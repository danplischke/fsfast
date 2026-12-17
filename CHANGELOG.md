# Changelog

## Unreleased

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
  - **Known issues.** An unparseable `FSFAST_AUTOTUNE` or
    `FSFAST_TUNE_OBJECTIVE` makes every filesystem constructor raise,
    including `file` and `memory`. The final gate's F-a1a-5 (a mix of fast
    and slow operations took the limit to 1), F-a1a-6 (a `readahead_max`
    range below the readers' default was not applied) and F-a1a-7
    (no regrowth without first-byte samples) are fixed; see below.
  - **Per-host limit (loop 2), changed 2026-12-16/17.** The limit follows
    delivered throughput instead of latency: STARTUP doubles while the
    delivered rate grows, then a hill climb probes larger and smaller limits
    and keeps one only when the rate says so (a gain beyond the noise it
    has measured; a probe is measured longer on a noisy endpoint and ends
    early when it is clearly losing). The rate counts every completed
    request per second of wall time, so a larger limit that serves a
    closed-loop workload is kept (a 100 ms, 16-client simulated host now
    reaches its demand instead of staying 20% below the defaults).
  - **`autotune_bounds["readahead_max"]` ranges are enforced.** A range
    (`lo < hi`) now bounds every reader on the instance, also after the
    tuner has published a value and also below a reader's own default
    (F-a1a-6). A pin (`lo == hi`) behaved correctly before and still does.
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

### Fixed

- **Memory budget: an idle budget no longer reports itself
  over-committed.** After the budget was shrunk, a waiter cancelled while
  it held part of its grant returned those permits without settling the
  shrink's debt, so `MemoryBudget::is_overcommitted()` stayed true until
  the next acquisition. The check now nets the debt against idle permits.

### Changed

- **The autotuner's pure controller is its own crate, `fsfast-tune`.** It
  has no runtime dependency; `fsfast-engine` keeps the async shell and
  re-exports the moved modules, so `fsfast_engine::tune::<module>` paths
  are unchanged. `OpKind` and `PriceClass` now live in
  `fsfast_tune::kinds` and are re-exported from `fsfast_engine::stats`.
  The decision reason `gradient` is now `steady`; `probe_rtt` and
  `probe_rtt_end` are gone (the limit is no longer halved to re-measure the
  round-trip floor), and so is the tuner state `"probe_rtt"`.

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
