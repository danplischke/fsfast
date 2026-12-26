"""fsspec's reference filesystem, accepting fsfast targets in either mode.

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

from typing import Any

from fsspec.asyn import get_loop
from fsspec.implementations.reference import ReferenceFileSystem as _Reference

from ._base import FsfastFileSystem

__all__ = ["ReferenceFileSystem"]

_VIEW_CLASSES: dict[type, type] = {}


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


class _Targets(dict):
    """The reference filesystem's ``fss`` mapping: protocol -> filesystem."""

    def __init__(self, asynchronous: bool, targets: dict[Any, Any]) -> None:
        super().__init__()
        self._asynchronous = asynchronous
        for protocol, fs in targets.items():
            self[protocol] = fs

    def __setitem__(self, protocol: Any, fs: Any) -> None:
        super().__setitem__(protocol, _in_mode(fs, self._asynchronous))


class ReferenceFileSystem(_Reference):
    """``fsspec.implementations.reference.ReferenceFileSystem``, usable with
    fsfast targets whatever their ``asynchronous`` flag.

    Same options and behaviour otherwise. ``install()`` of any fsfast protocol
    registers it for ``"reference"``. Code that imports fsspec's class
    directly does not get this.

    A target in the other mode is used through a view: ``ref.fss[protocol]``
    is then not the object passed in, though it is equal to it and shares its
    state.
    """

    @property
    def fss(self) -> dict[Any, Any]:
        return self._targets

    @fss.setter
    def fss(self, targets: dict[Any, Any]) -> None:
        # The base class assigns this during construction, after
        # ``asynchronous`` is set, and fills it before checking the flags.
        self._targets = _Targets(bool(self.asynchronous), targets)
