# Changelog

## Unreleased

### Added

- **Disk caches: `fsfast.SimpleCacheFileSystem` (`simplecache`),
  `fsfast.WholeFileCacheFileSystem` (`filecache`) and
  `fsfast.CachingFileSystem` (`blockcache`)**, subclasses of fsspec's with one
  record per entry instead of a shared index. Partial files are not served,
  changes made through the cache drop entries, and processes can share a
  directory. New options: `durable` (default on), `max_size`,
  `cache_namespace`, `trust_existing`. Files of an existing fsspec cache
  directory are fetched again. `install()` and `FSFAST_OVERRIDE=all` now
  register them, so existing `simplecache::`, `filecache::` and `blockcache::`
  URLs use them. See [docs/CACHING.md](docs/CACHING.md).

- **`fsfast.LazyReferenceMapper`**: writes Parquet reference sets with the
  rules `fsfast.ReferenceFileSystem` reads them with, also as kerchunk's
  `out=`. `create` deletes what is at its location, as fsspec's does.
- **FTP and FTPS: `fsfast.FTPFileSystem`** (crate `fsfast-ftp`, protocol
  `ftp`), a drop-in for fsspec's `FTPFileSystem` with explicit TLS. Options,
  and what differs from the reference: `docs/dev/python-parity.md`. New
  options of fsfast's own: `connections`, `atomic_writes`,
  `info_expiry_time`, `keepalive_interval`, `tls_verify`, `tls_max_version`,
  `ca_bundle`.
  Unlike the reference, server certificates are verified.

- **HTTP: options `http2_connections` (default 1) and `http2_ping` (default
  off)**, also new fields of the Rust `HttpConfig` (code that builds it
  without `..Default::default()` must name them). Only fsfast's own client
  (`FSFAST_HTTP_CLIENT=native`) acts on them; with the default client they
  are accepted and a warning is logged. 0 connections is refused.

- **HTTP: the variable `FSFAST_HTTP_CLIENT`** chooses the HTTP client while
  fsfast's own is being built: `reqwest` (the default) is the only one that
  works. `native` fails with "not built yet", and any other value is an
  error when a client is created.

### Changed

- **fsspec 2024.12.0 is the oldest release that fsfast installs with**
  (before: 2024.6.0, with which it did not import). CI tests it.
- **FTP and FTPS take fewer round trips.** `get_file` and `cat_file` are one
  `RETR` (no size asked first), `TYPE` is sent only when it changes, under TLS 1.2 the hello
  of a data connection no longer waits for the 150, `find` lists no directory
  twice, and a large read a little ahead of a download waits for it instead
  of starting a second one. `find` of a symbolic link to a directory on a
  server with only `LIST` now lists the directory, as fsspec does.
- **Reference filesystem (`fsfast.ReferenceFileSystem`, what `install()`
  registers for `reference`):**
  - `cat` takes time linear in the number of keys.
  - `cat_ranges` asks each target once for all its ranges (on S3, neighbouring
    ranges are then one `GET`).
  - A target that gives fewer bytes than a reference states is now a
    `ReferenceNotReachable` instead of short data.
  - `start` and `end` select from the reference as slicing does, and never
    reach the target's other bytes (on fsspec before its own fix, and where
    they cross, they did).
  - A negative offset or size, or a sum past 2^63 - 1, is a `ValueError`.
  - A template is `{{name}}`; anything else in double braces is an error.
    A set with `gen` needs `simple_templates=False`, and jinja2 then runs in
    its sandbox. A template expands to at most 64 KiB; `gen` makes at most
    20 million references.
  - `info`, `size` and `du` give the decoded length of a `base64:` value.
  - With a `fs=` mapping, a reference without a protocol needs the `None`
    entry (before: fsspec's local filesystem was assumed).
  - Parquet sets named by their location:
    - A partition that cannot be read or decoded is a `ReferenceNotReachable`
      (before: often missing chunks, which read as fill values). Only a
      partition file that does not exist means missing chunks.
    - `flush` no longer writes over a partition that it could not read, or
      merges into a cached copy of it (before: rows could be lost). A row
      given a new URL no longer keeps its old inline data, offset or size.
    - A missing row, and a key outside its array's grid or with the wrong
      number of indices, is missing: `FileNotFoundError` on reads, `KeyError`
      when written or deleted. A grid lists at most 100 million keys.
    - `ls`, `find`, `items` and `values` cope with missing chunks and groups.
      `ls` gives the length of inline data.
    - pyarrow is used if it is installed, else fastparquet (before: the other
      way round). Either is enough, reads sets written with the other, and
      writing no longer needs kerchunk. Reading with pyarrow needs no pandas.
    - Async reads load partitions off the event loop, once for all who wait.

### Fixed

- **HTTP: no mixture of two versions in `cat_file` from servers that hide the
  size or send less than was asked for.** The later requests of such a read
  carry `If-Match` as all others do, where the server gives a strong `ETag`:
  a file replaced in between is an error.
- **S3 and GCS: a download that is cut short no longer looks complete.**
  `get_file` and `get` gave the local file its full size at once, so a killed
  or cancelled process left a file of the right size with zeros in it, and a
  failed download removed the file that had been there. The content now goes
  to a temporary file beside the target (`.fsfast-*.part`), which is renamed
  when it is complete. Symbolic links and permissions stay as they are.
  Written in place as before: files with several hard links or of another
  owner, and those in a directory that takes no new files.

- **Closing an event loop ends the fsfast calls that were pending on it.**
  They kept their concurrency permits before, and after enough of them every
  later call on the same filesystem waited for ever.
- **`fsfast.install()` broke fsspec's reference filesystem in async use**
  (`asynchronous=True`, which zarr uses for `reference://`): references to
  `file` or `memory` raised "must have same value of asynchronous".
  `install()` of any protocol (and `FSFAST_OVERRIDE`) now also registers
  `fsfast.ReferenceFileSystem` for `reference`, which takes fsfast targets in
  either mode and leaves the flag of the instance you pass as it was; it is
  then used through an equal view that shares its state. `installed()` lists
  `reference`, and uninstalling the last protocol restores fsspec's class.

- **HTTP: an upload of unknown length could lose its data and be reported
  as successful.** After an HTTP/1.0 server or proxy had kept a connection
  open, a streamed upload on it was sent without its content. It now fails
  (`Unsupported`) before anything is sent; uploads of known length work as
  before.

### Changed

- **HTTP: a new filesystem sends up to 64 requests at once** (before: 16,
  growing from there), as the S3, GCS and Azure backends do.
  `limit_per_host` still caps it. A new TLS connection to a server that
  prefers the X25519MLKEM768 key share needs one round trip less.

- **GCS: `put_file` of a file that fills whole upload chunks** sends one
  request less.

- **HTTP: fsfast follows redirects itself** instead of leaving them to the
  HTTP library. Fields that belong to one origin (credentials, cookies, a
  `Host` set by the caller) are not sent to another one, nor on any later
  request of the same chain.

- **SFTP runs on our own SSH client (`fsfast-ssh`) instead of russh.**
  Option names are unchanged. What a user can notice:
  - The key exchange methods on the NIST curves (`ecdh-sha2-nistp256`,
    `-nistp384`, `-nistp521`) are offered by default, behind all others:
    servers that allow nothing else can be reached.
  - **Breaking: SHA-1 `ssh-rsa` is off by default**, for the server's host
    key signature and for signing with an RSA user key. A server that
    offers nothing else needs the new storage option
    `allow_ssh_rsa_sha1=True`. `rsa-sha2-256` and `rsa-sha2-512` are
    unaffected.
  - **Breaking: a host recorded in `known_hosts` with one key type is
    refused when it presents a key of another type**, in every host key
    policy (as paramiko does). Before, `auto_add` and `warning` accepted
    it.
  - **Breaking: a `known_hosts` file that exists and cannot be read fails
    the connection** instead of being skipped. A bad line costs only that
    line and is logged as a warning.
    One exception: a default location (`~/.ssh/known_hosts`,
    `/etc/ssh/ssh_known_hosts` and their `2` variants) that cannot be
    reached at all, because the home directory is not a directory
    (`HOME=/dev/null`) or a directory above the file may not be searched,
    is left out with a warning naming the path and the error. A file
    named by the `known_hosts` option or by `UserKnownHostsFile` or
    `GlobalKnownHostsFile` in `ssh_config` is never left out, and neither
    is a default file that is there and cannot be read.
  - Without a home directory (Windows without `HOME`), an `ssh_config` that
    sets only `UserKnownHostsFile` no longer drops the system's
    `known_hosts` files and the keys pinned in them.
  - Keyboard-interactive answers the password only to a single prompt that
    does not echo; other shapes are refused (stricter than paramiko).
  - An encrypted OpenSSH key with more than 1,024 bcrypt rounds is refused.
  - **Breaking: RSA keys under 2,048 bits are refused**, as user keys and
    as host keys (OpenSSH's default minimum is 1,024).
  - A `Match` line in `ssh_config` with a criterion we do not implement
    never matches.
  - A key re-exchange that takes over 120 s ends the connection, as does a
    server that sends other messages in the middle of one.
  - A warning is logged when a cipher open to prefix truncation
    ("Terrapin") is negotiated with a server without strict key exchange.
  - Memory: a reader that stops reading can have its queue plus one 64 MiB
    channel window buffered per connection.
- **HTTP dates follow RFC 9110 more closely** (`Last-Modified`,
  `Retry-After`, dates in S3 parameters): dates before 1970 and leap seconds
  are read, a two-digit year is at most 50 years ahead (so an RFC 850 date
  whose weekday does not fit the century this gives is refused), a date
  outside the years 1 to 9999 is no date, and an S3 timestamp parameter that
  is after the year 9999, or a number that is negative or not finite, is an
  error instead of a panic, a five-digit year or 1970.
- **Breaking (Rust API only): `fsfast-http-transport` has its own HTTP
  types.** `Method`, `StatusCode`, `Version` and everything in `header` are
  re-exports of the new crate `fsfast-http-proto` instead of the `http`
  crate's types. Names and behaviour are the same for what is there: names
  and values are accepted by the same rules, fields keep the same order, and
  sensitive values stay out of `Debug` output. Code that passes values of the
  `http` crate into the transport, or implements `ErrorParser` with them,
  changes its imports; parts of the `http` API that fsfast does not use are
  missing. `Url` is still `url::Url`. One response is read differently: a
  field that comes over HTTP/2 with a `"` in its name, which is no valid
  name, is left out instead of delivered.
- **`fsf` reads its command line with a parser of its own instead of
  clap.** What a command line means is unchanged (pinned by
  `crates/fsfast-cli/tests/args.rs`, which passed against clap first), and
  so are exit codes and streams. The texts changed:
  - Help: positional arguments are shown in upper case (`<URL>`, `<SRC>
    <DST>`, `<URLS>...`); a command's own options come first, then the
    program's; defaults are stated the same way everywhere
    (`[default: 8]`), and `bench --seed` now states its default.
  - Errors start with `fsf: error:` (was `error:`), show the usage line
    without the options already given, and point to `fsf COMMAND --help`
    (was `--help`). Hints are worded differently; an invalid value
    (`--start x`) now points to the command's help too.
  - The program is always called `fsf` in these texts, also when the
    binary was renamed.
  - Library: `fsfast_cli::cli::command()` is gone (use
    `fsfast_cli::cli::PROGRAM`), and `parse_args` returns
    `fsfast_cli::args::Stop` where it returned `clap::Error`.

### Added

- **Experimental autotuner, phase A1a (opt-in, default off).** Every
  `fsfast` filesystem class accepts `autotune`, `autotune_objective`,
  `autotune_value_of_time`, `autotune_egress_billed`, `autotune_seed` and
  `autotune_bounds`. Nothing changes unless `autotune` is set.
  - **What `autotune=True` (or `"online"`) does.** On the HTTP-based backends
    (`http`, `s3`, `gcs`, `abfs`) three loops run per host: a throttle
    governor (a request-rate limit after throttling responses, with a short
    host-wide hold only when several `Retry-After` responses arrive
    together), the per-host concurrency limiter (the tuner owns its growth;
    the limiter's own slow start is off and its cut on a throttle or timeout
    stays), and the readahead maximum (raised on long fat links, never below
    a reader's own default). A regret guard compares against the defaults
    and switches the tuner off for the host when it is worse; an oscillating
    knob is frozen and then falls back to the default.
    `limit_per_host` and the other explicit concurrency options are
    ceilings; `autotune_bounds` with `lo == hi` pins a knob.
    `file`, `memory`, `smb` and `sftp` validate and drop the keys (no loop).
    `"profile"` is accepted and moves nothing.
  - **Status: experimental.** The simulator still shows cases where the
    tuned run is slower than the defaults (after throttling bursts, after a
    step of the round-trip time, with requests that run for seconds); see
    `docs/autotune/a1a-status.md` and `docs/autotune/findings.md` before
    turning it on.
  - **Known issues (final gate, 2026-12-16).** A workload that mixes fast
    and slow operations on one host (for example small bodyless requests
    among larger GETs) can take the per-host limit down to 1 within seconds;
    the regret guard reverts to the defaults after about two minutes and the
    tuner then stays off for that host (F-a1a-5). An
    `autotune_bounds["readahead_max"]` **range** whose upper bound is below
    the readers' default is not applied by the readers once the tuner has
    run, although `stats()` reports it; a pin (`lo == hi`) works (F-a1a-6).
    An unparseable `FSFAST_AUTOTUNE` or `FSFAST_TUNE_OBJECTIVE` makes every
    filesystem constructor raise, including `file` and `memory`.
  - **Reporting.** `stats()["tuner"]` has `mode`, `kill_switch`,
    `objective`, `value_of_time`, `egress_billed`, `slack`, `seed`,
    `bounds`, `loops`, the `readahead_max` knob, and per endpoint the state,
    estimators, governor, counters and knobs (`in_slow_start`,
    `slow_start_threshold`, `request_rate`).
    `RustFileSystem.tuner_decisions()` and `fsfast.tuning.decisions(fs)`
    return the decision log.
  - **Kill switch.** `autotune=False` or `FSFAST_AUTOTUNE=0` (the
    environment wins over an explicit `True`) keeps every knob at today's
    value **and turns the per-host limiter's slow start off** (threshold 0:
    the limit grows by one per window of successes from its start instead of
    doubling up to 64). An instance that sets nothing is unchanged,
    **including slow start at 64**: the kill switch is not the default.
  - **Bounds.** `autotune_bounds` keys are knob names as in
    `stats()["tuner"]["knobs"]` (see the `_core.pyi` docstring). In A1a only
    `endpoint_concurrency` and `readahead_max` have an effect; bounds for
    other knobs are accepted and ignored until their loops exist.
  - **Not yet.** `autotune_profile` and `autotune_equal_parts` raise
    `NotImplementedError` (phases A3 and A1b).
  - Other environment: `FSFAST_AUTOTUNE=1|online|profile` applies only when
    the option is absent; `FSFAST_TUNE_OBJECTIVE` names the default preset.
    A bad value is a `ValueError` naming the variable, for every backend.

### Changed

- **Python `fsfast.S3FileSystem.default_block_size` is now 32 MiB.** It was
  50 MiB, s3fs's value. This is autotuner phase A0c, under owner
  decision 12 (docs/PLAN.md §13); details are in
  [docs/autotune/a0c.md](docs/autotune/a0c.md).
  - **What changes.** Calls that give no block size:
    - `open(path, "wb")` uploads multipart parts of 32 MiB instead of
      50 MiB;
    - `blockcache`/`background` reads use 32 MiB blocks.
  - **What does not change:**
    - ranged GETs stay 8 MiB (`cat_file`, `cat_ranges`, and default
      `readahead` reads), and their requests are byte-for-byte the same;
    - `put`/`put_file`/`pipe_file` parts: the backend's 16 MiB
      `part_size`, as before;
    - GCS (16 MiB), Azure and the Rust/CLI defaults;
    - any value you set yourself.
  - **Measured effect.** RustFS emulator, toxiproxy at 20 ms / 1 Gbit/s
    and 80 ms / 100 Mbit/s, 256 and 512 MiB objects:
    - uploads are no slower in any cell (lowest one-sided 90% bound of
      new ÷ old 0.985), and about 2% faster at 20 ms on 256 MiB;
    - reads are unchanged (bounds 0.976-0.999, identical requests);
    - sparse `blockcache` reads fetch up to 28% fewer bytes;
    - uploads send more PUT requests: 10 instead of 8 for 256 MiB (+25%),
      18 instead of 13 for 512 MiB;
    - buffered part memory per upload is up to 320 MiB instead of 500 MiB
      with 10 parts in flight.
  - **Explicit values win and are reported as the user's.** A
    `default_block_size` given to the constructor is now reported as the
    user's (`instance`) on `open()` even when it equals the class default.
  - **To restore the old behaviour exactly**, either:
    - set `fsfast.S3FileSystem.default_block_size = 50 * 2**20` before
      creating filesystems; or
    - pass `open(path, "wb", block_size=50 * 2**20)` per file.
  - **The constructor option is not an exact restore.**
    `S3FileSystem(default_block_size=50 * 2**20)` (also through
    `storage_options={"default_block_size": 52428800}`) restores the
    `open()` sizes, but it also reaches the backend: `put`/`put_file`/
    `pipe_file` then upload 50 MiB parts instead of 16 MiB, and the
    backend's `part_size` is reported user-pinned. That was already so
    before A0c.
  - **`default_block_size=0`** means "not given", as in s3fs. It is no
    longer forwarded to the backend, which reported it as a user pin.
  - **s3fs parity.** s3fs's `test_change_defaults_only_subsequent`, which
    asserts the literal 50 MiB, is an expected failure in the compliance
    run.
