"""FTP competitors of fsfast, behind the calls ``pyworker.py`` times
(docs/phases/ftp-plan.md, section 10): ftplib, pycurl, aioftp and Apache
OpenDAL.

Each is used the way somebody who knows it would use it: connections that are
kept and logged in, as many at once as fsfast's default (``CONNECTIONS``),
``MLSD``/``MLST`` where the server has them, one ``RETR`` for a whole file and
``REST`` for a range. A failed operation is tried once more on a new
connection, as a program would after a ``425``.

What one of them cannot do is an error in the report, not a workaround: the
servers require the TLS session to be reused on data connections, which
ftplib does only with the few lines of ``ReusingFTP`` and aioftp not at all.
"""

from __future__ import annotations

import asyncio
import ftplib
import io
import posixpath
import queue
import ssl
import threading
from collections.abc import Callable, Iterable
from concurrent.futures import ThreadPoolExecutor
from typing import Any
from urllib.parse import quote

#: Control connections at once: fsfast's default for ``connections``.
CONNECTIONS = 4
_PIECE = 1 << 20

Entry = tuple[str, str, int]  # name, "file" or "directory", size


def parse_list_line(line: str) -> Entry | None:
    """A line of ``LIST`` in the format of ``ls -l``."""
    fields = line.split(None, 8)
    if len(fields) < 9 or not fields[4].rstrip(",").isdigit():
        return None
    name = fields[8]
    if fields[0].startswith("l"):
        name = name.split(" -> ")[0]
    kind = "directory" if fields[0].startswith("d") else "file"
    return name, kind, int(fields[4].rstrip(","))


def parse_mlsx_line(line: str) -> Entry | None:
    """A line of ``MLSD``; ``None`` for the directory itself and its parent."""
    facts, _, name = line.partition(" ")
    values = dict(f.split("=", 1) for f in facts.lower().split(";") if "=" in f)
    kind = values.get("type", "file")
    if kind in ("cdir", "pdir") or name in (".", ".."):
        return None
    return name, "directory" if kind == "dir" else "file", int(values.get("size", 0))


class FtpBase:
    """The filesystem calls of ``pyworker.py`` on top of a client's transfers.

    A subclass gives ``connect``, ``close``, ``retr``, ``stor``, ``entries``,
    ``stat``, ``mkd``, ``dele`` and ``rmd``, each on one connection."""

    def __init__(self, options: dict[str, Any], mlsd: bool) -> None:
        self.options = options
        self.mlsd = mlsd
        self._idle: queue.LifoQueue = queue.LifoQueue()
        self._threads = ThreadPoolExecutor(CONNECTIONS)
        self._slots = threading.Semaphore(CONNECTIONS)

    def on_connection(self, job: Callable[[Any], Any]) -> Any:
        with self._slots:
            for attempt in (0, 1):
                try:
                    conn = self._idle.get_nowait()
                except queue.Empty:
                    conn = self.connect()
                try:
                    result = job(conn)
                except FileNotFoundError:
                    self._idle.put(conn)
                    raise
                except Exception:
                    self.close(conn)
                    if attempt:
                        raise
                    continue
                self._idle.put(conn)
                return result
        raise AssertionError("unreachable")

    def _many(self, job: Callable[[Any], Any], items: Iterable[Any]) -> list[Any]:
        return list(self._threads.map(job, items))

    # -- reading and writing ----------------------------------------------

    def cat_file(self, path: str, start: int | None = None, end: int | None = None):
        def job(conn: Any) -> bytes:
            out = io.BytesIO()
            length = None if end is None else end - (start or 0)
            self.retr(conn, path, out.write, start or 0, length)
            return out.getvalue()

        return self.on_connection(job)

    def cat(self, paths: list[str]) -> dict[str, bytes]:
        return dict(zip(paths, self._many(self.cat_file, paths)))

    def cat_ranges(self, paths: list[str], starts: list[int], ends: list[int]):
        return self._many(lambda a: self.cat_file(*a), zip(paths, starts, ends))

    def get_file(self, path: str, local: str) -> None:
        def job(conn: Any) -> None:
            with open(local, "wb") as f:
                self.retr(conn, path, f.write, 0, None)

        self.on_connection(job)

    def pipe_file(self, path: str, data: bytes) -> None:
        self.on_connection(lambda c: self.stor(c, path, io.BytesIO(data)))

    def pipe(self, values: dict[str, bytes]) -> None:
        self._many(lambda kv: self.pipe_file(*kv), values.items())

    def open(self, path: str, mode: str = "rb") -> Any:
        if mode == "wb":
            return _Upload(self, path)
        # A whole download that is read from memory: none of these clients
        # hands out a stream that outlives the call that opened it.
        return io.BytesIO(self.cat_file(path))

    # -- names ------------------------------------------------------------

    def info(self, path: str) -> dict[str, Any]:
        kind, size = self.on_connection(lambda c: self.stat(c, path))
        return {"name": path, "type": kind, "size": size}

    def exists(self, path: str) -> bool:
        try:
            self.info(path)
        except FileNotFoundError:
            return False
        return True

    def ls(self, path: str, detail: bool = False) -> list[Any]:
        found = self.on_connection(lambda c: self.entries(c, path))
        base = path.rstrip("/")
        out = [{"name": f"{base}/{n}", "type": t, "size": s} for n, t, s in found]
        return out if detail else [e["name"] for e in out]

    def find(self, path: str, detail: bool = False) -> Any:
        files: dict[str, dict[str, Any]] = {}
        level = [path]
        while level:
            listings = self._many(lambda d: self.ls(d, detail=True), level)
            entries = [e for listing in listings for e in listing]
            files.update({e["name"]: e for e in entries if e["type"] == "file"})
            level = [e["name"] for e in entries if e["type"] == "directory"]
        return files if detail else sorted(files)

    def mkdir(self, path: str) -> None:
        self.on_connection(lambda c: self.mkd(c, path))

    def makedirs(self, path: str, exist_ok: bool = False) -> None:
        parts = [p for p in path.split("/") if p]
        for i in range(1, len(parts) + 1):
            try:
                self.mkdir("/" + "/".join(parts[:i]))
            except Exception:  # noqa: BLE001 - it is there, or the last check fails
                pass
        if self.info(path)["type"] != "directory":
            raise NotADirectoryError(path)

    def rm_file(self, path: str) -> None:
        self.on_connection(lambda c: self.dele(c, path))

    def rm(self, path: str | list[str], recursive: bool = False) -> None:
        if isinstance(path, list):
            self._many(self.rm_file, path)
            return
        if not recursive:
            self.rm_file(path)
            return
        below = self.ls(path, detail=True)
        self._many(self.rm_file, [e["name"] for e in below if e["type"] == "file"])
        for e in below:
            if e["type"] == "directory":
                self.rm(e["name"], recursive=True)
        self.on_connection(lambda c: self.rmd(c, path))

    def invalidate_cache(self, path: str | None = None) -> None:
        """Nothing is remembered."""


class _Upload(io.BytesIO):
    """``open(path, "wb")``: sent when closed."""

    def __init__(self, fs: FtpBase, path: str) -> None:
        super().__init__()
        self.fs, self.path = fs, path

    def close(self) -> None:
        if not self.closed:
            self.seek(0)
            self.fs.on_connection(lambda c: self._send(c))
            super().close()

    def _send(self, conn: Any) -> None:
        self.seek(0)
        self.fs.stor(conn, self.path, self)


def _ssl_context(ca: str) -> ssl.SSLContext:
    ctx = ssl.create_default_context(cafile=ca)
    # The test servers' CA has no key usage extension, which Python's strict
    # check (on by default since 3.13) refuses.
    ctx.verify_flags &= ~ssl.VERIFY_X509_STRICT
    # ProFTPD with session reuse required fails under TLS 1.3.
    ctx.maximum_version = ssl.TLSVersion.TLSv1_2
    return ctx


class ReusingFTP(ftplib.FTP_TLS):
    """``FTP_TLS`` that reuses the control connection's session on data
    connections, which vsftpd and ProFTPD require."""

    def ntransfercmd(self, cmd: str, rest: Any = None) -> Any:
        conn, size = ftplib.FTP.ntransfercmd(self, cmd, rest)
        if self._prot_p:  # type: ignore[attr-defined]
            conn = self.context.wrap_socket(
                conn, server_hostname=self.host, session=self.sock.session
            )
        return conn, size


class FtplibFS(FtpBase):
    """ftplib, one ``FTP`` object per connection."""

    def connect(self) -> ftplib.FTP:
        o = self.options
        ftp: ftplib.FTP = (
            ReusingFTP(context=_ssl_context(o["ca"])) if o.get("ca") else ftplib.FTP()
        )
        ftp.connect(o["host"], o["port"], timeout=60)
        ftp.login(o["username"], o["password"])
        if o.get("ca"):
            ftp.prot_p()
        ftp.voidcmd("TYPE I")
        return ftp

    def close(self, ftp: ftplib.FTP) -> None:
        ftp.close()

    def retr(self, ftp, path, sink, start, length) -> None:
        with ftp.transfercmd(f"RETR {path}", rest=start or None) as data:
            left = length
            while left is None or left > 0:
                piece = data.recv(_PIECE if left is None else min(_PIECE, left))
                if not piece:
                    break
                sink(piece)
                if left is not None:
                    left -= len(piece)
            if length is None and isinstance(data, ssl.SSLSocket):
                data.unwrap()
        if length is None:
            ftp.voidresp()
            return
        # Cut off early: one or two replies follow; NOOP marks their end.
        ftp.putcmd("NOOP")
        for _ in range(4):
            try:
                if ftp.getresp().startswith("200"):
                    return
            except ftplib.error_temp:
                pass
        raise ftplib.error_proto("out of step after a cut download")

    def stor(self, ftp, path, source) -> None:
        ftp.storbinary(f"STOR {path}", source, blocksize=_PIECE)

    def entries(self, ftp, path) -> list[Entry]:
        lines: list[str] = []
        ftp.retrlines(f"{'MLSD' if self.mlsd else 'LIST'} {path}", lines.append)
        ftp.voidcmd("TYPE I")  # retrlines leaves TYPE A
        parse = parse_mlsx_line if self.mlsd else parse_list_line
        return [e for e in map(parse, lines) if e]

    def stat(self, ftp, path) -> tuple[str, int]:
        try:
            if self.mlsd:
                line = ftp.sendcmd(f"MLST {path}").splitlines()[1].strip()
                facts = line.split(" ", 1)[0].lower().split(";")
                values = dict(f.split("=", 1) for f in facts if "=" in f)
                kind = "directory" if values.get("type", "").endswith("dir") else "file"
                return kind, int(values.get("size", 0))
            try:
                return "file", ftp.size(path) or 0
            except ftplib.error_perm:
                ftp.cwd(path)
                ftp.cwd("/")
                return "directory", 0
        except ftplib.error_perm as e:
            raise FileNotFoundError(path) from e

    def mkd(self, ftp, path) -> None:
        ftp.mkd(path)

    def dele(self, ftp, path) -> None:
        ftp.delete(path)

    def rmd(self, ftp, path) -> None:
        ftp.rmd(path)


class PycurlFS(FtpBase):
    """libcurl through pycurl: one easy handle per connection, which keeps
    its control connection between transfers."""

    def connect(self) -> Any:
        import pycurl

        return pycurl.Curl()

    def close(self, curl: Any) -> None:
        curl.close()

    def _handle(self, curl: Any, path: str) -> Any:
        import pycurl

        o = self.options
        curl.reset()  # keeps the connection
        curl.setopt(pycurl.URL, f"ftp://{o['host']}:{o['port']}/{quote(path)}")
        curl.setopt(pycurl.USERPWD, f"{o['username']}:{o['password']}")
        curl.setopt(pycurl.FTP_FILEMETHOD, pycurl.FTPMETHOD_NOCWD)
        curl.setopt(pycurl.NOSIGNAL, 1)
        curl.setopt(pycurl.BUFFERSIZE, 512 << 10)
        # Or what libcurl makes of a NOBODY request lands on stdout.
        curl.setopt(pycurl.WRITEFUNCTION, len)
        if o.get("ca"):
            curl.setopt(pycurl.USE_SSL, pycurl.USESSL_ALL)
            curl.setopt(pycurl.CAINFO, o["ca"])
            curl.setopt(pycurl.SSLVERSION, pycurl.SSLVERSION_MAX_TLSv1_2)
        return curl

    def _perform(self, curl: Any, path: str) -> None:
        import pycurl

        try:
            curl.perform()
        except pycurl.error as e:
            # Remote file not found, or a refused command.
            if e.args[0] in (pycurl.E_REMOTE_FILE_NOT_FOUND, pycurl.E_QUOTE_ERROR):
                raise FileNotFoundError(path) from e
            raise

    def retr(self, curl, path, sink, start, length) -> None:
        import pycurl

        c = self._handle(curl, path)

        def write(piece: bytes) -> None:
            sink(piece)

        c.setopt(pycurl.WRITEFUNCTION, write)
        if length is not None:
            c.setopt(pycurl.RANGE, f"{start}-{start + length - 1}")
        elif start:
            c.setopt(pycurl.RESUME_FROM_LARGE, start)
        self._perform(c, path)

    def stor(self, curl, path, source) -> None:
        import pycurl

        c = self._handle(curl, path)
        size = source.seek(0, io.SEEK_END)
        source.seek(0)
        c.setopt(pycurl.UPLOAD, 1)
        c.setopt(pycurl.UPLOAD_BUFFERSIZE, 2 << 20)
        c.setopt(pycurl.READFUNCTION, source.read)
        c.setopt(pycurl.INFILESIZE_LARGE, size)
        self._perform(c, path)

    def entries(self, curl, path) -> list[Entry]:
        import pycurl

        out = io.BytesIO()
        c = self._handle(curl, path.rstrip("/") + "/")
        if self.mlsd:
            c.setopt(pycurl.CUSTOMREQUEST, "MLSD")
        c.setopt(pycurl.WRITEFUNCTION, out.write)
        self._perform(c, path)
        parse = parse_mlsx_line if self.mlsd else parse_list_line
        return [e for e in map(parse, out.getvalue().decode().splitlines()) if e]

    def _quote(self, curl: Any, path: str, command: str) -> list[str]:
        import pycurl

        lines: list[str] = []
        c = self._handle(curl, "/")
        c.setopt(pycurl.NOBODY, 1)
        c.setopt(pycurl.QUOTE, [command])
        c.setopt(pycurl.HEADERFUNCTION, lambda b: lines.append(b.decode()))
        self._perform(c, path)
        return lines

    def stat(self, curl, path) -> tuple[str, int]:
        import pycurl

        if self.mlsd:
            for line in self._quote(curl, path, f"MLST {path}"):
                if line.startswith(" "):
                    facts = line.strip().split(" ", 1)[0].lower().split(";")
                    values = dict(f.split("=", 1) for f in facts if "=" in f)
                    kind = values.get("type", "")
                    kind = "directory" if kind.endswith("dir") else "file"
                    return kind, int(values.get("size", 0))
            raise FileNotFoundError(path)
        try:
            c = self._handle(curl, path)
            c.setopt(pycurl.NOBODY, 1)
            c.setopt(pycurl.HEADERFUNCTION, len)
            self._perform(c, path)
            size = int(c.getinfo(pycurl.CONTENT_LENGTH_DOWNLOAD_T))
            if size >= 0:
                return "file", size
        except FileNotFoundError:
            pass
        self._quote(curl, path, f"CWD {path}")
        self._quote(curl, path, "CWD /")
        return "directory", 0

    def mkd(self, curl, path) -> None:
        self._quote(curl, path, f"MKD {path}")

    def dele(self, curl, path) -> None:
        self._quote(curl, path, f"DELE {path}")

    def rmd(self, curl, path) -> None:
        self._quote(curl, path, f"RMD {path}")


class AioftpFS(FtpBase):
    """aioftp on an event loop of its own thread."""

    def __init__(self, options: dict[str, Any], mlsd: bool) -> None:
        super().__init__(options, mlsd)
        self.loop = asyncio.new_event_loop()
        threading.Thread(target=self.loop.run_forever, daemon=True).start()

    def _run(self, coroutine: Any) -> Any:
        return asyncio.run_coroutine_threadsafe(coroutine, self.loop).result(600)

    def connect(self) -> Any:
        import aioftp

        o = self.options

        async def go() -> Any:
            client = aioftp.Client()
            await client.connect(o["host"], o["port"])
            if o.get("ca"):
                await client.upgrade_to_tls(_ssl_context(o["ca"]))
            await client.login(o["username"], o["password"])
            return client

        return self._run(go())

    def close(self, client: Any) -> None:
        self.loop.call_soon_threadsafe(client.close)

    def retr(self, client, path, sink, start, length) -> None:
        async def go() -> bool:
            stream = await client.download_stream(path, offset=start)
            left = length
            while left is None or left > 0:
                piece = await stream.read(_PIECE if left is None else min(_PIECE, left))
                if not piece:
                    break
                sink(piece)
                if left is not None:
                    left -= len(piece)
            if length is None:
                await stream.finish()
                return True
            stream.close()
            return False

        if not self._run(go()):
            # A cut download leaves aioftp's connection out of step.
            raise _Cut

    def on_connection(self, job: Callable[[Any], Any]) -> Any:
        def cut_is_fine(conn: Any) -> Any:
            try:
                return job(conn)
            except _Cut:
                return None

        return super().on_connection(cut_is_fine)

    def cat_file(self, path: str, start: int | None = None, end: int | None = None):
        out = io.BytesIO()
        length = None if end is None else end - (start or 0)

        def job(conn: Any) -> None:
            out.seek(0)
            out.truncate()
            try:
                self.retr(conn, path, out.write, start or 0, length)
            except _Cut:
                # The connection is of no more use: the next job logs in.
                self.close(conn)
                raise

        with self._slots:
            try:
                conn = self._idle.get_nowait()
            except queue.Empty:
                conn = self.connect()
            try:
                job(conn)
            except _Cut:
                return out.getvalue()
            self._idle.put(conn)
        return out.getvalue()

    def stor(self, client, path, source) -> None:
        async def go() -> None:
            async with client.upload_stream(path) as stream:
                while piece := source.read(_PIECE):
                    await stream.write(piece)

        self._run(go())

    def entries(self, client, path) -> list[Entry]:
        async def go() -> list[Entry]:
            raw = "MLSD" if self.mlsd else "LIST"
            found = []
            async for p, facts in client.list(path, raw_command=raw):
                kind = "directory" if facts.get("type") == "dir" else "file"
                found.append((posixpath.basename(str(p)), kind, int(facts.get("size", 0))))
            return found

        return self._run(go())

    def stat(self, client, path) -> tuple[str, int]:
        import aioftp

        async def go() -> Any:
            return await client.stat(path)

        try:
            facts = self._run(go())
        except (aioftp.StatusCodeError, FileNotFoundError) as e:
            raise FileNotFoundError(path) from e
        kind = "directory" if facts.get("type") == "dir" else "file"
        return kind, int(facts.get("size", 0))

    def mkd(self, client, path) -> None:
        self._run(client.command(f"MKD {path}", "257"))

    def dele(self, client, path) -> None:
        self._run(client.command(f"DELE {path}", "250"))

    def rmd(self, client, path) -> None:
        self._run(client.command(f"RMD {path}", "250"))


class _Cut(Exception):
    """A ranged download was ended before the file's end."""


class OpendalFtpFS(FtpBase):
    """Apache OpenDAL's blocking operator, which pools its own connections."""

    def __init__(self, options: dict[str, Any], mlsd: bool) -> None:
        super().__init__(options, mlsd)
        import opendal

        scheme = "ftps" if options.get("ca") else "ftp"
        self.op = opendal.Operator(
            "ftp",
            endpoint=f"{scheme}://{options['host']}:{options['port']}",
            user=options["username"],
            password=options["password"],
            root="/",
        )

    def connect(self) -> Any:
        return self.op

    def close(self, op: Any) -> None:
        pass

    def retr(self, op, path, sink, start, length) -> None:
        if start or length is not None:
            with op.open(path, "rb") as f:
                f.seek(start)
                left = length
                while left is None or left > 0:
                    piece = f.read(_PIECE if left is None else min(_PIECE, left))
                    if not piece:
                        break
                    sink(bytes(piece))
                    if left is not None:
                        left -= len(piece)
        else:
            sink(op.read(path))

    def stor(self, op, path, source) -> None:
        op.write(path, source.read())

    def entries(self, op, path) -> list[Entry]:
        prefix = path.strip("/") + "/"
        out = []
        for entry in op.list(prefix):
            name = entry.path.strip("/")
            if name == prefix.strip("/"):
                continue
            is_dir = entry.path.endswith("/")
            kind = "directory" if is_dir else "file"
            size = 0 if is_dir else entry.metadata.content_length
            out.append((posixpath.basename(name), kind, size))
        return out

    def stat(self, op, path) -> tuple[str, int]:
        import opendal

        try:
            meta = op.stat(path)
        except opendal.exceptions.NotFound as e:
            raise FileNotFoundError(path) from e
        is_dir = meta.mode.is_dir()
        return ("directory" if is_dir else "file"), (0 if is_dir else meta.content_length)

    def mkd(self, op, path) -> None:
        op.create_dir(path.rstrip("/") + "/")

    def dele(self, op, path) -> None:
        op.delete(path)

    def rmd(self, op, path) -> None:
        op.delete(path.rstrip("/") + "/")


CLIENTS = {
    "ftplib": FtplibFS,
    "pycurl": PycurlFS,
    "aioftp": AioftpFS,
    "opendal": OpendalFtpFS,
}


def make(impl: str, options: dict[str, Any], mlsd: bool) -> FtpBase:
    return CLIENTS[impl](options, mlsd)
