# Autotuner findings

Production bugs and doc defects found during the autotuner work
(docs/PLAN.md §4.9, docs/adr/0004-autotuner-foundations.md). Ids are
`F-a0-NNN` for phase A0 and `F-a1a-NNN` for phase A1a (found by the DST
`tune` world; each has a `tune-strict` replay line). Phases A0a and A0b change no behaviour, so none of
these is fixed there; a later stage fixes them test-first.

| id | title | severity | status |
|---|---|---|---|
| F-a0-001 | Python S3 forwards s3fs class defaults as explicit options | medium (autotuner) | source tracking done in A0b (values unchanged); judged not a bug by the fix-stage verifier (see "Fix-stage triage verdicts") |
| F-a0-002 | HTTP host limiter evicted while a waiter holds it | low | fixed (`f_a0_002_waiter_granted_permit_keeps_its_limiter`) |
| F-a0-003 | `plan_ranges` doc comment claims a false invariant | low (docs) | fixed (test `ops::tests::plan_ranges_may_cross_plain_groups_when_max_len_binds`) |
| F-a0-004 | SMB and SFTP report `ops[*].bytes` 0 and no TTFB or size buckets | low (autotuner signals) | fixed (`f_a0_004_smb_reads_and_writes_record_bytes_ttfb_and_size_buckets`, `f_a0_004_sftp_reads_and_writes_record_bytes_and_size_buckets`) |
| F-a0-005 | No write-rate sample for HTTP uploads whose response body is not read | low (autotuner signals) | fixed (`write_rate_sampled_when_response_body_is_not_read`) |
| F-a0-006 | `MemoryBudget::try_acquire` above `u32::MAX` bytes never samples `peak_in_use` | low (autotuner signals) | fixed (`budget::tests::f_a0_006_try_acquire_above_u32_max_samples_peak`) |
| F-a0-011 | PLAN claims Python S3 `open()` reads with 50 MiB requests | medium (planning: A0c premise, decision 12) | fixed (`test_plan_does_not_claim_python_s3_reads_use_50mib_requests`, `test_python_s3_open_ranged_get_size_comes_from_request_size_not_block_size`) |
| F-a0-012 | Python `HTTPFileSystem.open` ignored the filesystem's `cache_type` | low (parity) | fixed (`test_f_a0_012_instance_cache_type_is_used_by_open`) |
| F-a0-013 | Invalid filesystem-level `cache_options`/`block_size` raise `ValueError` instead of pyo3's `TypeError`/`OverflowError` | low (A0a error-path behaviour change) | fixed (`test_f_a0_013_invalid_default_cache_options_raise_as_before`, `test_f_a0_013_invalid_default_block_size_raises_as_before`) |
| F-a0-014 | SMB `pipe_file` through a handle counts `bytes_written` twice | low (stats) | fixed (`f_a0_014_pipe_file_counts_bytes_written_once`) |
| F-a0-015 | Guarded `cat_ranges` planner overflows on open-ended ranges (debug panic, release wrap) | low | fixed (`f_a0_015_guarded_plan_of_open_ended_ranges`, `range_planner::f_a0_015_*`) |
| F-a0-016 | Python Azure drops an explicit `blocksize` equal to adlfs's default (50 MiB) | low (parity; pin provenance for A1a) | fixed (`test_azure_explicit_blocksize_is_user_pinned[52428800]`) |
| F-a0-017 | S3 uploads of 16 MiB parts hit the 15 s idle `read_timeout` at 80 ms / 100 Mbit/s | high (the Rust/CLI S3 upload default failed or retried every part) | fixed in 19900b0 (`read_timeout_does_not_cut_off_16_mib_uploads_to_slow_readers`); follow-up gap fixed (`a_slow_producer_does_not_delay_detecting_a_server_that_never_answers`, `idle::tests::producer_pauses_do_not_stretch_the_tail_allowance`), its regression fixed (`a_producer_slightly_faster_than_the_link_is_not_cut_off`, `idle::tests::producer_paced_time_counts_up_to_the_credit`); residual: ~75-100 KB/s per-stream floor for tracked uploads at 15 s |
| F-a0-018 | SMB WRITE latency (`ttfb` signal) measured from when the handle waits for the reply, not from sending the WRITE | medium (signals: SMB write TTFB has no RTT; sweep network check of SMB W1w cells meaningless) | fixed (`tests::write_latency_is_measured_from_sending_the_write`) |
| F-a0-019 | Python SMB recursive `rm` of a share-relative path (`data/x`, no leading `/`) fails with `STATUS_DIRECTORY_NOT_EMPTY` | low (a path form the reference cannot use) | fixed (`test_recursive_rm_of_a_share_relative_path`, `test_share_relative_path_normalises_to_the_rooted_form`) |
| F-a0-020 | SFTP large reads that fan out into concurrent `read_at` calls (fsfast-py direct `cat_file`, guarded `cat_ranges`) keep `fan-out × max_inflight` READs in flight; raising the SFTP batch concurrency 32 → 64 doubled it | medium (`max_inflight` ceiling, decision 8; untracked memory) | fixed (`handle::tests::concurrent_read_at_calls_share_the_max_inflight_budget`) |
| F-a0-021 | SMB background warm-up: trees not pre-connected in the default Python flow; a mistyped first share latched warming; a failed background attempt added a whole attempt to a waiting operation | low (latency) | fixed (`other_slots_connect_in_the_background_after_the_first`, `failed_background_attempt_counts_as_the_waiting_operations_first`) |
| F-a0-022 | SFTP requests and SMB metadata compounds record no TTFB, so the sweep's network check cannot pass for SFTP cells or SMB W5/W5d/W6 | medium (signals and sweep validity; no wire change) | fixed (`tests::metadata_compound_ttfb_is_measured_from_sending_it`, `handle::tests::request_ttfb_runs_from_send_to_the_replys_arrival`, `write_ttfb_is_measured_from_sending_the_write`, `read_at_ttfb_is_its_first_replys`, `multi_chunk_reply_ttfb_is_its_first_chunks`, `tests::frame_ttfb_is_stamped_on_arrival_not_when_collected`) |
| F-a0-023 | SMB read fan-out ignores `max_inflight`: concurrent `read_at` calls (fsfast-py direct `cat_file`, 64) take the whole credit window | medium (`max_inflight` ceiling, decision 8; latency of other operations on the connection) | fixed (`tests::concurrent_read_at_calls_share_the_max_inflight_budget`) |
| F-a0-024 | A host evicted from the endpoint registry forgets an earlier decrease: slow start comes back after a second restore (`restore_cold`) or after any eviction (default registry) | low (no ceiling broken; a host known to congest doubles again, 16 → 64 by default) | fixed (`tune::registry::tests::second_restore_remembers_the_earlier_decrease`, `legacy_registry_remembers_a_decrease_across_eviction`) |
| F-a1a-1 | After the limiter's loss cuts the tuner (which owns growth) regrows one step per epoch where the limiter's slow start doubles; STARTUP and the epoch accumulators starved on slow requests; the governor rate-limited 1% stray timeouts | **high** (autotuner: tuned runs at 1.2x to 6x the defaults' cost on throttle-bursts and timeouts-1pct) | partly fixed (carry-over epochs, freeze hands growth back, stray timeouts, noise-level throttles); **open** for throttle-bursts and timeouts-1pct, `tune-strict` fails `[tune-regret]` there |
| F-a1a-2 | After an RTT step the limit controller's reference TTFB is stale and the limit shrinks to 1 to 3 (any ceiling) | medium (autotuner) | open; `tune-strict` fails `[tune-convergence]` and `[tune-regret]` on RTT-step seeds |
| F-a1a-3 | A control round at the defaults' limit has no backlogged request when the workload's concurrency is below that limit, so the round is inconclusive and the guard cannot revert | medium (autotuner: the regret guard is blind for such workloads) | open (the world plants a controller and a ceiling below the demand to reach the revert) |
| F-a1a-4 | When completions are sparse (requests running for seconds) a limit epoch rarely holds the TTFB samples the controller needs, so STARTUP's doubling is late or never comes while a plain limiter slow-starts at once | medium (autotuner: a slow-body endpoint ramps up late) | open (counted as `tune-regret-f-a1a-4`; `tune-strict` fails it) |
| F-a1a-5 | A stationary mix of fast and slow operations (30% to 50% 5 ms bodyless requests among 60 ms GETs, no queue anywhere) reads as queueing: the gradient takes the limit from 64 to 1 in 6 s, the freeze holds it at 2 to 5, and the run sits at 6% to 10% of the fixed-limit throughput until the regret guard reverts at about 135 s; the tuner is then off for the session | **high** (autotuner; the same shape as the review's "mix of fast and slow operations") | **fixed** (2026-12-16: the limit controller steers by delivered throughput; test `a_stationary_load_does_not_collapse_the_limit`, renamed from `bimodal_ttfb_does_not_collapse_the_limit` when the controller stopped reading TTFB) |
| F-a1a-6 | A user `autotune_bounds["readahead_max"]` range whose upper bound is below a reader's own default is not enforced once the host tuner has published its value (at the first request): `FileReader::apply_live` takes `max(tuned value, reader default)` | medium (a documented user bound is exceeded; found by the final gate in the fix for the "tuner lowers a large-block reader" review issue) | **fixed** (2026-12-17: the user range is published separately and clamps last, `LiveKnobs::effective_readahead_max`; tests `a_user_readahead_range_bounds_every_reader`, Python `test_user_readahead_range_bounds_the_readers`) |
| F-a1a-7 | After a loss cut to 1 or 2 with a fast first byte and bodies of 0.3 to 3 s, the carried epoch still ends before 8 TTFB samples arrive (16 epochs of 100 ms), the steady controller holds on `NoSamples`, and only the regret guard ends it: 10 to 12 minutes at a limit of 1 or 2, then the tuner is off for the session | medium (autotuner; the remainder of the review's "sparse completions" issue and of F-a1a-1/-4) | **fixed** (2026-12-16: growth needs no first-byte samples; test `regrows_after_a_cut`, renamed from `regrows_after_a_cut_without_any_ttfb_samples`) |

F-a0-001 through F-a0-003 were raised while writing ADR-0004 and moved here
from its appendix A when this file was created (A0b).

**F-a0-001: Python S3 forwards s3fs class defaults as explicit options,
including a concurrency limit.**

- *Location:* `python/fsfast/_s3.py:157-180` (`opts.update(...,
  max_concurrency=max_concurrency, default_cache_type=...,
  default_fill_cache=..., ...)`), with `max_concurrency: int = 10` in the
  signature (line 115). Read by `crates/fsfast-s3/src/options.rs:221-225`.
- *Evidence:* code reading. Every Python `S3FileSystem()` sends
  `max_concurrency=10`, whether or not the user set it. Rust and CLI
  callers that do not set it get `DEFAULT_MAX_CONCURRENCY = 16`
  (`options.rs:46`). `OptionReader` (`crates/fsfast-core/src/options.rs:19-40`)
  records only which keys were consumed, so Rust cannot tell the two cases
  apart.
- *Why it matters:* PLAN §4.9 lists the "default looks explicit" problem
  only for `block_size`, `cache_type` and `cache_options`. The same
  problem affects a concurrency option. If decision 8 makes user values
  exact pins, every Python S3 instance pins streams per read and upload
  concurrency at 10. If it makes them ceilings, every Python S3 instance
  is capped at 10. Either way `stats()` reports a source the user never
  chose. The value 10 itself is correct (s3fs parity); only its source is
  wrong.
- *Resolution (designed):* §1 and §6 of this ADR.
- *Test to write in A0b step 6:* `S3FileSystem(endpoint_url=...)` reports
  source `default` with value 10 for `streams_per_read`;
  `S3FileSystem(max_concurrency=10)` reports `user-pinned` or
  `user-ceiling`.
- *Severity:* medium for the autotuner (it blocks concurrency tuning for
  Python S3 and reports sources wrongly). No user-visible bug today.

**F-a0-002: an HTTP host limiter can be evicted while a waiter holds it,
leaving two limiters for one host.**

- *Location:* `crates/fsfast-http-transport/src/client.rs:272-288`
  (`limiter`, with `map.retain(|_, l| l.in_flight() > 0)` at 1,024 hosts)
  and `client.rs:299-300` (the limiter is cloned, then
  `limiter.acquire().await`). `in_flight` is raised only in `permit()`,
  after the semaphore grants the permit
  (`crates/fsfast-engine/src/aimd.rs:199-219`).
- *Evidence:* reproduced by the independent review (2026-12-10) with a
  temporary unit test in `client.rs`'s test module (reverted; kept at
  the scratchpad path in the review report): `current_thread` runtime,
  `initial_connections_per_host = max_connections_per_host = 1`; take
  host A's permit, spawn a waiter on A's limiter and yield, register
  1,023 other hosts, drop the first permit, register one more host, then
  `client.limiter(A).try_acquire()` succeeds while the waiter also
  completes with a permit: two permits for host A with limit 1. Run with
  `cargo test -j 2 -p fsfast-http-transport --lib repro_f_a0_002`; it
  fails with "two permits held for host A with limit 1". Mechanism: a
  limiter whose last request has just
  finished has `in_flight == 0`, even while a task is queued in
  `acquire()` or has been granted the permit but not yet polled. If a
  request to a new host (host number 1,025 or later) runs in that window,
  the limiter is pruned while the waiter still holds a clone. The next
  request to the same host then creates a second limiter. Together the
  two admit up to twice the per-host limit, with separate AIMD state.
  This can happen on a single-thread runtime.
- *Why it matters:* `max_connections_per_host` can be exceeded, and two
  AIMD loops react to the same congestion. It also breaks the rule "one
  owner per resource" that the registry (§4) relies on.
- *Resolution (designed):* §4, "Eviction that keeps learned state" (evict
  only when `in_flight() == 0` and the registry holds the only reference).
- *Test to write in the fix stage, test-first:* a `current_thread` runtime
  with paused time and one client with 1,024 idle hosts. Set
  `limit_per_host=1` and saturate host A. Queue a second request to A,
  finish the first, and insert host number 1,025 before the waiter is
  polled. Then a third request to A must find the same limiter, and at
  most one request to A may be in flight.
- *Severity:* low. It needs more than 1,024 distinct hosts on one client,
  and the over-admission is at most 2× per duplicate limiter.

**F-a0-003: the doc comment of fsfast-py's `plan_ranges` claims an
invariant that does not hold.**

- *Location:* `crates/fsfast-py/src/ops.rs:789-794` (789-790 before the fix, 766-767 when first
  raised; the doc comment of `plan_ranges`: "Every group stays
  within the plain rule's groups, so the plan only ever splits them").
- *Evidence:* found by the independent review. A faithful port of both
  functions (`coalesce_ranges` and `plan_ranges`) to Python, gap 1 MiB,
  `max_len` 150,000, ranges `[0,1)`, `[100000,100001)`,
  `[140000,160000)`: plain groups `{0,1} {2}`, guarded groups `{0} {1,2}`.
  The guarded group `{1,2}` crosses a plain group boundary.
- *Why it matters:* no wrong data. `read_ranges_guarded` only compares
  group counts, and each planned group is read and sliced correctly.
  But the comment invites an invariant check or property test that would
  fail, and the earlier text of this ADR repeated it as a planned
  property test (fixed in §3).
- *Severity:* low (documentation; no behaviour impact).
- *Status:* fixed (documentation only, no behaviour change). The comment
  (`ops.rs:789-794`) states the counterexample and the properties
  that do hold (ADR-0004 §3, D19): every bridged hole is `<= gap` and
  `<= max(useful + want, min(MIN_BRIDGED_GAP, gap))`, every group is within
  `max_len` unless it is a single range. Test
  `crates/fsfast-py/src/ops.rs` `ops::tests::plan_ranges_may_cross_plain_groups_when_max_len_binds`:
  first written to assert the old claim, it failed against the Rust code
  ("OLDCLAIM guarded group [1, 2] crosses plain groups", `ops.rs:1569`);
  it now asserts that a guarded group crosses the plain groups, pins plain
  `{0,1} {2}`, guarded `{0} {1,2}` and checks those properties. Run with
  `cargo test -p fsfast-py --lib plan_ranges`. The related guard miss
  (equal group counts send the backend's plain grouping, 100,001 bytes
  for 2 in the example) is unchanged and not part of this finding.

*A0b status of F-a0-001:* the Python classes now send `_fsfast_explicit`
(the keyword names the caller gave) and `OptionReader` records sources, so
`S3FileSystem()` reports `streams_per_read` with value 10 and source
`default`, and `S3FileSystem(max_concurrency=10)` reports `user-pinned`
(tests: `tests/python/test_a0b_signals.py`,
`crates/fsfast-cli/tests/knob_report.rs`). The value sent is unchanged.

*A0b status of F-a0-002:* the registry keeps the bare `in_flight() == 0`
eviction rule (bug included) so that A0b changes no behaviour;
`RegistryConfig::evict_only_unshared` (default `false`) is the switch the
fix stage turns on together with the test described above.

*Fix-stage status of F-a0-002: fixed.* `RegistryConfig::default()` (and so
`EndpointRegistry::legacy()`, which every `HttpClient` gets by default) now
has `evict_only_unshared: true`: at the hot-host threshold a limiter is
evicted only when it has nothing in flight *and* the registry holds the
only reference (`AimdLimiter::is_unshared`). A task waiting in `acquire()`,
or granted a permit but not yet polled, holds a clone, so its limiter stays
registered and the next lookup returns the same limiter. Regression test
(written first, failed with "two permits held for host 0 with limit 1
(F-a0-002)", passes after the fix):
`crates/fsfast-engine/src/tune/registry.rs`
`tests::f_a0_002_waiter_granted_permit_keeps_its_limiter`; run with
`cargo test -j 2 -p fsfast-engine --lib f_a0_002`. The engine test
`eviction_matches_the_old_rule_and_keeps_learned_state`, which pinned the
buggy rule, now asserts that a referenced idle limiter is kept (1,022
evictions instead of 1,023). Behaviour change: only for clients that use
more than 1,024 hosts; referenced idle limiters are no longer evicted, so
the hot map can briefly exceed 1,024 entries while tasks hold handles.

**F-a0-004: SMB and SFTP do not record per-request signals; `stats()`
reports their payload bytes as 0.**

- *Location:* A0b added `Stats::record(&RequestRecord)`, but only
  `crates/fsfast-http-transport/src/client.rs` calls it. SMB
  (`crates/fsfast-smb/src/handle.rs:144,165,293,459`) and SFTP
  (`crates/fsfast-sftp/src/fs.rs:239,724,793,1103`,
  `crates/fsfast-sftp/src/handle.rs:461`) still call
  `record_request(op, latency, ok)`. fsfast-py renders
  `ops[kind].bytes` from `StatsSnapshot::bytes_for`, which is 0 then.
- *Evidence:* found by the independent A0b review. Against the shared
  services, `fsfast.SMBFileSystem(...)` and `fsfast.SFTPFileSystem(...)`:
  `pipe` 6 MiB, read it back with `open().read()`, then `rust.stats()`
  reports `ops.read.bytes == 0`, `ops.write.bytes == 0`,
  `ttfb_p50_us: None` and `size_buckets == {}`. The same script against
  S3 reports `ops.read.bytes == 6293456`. The probe script was
  `/tmp/claude-0/-home-user-fsfast/8241493c-ca79-545e-9f81-305657811ae1/scratchpad/rev/probe.py` (ephemeral).
- *Why it matters:* PLAN §9.1 A0b asks for per-request bytes, TTFB and
  size-bucketed histograms in `record_request`. ADR-0004 §7 says "an
  absent key means not measured, never zero", but these zeros look like
  measurements. The A1a estimators (BtlBw, TTFB per size bucket) would get
  nothing for SMB and SFTP.
- *Fix (test-first):* SMB READ/WRITE and SFTP READ/WRITE replies record a
  `RequestRecord` with `bytes_in`/`bytes_out` and the reply time as
  `ttfb`. Until then, fsfast-py should report `bytes: None` for backends
  that do not record it. Test: the same pipe/read on SMB and SFTP gives
  `ops.read.bytes >= 6 MiB` and a non-empty `size_buckets.read`.
- *Severity:* low. These are observation-only signals; nothing on the
  wire changes.
- *Status:* fixed. SMB READ/WRITE replies (handle `read_at`, pipelined
  `cat_file`, compound reads, handle WRITEs and inline compound writes) go
  through `handle::record_reply` (`crates/fsfast-smb/src/handle.rs`), which
  calls `Stats::record` with the payload bytes and the reply time as TTFB
  (SMB answers with one message). SFTP `run`, `get_file`, handle `read_at`
  and each WRITE status call `Stats::record` with the payload bytes; they
  claim no TTFB because the latency covers a pipeline (absent, not zero).
  Request counts and price classes are unchanged. Tests:
  `crates/fsfast-smb/tests/stats_signals.rs`
  (`f_a0_004_smb_reads_and_writes_record_bytes_ttfb_and_size_buckets`) and
  `crates/fsfast-sftp/tests/stats_signals.rs`
  (`f_a0_004_sftp_reads_and_writes_record_bytes_and_size_buckets`), gated
  on the SMB/SFTP test services. Both fail when the recorded payload is
  forced back to 0 (the pre-fix `record_request` behaviour): `write bytes:
  StatsSnapshot { requests: 4, ... }` at `stats_signals.rs:38` (SMB) and
  `:42` (SFTP).

**F-a0-005: HTTP uploads whose response body is never read get no
write-rate sample.**

- *Location:* `crates/fsfast-http-transport/src/response.rs`. The rate
  sample (`Stats::record_transfer`) is taken in `Response::finish`, and
  `finish` runs only when the body is read to its end. `Response` has no
  `Drop` hook. S3 `UploadPart`/`PutObject` handlers
  (`crates/fsfast-s3/src/write.rs:147-159`, through `S3Client::execute`)
  read only the `ETag` header and drop the response.
- *Evidence:* found by the independent A0b review. Against RustFS, after
  `pipe` of 6 MiB and a 100-byte object, `rust.stats()["size_buckets"]
  ["write"]` has `count` 1 in `lt64k` and 1 in `1m_8m`, but
  `rate_p50_bps: None` in both. The transport test
  `request_signals_and_injected_registry` passes only because it calls
  `.bytes()` on the PUT response.
- *Why it matters:* upload throughput per size bucket, which A1a needs for
  part-size tuning, is never measured for S3 (and likely not for GCS or
  Azure, whose upload handlers also read only headers).
- *Fix (test-first):* take the write sample when the response head
  arrives (for a write, the request body has been sent by then), or when
  a `Response` with pending timing is dropped. Test: an S3 upload against
  the mock or the service gives `rate.count == 1` in its write bucket.
- *Severity:* low (signal only).
- *Fixed:* `HttpClient::attempt` (`crates/fsfast-http-transport/src/client.rs`)
  now records the write-rate sample (request body bytes over the time from
  issue to the response head) as soon as an accepted response arrives;
  `Response` keeps rate timing for reads only. Test:
  `crates/fsfast-http-transport/tests/client.rs::write_rate_sampled_when_response_body_is_not_read`
  (70 KiB PUT whose response is dropped, 100 B PUT through `send_with` that
  reads only the status; both give `rate.count == 1`). It fails with
  `(1, 0)` when the sample in `attempt` is removed. No change on the wire or
  to the AIMD limiter.

**F-a0-006: `MemoryBudget::try_acquire` of more than `u32::MAX` bytes
never samples the `peak_in_use` gauge.**

- *Location:* `crates/fsfast-engine/src/budget.rs`, `try_acquire`, in the
  branch for `got > CHUNK`. Before the DST Phase 1 extraction, this
  branch built its guard with `self.guard(0)` and added the chunks later
  (the shape is visible in `git show HEAD:crates/fsfast-engine/src/budget.rs`,
  lines 244-252; HEAD itself has no peak gauge: `peak_in_use` and the
  sampling in `guard` are uncommitted A0 work in the same file).
  `guard` samples `peak.fetch_max(in_use)` only when `bytes > 0`.
- *Evidence:* code reading during the extraction into
  `sm/budget.rs::BudgetCore`. Every other acquisition path samples the
  peak: `acquire`, `force_acquire`, and `try_acquire` of at most
  `u32::MAX` bytes. The extraction keeps the gap deliberately, because a
  behaviour-preserving refactor must keep it, and marks it with a
  comment.
- *Why it matters:* `peak_in_use` under-reports any peak that comes from
  a successful non-blocking acquisition above 4 GiB. Such a request is
  only possible with a budget larger than 4 GiB, so the effect is rare.
- *Fix (test-first):* build the multi-chunk guard through
  `self.guard(got)`. Test: on a budget of `u32::MAX as usize + 10` bytes,
  `try_acquire(u32::MAX as usize + 5)` leaves
  `peak_in_use() == u32::MAX as usize + 5`.
- *Severity:* low (signal only; byte accounting is correct).
- *Status:* fixed. `try_acquire` now builds every guard, including the
  multi-chunk one, through `self.guard(got)`. Regression test:
  `crates/fsfast-engine/src/budget.rs`
  `budget::tests::f_a0_006_try_acquire_above_u32_max_samples_peak`
  (budget of `u32::MAX + 10` bytes, `try_acquire(u32::MAX + 5)`; it failed
  before the fix with `peak_in_use() == 0` and passes after it). Run it
  with `cargo test -p fsfast-engine --lib f_a0_006`.

**F-a0-011: docs/PLAN.md claimed every Python S3 `open()` reads with
50 MiB requests and a readahead maximum of 8 × 50 MiB.**

(Raised by the A0a Python track as "F-a0-004"; that id was already taken
by the SMB/SFTP stats finding above, so it is filed here as F-a0-011; F-a0-007 to F-a0-010 were
left to findings other fix-stage tracks were filing at the same time.)

- *Location:* docs/PLAN.md §4.9 (the "Python layer hides today's real
  defaults" paragraph), the knob table row "Ranged-GET part size", the
  §9.1 A0a and A0c rows, and §13 decision 12. Code that shows the real
  behaviour: `crates/fsfast-py/src/ops.rs` `open_read` (the `block_size`
  goes only to `CacheMode::from_fsspec`; `ReadOptions.block_size` and
  `ReaderConfig.request_size` come from `cache_options["request_size"]`),
  `crates/fsfast-engine/src/reader/mod.rs:493-497` (request size is
  `cfg.request_size.unwrap_or(hints.request_size)`, readahead maximum
  `8 × request_size` clamped to [1, 128] MiB),
  `crates/fsfast-s3/src/read.rs:304-306`.
- *Evidence:* wire recording through `tests/python/wirecapture.py` in
  front of RustFS, 56 MiB object read whole: the default open and an
  explicit `block_size=50 MiB` send only ranged GETs of at most 8 MiB;
  only `cache_options={"request_size": 50 MiB}` sends a 50 MiB range. The
  A0a wire baseline (`tests/python/data/a0a_wire_baseline.json`) agrees:
  `read/seq` and `read/random` are identical between `default` and
  `explicit_small`; the 50 MiB appears only as block-cache block
  boundaries and as upload part sizes.
- *Why it matters:* the A0c step and decision 12 were framed as "move
  Python S3 reads off 50 MiB requests"; that premise was false. Runtime
  behaviour is correct and matches the `_file.py` docstring (block size is
  the block-cache block size; `request_size` is a separate cache option),
  so no code change.
- *Fix:* the plan text now says Python S3 reads use the backend's 8 MiB
  request size, readahead maximum 64 MiB, and that the 50 MiB class
  default sizes only block-cache blocks and upload parts. A0c and decision
  12 are reworded around that; the owner's decision itself stays open.
- *Tests:* `tests/python/test_plan_s3_read_size.py`:
  `test_plan_does_not_claim_python_s3_reads_use_50mib_requests` (failed
  before the plan fix, passes after) and
  `test_python_s3_open_ranged_get_size_comes_from_request_size_not_block_size`
  (gated on `FSFAST_TEST_S3_ENDPOINT`; pins the wire behaviour, passes
  before and after since the code was already correct).
- *Severity:* medium for planning; no runtime bug.

**F-a0-013: A0a changed the exception type for invalid filesystem-level
`cache_options` and `block_size` values.**

(Raised by the A0a review as "F-a0-005"; that id was already taken by the
HTTP upload write-rate finding above, and F-a0-007 to F-a0-012 were taken
or left to other fix-stage tracks, so it is filed here as F-a0-013.)

- *Location:* `crates/fsfast-py/src/knobs.rs`, `Defaults::usize` and
  `Defaults::string`, reached through `default_cache_options=` /
  `default_block_size=` in `python/fsfast/_http.py` and the `defaults`
  dict built in `python/fsfast/_file.py`.
- *What happened:* before A0a, `HTTPFileSystem(cache_options=X).open(url)`
  passed `X["maxblocks"]` (and `request_size`, `concurrency`, the
  filesystem block size) straight into the pyo3 `Option<usize>`
  parameters, so bad values raised pyo3's own `TypeError` (non-int) or
  `OverflowError` (negative int). A0a sends filesystem-level values in
  the separate `defaults` dict, and `Defaults::usize` replaced pyo3's
  error with `ValueError('default "max_blocks" must be a non-negative
  int, got x')` (`Defaults::string` likewise replaced it with its own
  `TypeError`). The same value given to `open()` still raised pyo3's
  error, so the exception type depended on where the value was set, the
  message named the internal key `max_blocks` instead of the user's
  `maxblocks`, and a caller's `except TypeError` no longer caught it.
  This broke the A0a "no behaviour change" contract (PLAN §9.1).
- *Evidence:* local HTTP server, `{'maxblocks': 'x'}`,
  `{'maxblocks': -1}`, `{'request_size': 1.5}`: filesystem-level gave
  `ValueError`; per-open gave `TypeError` / `OverflowError` /
  `TypeError`, as HEAD did for both. The reference fsspec also raises
  `TypeError` for these dicts (BytesCache rejects the keyword).
- *Fix:* `Defaults::usize`/`Defaults::string` propagate pyo3's extract
  error unchanged (`v.extract::<usize>()`), the same error the explicit
  argument raises. Unknown `defaults` keys (an internal-API error that
  users cannot reach) still raise `ValueError`.
- *Tests:* `tests/python/test_a0a_explicit_knobs.py`:
  `test_f_a0_013_invalid_default_cache_options_raise_as_before`
  (parametrised over four bad dicts; asserts the filesystem-level error
  has the same type as the per-open one and does not mention "default")
  and `test_f_a0_013_invalid_default_block_size_raises_as_before` (the
  Rust `open_read` `defaults` path against the explicit argument). Both
  failed before the fix and pass after. `test_rust_defaults_are_validated`
  pinned the old `ValueError` for `defaults={"block_size": "big"}`; it now
  expects `TypeError`.
- *Severity:* low (invalid input only).

**F-a0-012: Python `HTTPFileSystem.open` ignored the filesystem's
`cache_type`.**

(Raised by the A0a Python track as "F-a0-003"; that id was already taken
by the `plan_ranges` finding above, so it is filed here as F-a0-012.)

- *Location:* `python/fsfast/_http.py` `HTTPFileSystem._open`, which
  passed `default_cache_type="readahead"` whatever the instance had;
  reference `fsspec/implementations/http.py` `_open`
  (`cache_type=cache_type or self.cache_type`).
- *Evidence:* `fsfast.HTTPFileSystem(cache_type=X).open(url).cache_type`
  was `"readahead"` for every X (`none`, `bytes`, `mmap`, `blockcache`,
  `all`), while fsspec's file uses X. A `cache_type` given to `open()`
  itself was honoured. The behaviour predates A0a (HEAD had
  `cache_type or "readahead"`); A0a kept it as required.
- *Severity:* low (parity): data is correct, but the caching strategy and
  the requests on the wire differ from the reference.
- *Fix:* `_open` uses `self.cache_type` as the default when the user gave
  `cache_type` to the filesystem (`"cache_type" in _fsfast_user_keys`,
  which includes fsspec config defaults) and reports its source as
  `instance`. When the user gave none, the default stays fsfast's
  `readahead` (not the reference's class default `bytes`), so default
  opens, the A0a effective-value baseline and the wire baseline are
  unchanged.
- *Tests:* `tests/python/test_http_instance_cache_type.py`:
  `test_f_a0_012_instance_cache_type_is_used_by_open` (6 cases; failed
  before the fix, pass after), `test_f_a0_012_open_cache_type_overrides_instance`
  and `test_f_a0_012_class_default_unchanged` (pass before and after).

**F-a0-014: SMB `pipe_file` through a write handle counts `bytes_written`
twice.**

- *Location:* `crates/fsfast-smb/src/lib.rs` `pipe_file` ends with
  `self.client.stats.add_bytes_written(len)` for both paths, but the handle
  path (`write_via_handle`) already adds each WRITE's length in
  `crates/fsfast-smb/src/handle.rs` (after the WRITE reply). Pre-existing
  (also in the commit before A0b: `lib.rs:748` and `handle.rs:461`).
- *Evidence:* on the current code, one 6 MiB `pipe_file` to the shared
  Samba service gives `bytes_written` 12582912 (left) vs 6291456 (right).
  Replay: `eval "$(scripts/test-services.sh env)"; NO_PROXY=127.0.0.1,localhost
  cargo test -p fsfast-smb --test stats_signals`, adding
  `assert_eq!(s.bytes_written, data.len() as u64)` after the write.
- *Why it matters:* `stats()["bytes_written"]` doubles for SMB files larger
  than the inline-write limit. `ops.write.bytes` (from `RequestRecord`) is
  correct, because the outer `pipe_file` record carries 0 bytes on the
  handle path.
- *Severity:* low (observation only).
- *Fix:* `pipe_file` adds the length only when the inline compound wrote
  the payload; the handle and append paths keep their per-WRITE counts.
  Test (`tests/stats_signals.rs`, service-gated):
  `f_a0_014_pipe_file_counts_bytes_written_once` asserts
  `bytes_written == len` for an inline 1000-byte write, a 6 MiB handle
  write and a 3 MiB append. Before the fix the handle case failed with
  12582912 vs 6291456 (the inline and append cases already passed); after
  it all three pass.

**F-a0-015: the guarded `cat_ranges` planner overflows its requested-bytes
sum on open-ended ranges.**

- *Location:* fsfast-py's private `ops::plan_ranges` (before ADR-0004
  step 2) computed `*useful + want` and `*useful += want` with plain `+`.
  `read_ranges_guarded` builds that plan *before* it checks for open-ended
  ranges, and fsspec's `end=None` reaches it as `end == u64::MAX`.
- *Evidence:* `fs.cat_ranges([p, p], [0, 0], [None, None])` on any
  filesystem (local file of 10 KiB) with the pre-change debug wheel raises
  `PanicException: attempt to add with overflow`; the post-change wheel
  returns both 10240-byte results. Rust: the unit test
  `ops::tests::f_a0_015_guarded_plan_of_open_ended_ranges` failed on the old
  function (`ops.rs:813: attempt to add with overflow`) and passes on the
  core planner. In release builds the sum wraps instead; the wrapped budget
  can refuse a hole the rule bridges only when a group's members sum above
  `u64::MAX` within `max_len`, i.e. with `max_coalesced` near 2^62 or more
  (`range_planner::f_a0_015_saturating_budget` pins such a case). No
  backend's hints come near that, so release wheels were not affected.
- *Fix:* the one range planner (`fsfast_core::plan_ranges`, ADR-0004
  step 2) saturates. The property test `guarded_equals_old_py` compares it
  with a verbatim copy of the old function on every input on which the old
  function did not overflow; `f_a0_015_open_ended_ranges_do_not_overflow`
  covers the overflow case.
- *Severity:* low (debug builds, e.g. `maturin develop`, and absurd hint
  values only).

**F-a0-016: Python Azure drops an explicit `blocksize` equal to adlfs's
default (50 MiB).**

- *Location:* `python/fsfast/_azure.py`, `AzureBlobFileSystem.__init__`
  (`blocksize=blocksize if blocksize != _DEFAULT_BLOCK_SIZE else None`) and
  `_open` (`instance_block = self.blocksize if self.blocksize !=
  _DEFAULT_BLOCK_SIZE else None`). The class default doubled as the
  "omitted" sentinel.
- *Evidence:* with the pre-fix package, `AzureBlobFileSystem(account_name=
  "devstoreaccount1", anon=True, blocksize=50 * 2**20)` reports
  `stats()["tuner"]["knobs"]["upload_chunk_size"] == {"value": 8388608,
  "source": "default", ...}` and its handles get no block size, while
  `blocksize=49 * 2**20` reports `{"value": 51380224, "source":
  "user-pinned"}` and sizes the handles. adlfs uses the explicit value in
  both cases. `tests/python/test_a0b_closeout.py::
  test_azure_explicit_blocksize_is_user_pinned[52428800]` failed before the
  fix (`source == "default"`) and passes after it; the `[51380224]` case
  and `test_azure_omitted_blocksize_keeps_backend_defaults` passed before
  and after.
- *Fix:* the signature default is `_BLOCKSIZE_OMITTED`, an `int` subclass
  equal to 50 MiB, so `fs.blocksize` still reads 50 MiB (a plain `int`)
  when omitted; an explicit value of any size, 50 MiB included, is
  forwarded and pins the handles' block size, exactly as a 49 MiB value
  already did. A `blocksize` assigned to the attribute after construction
  still applies as before.
- *Behaviour change:* only for callers that pass `blocksize=50 * 2**20`
  explicitly: their uploads use 50 MiB blocks and their handles a 50 MiB
  block size (adlfs parity, and what any other explicit value does), and
  the knob is reported `user-pinned`, so A1a's safety rule 1 leaves it
  alone. Omitted `blocksize` is unchanged (8 MiB backend defaults, wire
  baselines of `test_wire_identical[azure]` unchanged).
- *Severity:* low.

**F-a0-017: S3 uploads of 16 MiB parts hit the 15 s idle `read_timeout`
at 80 ms / 100 Mbit/s.**

(Raised by the S3 baseline sweep,
`bench/results/sweep-baseline/baseline-report.md`, "Finding: 16 MiB uploads
hit the 15 s idle timeout".)

- *Location:* `crates/fsfast-http-transport/src/request.rs`
  (`RequestBody::to_reqwest`, `REUSABLE_BYTES_MAX`) and
  `crates/fsfast-http-transport/src/idle.rs`.
- *Cause:* in-memory request bodies of up to 16 MiB went to reqwest as one
  reusable buffer (so its redirect logic could resend them on 307/308).
  hyper takes such a buffer in one piece, so the idle clock saw no upload
  progress at all and `read_timeout` (15 s for S3) became a deadline for the
  whole body. A 16 MiB part needs more than 1.1 MB/s to leave within 15 s;
  10-16 streams sharing 100 Mbit/s get 0.8-1.2 MB/s each. Bodies above
  16 MiB (32 and 50 MiB parts) were already fed in tracked 1 MiB slices,
  which is why only 16 MiB parts (and smaller ones on slower links) failed.
  Not a toxiproxy/TBF artefact.
- *Fix (commit 19900b0, another session):* clients that do not follow
  redirects (S3) send every in-memory body as tracked zero-copy 1 MiB
  slices; redirect-following clients (HTTP, Azure; GCS sends chunk lists,
  which were always tracked) keep the reusable buffer for bodies up to
  16 MiB but start its idle clock `len / 64 KiB/s` late; and once a tracked
  body is fully handed over, the idle clock is deferred by the time the
  last 6 MiB (`TAIL`, an upper estimate of hyper's queue plus the kernel
  send buffer) took to hand over.
- *Review follow-up (this stage):* the tail deferral measured wall time
  between handovers, including time hyper spent waiting for a slow body
  *producer* (an `open_write` stream fed by a slow computation, file
  reads). Such time drains nothing, yet it stretched the deferral: a stream
  producing 1 MiB per 700 ms to a server that takes the body and never
  answers timed out 4.7 s after the last chunk instead of ~0.5 s (and, for
  a producer writing the last 6 MiB over an hour, an hour later). Now only
  drain-paced time counts (from handing a chunk to hyper until hyper polls
  again); in-memory bodies, whose producer is never pending, are
  unaffected. Tests: `faults.rs::a_slow_producer_does_not_delay_detecting_a_server_that_never_answers`
  (failed with 4.71 s, passes) and
  `idle::tests::producer_pauses_do_not_stretch_the_tail_allowance` (failed
  with a 6 s deferral, passes).
- *Second review (this stage):* leaving producer-paced time out entirely
  cut off a producer a little *faster* than a slow link: the kernel's send
  buffer absorbs the backlog, hyper never waits on the socket, so every
  drain-paced gap is ~0 and the allowance after the last chunk was 0 while
  several MiB still had to drain (6 MiB at 1 MiB per 200/250/350 ms to a
  reader at ~2-3 MB/s, `read_timeout` 1 s: timed out at exactly 6 x P + 1 s;
  19900b0 passed all three). Now the allowance is the wall-clock tail time
  (19900b0's rule) capped at the drain-paced tail time plus two
  `read_timeout`s (`Activity::for_idle_timeout`): the faster-producer cases
  pass again, and a slow producer delays detecting a server that never
  answers by at most 2 x `read_timeout` (the 700 ms/MiB black-hole test
  still passes with a 0.5 s timeout). Tests:
  `faults.rs::a_producer_slightly_faster_than_the_link_is_not_cut_off`
  (failed: "no progress for 1s" at 200 ms/MiB; passes) and
  `idle::tests::producer_paced_time_counts_up_to_the_credit`.
- *Evidence (`fsf cp` of 256 MiB to RustFS through `netem.py exec
  rtt80-100m`, release builds; "before" is the pre-19900b0 binary):*

  | parts | before | after |
  |---|---|---|
  | default (16 MiB, 16 streams) | failed after 76.0 s: 54 retries, 1.1 GiB sent, `no progress for 15s (read_timeout)` | 22.8 / 22.9 s, 0 retries, 256 MiB sent |
  | 16 MiB, `max_concurrency=10` | 38.3 s, 11 retries, 432 MiB sent | 22.8 / 22.9 s, 0 retries |
  | 32 MiB | 22.9 s, 0 retries | 22.9 / 22.9 s, 0 retries |
  | 8 MiB | - | 22.8 s, 0 retries |
  | 50 MiB | - | 23.0 s, 0 retries |

  22.8 s is the 100 Mbit/s line rate for 256 MiB plus protocol overhead,
  so every part size now saturates the link.
- *Residual (not changed):* bodies of redirect-following clients up to
  16 MiB still report no progress, so a server that stops reading one is
  detected only after `len / 64 KiB/s + read_timeout` (271 s for 16 MiB with
  15 s) per attempt; this affects HTTP `pipe`/PUT bodies and Azure
  `put_blob`/blocks of 16 MiB or less (Azure's default 50 MiB blocks are
  tracked). Removing it needs the transport to resend 307/308 itself so
  that every body can be tracked. Tracked bodies: a server that stops
  reading is detected `read_timeout` after the last handover; one that
  takes the whole body and never answers, after the tail allowance plus
  `read_timeout`: at most (chunks in the last 6 MiB + 3) x `read_timeout`,
  about 9 x with 1 MiB slices but up to ~99 x for a stream of 64 KiB
  chunks (an `open_write` fed by small writes; slices only split large
  chunks, they do not merge small ones).
- *Residual (minimum rate of tracked uploads, measured, not changed):*
  progress is seen only when hyper takes the next chunk, and hyper comes
  back only once the socket is writable again, which Linux signals after
  about a third of the autotuned send buffer has drained. A steady upload
  that drains less than ~1.1-1.5 MB per `read_timeout` is therefore cut
  off: a 24 MiB / 8 MiB in-memory body with a 1 s timeout failed against a
  reader at 64 KiB per 40 ms (~1.1 MB/s) and passed at 64 KiB per 30 ms
  (8 MiB in 5.5 s); 256 KiB and 64 KiB slices gave the same results, so a
  smaller `SLICE` does not help. At S3's 15 s that is a floor of about
  75-100 KB/s per stream (16 streams on an uplink below ~10-13 Mbit/s).
  s3fs/aiohttp has no such floor (body writes are not timed). 19900b0 is a
  strict improvement (before, the floor for a 16 MiB part was 1.1 MB/s);
  the netem reference point (~780 KB/s per stream) is far above it.
  Removing it needs the socket's own drain (`TCP_INFO` bytes acked), which
  reqwest does not expose.
- *Severity:* high (the Rust/CLI default S3 upload failed outright at the
  80 ms reference point; Python's 50 MiB parts and now 32 MiB were not
  affected).

**F-a0-018: SMB WRITE latency is measured from the wait, not the send.**

(Raised by the review of the second baseline pass: the `smb-wchunk-rtt20`
W1w network check failed with a minimum write TTFB of 8.45 ms at 20 ms
RTT.)

- *Location:* `crates/fsfast-smb/src/handle.rs` (`SmbWriteHandle::
  complete_one`, `dispatch`), `crates/fsfast-smb/src/conn.rs`
  (`Delivered::Msg`, `Response::recv_timed`).
- *Cause:* the write handle pipelines WRITEs and waits for the oldest one
  only when its window is full or it closes. The latency recorded for the
  `ttfb` signal started at that wait, so it measured how long the handle
  waited (about one chunk's transmission time once the pipe is full), not
  the request's round trip. Per-arm minima at 20 ms / 1 Gbit/s were 8.5 /
  17.6 / 36.5 / 70 ms for 1/2/4/8 MiB chunks (transmission 8.4 / 16.8 /
  33.5 / 67 ms) and 179.7 ms at 80 ms / 100 Mbit/s for 2 MiB (168 ms):
  no RTT in any of them.
- *Fix:* each in-flight WRITE records when it was handed to the
  connection; the connection's reader stamps every routed reply with its
  arrival time (`Response::recv_timed`); the latency is arrival − send.
  Test (failed with 33 µs, passes): `tests::write_latency_is_measured_from_sending_the_write`
  (the mock server answers after 300 ms; the handle collects the reply
  200 ms later).
- *Consequences:* the second baseline pass's SMB W1w network checks are
  not evidence (the `wchunk` failure is this artefact, the passes are
  chance); the A0b `ttfb` signals for SMB writes had the same bias. Reads
  were already measured from the send.
- *Severity:* medium (signals and sweep validity; no data or wire change).
- *Re-check (2026-12-13):* SMB W1w re-run with the fix at both profiles
  (`bench/results/sweep-baseline/smb/sweep-20261213T005148Z-*`,
  `...005217Z-*`): the network check passes (min write TTFB 285.7 ms at
  20 ms, 2,680 ms at 80 ms; mostly the wait behind the other WRITEs in
  flight on the capped link, plus the RTT).

**F-a0-019: Python SMB recursive `rm` of a share-relative path fails.**

(Found during the baseline sweep's SMB cleanup; recorded in
docs/BENCHMARKS.md before it had an id.)

- *Location:* `python/fsfast/_smb.py` `SMBFileSystem._strip_protocol`.
- *Cause:* `_strip_protocol("data/x")` kept the path as given, while the
  backend names every entry `/data/x/...`. `find` keys the root by the
  given path and the children by their names, so fsspec's deepest-first
  sorted expansion in `rm` (reverse order: `"data/x" > "/data/x/b/"`)
  removed the root before its children: `STATUS_DIRECTORY_NOT_EMPTY`.
  `find`/`ls` of `data/x` and of `/data/x` also returned different keys.
- *Reference:* fsspec's smb cannot use the form at all
  (`_as_unc_path` builds `\\127.0.0.1data\x` and fails to connect); its
  `_strip_protocol` is `infer_storage_options(path)["path"]`, which for
  every form it supports (`/share/...`, `smb://host/share/...`) already
  starts with `/`.
- *Fix:* `_strip_protocol` prefixes a missing leading `/`, so
  `data/x` names the same entry as `/data/x` everywhere (`find`, `ls`,
  `info`, `rm`, `_parent`). Supported forms are unchanged (`test_paths`
  still compares them with the reference).
- *Tests* (`tests/python/test_net_smb.py`; both shares):
  `test_share_relative_path_normalises_to_the_rooted_form` (offline),
  `test_recursive_rm_of_a_share_relative_path[deep=False/True]` (also
  checks `find`/`info`/`ls` agree between the two forms) and
  `test_async_recursive_rm_of_a_share_relative_path`. Before the fix all
  failed (the rm ones with `STATUS_DIRECTORY_NOT_EMPTY`); after it the
  module passes (27 passed).
- *Severity:* low.

**F-a0-020: SFTP read fan-out multiplies `max_inflight`.**

(Found by the adversarial review of the small-file wave, 2026-12-13.)

- *Location:* `crates/fsfast-sftp/src/handle.rs` (`SftpReadHandle::read_at`,
  `ReadPipeline`); callers in `crates/fsfast-py/src/ops.rs` (`DirectCat`
  and `read_ranges_guarded` take `max_concurrency` from the filesystem's
  hints, not the handle's).
- *Cause:* every `read_at` ran its own `ReadPipeline` with a window of up
  to `max_inflight` READs. A 256 MiB `cat_file` splits into 4 MiB parts
  read by up to `max_concurrency` concurrent `read_at` calls on one
  handle, so `max_inflight=64` meant up to 64 × 16 READs on one session
  (32 × 16 before the small-file wave raised the SFTP batch concurrency to
  64), and a user's `max_inflight=8` did not bound it. Each concurrent call
  also assembles its 4 MiB part, untracked by the memory budget.
- *Fix:* the handle owns a READ budget of `max_inflight` permits that all
  its pipelines share (a pipeline with nothing in flight waits for one, so
  each makes progress), and admits `io_hints().max_concurrency` (=
  `max_inflight/16`, at least 2) concurrent `read_at` calls, so a wide
  fan-out waits before allocating. A single pipeline still gets the whole
  window, so sequential reads and `get_file` are unchanged. The
  small-file batch concurrency stays 64.
- *Test* (scripted server that holds replies to count what is
  outstanding): 6 concurrent `read_at` calls with `max_inflight=8` had 48
  READs out before the fix, at most 8 after.
- *Measured:* loopback 256 MiB SFTP `cat_file`, 3 alternating runs per
  build: maxrss 395-398 MB at b80aad0, 462-467 MB with the wave's change,
  344-352 MB with the fix; 721-830 MB/s for all three (noise).
  W1r/W2/W3 before/after at both profiles: see
  `bench/results/small-file/README.md` ("SFTP W1r/W2/W3").
- *Severity:* medium.

**F-a0-021: SMB background warm-up gaps.**

(Found by the adversarial review of the small-file wave, 2026-12-13.)

- *Location:* `crates/fsfast-smb/src/client.rs` (`Client::warm`,
  `warm_slot`, `live_in`, `ctx`).
- *Causes:* (1) warming latched on its first call; the Python constructor
  calls `connect()` (no share known), so later operations never
  pre-connected the share's tree on the other slots (each still paid a
  TREE_CONNECT round trip on first use); (2) `ctx` named the share before
  its TREE_CONNECT had succeeded, so a mistyped first share was sent to
  every slot and a later valid share was never pre-connected; (3) an
  operation that waited for a slot's single-shot background attempt
  started its own attempts from scratch when that attempt failed, so a
  failing slot took up to one whole extra attempt (bounded by `timeout`)
  to report its error; (4) every operation did a read-modify-write on the
  shared `warming` flag.
- *Fix:* shares are noted once their tree has connected (on any slot) and
  pre-connected on every live slot, and on slots that connect later;
  `close` forgets them. A failed background attempt marks the slot, and an
  operation that waited for it counts it as its own first attempt
  (`register_session_retries` > 0; a failure nobody waited for is
  ignored). The flag is read before it is swapped. `connection_info` now
  reports `connections_with_tree`.
- *Tests* (live Samba): `other_slots_connect_in_the_background_after_the_first`
  (the `connect()`-then-operation flow and a mistyped first share now
  reach 4 of 4 connections with the tree; was 1 of 4);
  `failed_background_attempt_counts_as_the_waiting_operations_first`
  (a TCP proxy that fails every connection after the first: 4 connection
  attempts with the fix, 5 before).
- *Severity:* low.

**F-a0-022: SFTP and SMB metadata operations record no time to first
byte.**

(Open item of the small-file wave; a0-status.md "SMB W1w network check".)

- *Location:* `crates/fsfast-sftp/src/{session,handle,fs}.rs`,
  `crates/fsfast-smb/src/{conn,client,lib}.rs`; new `ttfb.rs` in both.
- *Cause:* SFTP recorded every request without a TTFB (pipelined reads
  and lazily reaped WRITEs were said to have none); SMB path operations
  (`info`, `ls`, `rm`, ...) went through `Stats::measure`, which records a
  latency only. `bench/sweep.py`'s network check needs a per-op median TTFB
  of at least 0.8 × RTT, so it reported "min None" for every SFTP cell and
  for SMB W5/W5d/W6.
- *Fix:* the SFTP reader task stamps each reply with the arrival of its
  first bytes (a multi-chunk DATA reply keeps the time of its first chunk);
  a `PendingCall` knows when its request was queued, and on completion
  notes `arrival - send` into a task-local scope. `run` (path operations:
  first reply, e.g. STAT, OPENDIR, OPEN), `read_at` and `get_file` (first
  READ reply) and each reaped WRITE record it. SMB stamps each request when
  its frame goes to the writer task (after the credit wait; `Response::
  sent_at`); `Ctx::exec` notes the first reply's arrival minus that into a
  task-local scope, which `SmbFileSystem::measure` records with the
  operation (READ/WRITE kinds unchanged: their payload requests record
  themselves). Error replies (NotFound) count, as HTTP 404s do. Request
  counts, latencies and the wire are unchanged.
- *Tests (red before, green after):* SMB mock server
  `tests::metadata_compound_ttfb_is_measured_from_sending_it` (a stat
  waits 300 ms for credits, the server answers after 250 ms: TTFB
  250-450 ms, latency >= 540 ms; also for STATUS_OBJECT_NAME_NOT_FOUND);
  SFTP scripted server `request_ttfb_runs_from_send_to_the_replys_arrival`
  (200 ms before the send, reply after 100 ms, collected 400 ms after the
  send: TTFB 100-250 ms; the mutant "TTFB measured when the caller polls"
  fails it and the WRITE test), `write_ttfb_is_measured_from_sending_the_write`
  (reply after 300 ms, reaped at 500 ms), `read_at_ttfb_is_its_first_replys`;
  live `metadata_ops_record_ttfb` (SMB), `every_timed_op_records_ttfb`
  (SFTP); Python `test_a0b_signals.py::test_metadata_ops_report_ttfb[smb,
  sftp]` (red with a HEAD build, green with the fix).
- *Review follow-up tests:* `multi_chunk_reply_ttfb_is_its_first_chunks`
  (SFTP: one DATA reply in two channel chunks 300 ms apart, TTFB ~100 ms;
  the mutant `arrived = Instant::now()` in `reader_task` fails it at
  402 ms) and `frame_ttfb_is_stamped_on_arrival_not_when_collected` (SMB:
  reply after 100 ms, collected 300 ms later, TTFB ~100 ms; the mutant
  "arrival = `Instant::now()` after `join_all`" in `recv_all_timed` fails
  it at 402 ms). SFTP `start_call` now takes the send stamp before
  `submit` queues the request, so `arrived >= sent` always holds (before,
  a preempted caller could stamp after the reader task had stamped the
  reply: TTFB 0 or too short).
- *Sweep check:* W5/W5d/W6 for SMB and SFTP at rtt20-1g and rtt80-100m
  (pilot 4, `w6_ops=200`, slot 4, release build of ceb2b8c plus this
  change): all 12 network checks pass, min per-op median TTFB 20.7-22.5 ms
  (floor 16) and 77.1-81.3 ms (floor 64). Values a little under the RTT
  are the histogram's quantile resolution. Raw data:
  `bench/results/slow-start/ttfb/sweep-20261213T023925Z-ttfb-smb`,
  `-024111Z-ttfb-sftp`, `-024348Z-ttfb80-smb`, `-025014Z-ttfb80-sftp`
  (`.json`/`.md`; per cell SMB 21.09/21.44/22.22 and 80.51-81.25 ms,
  SFTP 20.68/21.12/22.53 and 77.05-80.88 ms). Three rounds were
  CPU-contended (SMB rtt80-100m W6: 1 of 4; SFTP rtt80-100m W5: 2 of 4);
  the check is a TTFB floor, which contention can only raise, and the
  uncontended re-run (`bench/results/slow-start/sweep-20261213T032443Z-netcheck-smb`,
  `-033250Z-netcheck-sftp`, 0 contended rounds) passes all cells too.
- *Severity:* medium.

**F-a0-023: SMB read fan-out ignores `max_inflight`.**

(Open item of the small-file wave review; same pattern as F-a0-020.)

- *Location:* `crates/fsfast-smb/src/handle.rs` (`SmbReadHandle::read_at`,
  `read_exact_or_eof`, `read_pipelined`); caller `crates/fsfast-py/src/ops.rs`
  `DirectCat` (concurrency from the filesystem's hints, 64).
- *Measured before the fix* (`crates/fsfast-smb/examples/read_fanout.rs`,
  `read_parallel_into` as `DirectCat`, 2 MiB parts, 256 MiB file): fan-out
  64 keeps the whole credit window out (2,048 credits = 128 MiB) whatever
  `max_inflight` is, including 2; fan-out 16 keeps 512 (32 MiB).
  Throughput is the same (loopback 1.5-2.0 GB/s either way; 11.9 MB/s for
  every configuration at rtt80-100m, link-bound), and so is peak RSS
  (dominated by the 256 MiB result). What changes is everything else on
  the connection: an `info` of the same path during the read took a median
  32-36 ms on loopback (5-7 ms at fan-out 16) and 11.2 s at rtt80-100m
  (2.7 s at 16).
- *Fix:* the read handle owns a READ budget of `max_inflight` permits
  shared by all its concurrent `read_at` calls (a call with nothing in
  flight waits for one, so each makes progress); a single call still gets
  the whole window, so sequential reads are unchanged.
- *Test:* `tests::concurrent_read_at_calls_share_the_max_inflight_budget`
  (mock server holds READs until none arrive for 50 ms): 12 READs out at
  once before the fix, at most 4 (`max_inflight`) after.
- *After:* fan-out 64 behaves like 16 (512-514 credits; `info` median
  2.7 s at rtt80-100m, 15-18 ms on loopback); `max_inflight=2` keeps 64-67
  credits (`info` 0.25 s at rtt80-100m, 1 ms on loopback).
  Python `cat_file` of 256 MiB on loopback, release builds of ceb2b8c
  (before) and ceb2b8c plus the fixes (after), alternating, 3 runs each:
  default options 1293-1515 vs 1524-1668 MB/s, maxrss 325-329 vs 329-344
  MB, peak credits 2,048 vs 512; `max_inflight=2` 1318-1546 vs 1049-1107
  MB/s (about 25-30% slower on loopback: the explicit ceiling now holds,
  2,048 vs 64 credits; at rtt80-100m the link bounds both).
- *Raw data:* `bench/results/smb-read-budget/` (README there: builds,
  commands; `read_fanout-loopback.jsonl`, `read_fanout-rtt80-100m.jsonl`,
  `catfile-loopback.jsonl`). Re-measured 2026-12-13 after the review: the
  first write-up's figures (info 5.6 s vs 2.8 s at rtt80-100m, 49-65 vs
  2-7 ms on loopback, cat_file 1323-1537 vs 1398-1541 MB/s and
  `max_inflight=2` 1335-1466 vs 1038-1157 MB/s) had no saved output; the
  table above replaces them. The rtt80-100m before figure is 11.2 s, not
  5.6 s: 128 MiB queued ahead of the `info` at 11.9 MB/s is ~11 s.
- *Severity:* medium.

**F-a0-024: an evicted host forgets that it decreased before.**

(Review of the AIMD slow-start change, 2026-12-13.)

- *Location:* `crates/fsfast-engine/src/tune/registry.rs`
  (`EndpointRegistry::host`), `crates/fsfast-engine/src/aimd.rs`
  (`AimdLearned`, `AimdLimiter::learned`).
- *Cause:* the registry turned slow start off for a re-created host only
  when its cold state had `decreases > 0`, and only with `restore_cold`.
  `decreases` is the limiter's own epoch, which is 0 again in the restored
  limiter, so a second evict/restore without a new throttle re-enabled
  slow start from the lowered limit (7 in the test) towards 64. With the
  default registry (`restore_cold: false`, the HTTP default) the check was
  skipped entirely: a host that had throttled slow-started again 16 → 64
  after an eviction (beyond 1,024 hosts), where before slow start it grew
  additively.
- *Fix:* `AimdLearned::slow_start_over` (new public field): the limiter
  decreased, or was built without slow start (threshold 0, which the
  registry sets for such a host). The registry sets the threshold to 0 on
  every re-creation of a host whose cold state has it, in both registry
  modes; `initial_limit` is still restored only with `restore_cold`. A
  never-throttled host still slow-starts after eviction, as a new host
  does. Backwards compatibility: `decreases` keeps its meaning; adding a
  field breaks only struct literals of `AimdLearned`, and none exist
  outside `aimd.rs` (it is built by `AimdLimiter::learned`).
- *Tests (red before, green after):* the two registry tests above; the
  first is the reviewer's scenario (`max_hot_hosts` 1, two evict/restore
  cycles), the second throttles, evicts and re-creates with the default
  registry configuration.
- *Severity:* low.

## Fix-stage triage verdicts (not bugs)

The fix stage of the A0a/A0b + DST Phase 1 wave re-checked every raised item
against the reference implementation and fsfast's documented contract. These
reproduce as described but break neither, so they are not fixed; each stays
recorded for the owner (summary in `docs/autotune/a0-status.md`).

- **F-a0-001** (S3 forwards `max_concurrency=10`): s3fs's own default is
  `max_concurrency=10` (`s3fs/core.py:390`), so the effective value is
  exact parity; A0b reports it as source `default` (ADR-0004 step 6). Whether
  the Rust default 16 and the Python default 10 are unified is open owner
  decisions 8 and 12.
- **Unpickled file reports `block_size`/`cache_type` as `explicit`** (raised
  as "F-a0-002" by the a0a-python review; the id clashed and it was never
  filed): fsspec's `AbstractBufferedFile.__reduce__` reopens with explicit
  `block_size` and `cache_type` (`fsspec/spec.py:2309-2341`), and
  `FsfastFile.__reduce__` copies it; effective values are unchanged.
  Side note, pre-existing since before A0a: a pickled Azure file reopens with
  `blocksize` 50 MiB as an explicit value, so its ranged reads switch from the
  Rust default 8 MiB to 50 MiB requests after unpickling. Covered by the open
  owner decisions 6-12 (how pins behave across a reopen); not filed.
- **NOTE-a0a-1** (no `sch_netem` on this kernel; toxiproxy does not delay the
  TCP handshake), **NOTE-a0a-2** (no storage option for h2c prior knowledge;
  no reference implementation has one) and **NOTE-a0a-3** (toxiproxy adds
  about 0.7-2.1 ms per round trip; every asserted RTT check is within ±15%):
  environment and capability notes, documented in `docs/BENCHMARKS.md`.
- **Azure W5/W5d request errors** (baseline sweep; "unexplained" in
  docs/BENCHMARKS.md until 2026-12-12): each is the 404 of the HEAD that
  `ls_impl`/`find_impl` (`crates/fsfast-azure/src/ops.rs`) send for the
  path concurrently with the LIST, so a file path is answered in one round
  trip (adlfs returns the exact blob for a file path). A directory without
  a marker blob has no such blob: 1 GET-class request and 1 error per `ls`
  or `find` of a directory, no added latency (both are in flight at once).
  Counts match exactly (W5 = `ls` + `find` = 2; W5d = `walk`'s `ls` of
  each of 1 + f + f² directories plus `find`, `glob` and `du`: 76 at
  fanout 8, 24 at fanout 4), and live on Azurite `ls`/`find` of a
  directory give 2 requests with 1 error, of a file 2 with 0, of a
  container 1 with 0. `errors` is a stats counter only (AIMD reacts to
  throttles), and the sweep's FAIL marks failed iterations, not request
  errors. Not a bug; documented in
  `bench/results/sweep-baseline/baseline-report.md`. Cost note: the probe
  is a billable read per directory listing, and Azure `walk` lists per
  directory (152 requests for W5d at fanout 8 vs GCS's 3); an optimisation
  candidate, not a defect.
- **REV-GAP-2** (no loom/shuttle model asserts that an elastic grant never
  overtakes outstanding debt) and **OBS-1/2/3** (concurrency observations):
  test-coverage notes, not defects; the sequential engine tests catch the
  REV-GAP-2 mutant, and `docs/dst/concurrency.md` lists the gap.

## A1a findings (DST `tune` world, package A1a-6)

The `tune` world fails `[tune-regret]` (steady cost within 10% of a plain
limiter's on the same workload, or the guard reverted) and
`[tune-convergence]` on every swarm seed except the shapes below, which carry
a **narrow** tag (`tune-regret-f-a1a-1`, `tune-regret-f-a1a-2`,
`tune-convergence-f-a1a-2`, `tune-rmax-f-a1a-1`/`-2` on the same scenarios, and
`tune-regret-f-a1a-4` by state): they are counted as `finding:<tag>` and do not
fail `tune`, and fail in `tune-strict`. Everything else fails both worlds. A
first version demoted both oracles for every seed; a reviewer showed that a
controller forced to a limit of 1 then passed (it failed on only 2 of 200
seeds, incidentally), so the demotion is now per finding and per scenario.

- **F-a1a-1 (high): the tuned run ends well behind a plain limiter after
  the limiter's loss cuts.** Seen on throttle-bursts and timeouts-1pct
  seeds (about 20% of those seeds: 11 and 6 of 200 at base `rev3` after the
  fixes below, against 33 of 300 before): the limiter halves the limit at
  each refusal or timeout and, with a tuner attached, only the tuner grows
  it back, one gradient step per epoch (about 0.5 s), where a plain
  limiter's slow start doubles. Replay (base unmodified binary, before the
  fixes): `dst replay --world tune --seed 0x4cc09b1fbfbd819c --trace` (final
  limit 1, 6.85x the defaults' cost); after the fixes the worst seeds are
  `0x4cc09c1fbfbd830e` (timeouts-1pct, 5.99x), `0x4cc09c1fbfbd8394`
  (timeouts-1pct) and the throttle-bursts seeds listed by
  `dst run --world tune-strict --seeds 200 --seed-base rev3`. Root causes
  fixed test-first in this round:
  1. `close_epoch` dropped an epoch that held fewer TTFB samples than the
     limit controller needs (8): on slow requests at a low limit no epoch
     ever did, so growth held on `NoSamples` for ever. Now the accumulators
     carry over (at most 16 epochs): `core::tests::slow_requests_at_a_low_limit_grow_back_after_a_cut`.
  2. A freeze held the value with the tuner owning growth, so every cut
     during the minute stood: freeze now hands growth back to the limiter
     (it regrows to the frozen value) and takes it again at the unfreeze:
     `core::tests::a_freeze_hands_growth_to_the_limiter_until_it_releases`.
  3. One stray timeout in an epoch stopped all growth and ended STARTUP, and
     every timeout cut the request rate (39 cuts on a 1% endpoint, rate
     limited to a third of the demand): a throttle or timeout epoch now needs
     more than one failure in fifty requests, and a timeout reaches the
     governor only as the third within fifty requests (an explicit 503 or
     429 always does): `core::tests::a_stray_timeout_does_not_stop_growth`,
     `a_lone_timeout_does_not_cut_the_rate`.
  Still open: the doubling regrowth after a cut. A first version (the limit
  controller regrows by doubling to the pre-cut limit) broke four oscillation
  and freeze tests whose shell flips the limit on purpose, so it was reverted;
  it needs the shell to tell a limiter cut from a flip. Owner decision.
- **F-a1a-2 (medium): after an RTT step the limit shrinks to 1 to 3.** The
  limit controller's reference is the lowest epoch median seen, so after a
  1 ms to 50 ms step every epoch reads as queueing and the gradient halves
  the limit until the floor re-measurement, whose halved limit gives too few
  samples to refresh the reference. Replay:
  `dst replay --world tune-strict --seed 0x4cc09c1fbfbd8355 --trace` (2.77x
  the defaults' cost; the old, low-ceiling form `0x78162191e9316b6`).
- **F-a1a-3 (medium): the regret guard is blind when the defaults' limit is
  above the workload's concurrency.** A control sub-epoch at the defaults'
  limit has no backlogged request (the limit is never full), so its cost is
  unusable and every round is inconclusive, however far behind the tuned
  configuration is (3.5x in the world's planted case). The `tune` world
  reaches `tune:regret-revert` only by planting a stuck limit controller
  (`HostTuner::plant_limit_ctl`, feature `sim`) together with a ceiling of 8
  under 16 clients. Replay: `dst replay --world tune --seed 2 --trace`.
- **F-a1a-4 (medium): STARTUP is late or never comes when completions are
  sparse.** When requests run for seconds (bodies at a few kB/s under 24 to
  28 clients) a limit controller epoch rarely holds the 8 TTFB samples it
  needs, even carried over 16 epochs, and the tuner owns growth: the run
  stays at its start limit (or doubles late, in the steady window) while a
  plain limiter slow-starts at once. Counted under `tune-regret-startup` and
  `tune-stability-startup` (state `startup` at the end, or a `Startup`
  decision in the steady window). Replay:
  `dst replay --world tune-strict --seed 0x78162191e9315d9 --trace` (1.25x,
  never left startup) and `--seed 0x78162191e9316f3` (16 to 32 at 60% of a
  stationary run). A longer carry (10 s) did not fix it by itself:
  the controller also needs a utilised, backlogged epoch to double, so it
  needs a design change, not a constant (owner decision; reverted).
- Found and fixed by the world in this round: a range given by
  `autotune_bounds` that does not contain the limiter's starting limit
  applied only at the first epoch (requests were issued at limit 16 under
  `[1, 4]`): `host::tests::a_bounds_range_clamps_the_starting_limit`; and the
  freeze hand-back above let the limiter's native growth pass a range below
  its maximum: `host::tests::a_capped_range_keeps_growth_with_the_tuner`.

## A1a findings of the final gate (2026-12-16)

Found with a closed-loop driver against `TunerCore` in virtual time (a
scratch copy of the engine tests; the probes are not in the tree). Each was
a defect of the code as it stood; none was fixed by the gate. All three are
fixed since (see the table at the top).

- **F-a1a-5 (high): a stationary mix of fast and slow operations collapses
  the limit.** Workload: each request is, with probability p, a 5 ms bodyless
  request, else a 60 ms request of 1 MiB; the latency does not depend on the
  concurrency (no queue); start 16, default and ceiling 64, three seeds.
  With p = 0.3 and p = 0.5, on every seed: `Startup` to 64 in 0.3 s, then
  `Gradient` steps 64 -> 1 by 6 to 7 s, `Freeze` at 7 s (1 -> 3), a second
  `Freeze` at about 72 s, `RegretRevert` at 130 to 147 s. Completed requests
  per second in the 10 s windows between 20 s and 130 s are 6% to 12% of a
  fixed limit of 64. After the revert the limiter is back at 64 and the tuner
  stays off. With p = 0.7 the limit stays at 64 (one seed still ended
  `reverted` at 856 s). Cause: the limit controller compares one median TTFB
  per epoch with a reference; with two operation kinds the epoch median
  jumps between the two modes as the mix of an epoch varies, more so as the
  limit (and the samples per epoch) falls. The dispersion term added for the
  review's noise issue widens the slack by `exp(EWMA of |ln ratio|)`, which
  is far below a 12x jump. Log-normal noise on one operation kind is handled
  (sigma 0.15 to 1.0: 0.99 of the fixed-64 rate, 8 seeds each at 0.15, 0.3,
  0.5). Needs TTFB per operation kind (or per price class) in loop 2.
- **F-a1a-6 (medium): a `readahead_max` range is bypassed by the readers.**
  `fsfast-py` publishes the default clamped into the user range as the
  instance value (`LiveKnobs::set_readahead_max`). The host tuner starts at
  that clamped value, which differs from its default, so its first request
  publishes it as a *tuned* value (`set_tuned_readahead_max`). From then on
  `FileReader::apply_live` (`reader/mod.rs`) uses
  `tuned.max(reader default)`. Measured: range [1 MiB, 2 MiB], request size
  8 MiB: before the first request the effective value is 2 MiB; after it
  `tuned_readahead_max()` is `Some(2 MiB)` and a reader with the 64 MiB
  default uses 64 MiB. At reader level: instance value 500,000, tuned value
  300,000, reader default 1 MiB gives a window maximum of 1,048,576. End to
  end (Python, `HTTPFileSystem(autotune=True,
  autotune_bounds={"readahead_max": [MiB, 2 * MiB]})`, a sequential read of
  40 MiB): `stats()["readahead"]["window_bytes_max"]` is 41,943,040 and the
  GETs are 5 MiB, exactly as without autotune, while
  `stats()["tuner"]["knobs"]["readahead_max"]["value"]` reports 2 MiB; with
  the pin `[2 MiB, 2 MiB]` the window maximum is 2,097,152. A pin
  (`lo == hi`) is not affected (a pinned knob publishes nothing). The
  `max(tuned, default)` rule should apply only to values the tuner chose by
  its formula, not to a user range, or the reader should clamp into the
  user range last.
- **F-a1a-7 (medium): sparse completions with a fast first byte.** Requests
  with a 5 to 100 ms TTFB and a body of 0.3 to 3 s, constant latency, limit
  cut from 64 to 1 or 2 at 60 s (what a burst of refusals does). The epoch is
  100 ms (2 x floor), the carry is 16 epochs, so at a limit L and a duration
  D an epoch closes with about 1.6 L / D samples. Cut to 1 with 300 ms
  bodies: the limit is back above 32 only 625 s later, through
  `RegretRevert` at 681 s (rounds at 74 s, 374 s, 681 s); 1 s bodies, cut
  to 1: 675 s, revert at 732 s; 50 ms / 1 s cut to 2, 100 ms / 3 s cut to 2
  and 20 ms / 2 s cut to 4 also end `reverted` (0.89 to 0.98 of the fixed-64
  rate over minutes 11 to 31). Cut to 2 or 8 with 300 to 640 ms bodies
  regrows by itself (state `steady`, 1.00). The engine tests of the review
  fix (`sparse_completions_accumulate_across_time_epochs`,
  `a_loss_cut_regrows_when_requests_are_longer_than_an_epoch`) cover a limit
  of 2 at 300 ms and endpoints whose floor equals the request time.
