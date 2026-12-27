"""fsspec's reference filesystem, over fsfast and fsspec targets.

The class is fsspec's, with these differences:

* fsfast targets are accepted whatever their ``asynchronous`` flag (below);
* ``cat`` finds each key in the merged ranges by binary search, and
  ``cat_ranges`` asks each fsfast target once for all its ranges;
* a target that gives fewer bytes than a reference states is a
  ``ReferenceNotReachable``, and a negative or oversized offset or size is a
  ``ValueError``;
* templates are ``{{name}}``; anything else in double braces is an error.
  ``gen`` needs ``simple_templates=False``, which renders with jinja2's
  sandbox, and is counted before it is made;
* ``start`` and ``end`` select from the reference as slicing does, on every
  release of fsspec, and never reach the target's other bytes;
* ``info`` gives the decoded length of a ``base64:`` value;
* with a ``fs=`` mapping, a reference without a protocol needs its ``None``
  entry;
* a Parquet set named by its location is read with the rules of
  :mod:`fsfast._reference_parquet`, and async calls load its partitions off
  the event loop. A mapper that the caller made is used as it is: one of
  fsspec's ``LazyReferenceMapper`` keeps fsspec's behaviour (it may hold
  changes that are not written yet, and code tells the two apart by identity),
  :class:`fsfast.LazyReferenceMapper` has ours.

fsspec refuses an async target whose ``asynchronous`` flag differs from the
reference filesystem's own, and wraps a synchronous one. fsfast's classes are
async, so the plain class refuses them where it accepts fsspec's local or
memory filesystem. Their coroutines are not bound to fsspec's event loop and
their sync methods need none, so the flag only has to agree.

The flag is never changed on the target itself: fsspec caches instances, so the
caller, or anyone asking for the same options, holds the same object. The
reference filesystem gets a *view* instead: a second object with the same
attribute dictionary (one Rust handle, listings cache and settings) and its
own mode.
"""

from __future__ import annotations

import asyncio
import base64
import itertools
import re
from bisect import bisect_right
from collections.abc import Iterable
from functools import lru_cache
from typing import Any

from fsspec.asyn import AsyncFileSystem, get_loop
from fsspec.core import split_protocol
from fsspec.implementations import reference as _fsspec
from fsspec.implementations.asyn_wrapper import AsyncFileSystemWrapper
from fsspec.implementations.reference import LazyReferenceMapper, ReferenceNotReachable
from fsspec.implementations.reference import ReferenceFileSystem as _Reference
from fsspec.utils import merge_offset_ranges

from ._base import FsfastFileSystem
from ._reference_parquet import BadPartition, ParquetMapper, remembering

__all__ = ["ReferenceFileSystem"]

_VIEW_CLASSES: dict[type, type] = {}

#: Most references the ``gen`` entries of one set may make, together.
MAX_GEN_ITEMS = 20_000_000
#: Longest URL or key that a template may expand to.
MAX_EXPANDED_LENGTH = 64 * 1024
# The largest offset plus size a target can be asked for.
_MAX_END = 2**63 - 1

_PLACEHOLDER = re.compile(r"\{\{(?:([A-Za-z0-9_]+)\}\})?")


class _BadReference(ValueError):
    """A reference whose offset or size no target can be asked for."""


class _ShortData(OSError):
    """A target gave fewer bytes than the reference states."""

    def __init__(self, url: str, got: int, need: int) -> None:
        super().__init__(f"{url}: {got} bytes where the reference states {need}")


def _short(key: str, url: str, got: int, need: int) -> ReferenceNotReachable:
    error = ReferenceNotReachable(key, url)
    error.__cause__ = _ShortData(url, got, need)
    return error


def _too_long() -> ValueError:
    return ValueError(
        f"a template expands to more than {MAX_EXPANDED_LENGTH} characters (MAX_EXPANDED_LENGTH)"
    )


def _bounded(text: str) -> str:
    if len(text) > MAX_EXPANDED_LENGTH:
        raise _too_long()
    return text


def _expand(url: str, templates: dict[str, Any]) -> str:
    """``url`` with each ``{{name}}`` replaced by the template of that name."""
    length = len(url)

    def value(match: re.Match[str]) -> str:
        nonlocal length
        name = match[1]
        if name is None or name not in templates:
            raise ValueError(
                f"{url!r}: only {{{{name}}}} with the name of a template may be "
                "written in double braces"
            )
        out = str(templates[name])
        # Checked before the result is built.
        length += len(out) - len(match[0])
        if length > MAX_EXPANDED_LENGTH:
            raise _too_long()
        return out

    return _PLACEHOLDER.sub(value, url)


def _count(dimension: dict[str, Any]) -> int:
    """How many items a ``gen`` entry's dimensions make, without making them."""
    total = 1
    for values in dimension.values():
        try:
            size = len(values)
        except OverflowError:
            size = MAX_GEN_ITEMS + 1
        # Each dimension too: ``itertools.product`` holds every one of them,
        # also when another is empty.
        if size > MAX_GEN_ITEMS:
            total = size
            break
        total *= size
    return total


class _Replay:
    """Results already at hand, given to fsspec's ``_cat_ranges`` so that its
    handling of errors (which differs between releases) applies to them."""

    def __init__(self, results: list[Any], batch_size: int | None) -> None:
        self._results = results
        self.batch_size = batch_size

    async def _cat_file(self, index: int, start: Any = None, end: Any = None) -> Any:
        result = self._results[index]
        if isinstance(result, BaseException):
            raise result
        return result


def _one_call(fs: Any) -> bool:
    """Whether ``fs`` is asked for many ranges at once. A wrapped synchronous
    filesystem is not: it would read them one after another."""
    return bool(getattr(fs, "async_impl", False)) and not isinstance(
        fs, AsyncFileSystemWrapper
    )


def _view_class(base: type) -> type:
    """A subclass of ``base`` whose instances can carry their own mode.

    The mode and the viewed filesystem live in slots, outside the shared
    attribute dictionary. An object of this class with empty slots (one made
    by ``base``'s code through ``type(self)``) behaves as ``base`` does.
    """
    try:
        return _VIEW_CLASSES[base]
    except KeyError:
        pass

    def get_mode(self: Any) -> bool:
        mode = getattr(self, "_fsfast_mode", None)
        return self.__dict__["asynchronous"] if mode is None else mode

    def set_mode(self: Any, value: bool) -> None:
        if getattr(self, "_fsfast_mode", None) is None:
            self.__dict__["asynchronous"] = value
        else:
            self._fsfast_mode = value

    def get_loop_of_view(self: Any) -> Any:
        # ``base.loop`` stores the loop it makes in the attribute dictionary,
        # which the viewed filesystem shares.
        if getattr(self, "_fsfast_mode", None) is None:
            return base.loop.fget(self)
        return None if self._fsfast_mode else get_loop()

    def token(self: Any) -> str:
        origin = getattr(self, "_fsfast_origin", None)
        # An independent memory store's token includes ``id(self)``.
        return base._fs_token.fget(self) if origin is None else origin._fs_token

    def eq(self: Any, other: object) -> bool:
        return isinstance(other, base) and self._fs_token == other._fs_token

    def reduce(self: Any) -> Any:
        origin = getattr(self, "_fsfast_origin", None)
        if origin is not None:
            return origin.__reduce__()
        # This class cannot be found by name; the base one can.
        factory, (_, args, kwargs), *state = base.__reduce__(self)
        return (factory, (base, args, kwargs), *state)

    cls = type(base)(
        base.__name__,
        (base,),
        {
            "__slots__": ("_fsfast_mode", "_fsfast_origin"),
            "__module__": base.__module__,
            "__qualname__": base.__qualname__,
            "asynchronous": property(get_mode, set_mode),
            "loop": property(get_loop_of_view),
            "_fs_token": property(token),
            "__eq__": eq,
            "__hash__": base.__hash__,
            "__reduce__": reduce,
        },
    )
    return _VIEW_CLASSES.setdefault(base, cls)


def _in_mode(fs: Any, asynchronous: bool) -> Any:
    """``fs``, or a view of it in the asked mode if it is an fsfast filesystem
    in the other one."""
    if not isinstance(fs, FsfastFileSystem) or bool(fs.asynchronous) == asynchronous:
        return fs
    origin = getattr(fs, "_fsfast_origin", None)
    if origin is not None:
        return _in_mode(origin, asynchronous)
    cls = _view_class(type(fs))
    view = object.__new__(cls)
    view.__dict__ = fs.__dict__
    view._fsfast_mode = asynchronous
    view._fsfast_origin = fs
    return view


def _within(first: int, last: int, start: Any, end: Any) -> tuple[int, int]:
    """The part of ``first..last`` that ``[start:end]`` selects. It never lies
    outside, and bounds that cross select nothing: a target asked for them may
    take the negative length for "to the end of the file"."""
    if start is None and end is None:
        return first, last
    low, high, _ = slice(start, end).indices(last - first)
    return first + low, first + max(low, high)


class _Targets(dict):
    """The reference filesystem's ``fss`` mapping: protocol -> filesystem."""

    def __init__(self, asynchronous: bool, targets: dict[Any, Any]) -> None:
        super().__init__()
        self._asynchronous = asynchronous
        for protocol, fs in targets.items():
            self[protocol] = fs

    def __setitem__(self, protocol: Any, fs: Any) -> None:
        super().__setitem__(protocol, _in_mode(fs, self._asynchronous))

    def __missing__(self, protocol: Any) -> Any:
        if protocol is None:
            raise ValueError(
                "a reference without a protocol needs a None entry in the fs= mapping"
            )
        raise KeyError(protocol)


_ReferenceFile = getattr(_fsspec, "ReferenceFile", None)  # not in older releases

if _ReferenceFile is not None:

    class _CheckedFile(_ReferenceFile):
        """fsspec's file over part of a target, refusing short data."""

        def _fetch_range(self, start: int, end: int) -> bytes:
            data = super()._fetch_range(start, end)
            need = min(end, self.end - self.start) - start
            if len(data) < need:
                raise _short(self.path, self.src_path, len(data), need)
            return data


class _Quiet:
    """A Parquet set for fsspec's grouping of paths by protocol, which only
    asks ``get``: a partition that cannot be read is the key's own error,
    raised where the key is looked up."""

    def __init__(self, references: Any) -> None:
        self._references = references

    def get(self, key: str) -> Any:
        try:
            return self._references.get(key)
        except BadPartition:
            return None


class ReferenceFileSystem(_Reference):
    """``fsspec.implementations.reference.ReferenceFileSystem``, usable with
    fsfast targets whatever their ``asynchronous`` flag, and refusing short
    data (see the module's documentation for every difference).

    Same options otherwise. ``install()`` of any fsfast protocol registers it
    for ``"reference"``. Code that imports fsspec's class directly does not
    get this.

    A target in the other mode is used through a view: ``ref.fss[protocol]``
    is then not the object passed in, though it is equal to it and shares its
    state.
    """

    def __init__(
        self,
        fo: Any,
        target: Any = None,
        ref_storage_args: Any = None,
        target_protocol: Any = None,
        target_options: Any = None,
        remote_protocol: Any = None,
        remote_options: Any = None,
        fs: Any = None,
        *args: Any,
        **kwargs: Any,
    ) -> None:
        # A location, not a mapping: a Parquet mapper made for it is ours.
        self._from_location = isinstance(fo, str)
        super().__init__(
            fo,
            target,
            ref_storage_args,
            target_protocol,
            target_options,
            remote_protocol,
            remote_options,
            fs,
            *args,
            **kwargs,
        )
        if isinstance(fs, dict) and None not in fs:
            # The base class put fsspec's local filesystem there.
            self.fss.pop(None, None)
        self._from_location = False

    @property
    def references(self) -> Any:
        return self._references

    @references.setter
    def references(self, value: Any) -> None:
        # fsspec's construction makes the mapper of a Parquet set itself.
        if self._from_location and type(value) is LazyReferenceMapper:
            value = ParquetMapper(value.root, value.fs, cache_size=value.cache_size)
        self._references = value

    def _parquet(self) -> ParquetMapper | None:
        references = self.references
        return references if isinstance(references, ParquetMapper) else None

    @property
    def fss(self) -> dict[Any, Any]:
        return self._targets

    @fss.setter
    def fss(self, targets: dict[Any, Any]) -> None:
        # The base class assigns this during construction, after
        # ``asynchronous`` is set, and fills it before checking the flags.
        self._targets = _Targets(bool(self.asynchronous), targets)

    # -- the set ------------------------------------------------------------

    def _process_references1(
        self, references: Any, template_overrides: Any = None
    ) -> None:
        gens = references.get("gen") or []
        if gens and self.simple_templates:
            raise ValueError("a reference set with 'gen' needs simple_templates=False")
        self.references = {}
        self._process_templates(references.get("templates", {}))
        compiled = None if self.simple_templates else self._compiler()

        @lru_cache(1000)
        def render(url: str) -> str:
            if compiled is None:
                return _expand(url, self.templates)
            return _bounded(compiled(url).render(**self.templates))

        for key, value in references.get("refs", {}).items():
            if isinstance(value, str):
                if value.startswith("base64:"):
                    base64.b64decode(value[7:])  # a bad value is refused here
                self.references[key] = value
            elif isinstance(value, dict):
                self.references[key] = _fsspec.json.dumps(value)
            elif self.templates:
                url = value[0]
                if "{{" in url:
                    url = render(url)
                self.references[key] = (
                    [url] if len(value) == 1 else [url, value[1], value[2]]
                )
            else:
                if compiled is None and isinstance(value, (list, tuple)) and value:
                    url = value[0]
                    if isinstance(url, str) and "{{" in url:
                        render(url)  # raises: there is no template to name
                self.references[key] = value
        self.references.update(self._process_gen(gens))

    def _compiler(self) -> Any:
        """``text -> compiled template``, in jinja2's sandbox."""
        import jinja2.sandbox

        return lru_cache(1000)(jinja2.sandbox.SandboxedEnvironment().from_string)

    def _process_templates(self, templates: dict[str, Any]) -> None:
        self.templates = {}
        if self.template_overrides is not None:
            templates.update(self.template_overrides)
        compiled = None
        for name, value in templates.items():
            if "{{" not in value:
                self.templates[name] = value
                continue
            if self.simple_templates:
                raise ValueError(
                    f"template {name!r}: a value cannot hold double braces "
                    "(simple_templates=False renders them)"
                )
            compiled = compiled or self._compiler()
            self.templates[name] = lambda temp=value, _compiled=compiled, **kwargs: (
                _bounded(_compiled(temp).render(**kwargs))
            )

    def _process_gen(self, gens: list[Any]) -> dict[str, list[Any]]:
        dimensions = []
        total = 0
        for gen in gens:
            dimension = {
                name: (
                    values
                    if isinstance(values, list)
                    else range(
                        values.get("start", 0), values["stop"], values.get("step", 1)
                    )
                )
                for name, values in gen["dimensions"].items()
            }
            total += _count(dimension)
            if total > MAX_GEN_ITEMS:
                raise ValueError(
                    f"'gen' makes more than {MAX_GEN_ITEMS} references (MAX_GEN_ITEMS)"
                )
            dimensions.append(dimension)
        if not gens:
            return {}
        compiled = self._compiler()
        out = {}
        for gen, dimension in zip(gens, dimensions):
            if ("offset" in gen) != ("length" in gen):
                raise ValueError(
                    "Both 'offset' and 'length' are required for a "
                    "reference generator entry if either is provided."
                )
            fields = (
                ["key", "url", "offset", "length"]
                if "offset" in gen
                else ["key", "url"]
            )
            templates = [compiled(gen[field]) for field in fields]
            for values in itertools.product(*dimension.values()):
                names = dict(zip(dimension, values))
                key, url, *extent = [
                    t.render(**names, **self.templates) for t in templates
                ]
                out[_bounded(key)] = [_bounded(url), *map(int, extent)]
        return out

    # -- reading ------------------------------------------------------------

    def _cat_common(self, path: str, start: Any = None, end: Any = None) -> tuple:
        """fsspec's, with the offset and size of a ranged reference checked."""
        url, first, last = _Reference._cat_common(self, path)  # the reference itself
        if (
            first is not None  # inline values and whole files have no range
            and (first < 0 or last < first or last > _MAX_END)
        ):
            raise _BadReference(
                f"reference {path!r}: offset {first} and size {last - first} are not a range"
            )
        if first is not None:
            first, last = _within(first, last, start, end)
        elif not isinstance(url, bytes):
            first, last = start, end  # a whole file: the target's to judge
        return url, first, last

    def _locate(self, path: str, start: Any, end: Any) -> tuple[Any, Any, Any, int]:
        """``_cat_common``, and how many bytes the target has to give. A whole
        file has no stated length."""
        url, first, last = self._cat_common(path)
        if first is not None:
            first, last = _within(first, last, start, end)
            return url, first, last, last - first
        return url, start, end, 0

    async def _cat_file(
        self, path: str, start: Any = None, end: Any = None, **kwargs: Any
    ) -> bytes:
        parquet = self._parquet()
        if parquet is None:
            url, first, last, need = self._locate(path, start, end)
        else:
            memo = await parquet.preload([self._strip_protocol(path)])
            with remembering(memo):
                url, first, last, need = self._locate(path, start, end)
        if isinstance(url, bytes):
            return url[start:end]
        protocol, _ = split_protocol(url)
        try:
            data = await self.fss[protocol]._cat_file(url, start=first, end=last)
        except Exception as e:
            raise ReferenceNotReachable(path, url) from e
        if len(data) < need:
            raise _short(path, url, len(data), need)
        return data

    def cat_file(
        self, path: str, start: Any = None, end: Any = None, **kwargs: Any
    ) -> bytes:
        url, first, last, need = self._locate(path, start, end)
        if isinstance(url, bytes):
            return url[start:end]
        protocol, _ = split_protocol(url)
        try:
            data = self.fss[protocol].cat_file(url, start=first, end=last)
        except Exception as e:
            raise ReferenceNotReachable(path, url) from e
        if len(data) < need:
            raise _short(path, url, len(data), need)
        return data

    def cat(
        self, path: Any, recursive: bool = False, on_error: str = "raise", **kwargs: Any
    ) -> Any:
        if isinstance(path, str) and recursive:
            raise NotImplementedError
        if isinstance(path, list) and (recursive or any("*" in p for p in path)):
            raise NotImplementedError
        if self._parquet() is None:
            return self._cat_keys(path, on_error, self.references)
        with remembering():
            return self._cat_keys(path, on_error, _Quiet(self.references))

    def _cat_keys(self, path: Any, on_error: str, grouping: Any) -> Any:
        out: dict[str, Any] = {}
        for protocol, paths in _fsspec._protocol_groups(path, grouping).items():
            inline = []
            ranged = []  # (key, url, start, end)
            for p in paths:
                try:
                    url, start, end = self._cat_common(p)
                    if not isinstance(url, (bytes, str)):
                        continue  # nan or None from a Parquet set
                except (FileNotFoundError, _BadReference, BadPartition) as err:
                    if on_error == "raise":
                        raise
                    if on_error != "omit":
                        out[p] = err
                    continue
                if isinstance(url, bytes):
                    inline.append((p, url))
                else:
                    ranged.append((p, url, start, end))
            out.update(inline)
            if ranged:
                self._cat_merged(self.fss[protocol], ranged, out)

        for key, value in out.copy().items():
            # Valid references whose fetch failed.
            if not isinstance(value, Exception) or isinstance(
                value, (_BadReference, BadPartition)
            ):
                continue
            if key in self.references or isinstance(value, _ShortData):
                reference = self.references[self._strip_protocol(key)]
                error = ReferenceNotReachable(key, reference)
                error.__cause__ = value
                if on_error == "raise":
                    raise error
                if on_error != "omit":
                    out[key] = error

        if len(out) == 1 and isinstance(path, str) and "*" not in path:
            return next(iter(out.values()))
        return out

    def _cat_merged(self, fs: Any, ranged: list[tuple], out: dict[str, Any]) -> None:
        """Read the targets of ``ranged`` with neighbouring ranges merged,
        whole files first, and put each key's bytes or error into ``out``."""
        whole = {url for _, url, start, _ in ranged if start is None}
        wanted = [item for item in ranged if item[2] is None]
        wanted += [
            item for item in ranged if item[2] is not None and item[1] not in whole
        ]
        paths, starts, ends = merge_offset_ranges(
            [item[1] for item in wanted],
            [item[2] for item in wanted],
            [item[3] for item in wanted],
            sort=True,
            max_gap=self.max_gap,
            max_block=self.max_block,
        )
        data = fs.cat_ranges(paths, starts, ends)

        # url -> the starts of its merged ranges, ascending, and (end, data).
        blocks: dict[str, tuple[list, list]] = {}
        for url, start, end, block in zip(paths, starts, ends, data):
            found = blocks.setdefault(url, ([], []))
            found[0].append(start)
            found[1].append((end, block))

        missed = []
        for key, url, start, end in ranged:
            if key in out:
                continue
            first, rest = blocks[url]
            if url in whole:
                block = rest[-1][1]
                piece = slice(start, end)
            else:
                # The last range that starts at or before this one.
                index = bisect_right(first, start) - 1
                stop, block = rest[index]
                if index < 0 or (stop is not None and end > stop):
                    missed.append((key, url, start, end))
                    continue
                piece = slice(start - first[index], end - first[index])
            out[key] = self._piece(url, block, piece, start, end)
        if missed:
            # Some releases' merge leaves a range out when ranges nest.
            data = fs.cat_ranges(*(list(column) for column in list(zip(*missed))[1:]))
            for (key, url, start, end), block in zip(missed, data):
                out[key] = self._piece(url, block, slice(None), start, end)

    def _piece(self, url: str, block: Any, piece: slice, start: Any, end: Any) -> Any:
        if isinstance(block, Exception):
            return block
        data = block[piece]
        # ``start`` is None for a whole file, which has no stated length. A
        # ranged reference into a file also read whole has one.
        if start is not None and len(data) < end - start:
            return _ShortData(url, len(data), end - start)
        return data

    def _sort_by_target(
        self,
        paths: list[str],
        starts: Any,
        ends: Any,
        results: list[Any],
        targets: dict[int, tuple[Any, list[tuple]]],
    ) -> None:
        """For ``_cat_ranges``: what is at hand or wrong goes into ``results``,
        what a target has to give into ``targets``."""
        for index, (path, start, end) in enumerate(zip(paths, starts, ends)):
            try:
                url, first, last, need = self._locate(path, start, end)
                if isinstance(url, bytes):
                    results[index] = url[start:end]
                    continue
                protocol, _ = split_protocol(url)
                try:
                    fs = self.fss[protocol]
                except Exception as e:
                    raise ReferenceNotReachable(path, url) from e
            except Exception as e:  # noqa: BLE001, that range's result
                results[index] = e
                continue
            targets.setdefault(id(fs), (fs, []))[1].append(
                (index, url, first, last, need)
            )

    async def _cat_ranges(
        self,
        paths: list[str],
        starts: Any,
        ends: Any,
        max_gap: int | None = None,
        batch_size: int | None = None,
        on_error: str = "return",
        **kwargs: Any,
    ) -> list[Any]:
        options = {
            "max_gap": max_gap,
            "batch_size": batch_size,
            "on_error": on_error,
            **kwargs,
        }
        if isinstance(paths, list):
            starts = starts if isinstance(starts, Iterable) else [starts] * len(paths)
            ends = ends if isinstance(ends, Iterable) else [ends] * len(paths)
        if (
            max_gap is not None
            or not isinstance(paths, list)
            or not (hasattr(starts, "__len__") and hasattr(ends, "__len__"))
            or not len(paths) == len(starts) == len(ends)
        ):
            return await super()._cat_ranges(paths, starts, ends, **options)  # raises

        parquet = self._parquet()
        memo = None
        if parquet is not None:
            memo = await parquet.preload([self._strip_protocol(p) for p in paths])
        results: list[Any] = [None] * len(paths)
        targets: dict[int, tuple[Any, list[tuple]]] = {}
        with remembering(memo):
            self._sort_by_target(paths, starts, ends, results, targets)
        if not all(_one_call(fs) for fs, _ in targets.values()):
            return await super()._cat_ranges(paths, starts, ends, **options)

        limit = batch_size or self.batch_size
        extra = {"batch_size": limit} if limit else {}

        async def fetch(fs: Any, items: list[tuple]) -> None:
            _, urls, firsts, lasts, _ = (list(column) for column in zip(*items))
            try:
                got = await fs._cat_ranges(
                    urls, firsts, lasts, on_error="return", **extra
                )
            except Exception as e:  # noqa: BLE001, each range's result
                got = [e] * len(items)
            for (index, url, _, _, need), data in zip(items, got):
                if isinstance(data, BaseException):
                    error = ReferenceNotReachable(paths[index], url)
                    error.__cause__ = data
                    results[index] = error
                elif len(data) < need:
                    results[index] = _short(paths[index], url, len(data), need)
                else:
                    results[index] = data

        await asyncio.gather(*(fetch(fs, items) for fs, items in targets.values()))
        if any(isinstance(result, BaseException) for result in results):
            replay = _Replay(results, self.batch_size)
            every = list(range(len(paths)))
            return await AsyncFileSystem._cat_ranges(
                replay, every, starts, ends, batch_size=batch_size, on_error=on_error
            )
        return results

    def _open(
        self,
        path: str,
        mode: str = "rb",
        block_size: int | None = None,
        cache_options: Any = None,
        **kwargs: Any,
    ) -> Any:
        if _ReferenceFile is not None:
            url, start, end = self._cat_common(path)
            if not isinstance(url, bytes) and (start is not None or end is not None):
                return _CheckedFile(
                    self,
                    path,
                    mode,
                    block_size=block_size,
                    cache_options=cache_options,
                    **kwargs,
                )
        # Older releases read through ``cat_file``, which checks.
        return super()._open(
            path, mode, block_size=block_size, cache_options=cache_options, **kwargs
        )

    # Listing and ``info`` of a Parquet set read partitions too.

    async def _info(self, path: str, **kwargs: Any) -> dict[str, Any]:
        parquet = self._parquet()
        if parquet is None:
            return await super()._info(path, **kwargs)
        key = self._strip_protocol(path)
        with remembering(await parquet.preload([key])):
            if self.references.get(key) is not None:
                return await super()._info(key, **kwargs)
        # A directory, or nothing: listing it reads all its partitions.
        return await asyncio.to_thread(self.info, path, **kwargs)

    async def _ls(self, path: str, detail: bool = True, **kwargs: Any) -> Any:
        if self._parquet() is None:
            return self.ls(path, detail, **kwargs)
        return await asyncio.to_thread(self.ls, path, detail, **kwargs)

    def info(self, path: str, **kwargs: Any) -> dict[str, Any]:
        out = super().info(path, **kwargs)
        if out["type"] == "file":
            value = self.references.get(path)
            if isinstance(value, str) and value.startswith("base64:"):
                value = value.encode()
            if isinstance(value, bytes) and value.startswith(b"base64:"):
                try:
                    out["size"] = len(base64.b64decode(value[7:]))
                except ValueError:
                    pass  # not base64 after all: reading it says so
        return out
