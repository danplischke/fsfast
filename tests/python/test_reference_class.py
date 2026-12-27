"""``fsfast.ReferenceFileSystem`` against fsspec's class.

Where nothing else is said here, the two behave alike. The differences: data
checks (short data, offsets and sizes), templates and ``gen``, the size
``info`` gives of a ``base64:`` value, and a ``fs=`` mapping without ``None``.

The S3 tests need the services (``eval "$(scripts/test-services.sh env)"``);
the jinja2 ones need jinja2.
"""

from __future__ import annotations

import asyncio
import base64
import collections
import http.client
import json
import os
import tempfile
import threading
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit

import fsspec
import pytest
from fsspec.implementations.local import LocalFileSystem as FsspecLocal
from fsspec.implementations.reference import ReferenceFileSystem as FsspecReference
from fsspec.implementations.reference import ReferenceNotReachable
from fsspec.utils import merge_offset_ranges
from hypothesis import HealthCheck, given, settings
from hypothesis import strategies as st

import fsfast
from fsfast import _reference

DATA = bytes(range(256)) * 8
SMALL = bytes(reversed(range(200)))

# Some releases' merge shortens a merged range when a range nested in it
# follows, and fsspec's ``cat`` then leaves keys out.
NESTING_LOSES_KEYS = merge_offset_ranges(["a", "a"], [0, 1], [9, 2])[2] != [9]

#: fsfast targets (read in one call) and fsspec's local one (wrapped).
TARGETS = {
    "fsfast-local": lambda: fsfast.LocalFileSystem(),
    "fsspec-local": lambda: FsspecLocal(skip_instance_cache=True),
}


def _bounds_are_kept() -> bool:
    ref = FsspecReference(
        {"k": ["memory://bounds", 1, 2]}, fs=fsspec.filesystem("memory")
    )
    return ref._cat_common("k", 0, 9)[2] == 3


#: Whether this release of fsspec keeps ``end`` within the reference.
BOUNDS_ARE_KEPT = _bounds_are_kept()


@pytest.fixture(scope="module")
def files():
    """``(url of DATA, url of SMALL, url of a file that is not there)``."""
    with tempfile.TemporaryDirectory() as root:
        urls = []
        for name, data in (("data", DATA), ("small", SMALL)):
            path = os.path.join(root, name)
            with open(path, "wb") as f:
                f.write(data)
            urls.append("file://" + path.replace(os.sep, "/"))
        urls.append("file://" + os.path.join(root, "absent").replace(os.sep, "/"))
        yield tuple(urls)


def _outcome(call):
    """What a call gave: its value, or what it raised."""
    try:
        return _plain(call())
    except Exception as e:  # noqa: BLE001, whatever it raised
        return _plain(e)


def _plain(value):
    if isinstance(value, ReferenceNotReachable):
        return ("unreachable", value.reference, str(value.target))
    if isinstance(value, BaseException):
        # An exception left in a result by ``on_error="omit"`` carries the
        # path of the target that was asked.
        return ("error", type(value).__name__)
    if isinstance(value, dict):
        return {k: _plain(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [_plain(v) for v in value]
    return value


# ---------------------------------------------------------------------------
# the same as fsspec's (T2)


@st.composite
def _sets(draw, files):
    """A version 0 or 1 reference set whose ranges lie within their files."""
    data, small, absent = files
    templated = draw(st.booleans())
    refs = {}
    for i in range(draw(st.integers(1, 8))):
        key = draw(st.sampled_from([f"k{i}", f"a/k{i}", f"a/b/k{i}"]))
        kind = draw(
            st.sampled_from(
                ["range"] * 5
                + ["whole", "text", "base64", "object", "target", "absent"]
            )
        )
        url, size = draw(st.sampled_from([(data, len(DATA)), (small, len(SMALL))]))
        if templated and kind == "target":
            kind = "range"  # a null URL is not for a set with templates
        if templated and url == data and kind in ("range", "whole"):
            url = "{{u}}"
        # Disjoint slots where nested ranges would lose keys (above).
        low = i * 25 if NESTING_LOSES_KEYS else 0
        high = low + 24 if NESTING_LOSES_KEYS else size
        offset = draw(st.integers(low, high))
        length = draw(
            st.integers(0, (high - offset) if NESTING_LOSES_KEYS else size - offset)
        )
        refs[key] = {
            "range": [url, offset, length],
            "whole": [url],
            "text": "text",
            "base64": "base64:" + base64.b64encode(DATA[:offset]).decode(),
            "object": {"zarr_format": 2},
            "target": [None, offset, length],
            "absent": [absent, 0, 4],
        }[kind]
    if templated:
        return {"version": 1, "templates": {"u": data}, "refs": refs}
    return refs


def _copy(refs):
    # The classes change what they are given (templates, version 0 objects).
    return {k: dict(v) if isinstance(v, dict) else v for k, v in refs.items()}


BOUND = st.one_of(
    st.none(), st.integers(-60, 60), st.sampled_from([0, 10**6, -(10**6)])
)
ON_ERROR = st.sampled_from(["raise", "omit", "return"])


@pytest.mark.parametrize("target", TARGETS)
@settings(max_examples=60, deadline=None, suppress_health_check=list(HealthCheck))
@given(data=st.data())
# spec: none
# fsspec's behaviour with the same targets.
def test_the_same_answers_as_fsspec(files, target, data):
    refs = data.draw(_sets(files))
    keys = list(refs.get("refs", refs))
    options = {
        "target": files[0],
        "max_gap": data.draw(st.sampled_from([-1, 0, 30, 64_000])),
    }
    ours = fsfast.ReferenceFileSystem(_copy(refs), fs=TARGETS[target](), **options)
    theirs = FsspecReference(
        _copy(refs), fs=TARGETS[target](), skip_instance_cache=True, **options
    )

    def same(call):
        want = _outcome(lambda: call(theirs))
        assert _outcome(lambda: call(ours)) == want

    def fsspecs(key, start, end):
        """The bounds to give fsspec. Where they cross, and on older releases
        always, it may read past the reference, which ours never does."""
        reference = refs.get("refs", refs).get(key)
        if isinstance(reference, list) and len(reference) == 3:
            low, high, _ = slice(start, end).indices(reference[2])
            if high < low or not BOUNDS_ARE_KEPT:
                return low, max(low, high)
        return start, end

    names = st.sampled_from(keys + ["missing", "a", "a/b", ""])
    key, start, end = data.draw(names), data.draw(BOUND), data.draw(BOUND)

    def bounds(fs, key, start, end):
        return fsspecs(key, start, end) if fs is theirs else (start, end)

    def cat_file(fs):
        low, high = bounds(fs, key, start, end)
        return fs.cat_file(key, start=low, end=high)

    same(cat_file)
    some = data.draw(st.lists(st.sampled_from(keys + ["missing"]), max_size=6))
    mode = data.draw(ON_ERROR)
    # ``cat`` of a key whose reference has no URL asks the default target,
    # which is the only one here.
    same(lambda fs: fs.cat(some, on_error=mode))
    same(lambda fs: fs.cat(key, on_error=mode))
    starts = data.draw(st.lists(BOUND, min_size=len(some), max_size=len(some)))
    ends = data.draw(st.lists(BOUND, min_size=len(some), max_size=len(some)))

    def cat_ranges(fs, starts, ends):
        each = [bounds(fs, *item) for item in zip(some, starts, ends)]
        lows, highs = [low for low, _ in each], [high for _, high in each]
        return fs.cat_ranges(some, lows, highs, on_error=mode)

    same(lambda fs: cat_ranges(fs, starts, ends))
    every = len(some)
    same(lambda fs: cat_ranges(fs, [start] * every, [end] * every))
    for detail in (False, True):
        same(lambda fs, detail=detail: fs.ls(key, detail=detail))
        same(lambda fs, detail=detail: fs.find(key, detail=detail))
    same(lambda fs: fs.glob("a/*"))
    same(lambda fs: list(fs.walk("")))
    # The difference: ``info``, and ``du`` which asks it, give the decoded
    # length of a ``base64:`` value.
    decoded = {
        k: len(base64.b64decode(v[7:]))
        for k, v in refs.get("refs", refs).items()
        if isinstance(v, str) and v.startswith("base64:")
    }
    want = _outcome(lambda: theirs.du("", total=False))
    if isinstance(want, dict):
        want |= {k: n for k, n in decoded.items() if k in want}
    assert _outcome(lambda: ours.du("", total=False)) == want
    want = _outcome(lambda: theirs.info(key))
    if key in decoded:
        want["size"] = decoded[key]
    assert _outcome(lambda: ours.info(key)) == want


@pytest.mark.parametrize("target", TARGETS)
@pytest.mark.parametrize(
    "arguments",
    [
        {"paths": "k", "starts": [0], "ends": [1]},
        {"paths": ["k"], "starts": [0, 1], "ends": [1]},
        {"paths": ["k"], "starts": [0], "ends": [1], "max_gap": 3},
        {"paths": ["k"], "starts": (0,), "ends": iter([4])},
        {"paths": [], "starts": [], "ends": []},
    ],
    ids=["not-a-list", "lengths", "max_gap", "iterables", "empty"],
)
# spec: none
# fsspec's checks of the arguments of cat_ranges.
def test_cat_ranges_takes_the_arguments_fsspec_takes(files, target, arguments):
    refs = {"k": [files[0], 3, 9]}
    ours = fsfast.ReferenceFileSystem(dict(refs), fs=TARGETS[target]())
    theirs = FsspecReference(dict(refs), fs=TARGETS[target](), skip_instance_cache=True)
    again = dict(arguments)
    if "ends" in arguments and not isinstance(arguments["ends"], list):
        again["ends"] = iter([4])
    assert _outcome(lambda: ours.cat_ranges(**arguments)) == _outcome(
        lambda: theirs.cat_ranges(**again)
    )


# ---------------------------------------------------------------------------
# merged and batched reads (T3)


@st.composite
def _ranges(draw):
    """``[(offset, size) or None for the whole file]``: overlapping, nested,
    repeated and empty ones."""
    ranged = st.tuples(st.integers(0, 90), st.integers(0, 40))
    out = draw(
        st.lists(st.one_of(ranged, ranged, ranged, st.none()), min_size=1, max_size=10)
    )
    return out + draw(st.lists(st.sampled_from(out), max_size=3))


@pytest.mark.parametrize("target", TARGETS)
@settings(max_examples=150, deadline=None, suppress_health_check=list(HealthCheck))
@given(
    ranges=_ranges(),
    max_gap=st.sampled_from([-(10**9), -1, 0, 1, 7, 10**9]),
    max_block=st.sampled_from([None, -1, 0, 1, 20, 10**12]),
)
# spec: none
# A direct read of the target.
def test_each_result_equals_a_direct_read(files, target, ranges, max_gap, max_block):
    url, small = files[0], files[1]
    refs, want = {}, {}
    for i, extent in enumerate(ranges):
        for name, source, data in (("d", url, DATA), ("s", small, SMALL)):
            key = f"{name}{i}"
            if extent is None:
                refs[key], want[key] = [source], data
            else:
                offset, size = extent
                refs[key], want[key] = (
                    [source, offset, size],
                    data[offset : offset + size],
                )
    ref = fsfast.ReferenceFileSystem(
        refs, fs=TARGETS[target](), max_gap=max_gap, max_block=max_block
    )
    keys = list(want)
    assert ref.cat(keys) == want
    none = [None] * len(keys)
    assert ref.cat_ranges(keys, none, none) == [want[k] for k in keys]
    starts, ends = [1] * len(keys), [-1] * len(keys)
    # The bounds of a whole file are the target's to judge.
    part = [k for k in keys if len(refs[k]) == 3]
    got = ref.cat_ranges(part, starts[: len(part)], ends[: len(part)])
    assert got == [want[k][1:-1] for k in part]
    for key in keys[:3]:
        assert ref.cat_file(key) == want[key]


class _Counting(fsspec.asyn.AsyncFileSystem):
    """An async target that records what it is asked for."""

    protocol = "counting"
    cachable = False

    def __init__(self, data: bytes = DATA, **kwargs):
        super().__init__(**kwargs)
        self.data = data
        self.calls: list[tuple] = []

    async def _cat_file(self, path, start=None, end=None, **kwargs):
        self.calls.append(("cat_file", path, start, end))
        return self.data[start:end]

    async def _info(self, path, **kwargs):
        self.calls.append(("info", path))
        return {"name": path, "type": "file", "size": len(self.data)}

    async def _cat_ranges(self, paths, starts, ends, **kwargs):
        self.calls.append(("cat_ranges", len(paths)))
        return [self.data[s:e] for s, e in zip(starts, ends)]


# spec: none
# fsfast's rule: the ranges of one call to one target go to it at once.
def test_cat_ranges_asks_each_target_once():
    mine, other = _Counting(), _Counting(SMALL)
    other.protocol = "other"
    refs = {f"a{i}": ["counting://x", i, 3] for i in range(20)}
    refs |= {f"b{i}": ["other://y", i, 3] for i in range(10)}
    refs["inline"] = "text"
    ref = fsfast.ReferenceFileSystem(refs, fs={"counting": mine, "other": other})
    keys = list(refs)
    got = ref.cat_ranges(keys, [None] * len(keys), [None] * len(keys))
    assert (
        got[:2] == [DATA[0:3], DATA[1:4]]
        and got[20] == SMALL[0:3]
        and got[-1] == b"text"
    )
    assert mine.calls == [("cat_ranges", 20)] and other.calls == [("cat_ranges", 10)]


# spec: none
# fsspec's behaviour: what a target raises as a whole is each key's error.
def test_a_target_that_fails_as_a_whole():
    class Broken(_Counting):
        async def _cat_ranges(self, paths, starts, ends, **kwargs):
            raise PermissionError("no")

    ref = fsfast.ReferenceFileSystem(
        {"a": ["counting://x", 0, 2], "b": ["counting://x", 2, 2]}, fs=Broken()
    )
    got = ref.cat_ranges(["a", "b", "missing"], None, None)
    assert [type(x) for x in got] == [
        ReferenceNotReachable,
        ReferenceNotReachable,
        FileNotFoundError,
    ]
    assert isinstance(got[0].__cause__, PermissionError)


# ---------------------------------------------------------------------------
# short data (T4)


def _raises_from_cat_ranges() -> bool:
    """Whether this release's ``cat_ranges(on_error="raise")`` raises."""
    ref = FsspecReference({}, fs=_Counting(), skip_instance_cache=True)
    return isinstance(
        _outcome(lambda: ref.cat_ranges(["x"], 0, 1, on_error="raise")), tuple
    )


def _short(error):
    assert isinstance(error, ReferenceNotReachable), error
    assert "where the reference states" in str(error.__cause__), error.__cause__


@pytest.mark.parametrize("target", [*TARGETS, "fsfast-memory"])
# spec: none
# fsfast's rule: fewer bytes than the reference states is an error.
def test_short_data_is_an_error(files, target):
    if target == "fsfast-memory":
        fs = fsfast.MemoryFileSystem(global_store=False, skip_instance_cache=True)
        fs.pipe_file("/small", SMALL)
        url = "memory:///small"
    else:
        fs, url = TARGETS[target](), files[1]
    # ``short`` states 50 bytes from 180 of a file of 200; ``good`` fits.
    refs = {"short": [url, 180, 50], "good": [url, 0, 5], "past": [url, 500, 5]}
    ref = fsfast.ReferenceFileSystem(refs, fs=fs, max_gap=-1)

    for key in ("short", "past"):
        with pytest.raises(ReferenceNotReachable) as error:
            ref.cat_file(key)
        _short(error.value)

        async def main(key=key):
            await ref._cat_file(key)

        with pytest.raises(ReferenceNotReachable):
            asyncio.run(main())
        for paths in (key, [key, "good"]):
            with pytest.raises(ReferenceNotReachable) as error:
                ref.cat(paths)
            _short(error.value)
        with pytest.raises(ReferenceNotReachable):
            ref.cat(f"reference://{key}")
        returned = ref.cat([key, "good"], on_error="return")
        _short(returned[key])
        assert returned["good"] == SMALL[:5]
        # As fsspec treats a target's error with "omit": the bare error stays.
        assert isinstance(ref.cat([key, "good"], on_error="omit")[key], OSError)
        got = ref.cat_ranges([key, "good"], None, None)
        _short(got[0])
        assert got[1] == SMALL[:5]
        if _raises_from_cat_ranges():
            with pytest.raises(ReferenceNotReachable):
                ref.cat_ranges([key, "good"], None, None, on_error="raise")
        with pytest.raises(ReferenceNotReachable), ref.open(key) as f:
            f.read()
    with pytest.raises(ReferenceNotReachable), ref.open("short", block_size=8) as f:
        f.seek(10)
        f.read(20)


@pytest.mark.parametrize("target", TARGETS)
# spec: none
# Bounds select as in slicing (nothing if they cross), and never bytes of the
# target outside the reference.
def test_bounds_stay_within_the_reference(files, target):
    refs = {"one": [files[0], 10, 1], "ten": [files[0], 10, 10]}
    ref = fsfast.ReferenceFileSystem(refs, fs=TARGETS[target]())
    for key, start, end in [("one", 1, -1), ("ten", 5, 3), ("ten", 99, 2)]:
        assert ref.cat_file(key, start=start, end=end) == b""
        assert ref.cat_ranges([key], [start], [end]) == [b""]
    for start, end in [(5, 50), (-50, None), (-50, 50), (None, 11)]:
        want = [DATA[10:20][start:end]]
        assert [ref.cat_file("ten", start=start, end=end)] == want
        assert ref.cat_ranges(["ten"], [start], [end]) == want


@pytest.mark.parametrize("target", TARGETS)
# spec: none
# The asked range within a reference is what the target owes; a whole file has
# no stated length, and past the end of an inline value is slicing.
def test_what_is_not_short_data(files, target):
    url = files[1]
    refs = {"short": [url, 180, 50], "whole": [url], "inline": "abc"}
    ref = fsfast.ReferenceFileSystem(refs, fs=TARGETS[target]())
    assert ref.cat_file("short", start=0, end=20) == SMALL[180:]
    assert ref.cat_file("short", start=5, end=15) == SMALL[185:195]
    assert ref.cat_ranges(["short"], [0], [20]) == [SMALL[180:]]
    if _reference._ReferenceFile is not None:  # older releases load it whole
        with ref.open("short", block_size=0) as f:
            assert f.read(20) == SMALL[180:]
    assert ref.cat_file("whole", start=190, end=900) == SMALL[190:]
    assert ref.cat_ranges(["whole", "inline"], [190, 1], [900, 99]) == [
        SMALL[190:],
        b"bc",
    ]
    assert ref.cat_file("inline", start=2, end=50) == b"c"
    assert ref.cat(["whole", "inline"]) == {"whole": SMALL, "inline": b"abc"}


# spec: none
# A range that lies in a file also read whole has its stated length checked.
def test_short_data_within_a_file_that_is_read_whole(files):
    ref = fsfast.ReferenceFileSystem(
        {"whole": [files[1]], "short": [files[1], 190, 30]}, fs=fsfast.LocalFileSystem()
    )
    got = ref.cat(["whole", "short"], on_error="return")
    assert got["whole"] == SMALL
    _short(got["short"])


# ---------------------------------------------------------------------------
# a target replaced during a read, on S3 (T5)


class _Replacing(BaseHTTPRequestHandler):
    """Forwards to the S3 service. When armed, lets one ``GET`` through, runs
    the hook and only then lets the others go."""

    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def _forward(self):
        server = self.server
        body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        first = False
        if self.command == "GET" and server.hook is not None:
            with server.lock:
                first, server.first_taken = not server.first_taken, True
                server.gets += 1
            if not first:
                server.replaced.wait(30)
        upstream = http.client.HTTPConnection(*server.upstream, timeout=30)
        upstream.request(self.command, self.path, body, dict(self.headers))
        answer = upstream.getresponse()
        payload = answer.read()
        if first:
            server.hook()
            server.replaced.set()
        self.send_response_only(answer.status)
        for name, value in answer.getheaders():
            if name.lower() not in (
                "transfer-encoding",
                "content-length",
                "connection",
            ):
                self.send_header(name, value)
        length = (
            answer.getheader("content-length")
            if self.command == "HEAD"
            else len(payload)
        )
        self.send_header("Content-Length", str(length))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(payload)
        upstream.close()

    do_GET = do_HEAD = do_PUT = do_POST = do_DELETE = _forward


@pytest.fixture
def replacing():
    endpoint = os.environ.get("FSFAST_TEST_S3_ENDPOINT")
    if not endpoint:
        pytest.skip("FSFAST_TEST_S3_ENDPOINT not set")
    credentials = {
        "key": os.environ["FSFAST_TEST_S3_KEY"],
        "secret": os.environ["FSFAST_TEST_S3_SECRET"],
    }
    server = ThreadingHTTPServer(("127.0.0.1", 0), _Replacing)
    server.upstream = (urlsplit(endpoint).hostname, urlsplit(endpoint).port)
    server.hook = None
    server.first_taken, server.gets = False, 0
    server.lock, server.replaced = threading.Lock(), threading.Event()
    threading.Thread(target=server.serve_forever, daemon=True).start()
    direct = fsfast.S3FileSystem(
        endpoint_url=endpoint, skip_instance_cache=True, **credentials
    )
    bucket = f"fsfast-ref-{uuid.uuid4().hex[:12]}"
    direct.mkdir(bucket)
    proxied = fsfast.S3FileSystem(
        endpoint_url=f"http://127.0.0.1:{server.server_address[1]}",
        request_size=64 * 1024,
        skip_instance_cache=True,
        **credentials,
    )
    yield server, direct, proxied, f"{bucket}/big"
    server.shutdown()
    server.server_close()
    direct.rm(bucket, recursive=True)


SIZE = 1 << 20


@pytest.mark.parametrize("call", ["cat_file", "cat", "cat_ranges", "open"])
# spec: none
# fsfast's rule: the bytes of one result come from one version of the object,
# on a target that can pin.
def test_a_replaced_target_is_an_error_not_a_mixture(replacing, call):
    server, direct, proxied, path = replacing
    direct.pipe_file(path, b"a" * SIZE)
    url = f"s3://{path}"
    # Two neighbouring ranges, so that ``cat`` and ``cat_ranges`` merge them.
    refs = {
        "x": [url, 0, SIZE // 2],
        "y": [url, SIZE // 2, SIZE // 2],
        "all": [url, 0, SIZE],
    }
    ref = fsfast.ReferenceFileSystem(refs, fs=proxied)
    server.hook = lambda: direct.pipe_file(path, b"b" * SIZE)

    def read():
        if call == "cat_file":
            return ref.cat_file("all")
        if call == "cat":
            return b"".join(ref.cat(["x", "y"]).values())
        if call == "cat_ranges":
            return b"".join(ref.cat_ranges(["x", "y"], None, None, on_error="return"))
        with ref.open("all", block_size=64 * 1024, cache_type="none") as f:
            return f.read(SIZE // 2) + f.read()

    try:
        got = read()
    except (ReferenceNotReachable, TypeError, fsfast.PreconditionFailed) as error:
        # TypeError: joining the errors that cat_ranges returned. An open file
        # raises the target's own error, as fsspec's does.
        expected = {"cat_ranges": TypeError, "open": fsfast.PreconditionFailed}
        assert isinstance(
            error, (ReferenceNotReachable, expected.get(call, ReferenceNotReachable))
        )
    else:
        pytest.fail(f"no error: {got.count(b'a')} old and {got.count(b'b')} new bytes")
    assert server.gets > 1


# ---------------------------------------------------------------------------
# templates and gen (T6)


def _versioned(refs, templates=None, gen=None):
    out = {"version": 1, "refs": refs}
    if templates is not None:
        out["templates"] = templates
    if gen is not None:
        out["gen"] = gen
    return out


def _made(spec, **options):
    return fsfast.ReferenceFileSystem(spec, fs=_Counting(), **options).references


# spec: KERCHUNK:2:2
# References specification, "Version 1": templates are named strings used in
# URLs.
def test_plain_names_are_replaced():
    spec = _versioned(
        {
            "a": ["{{u}}/a", 0, 1],
            "b": ["counting://{{h_1}}/{{u}}{{h_1}}"],
            "c": ["counting://{literal}}/{0}/}", 1, 2],
            "d": "{{not a url}}",
        },
        templates={"u": "counting://x", "h_1": "{h}"},
    )
    assert _made(spec) == {
        "a": ["counting://x/a", 0, 1],
        "b": ["counting://{h}/counting://x{h}"],
        "c": ["counting://{literal}}/{0}/}", 1, 2],
        "d": "{{not a url}}",
    }


# spec: none
# fsspec's template_overrides option.
def test_overrides_replace_and_add_templates():
    spec = _versioned({"a": ["{{u}}/{{v}}"]}, templates={"u": "counting://old"})
    made = _made(spec, template_overrides={"u": "counting://new", "v": "w"})
    assert made == {"a": ["counting://new/w"]}


@pytest.mark.parametrize(
    "url",
    [
        "{{ u }}",
        "{{missing}}",
        "{{u|upper}}",
        "{{u()}}",
        "{{u.x}}",
        "{{1+1}}",
        "{{}}",
        "{{{u}}}",
        "counting://{{u",
    ],
)
@pytest.mark.parametrize(
    "templates", [None, {"u": "counting://x"}], ids=["none", "some"]
)
# spec: none
# fsfast's rule by default, {{name}} only (spec-coverage/KERCHUNK.tsv,
# deviation KERCHUNK:2:13: the specification has jinja2 render them).
def test_other_forms_in_double_braces_are_refused(url, templates):
    with pytest.raises(ValueError, match="only {{name}}"):
        _made(_versioned({"a": [url, 0, 1]}, templates=templates))


# spec: none
# fsfast's rule: with no templates, a name has nothing to stand for.
def test_a_name_without_templates_is_refused():
    with pytest.raises(ValueError, match="only {{name}}"):
        _made(_versioned({"a": ["{{u}}"]}))


# spec: none
# fsfast's rule (deviation KERCHUNK:2:14): a template that takes variables
# needs simple_templates=False.
def test_a_template_value_cannot_hold_braces():
    with pytest.raises(ValueError, match="simple_templates=False"):
        _made(_versioned({}, templates={"f": "{{c}}"}))


# spec: none
# fsfast's limit, MAX_EXPANDED_LENGTH.
def test_the_expanded_length_is_limited():
    limit = _reference.MAX_EXPANDED_LENGTH
    spec = _versioned({"a": ["{{u}}{{u}}"]}, templates={"u": "x" * (limit // 2)})
    assert len(_made(spec, remote_protocol="counting")["a"][0]) == limit
    for url in ("{{u}}{{u}}y", "{{u}}" * 100_000):
        spec = _versioned({"a": [url]}, templates={"u": "x" * (limit // 2)})
        with pytest.raises(ValueError, match="MAX_EXPANDED_LENGTH"):
            _made(spec)


GEN = [{"key": "k{{i}}", "url": "{{u}}", "dimensions": {"i": {"stop": 2}}}]


# spec: none
# fsfast's rule (deviation KERCHUNK:2:3): gen needs simple_templates=False.
def test_gen_needs_jinja():
    with pytest.raises(ValueError, match="simple_templates=False"):
        _made(_versioned({}, templates={"u": "counting://x"}, gen=GEN))
    assert _made(_versioned({"a": "b"}, gen=[])) == {"a": "b"}


# The example of the specification and what it says it evaluates to.
EXAMPLE = {
    "version": 1,
    "templates": {"u": "server.domain/path", "f": "{{c}}"},
    "gen": [
        {
            "key": "gen_key{{i}}",
            "url": "http://{{u}}_{{i}}",
            "offset": "{{(i + 1) * 1000}}",
            "length": "1000",
            "dimensions": {"i": {"stop": 5}},
        }
    ],
    "refs": {
        "key0": "data",
        "key1": ["http://target_url", 10000, 100],
        "key2": ["http://{{u}}", 10000, 100],
        "key3": ["http://{{f(c='text')}}", 10000, 100],
    },
}
EVALUATED = {
    "key0": "data",
    "key1": ["http://target_url", 10000, 100],
    "key2": ["http://server.domain/path", 10000, 100],
    "key3": ["http://text", 10000, 100],
    **{
        f"gen_key{i}": [f"http://server.domain/path_{i}", 1000 * (i + 1), 1000]
        for i in range(5)
    },
}


# spec: KERCHUNK:2:4 KERCHUNK:2:5 KERCHUNK:2:11 KERCHUNK:2:12 KERCHUNK:2:15
# References specification, "Version 1": its own example.
def test_the_example_of_the_specification():
    pytest.importorskip("jinja2")
    spec = {**EXAMPLE, "templates": dict(EXAMPLE["templates"])}
    ref = fsfast.ReferenceFileSystem(spec, fs=_Counting(), simple_templates=False)
    assert ref.references == EVALUATED


# spec: none
# fsfast's rule: jinja2's sandbox.
def test_jinja_runs_in_its_sandbox():
    jinja2 = pytest.importorskip("jinja2")
    spec = _versioned({"a": ["{{u.__class__.__mro__}}"]}, templates={"u": "x"})
    with pytest.raises(jinja2.exceptions.SecurityError):
        _made(spec, simple_templates=False)
    spec = _versioned({"a": ["{{ 'x' * 70000 }}"]}, templates={"u": "x"})
    with pytest.raises(ValueError, match="MAX_EXPANDED_LENGTH"):
        _made(spec, simple_templates=False)


# spec: KERCHUNK:2:8 KERCHUNK:2:9 KERCHUNK:2:10 KERCHUNK:2:19
# References specification, "Version 1": dimensions are lists or ranges, and
# several form a cartesian product.
def test_gen_dimensions():
    pytest.importorskip("jinja2")
    gen = [
        {
            "key": "{{i}}.{{j}}",
            "url": "counting://{{i}}/{{j}}",
            "dimensions": {"i": {"start": 1, "stop": 8, "step": 3}, "j": [5, 2]},
        },
        {"key": "n", "url": "counting://n", "dimensions": {"z": {"stop": 1}}},
    ]
    assert _made(_versioned({}, gen=gen), simple_templates=False) == {
        **{f"{i}.{j}": [f"counting://{i}/{j}"] for i in (1, 4, 7) for j in (5, 2)},
        "n": ["counting://n"],
    }


@pytest.mark.parametrize("given_field", ["offset", "length"])
# spec: KERCHUNK:2:6 KERCHUNK:2:7
# References specification, "Version 1": each is required with the other.
def test_gen_offset_and_length_go_together(given_field):
    pytest.importorskip("jinja2")
    gen = [{**GEN[0], "url": "counting://x", given_field: "1"}]
    with pytest.raises(ValueError, match="Both 'offset' and 'length'"):
        _made(_versioned({}, gen=gen), simple_templates=False)


# ---------------------------------------------------------------------------
# limits (T7)


def _many(*dimensions, entries=1):
    entry = {
        "key": "{{d0}}",
        "url": "counting://x",
        "dimensions": {f"d{i}": d for i, d in enumerate(dimensions)},
    }
    return _versioned({}, gen=[entry] * entries)


@pytest.mark.parametrize(
    "spec",
    [
        _many({"stop": 10**12}),
        _many({"stop": 10**6}, {"stop": 10**6}),
        _many({"stop": 10**30}),
        _many([1] * 5000, [1] * 5000),
        _many({"stop": 0}, {"stop": 10**12}),
        _many({"stop": 7_000_000}, entries=3),
    ],
    ids=[
        "one",
        "product",
        "beyond-len",
        "lists",
        "beside-an-empty-one",
        "entries-together",
    ],
)
# spec: none
# fsfast's limit, MAX_GEN_ITEMS: counted before anything is made.
def test_gen_is_counted_before_it_is_made(spec):
    pytest.importorskip("jinja2")
    with pytest.raises(ValueError, match="MAX_GEN_ITEMS"):
        _made(spec, simple_templates=False)


@pytest.mark.parametrize(
    "offset, size",
    [(-1, 4), (4, -1), (-4, -4), (2**63, 0), (0, 2**63), (2**62, 2**62), (10**30, 1)],
)
# spec: KERCHUNK:1:2
# References specification, "Version 0": an offset and a length in bytes.
def test_offsets_and_sizes_that_are_no_range(files, offset, size):
    refs = {"bad": [files[0], offset, size], "good": [files[0], 0, 2]}
    for fs in (fsfast.LocalFileSystem(), FsspecLocal(skip_instance_cache=True)):
        ref = fsfast.ReferenceFileSystem(refs, fs=fs)
        for call in (ref.cat_file, ref.cat, ref.open):
            with pytest.raises(ValueError, match="not a range"):
                call("bad")
        assert ref.cat(["bad", "good"], on_error="omit") == {"good": DATA[:2]}
        returned = ref.cat(["bad", "good"], on_error="return")
        assert isinstance(returned["bad"], ValueError)
        got = ref.cat_ranges(["bad", "good"], None, None)
        assert isinstance(got[0], ValueError) and got[1] == DATA[:2]


# spec: none
# The largest range a target can be asked for.
def test_the_largest_range_is_accepted(files):
    ref = fsfast.ReferenceFileSystem(
        {"k": [files[0], 0, 2**63 - 1]}, fs=fsfast.LocalFileSystem()
    )
    assert ref.cat_file("k", end=4) == DATA[:4]


# ---------------------------------------------------------------------------
# values, info and the fs= mapping


# spec: KERCHUNK:1:1 KERCHUNK:1:3 KERCHUNK:2:17 KERCHUNK:2:18
# References specification, "Version 0" and "Version 1": the forms of a value.
def test_the_value_forms_of_version_0(files):
    refs = {
        "text": "data",
        "object": {"a": 1},
        "whole": [files[1]],
        "part": [files[1], 2, 3],
    }
    ref = fsfast.ReferenceFileSystem(refs, fs=fsfast.LocalFileSystem())
    assert json.loads(ref.cat_file("object")) == {"a": 1}
    assert ref.cat(list(refs)) == {
        "text": b"data",
        # fsspec writes the object out with whichever JSON library it has.
        "object": ref.cat_file("object"),
        "whole": SMALL,
        "part": SMALL[2:5],
    }


# spec: KERCHUNK:2:1
# References specification, "Version 1": the version must be 1.
def test_any_other_version_is_refused():
    with pytest.raises(ValueError, match="version"):
        _made({"version": 2, "refs": {}})


@pytest.mark.parametrize("raw", [b"", b"a", b"ab", b"abc", DATA], ids=len)
# spec: KERCHUNK:2:16
# References specification, "Version 1": "base64:" values are binary.
def test_info_of_a_base64_value_is_the_decoded_length(raw):
    encoded = "base64:" + base64.b64encode(raw).decode()
    for value in (encoded, encoded.encode()):
        ref = fsfast.ReferenceFileSystem({"d/k": value}, fs=_Counting())
        assert ref.info("d/k")["size"] == ref.size("d/k") == len(raw)
        assert ref.cat_file("d/k") == raw

        async def main(ref=ref):
            return await ref._info("d/k")

        assert asyncio.run(main())["size"] == len(raw)


# spec: none
# fsfast's rule: a mapping without a None entry has no default filesystem.
def test_a_mapping_needs_none_for_a_reference_without_a_protocol(files):
    bare = files[1].removeprefix("file://")
    refs = {"bare": [bare, 0, 2], "named": [files[1], 2, 2], "inline": "x"}
    ref = fsfast.ReferenceFileSystem(refs, fs={"file": fsfast.LocalFileSystem()})
    assert None not in ref.fss
    assert ref.cat(["named", "inline"]) == {"named": SMALL[2:4], "inline": b"x"}
    assert ref.cat_file("inline") == b"x"
    for call in (lambda: ref.cat(["bare"]), lambda: ref.cat_file("bare")):
        with pytest.raises((ValueError, ReferenceNotReachable)) as error:
            call()
        assert "None entry" in str(error.value.__cause__ or error.value)
    got = ref.cat_ranges(["bare", "named"], None, None)
    assert "None entry" in str(got[0].__cause__) and got[1] == SMALL[2:4]

    with_none = fsfast.ReferenceFileSystem(
        refs, fs={"file": fsfast.LocalFileSystem(), None: fsfast.LocalFileSystem()}
    )
    assert with_none.cat(["bare", "named"]) == {"bare": SMALL[:2], "named": SMALL[2:4]}


# spec: none
# fsspec's behaviour: ``references`` keeps its type and identity.
def test_references_stay_what_they_were():
    mine = collections.UserDict(k="v")
    assert fsfast.ReferenceFileSystem(mine, fs=_Counting()).references is mine
    made = fsfast.ReferenceFileSystem(_versioned({"k": "v"}), fs=_Counting()).references
    assert type(made) is dict
