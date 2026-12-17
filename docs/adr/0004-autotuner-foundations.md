# ADR-0004: Autotuner foundations: core hooks, endpoint registry, localio extension, explicit options

- Status: Accepted (DST owner review in section 15; every DST concern is
  resolved in this text). Signed off by the project owner on 2026-12-11. The autotuner owner decisions that are still open
  (PLAN §13, decisions 6-12) and DST decisions 3-11 (DST_PLAN §14) are not
  decided here; section 13 shows that the design works with either answer.
- Date: 2026-12-10
- Phase: A0a (design, PLAN §9.1). Implementation: A0b.
- Amends: ADR-0001 (`OptionReader`, `IoHints`, coalescing). Coordinates with
  the DST seams of `docs/dst/contract.md`.
- Behaviour change: **none**. Every step of section 9 keeps the effective knob
  values and the requests on the wire identical to today. Changing a value is
  a later, separately benchmarked phase (A0c, A1a and later).

## Context

PLAN §4.9 specifies an autotuner. Before any controller exists, A0b has to
add plumbing to several crates without changing behaviour. This ADR fixes
the shape of that plumbing, because it crosses `fsfast-core` (a cross-cutting
change under `CLAUDE.md`) and the DST seams. What the code does today
(read for this ADR on 2026-12-10):

- **Options.** `OptionReader` (`crates/fsfast-core/src/options.rs:19-24`)
  tracks the keys that were *consumed*, not which keys the caller supplied.
  A typed getter returns `None` for an absent key or a `None` value
  (`options.rs:36-40`). This is enough for Rust and CLI callers. It is not
  enough for Python: `S3FileSystem.__init__` forwards s3fs's class defaults
  as ordinary options, among them `max_concurrency=10`,
  `default_cache_type="readahead"` and `default_fill_cache=True`
  (`python/fsfast/_s3.py:157-180`). The Rust side cannot tell them apart from
  values the user typed (finding F-a0-001, docs/autotune/findings.md).
- **Per-open values.** `S3FileSystem._open` passes `block_size or
  self.default_block_size` and `cache_type or self.default_cache_type`
  (`_s3.py:620-622`), GCS does the same (`_gcs.py:568`), and `FsfastFile`
  forwards `block_size` as `explicit_block` together with the
  `cache_options` keys (`python/fsfast/_file.py:82, 104-112`).
  `ops::open_read` turns `request_size` into `ReadOptions::block_size`
  (`crates/fsfast-py/src/ops.rs:1266-1284`), and S3 turns that into the
  handle's `hints.request_size` (`crates/fsfast-s3/src/read.rs:304-307`).
- **Hints.** `IoHints` is a `Copy` struct (`crates/fsfast-core/src/fs.rs:57-77`).
  S3 builds it once in `with_options` (`crates/fsfast-s3/src/lib.rs:192-198`),
  and each handle keeps its own copy (`read.rs:219-221, 304-316`).
  `FileSystem::io_hints()` and `ReadHandle::io_hints()` are already methods
  (`fs.rs:161, 237`).
- **Coalescing.** There are five call sites with two different rules:
  core's `read_ranges_coalesced_within` (`fs.rs:471-519`), the GCS vectored
  read (`crates/fsfast-gcs/src/read.rs:507`) and local handles
  (`crates/fsfast-local/src/handles.rs:230`) call `coalesce_ranges`
  (`crates/fsfast-core/src/range.rs:132`). fsfast-py's `plan_ranges` adds an
  amplification guard (`crates/fsfast-py/src/ops.rs:751-796`), and
  `read_ranges_guarded` (`ops.rs:804-862`) picks between the two plans by
  comparing their group counts. The two rules also treat empty ranges
  differently: `coalesce_ranges` attaches them to the first group, while
  `plan_ranges` drops them.
- **Limiters.** Each `HttpClient` owns a
  `Mutex<HashMap<String, AimdLimiter>>` keyed by `scheme://host:port`
  (`crates/fsfast-http-transport/src/client.rs:42-51, 272-288`). Limiters are
  therefore per filesystem instance, not per process. When the map reaches
  `MAX_TRACKED_HOSTS` (1,024) entries, every limiter with no request in
  flight is dropped together with its learned limit. A limiter can be
  dropped between the moment a waiter is granted a permit and the moment
  the waiter counts itself in flight (F-a0-002, docs/autotune/findings.md).
- **Local I/O.** `fsfast_core::localio` (`crates/fsfast-core/src/localio.rs`)
  has `open`/`create`/`OpenOptions` (with `create_new`), `read`, `write`,
  `remove_file`, `rename`, `metadata`, `create_dir_all` and `sync`
  variants. It has no `read_dir`, no no-follow flag, no creation mode, and
  no owner or mode in `Metadata` (`localio.rs:46-51`). Its simulator trait
  `LocalIo` (`localio.rs:517-533`) is implemented by `MemLocalIo`, and by
  `SimSys` from DST Phase 4.
- **Seams.** The five DST hooks are thread-local slots
  (`crates/fsfast-core/src/sim.rs:60-89`) bundled in `sim::Hooks`.
  `MemoryBudget::global()` (`crates/fsfast-engine/src/budget.rs:109-125`) is
  the only process-wide engine state. It is a known DST violation that is
  planned to become per-instance in Phase 1
  (`docs/dst/shared-state-sites.txt`).
- **Stats.** `Stats::record_request(op, latency, ok)`
  (`crates/fsfast-engine/src/stats.rs:295`) records neither bytes, TTFB,
  in-flight count nor price class. `stats()` in Python
  (`crates/fsfast-py/src/filesystem.rs:1033-1105`) returns `requests`,
  `errors`, `bytes_read`, `bytes_written`, `retries`, `throttles`,
  `ops{kind}`, `source` and `calls`.

## Decision overview

| # | Piece | Crate (module) | Core change? | Lands in |
|---|---|---|---|---|
| 1 | Explicit key set in `OptionReader` (`OptionSource`) | `fsfast-core` (`options`) | additive | A0b step 1 |
| 2 | Live hints: `TunedHints` + `HintOverrides`, snapshot per operation | `fsfast-engine` (`tune::hints`) | none | A0b step 4 (wiring); values move from A1a |
| 3 | One range planner (`RangePolicy`, `plan_ranges`) | `fsfast-core` (`range`) | additive | A0b step 2 |
| 4 | `EndpointRegistry` + `TuneContext`, injected; ambient slot for DST | `fsfast-engine` (`tune::registry`) | additive (`sim::in_world`, public `HookGuard::new`) | A0b step 5 |
| 5 | `localio` extension (`read_dir`, `symlink_metadata`, no-follow, creation mode, owner and mode, `current_uid`) | `fsfast-core` (`localio`) | additive | A0b step 3 (A3 is its first user) |
| 6 | Explicit-option tracking (Rust and Python) and the pin table with both pin kinds behind one switch | `fsfast-engine` (`tune::pins`), backends (`PINS` tables), `fsfast-py` (`knobs`), `python/fsfast` | none beyond #1 | A0a (per-open sources in fsfast-py and Python), A0b step 6 |
| 7 | `stats()` signal names | `fsfast-engine` (`stats`, `tune::signals`), `fsfast-py` | none | A0b step 7 |
| 8 | Workload trace schema | `fsfast-engine` (`tune::trace`) | none | A0b step 8 |

`fsfast-engine::tune` is a new module that starts in A0b with `hints`,
`registry`, `pins`, `signals` and `trace`. The controllers of A1a are added
to it later. It is new code, so the DST lint is blocking for it from the
first commit (section 15, concern D10).

---

## 1. `OptionReader`: which keys the caller supplied

### API (additive, `crates/fsfast-core/src/options.rs`)

```rust
/// Where an option's value came from, as far as the caller told us.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OptionSource {
    /// Absent, or present with a `None` value: the backend default applies.
    Absent,
    /// Present, but the caller declared it a forwarded class default (a
    /// Python class that passes s3fs's `max_concurrency=10` on its own).
    Forwarded,
    /// Present and supplied by the user.
    Explicit,
}

/// Reserved option key: the list of keys the user actually supplied. Read
/// and removed by `OptionReader::new`; never reaches a backend's getters.
pub const EXPLICIT_KEYS_OPTION: &str = "_fsfast_explicit";

/// The sources of all present keys, kept by a backend after `finish`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OptionSources { /* BTreeMap<String, OptionSource>, dotted paths */ }

impl OptionSources {
    pub fn source(&self, key: &str) -> OptionSource;   // "config_kwargs.max_pool_connections"
    pub fn is_explicit(&self, key: &str) -> bool;
    pub fn iter(&self) -> impl Iterator<Item = (&str, OptionSource)>; // sorted by key
}

impl OptionReader {
    // existing: new, the typed getters, nested, accept_ignored, remaining, finish
    pub fn source(&self, key: &str) -> OptionSource;
    /// `finish()` that also returns the sources of every present key.
    pub fn finish_with_sources(self) -> Result<OptionSources>;
}
```

### Rules

- **No reserved key** (every Rust caller, the CLI, and Python before A0b):
  every present key with a non-`None` value is `Explicit`. This is what a
  Rust caller means today, so nothing changes for anyone who does not send
  the key.
- **Reserved key present.** It must be a list of strings, otherwise
  `InvalidInput` (the strict-options rule of ADR-0001). A present key named
  in the list is `Explicit`; a present key not named is `Forwarded`. A
  listed key that is absent is ignored (Python may have dropped a `None`).
  `OptionReader::new` removes the reserved key from the map. It is
  therefore never "unknown", and `finish()` behaves exactly as today.
- **Nested readers** (`nested("config_kwargs")`, `nested("client_kwargs")`)
  inherit the parent's sources under a dotted prefix. A nested key is
  `Explicit` if the parent key is `Explicit`, or if its dotted path is
  listed (`"config_kwargs.max_pool_connections"`). Python's
  `_botocore_to_options` only forwards what the user put in `config_kwargs`,
  so in practice the parent rule decides. Today `nested()` builds the
  child with `OptionReader::new(self.protocol, m)` (`options.rs:154-156`).
  That path must change: `new` treats a map without the reserved key as
  "everything Explicit", which would relabel a forwarded nested key.
  `nested()` therefore builds the child through a private constructor
  that takes the parent's sources under the dotted prefix, and it never
  reads a reserved key inside a nested map (a nested `_fsfast_explicit`
  key stays an ordinary unknown option, so `finish()` rejects it).
- **Aliases** (`string_any`): the strongest source among the aliases wins
  (`Explicit` > `Forwarded` > `Absent`; the derived `Ord` gives this
  order).
- **Pickling and tokens.** fsfast-py's `__reduce__` pickles
  `self.inner.options` (`filesystem.rs:1065-1077`), so the reserved key
  survives pickling and a worker sees the same sources. Python adds the key
  only to the dict passed to `make_filesystem`, never to `storage_options`,
  so fsspec's instance token does not change.

`OptionReader::new` keeps its signature. `finish()` stays and returns
`Result<()>`. No backend has to change until it wants the sources.

### Migration constraint

Python may send `_fsfast_explicit` only once the Rust `OptionReader` consumes
it. An older extension would reject the key as unknown. Python and the
extension ship as one wheel, so it is enough that Python starts sending the
key in the same commit as, or a later commit than, A0b step 1. In A0a,
Python may record the construction-time explicit set on its own instance
(`self._fsfast_explicit`), but does not send it yet.

---

## 2. Live hints: snapshot per operation

`IoHints` in core does not change: it stays `Copy`, has the same fields,
and `FileSystem::io_hints()` and `ReadHandle::io_hints()` keep their
signatures. What changes is where backends get the value from.

```rust
// crates/fsfast-engine/src/tune/hints.rs
/// The live hints of one filesystem instance (later: of one registry entry).
/// One writer (the tuner, from A1a); any number of readers. A0b never writes.
#[derive(Debug)]
pub struct TunedHints { cur: parking_lot::Mutex<IoHints>, generation: AtomicU64 }

impl TunedHints {
    pub fn new(initial: IoHints) -> Arc<Self>;
    /// A consistent copy. Called once per operation, never per byte.
    pub fn snapshot(&self) -> IoHints;
    /// Bumped on every change (stats, tests).
    pub fn generation(&self) -> u64;
    /// Tuner only (A1a). Values are clamped by the caller's bounds.
    pub(crate) fn set(&self, f: impl FnOnce(&mut IoHints));
}

/// Per-handle values fixed at open (a per-open `block_size` is an exact pin).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HintOverrides {
    pub request_size: Option<usize>,
    pub max_concurrency: Option<usize>,
    pub coalesce_gap: Option<u64>,
    pub max_coalesced: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct HintsView { base: Arc<TunedHints>, over: HintOverrides }
impl HintsView {
    pub fn new(base: Arc<TunedHints>, over: HintOverrides) -> Self;
    /// `base.snapshot()` with the overrides applied: what `io_hints()` returns.
    pub fn snapshot(&self) -> IoHints;
}
```

- **Why a mutex rather than one atomic per field (as PLAN §4.9 says).**
  Readers need a consistent tuple: a torn read could pair a new
  `coalesce_gap` with an old `max_coalesced`, which neither the old nor the
  new plan would produce. An uncontended `parking_lot::Mutex` costs about
  20 ns, taken once per `read_at` or `read_ranges` call, against at least
  tens of µs of I/O. A seqlock would also be consistent, but it is a
  classic source of lock-free bugs that would need its own shuttle model.
  It can replace the mutex later if the A0b benchmark shows a cost.
- **Backends (A0b, step 4).** S3, GCS, Azure, HTTP, SMB and SFTP replace
  `inner.hints: IoHints` with `inner.hints: Arc<TunedHints>` and each
  handle's copied `hints` with `HintsView`. S3's open-time override
  (`read.rs:304-307`) becomes `HintOverrides { request_size:
  opts.block_size.filter(|b| *b > 0), .. }`. Every former read of
  `self.inner.hints` becomes `self.hints.snapshot()` at the start of the
  operation. Because nothing writes `TunedHints` in A0b, every snapshot
  equals today's copy. That is the no-change argument, and the tests check
  it (section 9).
- **Local and memory** do not depend on fsfast-engine
  (`crates/fsfast-local/Cargo.toml`, `crates/fsfast-memory/Cargo.toml`).
  They keep their static hints. Tuning local coalescing is out of A0 scope.
  When it is wanted, adding an engine dependency to `fsfast-local` is that
  phase's decision.

---

## 3. One range planner

The planner goes into **core** as an additive pure function, not into the
engine (PLAN §4.9 left the choice to this ADR). The reason is structural:
core's default `ReadHandle::read_ranges` (`fs.rs:189-191`) must call it, and
core cannot depend on the engine. The cost-aware gap of loop 6 (A1b) is
computed by the engine from estimators and reaches the planner as a value
in `RangePolicy`. The planner itself stays arithmetic.

```rust
// crates/fsfast-core/src/range.rs (additive)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmplificationGuard {
    /// Bridge any gap <= `gap` (today's `coalesce_ranges`).
    Off,
    /// Bridge a gap only if it is <= the requested bytes it joins, or
    /// <= `min(min_bridged, gap)` (today's fsfast-py `plan_ranges`).
    BridgedBytes { min_bridged: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyRanges {
    /// Attach empty ranges to the first group (today's `coalesce_ranges`).
    AttachToFirst,
    /// Leave them out of every group (today's `plan_ranges`).
    Drop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RangePolicy {
    pub gap: u64,
    pub max_len: u64,               // used as given; `plain`/`guarded` clamp to >= 1
    pub guard: AmplificationGuard,
    pub empties: EmptyRanges,
}

impl RangePolicy {
    /// Exactly `coalesce_ranges(r, h.coalesce_gap, h.max_coalesced.max(1))`.
    pub fn plain(h: &IoHints) -> Self;
    /// Exactly fsfast-py's `plan_ranges(r, h.coalesce_gap, h.max_coalesced)`.
    pub fn guarded(h: &IoHints) -> Self;      // min_bridged = 64 KiB
}

/// Group `ranges` into fetches. Same output contract as `coalesce_ranges`.
pub fn plan_ranges(ranges: &[Range<u64>], policy: &RangePolicy) -> Vec<CoalescedRange>;
```

- `coalesce_ranges(r, gap, max)` stays as a public one-line wrapper:
  `plan_ranges(r, &RangePolicy { gap, max_len: max, guard: Off, empties:
  AttachToFirst })`. Nothing downstream breaks.
- **Exact equivalence** is the migration requirement. The merge test of
  `coalesce_ranges` (`r.start <= last.end + gap`, saturating) is the same
  as `plan_ranges`'s `hole <= gap` with `hole = start.saturating_sub(end)`.
  The length test is the same in both. `plan_ranges` counts `useful` by
  adding each member's length, so overlapping members are counted twice.
  The new planner reproduces that exactly, and a property test pins it
  (section 9).
- **The guard does not only split plain groups** (review correction).
  The doc comment of today's fsfast-py `plan_ranges` (`ops.rs:766-767`)
  claims that "every group stays within the plain rule's groups". That
  is false once `max_len` binds: after the guard splits a group early,
  the next group starts later, so a range that the plain rule had to
  start a new group for (length limit) can join it. Counterexample, gap
  1 MiB, `max_len` 150,000: ranges `[0,1)`, `[100000,100001)`,
  `[140000,160000)` give plain groups `{0,1} {2}` and guarded groups
  `{0} {1,2}` (F-a0-003). The output is still correct (every member is
  served), and `read_ranges_guarded` only compares group counts, so
  nothing breaks. The planner must therefore **not** assert this
  invariant, and no property test may claim it. The properties that do
  hold, and that step 2 tests, are: every bridged hole is `<= gap` in
  both rules; a guarded bridged hole is also `<= max(useful + want,
  min(min_bridged, gap))`; every group is within `max_len` unless it is a
  single range; when `gap <= min_bridged` the guarded plan equals the
  plain plan (except for empty ranges).
- **`max_len` clamping lives in the constructors, not in `plan_ranges`.**
  Every call site clamps today (`max_coalesced.max(1)`), but the public
  `coalesce_ranges` itself does not: `coalesce_ranges(r, gap, 0)` never
  merges, while a clamp to 1 would merge two identical 1-byte ranges. So
  `RangePolicy::plain` and `RangePolicy::guarded` clamp, and
  `plan_ranges` uses `policy.max_len` as given. The `coalesce_ranges`
  wrapper then stays exactly equal for every input, `max_len == 0`
  included (a proptest case).
- **Sites (A0b, step 2), all with identical output:** core
  `read_ranges_coalesced_within` → `RangePolicy::plain`; GCS `read.rs:507`
  → `plain`; local `handles.rs:230` → `plain`; fsfast-py `plan_ranges` →
  `guarded` with `EmptyRanges::Drop`, and the private function is deleted;
  the plain count in `read_ranges_guarded` → `plain`. In A1b, the policy
  values come from the live `io_hints()` and the objective (loop 6). The
  choice between the plain and the guarded plan
  (`read_ranges_guarded`) stays in fsfast-py until A1b moves it behind the
  objective's `"throughput"` exception. The planner already provides
  both rules.

---

## 4. `EndpointRegistry`: an injected value, with one owner per resource

### Types (`crates/fsfast-engine/src/tune/registry.rs`)

```rust
/// What owns the connection pool and the in-flight requests to one server.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HostKey { pub scheme: String, pub host: String, pub port: u16 }

/// What owns tuned hints, stats, the throttle governor (A2b), the decision
/// log and the profile (A3): one namespace on one host.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EndpointKey {
    pub protocol: &'static str,       // canonical fsspec protocol, e.g. "s3"
    pub host: HostKey,
    pub namespace: Option<String>,    // bucket / container / share
    pub prefix: Option<String>,       // depth 0 (None) by default
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HttpVersion { Http1, Http2, NotHttp }

#[derive(Debug, Clone)]
pub struct RegistryConfig {
    /// Hot entries before idle ones are evicted (today's MAX_TRACKED_HOSTS).
    pub max_hot_hosts: usize,              // 1024
    /// Cold (evicted) learned states kept; oldest-inserted dropped first.
    pub max_cold: usize,                   // 4096
    /// Whether a re-created limiter starts from the cold state (A2b) or
    /// from `AimdConfig::initial_limit` (A0b: false, today's behaviour).
    pub restore_cold: bool,
}

pub struct EndpointRegistry { /* see "State" */ }

impl EndpointRegistry {
    pub fn new(cfg: RegistryConfig) -> Arc<Self>;
    /// The configuration that reproduces today's per-client behaviour.
    pub fn legacy() -> Arc<Self>;          // new(RegistryConfig { 1024, 4096, false })
    /// The process-wide registry (lazily created; DST lint allow-listed).
    pub fn process_default() -> Arc<Self>;
    /// The registry a constructor uses when none is passed explicitly:
    /// the one installed on this thread by a simulator, else the process
    /// default. Called at construction only, never per request.
    pub fn ambient() -> Arc<Self>;
    /// The host's limiter, created with `cfg` on first use.
    pub fn limiter(&self, key: &HostKey, cfg: &AimdConfig) -> AimdLimiter;
    /// The endpoint's entry, created on first use (after host and region
    /// resolution, PLAN §4.9 "Structure").
    pub fn entry(&self, key: &EndpointKey, init: impl FnOnce() -> EntryInit) -> Arc<EndpointEntry>;
    /// Sorted by key; used by stats() and by DST end-of-world checks.
    pub fn snapshot(&self) -> RegistrySnapshot;
    /// Fork: replace live limiters (their in-flight counts belong to the
    /// parent's tasks) and keep the cold learned state. Called by
    /// fsfast-py's fork hook.
    pub fn after_fork(&self);
}

pub struct EndpointEntry {
    pub key: EndpointKey,
    pub hints: Arc<TunedHints>,
    pub stats: Arc<Stats>,
    pub http_version: AtomicU8,            // learned from the first response
    // A1a+: controller state, decision ring buffer; A3: profile state
}

/// Everything a backend constructor needs from the tuner side.
#[derive(Clone, Debug)]
pub struct TuneContext {
    pub registry: Arc<EndpointRegistry>,
    /// Phase 1 replaces `MemoryBudget::global()` with this; `None` keeps
    /// the global budget until then.
    pub budget: Option<MemoryBudget>,
}
impl TuneContext {
    /// A0b: `legacy()` per client (no sharing). A2b: `ambient()` when
    /// autotune is on. See "Sharing".
    pub fn for_new_client() -> Self;
}

#[cfg(feature = "sim")]
pub fn install(reg: Arc<EndpointRegistry>) -> fsfast_core::sim::HookGuard; // thread-local ambient slot
```

### State and locking

`EndpointRegistry` holds one `parking_lot::Mutex` around
`{ hosts: BTreeMap<HostKey, AimdLimiter>, entries: BTreeMap<EndpointKey,
Arc<EndpointEntry>>, cold: BTreeMap<HostKey, ColdState>, cold_order:
BTreeMap<u64, HostKey>, next_ordinal: u64 }`. No await happens under the
lock. `BTreeMap` is used, not `HashMap` (DST rule "Ordering"). Eviction
order and the cold queue are based on a logical insertion ordinal, never on
time.

### One owner per resource

- **The host limiter owns the in-flight requests to a host.** That is the
  resource the connection pool and the server share. Two buckets on one
  S3 host therefore share one limiter. PLAN §4.9 put the limiter inside
  each `(endpoint, namespace)` entry. That would give two buckets on one
  connection pool two independent owners of the same resource, which
  breaks PLAN's own rule. This is a deliberate refinement (see
  "Deviations").
- **The endpoint entry owns per-namespace state:** hints, stats, the
  throttle governor (S3 throttles per prefix), the decision log and the
  profile. The governor sets a rate ceiling, and the limiter stays the
  only owner of concurrency, as in PLAN's timescale table.
- **Per-instance pins** (PLAN, "Pins per instance") are a local semaphore
  that the instance holds in front of the shared limiter. They are never
  stored in the registry.
- **SMB and SFTP** keep owning their connections, credits and windows in
  their own pools. In A0b they register an entry only to publish signals
  (credits, window). From A2a their window controllers live in that entry.

### Eviction that keeps learned state

The rule is today's (`client.rs:283-285`), made safe and lossless. When
`hosts.len() >= max_hot_hosts` on insert, a limiter is evicted only if
`in_flight() == 0` **and** the registry holds the only reference to it
(`AimdLimiter` gains `fn is_unshared(&self) -> bool`, which checks
`Arc::strong_count == 1`). The second condition closes F-a0-002: a waiter
that already holds a clone keeps the limiter alive and in the map. The
evicted limiter's `{limit, epoch of last decrease, successes}` (later also
the estimators) go into `cold`, with an insertion ordinal. When `cold`
exceeds `max_cold`, the lowest ordinal is dropped. When a host comes back,
its limiter is re-created at `initial_limit` (A0b, `restore_cold:
false`, as today) or at the cold limit (A2b). A3 also hands cold states to
the profile store.

**Is the strong-count condition a behaviour change?** Only in the race
F-a0-002 describes, where today's code creates a second limiter for the
same host. Without that race, the evicted set is the same as today's
whenever no clone is outstanding. A clone is outstanding only during
`attempt()`, between `limiter()` and the end of `acquire()`. That is
exactly the window of the bug. So the effective limits are unchanged
except where today's behaviour is the bug. F-a0-002 is fixed test-first by
the later fix stage. If that stage has not run when A0b lands, A0b keeps
the bare `in_flight() == 0` rule and adds the strong-count check in the
F-a0-002 fix.

### Sharing (who gets which registry)

Sharing limiters across instances is a behaviour change (PLAN A2b: "Per-
endpoint limiter shared across instances"). A0b must not make it:

- **A0b:** `HttpClientBuilder` gains `.tune(TuneContext)`. When none is
  given, `build()` uses `TuneContext::for_new_client()`, which is a fresh
  `EndpointRegistry::legacy()` per client. This reproduces today's
  `Inner.limiters` exactly: the same keys, the same 1,024 threshold
  counted per client, no restoring. Each backend gets an additive
  constructor, `from_options_in(opts, &TuneContext)`. `from_options(opts)`
  calls it with `TuneContext::for_new_client()`. The fsfast-py and
  fsfast-cli registries keep calling `from_options` in A0b.
- **A2b:** when `autotune` is not `False`, `for_new_client()` returns
  `ambient()` with `restore_cold: true`. Instances then share host
  limiters, and learned state survives eviction. `autotune=False`
  (`FSFAST_AUTOTUNE=0`) keeps the A0b behaviour. This holds whatever the
  owner decides on the default (decision 6).

### How DST worlds inject a registry

1. **Explicitly (preferred).** A world builds `EndpointRegistry::new(cfg)`
   and passes it in `TuneContext` to `from_options_in` or
   `HttpClientBuilder::tune`. Two processes in one world are two
   registries passed to two sets of clients (PLAN §4.9 "Testing": the
   8-tuner and two-registry worlds). A thread-local slot can only express
   one registry, so explicit injection is required for these worlds.
2. **Ambient.** For code paths that build clients deep inside (the Python
   cheap tier, the CLI over `SimFs`), the world calls
   `fsfast_engine::tune::registry::install(reg)` on the world thread next
   to `sim::Hooks::install()`. `ambient()` returns the installed registry.
   The registry is resolved **once, in the constructor**. Requests never
   consult the thread-local, because in production they run on whichever
   worker thread polls them. The installed `Arc` is dropped with the
   world's guard, so no learned state leaks into the next world in the
   same process.
3. **Guard rail.** Under feature `sim`, `process_default()` called on a
   thread where `fsfast_core::sim::in_world()` is true panics with "world
   code reached the process-default registry". A canary world
   (`canary-ambient-registry`) builds a client through
   `EndpointRegistry::process_default()` and must fail this way.

Two core additions support this, both additive and both under feature
`sim`: `pub fn sim::in_world() -> bool` (true if any seam hook is installed
on this thread), and making `sim::HookGuard::new` public, so the engine's
slot returns the same guard type and `fsfast-sim` can keep every guard in
one list. `sim::Hooks` itself cannot carry the registry, because core
cannot name an engine type. `fsfast-sim` therefore gains a dependency on
`fsfast-engine`, which is fine for a test-only crate.

**Lint waivers (review addition).** The DST grep lint flags both new
statics: the `thread_local!` of the ambient slot (rule `thread-local`)
and the `OnceLock` behind `process_default()` (rule `global-state`).
Because `tune/` is lint-blocking from its first commit (D10), each gets
a line waiver: `// dst-allow(thread-local): sim-only ambient registry
slot, cleared by the world's guard` (the slot is compiled only under
`sim`) and `// dst-allow(global-state): the allow-listed registry
default (PLAN §4.9); panics inside a world under sim`. Nothing is added
to `scripts/dst/lint-allow.txt`, so the rest of `tune/` stays fully
checked.

### Fork

fsfast-py rebuilds network backends after `fork()`
(`crates/fsfast-py/src/registry.rs:64-69`, `rebuild_after_fork`). With
per-client registries (A0b), the rebuilt client has a fresh registry, so
nothing changes. With the shared process default (A2b), the child
inherits limiters whose in-flight counts belong to parent tasks that do
not exist in the child. fsfast-py's existing fork hook therefore calls
`EndpointRegistry::process_default().after_fork()`. This replaces the hot
maps and keeps `cold`, so learned limits survive. A3 also gives the child
a fresh writer id.

**Lock safety across fork (review addition).** `after_fork()` takes the
registry mutex in the child. If another parent thread held it at the
moment of `fork()`, the child would deadlock (contract rule "Fork
safety"; `crates/fsfast-py/src/gate.rs` explains the mechanism). The fork
gate only drains polls that fsfast-py drives itself. Its own doc comment
says tasks the engine spawns (read-ahead prefetches) are not covered,
and those tasks issue HTTP requests that call `limiter()`. Therefore:
(a) the registry lock is held only for map operations, never across an
await or a callback, so it is free whenever no poll is in progress; and
(b) `after_fork()` does not lock. It replaces the whole state through a
child-only path: under `register_at_fork(after_in_child)`, only the
forking thread exists, so it rebuilds the inner `Mutex` (the registry
keeps its state in an `ArcSwap`/`Mutex<Arc<State>>` pair, or uses
`parking_lot::Mutex::force_unlock` behind a `// SAFETY:` comment in the
child only). The A2b test forks while a prefetch task holds the lock
(a test hook parks inside the critical section) and checks that the
child's first request does not hang. With A0b's per-client registries
none of this runs.

---

## 5. `localio` extension (additive, coordinated with the DST seam)

The profile store (A3) needs directory listing, symlink-safe opens,
exclusive creation with a mode, and owner and mode checks
(PLAN §4.9 level 3, "Trust"). Everything goes through `localio`, so
simulated worlds can test the store. The additions follow the existing
pattern: each function mirrors a std/tokio call, and a simulator overrides
it per thread.

```rust
// crates/fsfast-core/src/localio.rs (additive)
pub struct DirEntry { name: std::ffi::OsString, kind: FileKind }
impl DirEntry {
    pub fn new(name: OsString, kind: FileKind) -> Self;
    pub fn file_name(&self) -> &OsStr;
    /// Kind without following symlinks (a symlink reports `Symlink`).
    pub fn kind(&self) -> FileKind;
}

/// Entries of a directory, without "." and "..", **sorted by name bytes**.
pub async fn read_dir(path: impl AsRef<Path>) -> io::Result<Vec<DirEntry>>;
/// Metadata without following a final symlink (`tokio::fs::symlink_metadata`).
pub async fn symlink_metadata(path: impl AsRef<Path>) -> io::Result<Metadata>;
/// `create_dir_all` with a mode for directories it creates (Unix
/// `DirBuilder::mode`; ignored elsewhere).
pub async fn create_dir_all_mode(path: impl AsRef<Path>, mode: u32) -> io::Result<()>;
/// The uid files must be owned by (Unix `getuid`; `None` elsewhere).
/// Behind the seam so worlds can model foreign-owned files.
pub fn current_uid() -> Option<u32>;

impl OpenOptions {
    /// Fail instead of following a final symlink (Unix `O_NOFOLLOW`;
    /// Windows `FILE_FLAG_OPEN_REPARSE_POINT` plus a reparse-point check
    /// on the opened handle).
    pub fn no_follow(&mut self, v: bool) -> &mut Self;
    /// Permission bits for a file this open creates (Unix
    /// `OpenOptionsExt::mode`; ignored elsewhere).
    pub fn mode(&mut self, mode: u32) -> &mut Self;
    pub fn is_no_follow(&self) -> bool;
    pub fn creation_mode(&self) -> Option<u32>;
}

impl Metadata {
    /// Attach Unix owner and permission bits (for `LocalIo` implementations).
    pub fn with_unix(self, uid: u32, mode: u32) -> Self;
    pub fn unix_uid(&self) -> Option<u32>;
    pub fn unix_mode(&self) -> Option<u32>;   // st_mode & 0o7777
}
```

- **Exclusive open** already exists (`OpenOptions::create_new`,
  `localio.rs:155-158`). Temp and heartbeat files use
  `create_new(true).no_follow(true).mode(0o600)`.
- **TOCTOU-safe trust check:** open with `no_follow(true)`, then
  `File::metadata()` (fstat of the opened file) for owner, mode and size.
  This never checks a path's metadata first and opens it afterwards.
- **`read_dir` returns a sorted `Vec`.** `std::fs::read_dir` order is
  unspecified, so any decision taken while iterating it (garbage
  collection of fragments, merge order) would be nondeterministic. Sorting
  in the seam fixes the order for production and simulation alike. The
  directory is bounded (PLAN: at most 1,000 keys), so collecting it is
  cheap. In production the call is `tokio::fs::read_dir`, collected, with
  each entry's `file_type()` (which does not follow links), then a sort.
- **`Metadata::new` keeps its signature** and leaves the Unix fields
  `None`. `from_std` fills them on Unix. `Metadata` stays `Copy`, and its
  fields stay private, so adding them is additive.
- **The simulator trait gains defaulted methods**, so existing
  implementers keep compiling:

  ```rust
  // inside `trait LocalIo` (feature `sim`)
  async fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> { Err(unsupported("read_dir")) }
  async fn symlink_metadata(&self, path: &Path) -> io::Result<Metadata> { self.metadata(path).await }
  async fn create_dir_all_mode(&self, path: &Path, _mode: u32) -> io::Result<()> { self.create_dir_all(path).await }
  fn current_uid(&self) -> Option<u32> { None }
  ```

  `open(path, &OpenOptions)` already receives the options, so `no_follow`
  and `mode` reach implementers without a signature change. A disk
  without symlinks may ignore `no_follow`.
- **`MemLocalIo` implements all of them in the same A0b change.** This
  covers sorted `read_dir`, per-file uid and mode,
  `insert_symlink(path, target)`, `set_owner(path, uid)`,
  `set_mode(path, mode)` and `set_current_uid(Option<u32>)`, plus new
  `LocalOpKind`s (`ReadDir`, `SymlinkMetadata`, `CreateDirMode`) so the
  fault hook and the yield points cover the new operations. A3's trust
  tests (planted symlink, foreign owner, group-writable, oversized) can
  then run on `MemLocalIo` before Phase 4.
- **Phase 4 coordination.** `SimSys` must implement the four methods and
  honour `no_follow` and `mode`. This is added to `SimSys`'s acceptance
  list for "`SimSys` as the backing of `fsfast_core::localio`" (DST_PLAN
  §12, Phase 4).
- **Deferred:** filesystem-type detection for the NFS rule (PLAN level 3,
  "Location") needs `statfs`. It is added the same way in A3, as
  `localio::fs_kind(path) -> io::Result<FsKind { Local, Network,
  Unknown }>`, because it has no user before A3.
- **Lint.** These functions are the seam, so the `std::fs` and `tokio::fs`
  calls inside them carry the same `#[allow(clippy::disallowed_methods)]
  // this is the seam` marker as the existing ones. The uid lookup uses
  `libc::getuid` on Unix behind `// dst-allow(process-identity): this is
  the seam`. `scripts/dst/lint-allow.txt` already lists `localio.rs`.

---

## 6. Explicit-option tracking and the pin table

### Python (A0a: per-open sources; A0b: construction-time sources)

- **Construction.** Each fsfast class (S3, GCS, Azure, HTTP, SMB, SFTP,
  local, memory) computes `explicit = {k for k in the user's kwargs and
  storage_options}` before it merges in class defaults. In A0a it is kept
  as `self._fsfast_explicit: frozenset[str]` and nothing is sent. In A0b,
  `_rust_options` adds `"_fsfast_explicit": sorted(explicit)` to the dict
  for `make_filesystem`. The effective option values sent to Rust stay
  exactly as today (S3 keeps sending `max_concurrency=10`). Only the
  source label changes, from `Explicit` to `Forwarded`.
- **Per open.** The Python→Rust `open_read` contract is the one the A0a
  Python track is implementing in the working tree as this ADR is
  written (`crates/fsfast-py/src/knobs.rs`, uncommitted; `open_read`
  in `filesystem.rs`). This ADR adopts it unchanged:

  ```python
  rfs.open_read(path,
      cache_type=None | str,       # None unless the caller of open() gave it
      block_size=None | int,
      max_blocks=None | int, request_size=None | int, concurrency=None | int,
      version=..., extra=...,
      *, defaults={"cache_type": ..., "block_size": ..., "max_blocks": ...,
                   "request_size": ..., "concurrency": ...})   # class/fs defaults
  ```

  fsfast-py resolves each value as `Knob::resolve(explicit, default)`,
  with source `explicit` or `default`, and keeps the result on the reader
  (`RustReader.knobs`, and `RustWriter.knobs` for `open_write`). The
  effective value is `explicit.or(default)`, which is exactly the value
  Python sent before. The wire is therefore unchanged, and A0c later only
  changes the Python class default (decision 12). A caller that uses the
  old call shape (no `defaults`) has every given value reported as
  explicit. This is the documented behaviour of `knobs.rs`, and it is
  backwards compatible. A0b maps those per-open sources through the pin
  table: `explicit` becomes `UserPinned` or `UserCeiling`, and `default`
  becomes `Default`. A0b also aggregates them into
  `stats()["tuner"]["opens"]` (§7). The per-open part therefore needs no
  further Python→Rust change. Only the construction-time reserved key
  waits for A0b step 6.

### The pin table (`crates/fsfast-tune/src/pins.rs`, re-exported as `fsfast_engine::tune::pins`)

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Knob {
    RequestSize, StreamsPerRead, EndpointConcurrency, PartSize, UploadConcurrency,
    UploadChunkSize, CopyPartSize, CoalesceGap, MaxCoalesced, ReadaheadMax,
    BlockCacheBlocks, CacheStrategy, Connections, SftpMaxInflight, SftpChunk,
    SmbMaxInflight, SmbMaxCredits, SmbReadChunk, SmbWriteChunk, BatchFanOut,
}
impl Knob { pub fn name(self) -> &'static str; } // snake_case, the stats() key

/// What a user value means for the tuner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinClass {
    /// Changes what goes on the wire (part, request, chunk sizes, a per-open
    /// block_size): always an exact pin (PLAN safety rule 1).
    WireShaping,
    /// A concurrency limit: exact pin or ceiling, per `ConcurrencyPins`.
    Concurrency,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinKind { Exact, Ceiling }

/// The one switch for PLAN decision 8.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConcurrencyPins { Exact, Ceiling }
/// Until the owner decides: `Exact` (the conservative reading of fsspec
/// users' intent). Changing the answer is this one line plus its tests.
pub const DEFAULT_CONCURRENCY_PINS: ConcurrencyPins = ConcurrencyPins::Exact;

pub struct PinRule { pub option: &'static str, pub knob: Knob, pub class: PinClass }

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum KnobSource { Default, Profile, Online, UserPinned, UserCeiling }
impl KnobSource { pub fn as_str(self) -> &'static str; } // "default", "profile", "online", "user-pinned", "user-ceiling"

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KnobState { pub value: u64, pub default: u64, pub source: KnobSource, pub lo: u64, pub hi: u64 }

/// Resolve every rule of `table` against the parsed sources.
pub fn resolve(table: &[PinRule], sources: &OptionSources, policy: ConcurrencyPins)
    -> BTreeMap<Knob, (KnobSource, Option<PinKind>)>;
```

- `Absent` and `Forwarded` map to `Default`. `Explicit` maps to
  `UserPinned` for `WireShaping` rules, and for `Concurrency` rules to
  `UserPinned` or `UserCeiling` according to the switch.
  `autotune_bounds` (A1a) overrides both with an explicit range, and
  `autotune=False` makes every knob exact.
- **The pin kind changes no value in A0b**, because no controller exists.
  The effective value is the user's value in both cases. Only
  `stats()["tuner"]["knobs"][k]["source"]` differs. Tests run with both
  switch values.
- **Where the switch lives.** `TuneConfig.concurrency_pins` in each
  instance, defaulting to `DEFAULT_CONCURRENCY_PINS`. A per-instance
  option to override it would be a new fsfast-only option name, which is
  decision 9. It is added only if the owner approves; until then the
  switch is a constant plus a constructor parameter for tests and DST.
- **Tables live with the backends:** `pub const PINS: &[PinRule]` in each
  backend crate, next to the option parser. The A0b content is:

| Backend | Option (dotted path) | Knob | Class |
|---|---|---|---|
| S3 | `request_size` | RequestSize | WireShaping |
| S3 | `part_size`, `default_block_size` (write parts) | PartSize | WireShaping |
| S3 | `copy_part_size` | CopyPartSize | WireShaping |
| S3 | `max_concurrency` | StreamsPerRead, UploadConcurrency | Concurrency |
| S3 | `config_kwargs.max_pool_connections` | EndpointConcurrency | Concurrency |
| HTTP transport (all HTTP backends) | `limit_per_host` | EndpointConcurrency | Concurrency |
| HTTP | `block_size` | RequestSize | WireShaping |
| GCS | `request_size` / `max_concurrency` / `upload_chunk_size` | RequestSize / StreamsPerRead / UploadChunkSize | W / C / W |
| Azure | `request_size` / `max_concurrency` / `upload_concurrency` | RequestSize / StreamsPerRead / UploadConcurrency | W / C / C |
| SMB | `max_inflight` / `max_credits` / `connections` | SmbMaxInflight / SmbMaxCredits / Connections | C / C / C |
| SMB | `read_chunk_size` / `write_chunk_size` | SmbReadChunk / SmbWriteChunk | W / W |
| SFTP | `max_inflight` / `connections` | SftpMaxInflight / Connections | C / C |
| SFTP | `read_chunk_size` / `write_chunk_size` | SftpChunk | W |
| Python, per open | `block_size`, `cache_options.request_size` | RequestSize | WireShaping |
| Python, per open | `cache_options.concurrency` | StreamsPerRead | Concurrency |
| Python, per open | `cache_type`, `cache_options.maxblocks` | CacheStrategy, BlockCacheBlocks | WireShaping (exact; the classifier never overrides them) |
| Python, per open (write) | `block_size`; class/filesystem `default_block_size` (S3) | OpenPartSize (note 22) | WireShaping |

Semantic options (`fixed_upload_size`, `verify_crc32c`, `copy_threshold`,
SSE, ...) are not knobs and are not in any table. The tuner can never
reach them (PLAN non-goals). The fsfast-only knob options of PLAN §4.9
(`coalesce_gap`, `max_coalesced`, `readahead_max`, `http2_connections`,
`hedge_after`) are added to the tables in the same change that adds the
option names, which depends on decision 9.

---

## 7. `stats()` signal names

The names are defined once, as `&'static str` constants in
`fsfast_engine::tune::signals`, and used by fsfast-py and the CLI. Existing
keys keep their names and meaning. New keys are added beside them:

| Key | Type | Meaning | Source in code |
|---|---|---|---|
| `ops[kind].bytes` | int | payload bytes of that op kind (in for reads/lists, out for writes) | `RequestRecord.bytes_in/out` |
| `ops[kind].ttfb_p50_us`, `ttfb_p99_us` | float | time to response head | `RequestRecord.ttfb` |
| `requests_by_class` | `{"get","put","free"}` | price classes: GET/HEAD; PUT/POST/LIST/COPY; DELETE and unpriced | `Request::price_class` |
| `app_limited` | int | requests issued app-limited (in flight < limit, or no waiter) | `RequestRecord` |
| `size_buckets[op][b]` | `{"count","ttfb_p50_us","rate_p50_bps"}` | for `read`/`write`, b in `lt64k`, `64k_1m`, `1m_8m`, `8m_64m`, `ge64m` | `Stats` size histograms |
| `endpoints` | list of `{"key","http_version","limit","in_flight","available","owner"}` | per host limiter (AIMD limit and in-flight, `aimd.rs:183-194`); `owner` is `"client"` (A0b) or `"shared"` | `RegistrySnapshot` |
| `budget` | `{"capacity","in_use","available","overcommitted","peak_in_use"}` | `budget.rs:128-145` plus a new peak gauge | `MemoryBudget` |
| `readahead` | `{"files","hits","misses","resets","window_bytes_max","bytes_prefetched","bytes_wasted"}` | aggregated over this instance's readers | `FileReader` counters |
| `coalescing` | `{"calls","ranges","groups","bytes_requested","bytes_fetched"}` | amplification = fetched ÷ requested | planner call sites |
| `sftp` | `{"window_max","window_last","inflight_max"}` | SFTP read window (`crates/fsfast-sftp/src/handle.rs`) | per connection |
| `smb` | `{"credits_available","credits_outstanding","credit_waits"}` | `crates/fsfast-smb/src/credits.rs:56-61` | per connection |
| `tuner` | see below | | |

`stats()["tuner"]` in A0b:
`{"mode": "off", "objective": None, "concurrency_pins": "exact"|"ceiling",
"knobs": {name: {"value", "default", "source", "lo", "hi", "last_change":
None, "reason": None}}, "opens": {knob_name: {source: count}}, "decisions":
0, "probe_requests": 0}`. `opens` counts per-open sources. After a default
`fs.open(path)`, `opens["request_size"] == {"default": 1}` and
`opens["cache_strategy"] == {"default": 1}`. This is the A0b exit test of
PLAN §9.1. Keys of A1a and later (estimators, `requests_saved`,
`bytes_wasted` against R_max, ...) are added as they get values. An absent
key means "not measured", never zero.

The Rust side keeps `Stats::record_request(op, latency, ok)` and adds:

```rust
pub enum PriceClass { Get, Put, Free }
pub struct RequestRecord {
    pub op: OpKind, pub class: PriceClass, pub ok: bool,
    pub latency: Duration, pub ttfb: Option<Duration>,
    pub bytes_in: u64, pub bytes_out: u64,
    pub in_flight_at_issue: u32, pub limit_at_issue: u32,
    pub waiter: bool,                       // a caller awaited this request
    pub http_version: HttpVersion,
}
impl Stats { pub fn record(&self, r: &RequestRecord); }
```

- `in_flight_at_issue` and `limit_at_issue` come from `AimdPermit`, which
  already computes both (`aimd.rs:209-219`) and gains accessors.
- `waiter` comes from a `tokio::task_local!` `Demand` scope. `FileReader`
  sets it around demand reads, and prefetch and readahead tasks run
  without it. A task-local is per task, so it is deterministic under
  simulation. It is not a `thread_local!`, which the lint flags.
- `Request::price_class(PriceClass)` is set explicitly by builders whose
  method does not give the price (S3, GCS and Azure listings are `GET`
  but priced as `Put`). The default follows the method: GET and HEAD are
  `Get`, DELETE is `Free`, everything else is `Put`.
- All timing uses `tokio::time::Instant`, which is virtual under the
  paused clock.

`StatsSnapshot` is only constructed in `stats.rs:348`, so adding fields is
source compatible.

---

## 8. Workload trace schema (`fsfast-engine::tune::trace`)

The module holds the schema types and an encoder that writes JSON lines to
any `std::io::Write`. It sits behind engine feature `trace` (optional
`serde` and `serde_json` dependencies; both are already in `Cargo.lock`).
zstd compression belongs to the writer that owns the file (fsfast-py's
`fsfast.tuning.record`, fsfast-cli's `--record`), so the engine gains no
compression dependency.

```rust
pub const TRACE_SCHEMA: u32 = 1;

#[derive(Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum TraceLine {
    Header { schema: u32, fsfast: String, protocol: String,
             endpoint: Option<EndpointKeyRepr>, started_unix_us: i64, keep_paths: bool },
    Ev { ts_us: u64, task: u32, call: u64, op: TraceOp, path: u32,
         off: Option<u64>, len: Option<u64>, ret: Option<u64>,
         err: Option<String> /* ErrorKind name */, dur_us: u64 },
    Size { path: u32, size: u64 },
    Path { path: u32, name: String },        // only with keep_paths
    End { events: u64 },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum TraceOp { Info, Ls, Find, CatFile, CatRanges, PipeFile, PutFile, GetFile,
    CpFile, MvFile, RmFile, RmFiles, Mkdir, Rmdir, Touch, OpenRead, ReadAt,
    ReadRanges, CloseRead, OpenWrite, Write, Flush, CloseWrite, Abort }

/// A transparent `FileSystem` decorator that records every call and every
/// handle operation of `inner`.
pub struct RecordingFileSystem<F> { /* inner, Arc<Recorder> */ }
pub struct Recorder { /* sink, start: tokio::time::Instant, path ids, task ids */ }
```

- **Time.** `ts_us` and `dur_us` are measured from the recording's start
  with `tokio::time::Instant`. `started_unix_us` comes from
  `fsfast_core::clock::wall_now()`.
- **Path ids are ordinals by first appearance** (a `BTreeMap<String, u32>`
  in the recorder), not salted hashes. They are deterministic, reveal
  nothing about the path, and need no salt from the entropy seam. Replay
  against synthetic objects only needs identity and sizes. With
  `--keep-paths`, a `Path` line maps the id to the real name.
- **Task ids are ordinals.** A `BTreeMap<tokio::task::Id, u32>` is filled
  by first appearance. tokio's ids come from a process-global counter, so
  they never appear in the file. `call` is a per-recorder counter that
  groups the ranges of one `cat_ranges` call and the operations of one
  handle.
- **No payloads, ever.** `cat_ranges` records one event per range with a
  shared `call`.
- **Compatibility.** Readers ignore unknown `TraceOp` values and unknown
  fields, so additions are backwards compatible. A changed meaning bumps
  `TRACE_SCHEMA`.
- **Users.** The fsfast-sim workload driver (A4) replays traces into a
  world and folds each replayed event into the trace hash
  (`crates/fsfast-sim/src/trace.rs` keeps digests, not structured events).
  The W1-W8 workloads of `fsf bench` become built-in traces in A4.

---

## 9. Migration (A0b), in order, each step behaviour-preserving

| Step | Change | Proof of "no behaviour change" |
|---|---|---|
| 1 | `OptionSource`, `OptionSources`, `finish_with_sources`, reserved-key handling in `OptionReader` | Unit and property tests: without the reserved key every present non-null key is `Explicit`, and `finish()` errors are byte-identical (existing `options.rs` and `tests/contracts.rs` stay green unchanged) |
| 2 | `RangePolicy` + `plan_ranges` in core; the five sites switch; fsfast-py's private `plan_ranges` is deleted | proptest: `plan_ranges(plain) == coalesce_ranges` and `plan_ranges(guarded) == the old fsfast-py plan_ranges` (copied into the test as the oracle) on random overlapping, unsorted, empty and `u64::MAX`-ended inputs; plus the properties of §3 (not the false "guard only splits" invariant) and a `max_len == 0` case; Kani harness: every index in exactly one group (or dropped iff empty under `Drop`), no overflow, groups sorted by start (not disjoint: today both rules emit overlapping groups when the length limit splits overlapping ranges, e.g. `[0,10)`,`[5,15)` with `max_len` 10 gives `[0,10)` and `[5,15)`), each within `max_len` unless a single range |
| 3 | `localio` additions + `MemLocalIo` implementations + new `LocalOpKind`s | No production caller yet; unit tests on real temp directories (Unix: `O_NOFOLLOW` gives `ELOOP` on a symlink, mode 0600 on create, sorted `read_dir`) and on `MemLocalIo` |
| 4 | `TunedHints`/`HintsView` in S3, GCS, Azure, HTTP, SMB, SFTP | Each backend's existing unit and mock tests; a new test per backend asserts `handle.io_hints()` equals the old copied value for default options and for an open-time `block_size`; request transcripts of the in-crate mocks (S3 `tests/requests.rs`, GCS and Azure mock servers) are compared before and after |
| 5 | `EndpointRegistry` (`legacy()` per client), `HttpClientBuilder::tune`, `from_options_in`; `client.rs` limiter map removed | Unit test: 1,025 hosts on one client evict exactly the idle limiters as the old code did; `host_limit()` unchanged; the shared-state site file gains the registry with status `planned: shuttle model (lookup/evict/restore)` |
| 6 | Pin tables, `resolve`, mapping of the A0a per-open `knobs` sources; Python sends `_fsfast_explicit` (one commit with the `OptionReader` change of step 1, or after it) | tests/python: a default `fs.open()` reports `default` for `request_size` and `cache_strategy` in `stats()["tuner"]["opens"]` for every class; explicit `block_size=...` reports `user-pinned`; S3 `max_concurrency` forwarded by the class reports `default` with value 10; request counts and sizes against moto and the services identical to before |
| 7 | `RequestRecord`, size buckets, the hidden signals in `stats()` | Counters only; `bench/` runs within noise of before (PLAN A0b exit) |
| 8 | `tune::trace` + `RecordingFileSystem`, `--record` and `fsfast.tuning.record` | The recorder is a transparent decorator: the testkit conformance suite passes over `RecordingFileSystem<MemoryFileSystem>` |

Every step runs `cargo fmt`, clippy with `-D warnings` and the tests of
each touched crate, with and without `--features sim` where the crate has
it, plus the Python suite for steps 6-8.

## 10. Backwards compatibility

- **Core API:** additions only (`OptionSource`, `OptionSources`,
  `EXPLICIT_KEYS_OPTION`, `finish_with_sources`, `source`; `RangePolicy`,
  `AmplificationGuard`, `EmptyRanges`, `plan_ranges`; the localio
  functions, `DirEntry`, `OpenOptions::{no_follow, mode}`, `Metadata` Unix
  accessors; under `sim`: `in_world`, public `HookGuard::new`, defaulted
  `LocalIo` methods). No signature changes, no removed items, no changed
  defaults. `coalesce_ranges` and `IoHints` are unchanged.
- **Backend API:** `from_options` is unchanged; `from_options_in` is new.
  `HttpClientBuilder::tune` is new, and its default reproduces today.
- **Python API:** `stats()` keys are added, none renamed. The A0a
  `open_read(..., *, defaults=None)` keyword (§6) is optional. A caller
  that passes the effective value in `block_size` without `defaults`, as
  before, gets the same request size; that value is reported as
  `user-pinned`. This is exactly the "default looks explicit" bug, and it
  remains only for callers that bypass the Python classes.
- **Pickles** of an A0b instance carry `_fsfast_explicit`. Unpickling one in
  an older extension fails with "unknown option" and a clear message. This
  is accepted: fsfast pickles are not promised to work across versions.

## 11. How DST exercises each piece

| Piece | Simulator / worlds | `SimFs` | `ModelFs` and other oracles | Concurrency checkers |
|---|---|---|---|---|
| Explicit key set | Phase 1 configuration fuzz (family 9): a malformed reserved key is an error, never ignored | — | — | — |
| Live hints | memory world: `SimFs::io_hints` forwards the inner value (`crates/fsfast-sim/src/simfs.rs:145`); from A1a, end-of-world `TunedHints` snapshots fold into the trace hash | Phase 1 capacity model drives the values from A1a | cost oracle (family 8) reads the live hints of each operation | none needed (mutex); listed in the site file with a waiver once that is checked |
| Range planner | memory world `cat_file` with ranges and `read_ranges` (through core's default) | — | cost oracle with an **independent** bound (fetched ≤ requested + gap × (groups − 1) + alignment), not the planner itself; Kani and proptest as in step 2 | — |
| `EndpointRegistry` | every HTTP-family world injects its own registry explicitly; position independence (DST_PLAN §4.7) catches leaks; `canary-ambient-registry`; the two-registry and 8-tuner worlds of PLAN §4.9 | `SimFs` capacity model throttles against the registry's limiter (DST_PLAN §8.1) | leak oracle (family 4): every `endpoints[*].in_flight == 0` and `budget.in_use == 0` at quiescence, read from the same snapshot `stats()` uses | shuttle model of lookup / evict / restore, invariant: at most one live limiter per `HostKey` (F-a0-002 as its mutant) |
| `localio` extension | memory world put/get over `MemLocalIo`; A3 two-registry fragment merge world; fault hook on the new op kinds; Phase 4 `SimSys` | — | trust oracle (A3): planted symlink, foreign uid, group-writable and oversized files change nothing | — |
| Explicit tracking and pins | Phase 1 Python cheap tier on `SimFileSystem` asserts the source labels | — | property: a pinned knob never moves (A1a) | — |
| `stats()` signals | worlds fold the `tuner` section into the trace hash at world end (double run catches nondeterministic decisions) | — | leak and cost oracles use the same accessors | `Stats` atomics: existing site entry |
| Trace | memory world under `RecordingFileSystem`: same seed gives identical trace bytes; with and without the recorder the `ModelFs` history is identical (transparency); A4 replays a recorded trace into a world | the recorder wraps `SimFs` | `ModelFs` check unchanged | — |

## 12. What this unblocks in A0b (and later)

| A0b deliverable (PLAN §9.1) | Unblocked by |
|---|---|
| Per-request bytes, TTFB, price class, in-flight and app-limited flag; size-bucketed histograms | §7 (`RequestRecord`, `Request::price_class`, `AimdPermit` accessors, `Demand` task-local) |
| Hidden signals in `stats()` (AIMD limit and in-flight, budget, readahead, coalescing amplification, SFTP window, SMB credits) | §7 names; §4 `RegistrySnapshot`; §3 planner call sites count `coalescing` |
| `EndpointRegistry` as an injected value with HTTP limiters looked up there and eviction that keeps learned state | §4 |
| Rust side of explicit-option tracking and the pin table (both pin kinds) | §1, §6 |
| Workload trace schema and `--record` | §8 |
| "A default `fs.open()` reports source `default`" | §6 Python contract plus `tuner.opens` (§7) |

Later phases: A1a uses `TunedHints::set`, entry controller state and the
`tune` module; A1b uses `RangePolicy` with loop 6 values; A2b turns on
sharing with `restore_cold`; A3 uses the `localio` extension, cold states
and writer ids; A4 uses the trace schema; the simulation performance model
plugs into `SimFs` beside the registry.

## 13. Open owner decisions: the design works with either answer

| Decision | How the design stays neutral |
|---|---|
| PLAN 6: autotune default | Sharing and `restore_cold` hang on the autotune mode, not on its default; `autotune=False` keeps A0b behaviour exactly **Decided 2026-12-15: opt-in first, on by default after one opt-in release.** |
| PLAN 7: profile persistence default | The profile store is an optional part of `TuneContext` (A3); `None` means memory-only. The `localio` extension is needed either way, because DST tests the store |
| PLAN 8: concurrency pin kind | `ConcurrencyPins` switch with `DEFAULT_CONCURRENCY_PINS`; both kinds implemented and tested from A0b; no value differs until a controller exists. **Decided 2026-12-11: `Ceiling`** (explicit concurrency options report `user-ceiling`) |
| PLAN 9: fsfast-only option names | No new option names in A0. The reserved key `_fsfast_explicit` is internal (Python adds it; users never type it). Knob names exist only as `stats()` keys |
| PLAN 10: objective presets | Nothing in A0 depends on them; `requests_by_class` records what any preset needs **Decided 2026-12-15: presets as proposed in PLAN §13.** |
| PLAN 11: real-endpoint budget | Not needed for A0 |
| PLAN 12: Python S3 read size | The class default travels separately (`defaults["block_size"]`, §6), so A0c changes one Python constant with no plumbing. **Decided 2026-12-11: yes, gated** on the baseline sweep and its netem run, with a release note |
| DST 3 (retry ambiguity), 4 (contracts) | No retry, write or drop semantics change |
| DST 5 (local durability) | The profile store fsyncs its own fragments before the rename whatever the local backend does; its crash checker (A3) is strict for the store only |
| DST 6 (parity vs correctness) | Python keeps forwarding s3fs's class defaults (parity); only their source label changes |
| DST 7-8 (toolchain, platform jobs) | Windows `no_follow` and `mode` semantics are specified (§5); their tests run where Windows jobs run |
| DST 9-11 | Not affected; the `tune` module's lint is blocking from A0b regardless of decision 11 |

## 14. Alternatives considered

- **Pass explicit keys as a constructor parameter** (`from_options(opts,
  explicit)`) instead of a reserved key: every backend signature and the
  fsfast-py registry would change. The reserved key reaches every backend
  through `OptionReader::new` with no signature change. Rejected.
- **Planner in fsfast-engine:** core's default `read_ranges` cannot call
  it. Rejected.
- **Registry only as a thread-local:** cannot express two processes in one
  world, and it is wrong in production, where requests run on any worker.
  Rejected in favour of explicit injection with an ambient fallback
  resolved at construction.
- **Process-wide registry from A0b:** shares limiters across instances,
  which is a behaviour change. Deferred to A2b behind the autotune mode.
- **Atomics per hint field:** torn tuples (§2). Rejected for a mutex.
- **Salted path hashes in traces:** need entropy and a salt, and reveal
  nothing more useful than ordinals. Rejected.
- **A background task for eviction, heartbeats or saves:** a periodic task
  keeps a world from quiescing (`docs/dst/simulator.md`, "What a world
  gets"). Everything is done inline on the request path, at `close()`, or
  at interpreter exit (section 15, D8).

## 15. DST owner review

Reviewed against DST_PLAN §4.1-4.8 and §8.1, `docs/dst/contract.md`,
`docs/dst/simulator.md` and `docs/dst/shared-state-sites.txt`. Each concern
and where the text resolves it:

| # | Concern (rule) | Resolution in this ADR |
|---|---|---|
| D1 | **Global state:** `process_default()` is a process static | It is the one allow-listed static (PLAN §4.9, DST lint allow-list). It is never reached inside a world: injection is explicit or through the ambient slot resolved at construction (§4); under `sim` it panics when called on a world thread, and `canary-ambient-registry` proves the guard. Position independence covers the rest |
| D2 | **Thread-local injection:** one slot cannot model two processes; production polls tasks on any thread | Explicit `TuneContext` is the primary path; the slot is a fallback read only in constructors (§4, "How DST worlds inject a registry") |
| D3 | **Ordering:** today's limiter map is a `HashMap` (`client.rs:47`) | `BTreeMap` for hosts, entries and the cold map; eviction by logical ordinal; `snapshot()` sorted (§4) |
| D4 | **Time:** eviction or expiry by wall clock or `std::time::Instant` | No time-based eviction (ordinal). Stats and trace timing use `tokio::time::Instant`; the trace header uses `clock::wall_now()` (§7, §8) |
| D5 | **Randomness** | A0b draws no randomness. A3's writer id comes from `fsfast_core::entropy` (§4 Fork, §5). Path ids are ordinals, not salted hashes (§8) |
| D6 | **Process identity:** PLAN level 3 names fragments `<hash>.<pid>.<rand>` and checks the owner uid with `getuid` | Fragment names use the writer id, not the pid (amends PLAN level 3 "Files"); the uid comes from `localio::current_uid()`, behind the seam, so worlds model foreign owners (§5) |
| D7 | **Local files:** profile I/O and directory listing outside the seam; `read_dir` order is unspecified | Everything goes through `localio`; `read_dir` returns a sorted `Vec` (§5) |
| D8 | **Spawn and quiescence:** heartbeat refresh (every 10 s) and periodic saves (every 60 s) as background tasks would keep a world from quiescing | No background tasks: eviction is inline on insert; heartbeats and saves piggyback on requests ("at most every N s of `tokio::time` since the last") and run at `close()` / interpreter exit (§14) |
| D9 | **Shared-state sites:** registry mutex, `TunedHints`, cold map | Added to `docs/dst/shared-state-sites.txt` in A0b step 5 with status `planned: shuttle model (lookup/evict/restore)`; F-a0-002 is that model's first mutant (§4, §11) |
| D10 | **Lint coverage of new code** | `crates/fsfast-engine/src/tune/` runs `scripts/dst/lint.py` as a blocking step from its first commit (contract "Promotion", option 3), before the engine crate as a whole is deny-level |
| D11 | **Feature hygiene:** hooks inert unless installed; no logic duplicated under `cfg` | The registry slot and `in_world` exist only under `sim` and are inert when empty; the defaulted `LocalIo` methods add no production code path; `release-features.sh` keeps checking that `sim` does not reach the wheel or `fsf` |
| D12 | **Oracle independence:** using the planner under test as the cost oracle's reference would hide planner bugs | The cost oracle uses an independent arithmetic bound (§11) |
| D13 | **Determinism of new signals:** nondeterministic decisions would go unnoticed | The `tuner` stats section is folded into the trace hash at world end (§11); the decision log joins it in A1a |
| D14 | **Fork** cannot be simulated | `after_fork()` is specified (§4 Fork) and covered by the Python fork, spawn and forkserver tests, not by DST; listed as not covered by simulation |
| D15 | **Entropy stream shift:** new draws shift the world's draw sequence | Accepted. Hashes are per commit, and A0b adds no draws |
| D16 | **"No behaviour change" must be checked, not asserted** | Equivalence property tests, mock transcripts and the Python request-count comparison, per step (§9) |
| D17 | **Lint coverage of the new statics** (independent review): the ambient `thread_local!` slot and the `process_default()` `OnceLock` would fail the blocking `tune/` lint | Line waivers with reasons, no file-level allowance (§4, "Lint waivers") |
| D18 | **Fork safety** (independent review): `after_fork()` locking a mutex that a spawned prefetch task held at `fork()` deadlocks the child; the fork gate does not cover engine-spawned tasks | `after_fork()` does not lock; it rebuilds the state on the child-only path; A2b fork test with a parked critical section (§4, "Lock safety across fork") |
| D19 | **Oracle soundness of the planner properties** (independent review): the "guard only splits plain groups" invariant is false (F-a0-003), so a property test of it would fail or, if weakened ad hoc, hide bugs | Removed; replaced by properties that hold, listed in §3; `max_len` clamp moved to the constructors so the wrapper stays exact for `max_len == 0` |

**Verdict:** every concern, including D17-D19 raised by the independent
adversarial review of this ADR, is resolved in the text above. The ADR is
accepted for A0b implementation.

## Consequences

- A0b can land in eight independent, behaviour-preserving steps. Each step
  touches a known set of crates, so concurrent tracks can work on them.
- From A1a, the tuner writes values through one object per instance
  (`TunedHints`) and one per host (the limiter). Every reader sees changes
  at the next operation, never in the middle of one.
- Python's "default looks explicit" problem is fixed at the source (the
  class tells Rust what the user typed). This also covers concurrency
  options that Python forwards (F-a0-001), which PLAN §4.9 did not list.
- One more core module change. All of it is additive and reviewed here;
  `CLAUDE.md`'s cross-cutting rule is satisfied by this ADR.

## Deviations from the PLAN text

1. **Limiter ownership is per host (`HostKey`), not per `(endpoint,
   namespace)` entry.** Entries keep the per-namespace state. This applies
   PLAN's own "one owner per resource" rule to the shared connection pool
   (§4).
2. **The negotiated HTTP version is an attribute of the entry, not part of
   the lookup key.** It is unknown before the first response. The profile
   key (A3) may still include it once it is known.
3. **`TunedHints` uses a mutex, not atomics,** for consistent multi-field
   snapshots (§2).
4. **Trace path ids are first-appearance ordinals,** not salted hashes
   (§8).
5. **Profile fragment names use a writer id from the entropy seam
   instead of the pid** (DST rule "Process identity"; amends PLAN level 3
   "Files").
6. **Sharing limiters across instances and restoring cold state are
   deferred from A0b to A2b**, because both change behaviour. A0b builds
   the registry and its eviction with `legacy()` semantics (§4).
7. **PLAN calls A0a "no crate changes", but its per-open contract
   ("passing `None` plus the class default as a separate effective
   value") needs one.** The `open_read`/`open_write` signatures in
   fsfast-py must change. The A0a Python track makes that change inside
   `fsfast-py` (`knobs.rs`, the `defaults=` keyword), and this ADR adopts
   it (§6). Only the construction-time reserved key `_fsfast_explicit`
   waits for the core `OptionReader` change (A0b steps 1 and 6).
8. **The range planner lives in core,** a choice PLAN §4.9 delegated to
   this ADR (§3).

## A0b implementation notes (deviations from this ADR, with reasons)

A0b (track `a0b-signals`) implemented steps 1, 5, 6, 7 and 8 of §9. Track
`a0b-adr-steps` then implemented steps 2 (one range planner), 3 (`localio`
extension) and 4 (`TunedHints`); notes 14-21 cover those. Where the
implementation differs from the text above:

1. **Waiter flag: a `speculative` scope instead of a `Demand` scope.**
   §7 has demand reads set a scope. The implementation inverts it: a
   task-local `SPECULATIVE` scope (`tune::signals::speculative`) wraps the
   readahead's speculative fetches (`Fetch::spawn_speculative`), and any
   request outside it counts as having a waiter. Reason: every entry point
   that is not a prefetch (`cat_file`, `cat_ranges`, `info`, uploads, ...)
   is a demand, and marking the one speculative site is smaller and cannot
   miss a demand path. The block cache's background prefetch
   (`reader/blocks.rs`, `maybe_prefetch`) uses the same
   `Fetch::spawn_speculative`, and `parallel::run_parts` re-enters the
   scope for each part it spawns when its caller is speculative (task-locals
   are not inherited by spawned tasks), so a large prefetched block's
   parallel parts count as app-limited too. App-limited counts are exact
   for every engine prefetch (tests `tune::signals::tests::
   block_cache_prefetch_is_speculative`,
   `large_block_prefetch_parts_are_speculative`).
2. **`EndpointEntry` has no `hints` field** (that is `TunedHints`, step 4).
3. **`EndpointRegistry::after_fork` is an `unsafe fn` and is not called
   from fsfast-py.** A0b gives every client its own `legacy()` registry, so
   no registry is shared across a fork yet; fsfast-py rebuilds backends
   after a fork as before. It is wired in A2b together with sharing.
4. **`RegistryConfig::evict_only_unshared` defaulted to `false` in A0b**:
   the bare `in_flight() == 0` rule (F-a0-002 included) was kept so A0b
   changed no behaviour. The fix stage flipped the default to `true`
   test-first (`f_a0_002_waiter_granted_permit_keeps_its_limiter`).
5. **Trace ops beyond §8's list:** `exists`, `makedirs`, `sign` are recorded
   as their own ops (the `FileSystem` trait has them). `cat_ranges` and
   `rm_files` write one event per item with a shared call id. The enum is
   `#[non_exhaustive]` and readers skip unknown ops.
6. **Price class of listings:** a request whose op is `List` counts as
   `put` (S3/GCS/Azure bill LIST in the PUT class); otherwise GET/HEAD are
   `get`, DELETE is `free`, everything else `put`; a request may override
   it (`Request::price_class`).
7. **Budget peak** (`stats()["budget"]["peak_in_use"]`) is sampled when a
   guard is acquired (`fetch_max` of `in_use`), so a peak reached only
   through `split` is not seen; the budget is process-wide in A0b
   (`"scope": "process"`).
8. **Backends without HTTP clients (`smb`, `sftp`, `local`, `memory`) have
   no `from_options_in`:** the registry holds only HTTP host limiters.
   `s3`, `gcs`, `azure` and `http` have `from_options_in(opts,
   &TuneContext)`; `from_options` passes `TuneContext::for_new_client()`,
   which is exactly the old per-client behaviour.
9. **Nested sources:** `OptionSources` records dotted keys for the nested
   readers a backend merges (`client_kwargs.*`, `config_kwargs.*` for S3;
   `session_kwargs.*` for GCS). HTTP's `client_kwargs` are parsed inside
   `HttpConfig`, so only the top-level key is recorded there; nested keys
   inherit the parent's source either way. S3's `client_kwargs['config']`
   map is not recorded (no pin rule reads it).
10. **SFTP chunk knob:** `read_chunk_size` defaults to "negotiated with the
    server"; `knobs()` reports it as `0` then.
11. **Per-open sources in `stats()["tuner"]["opens"]`** count
    `request_size`, `cache_strategy`, `block_cache_blocks` and
    `streams_per_read` per `open_read`; an explicit `open()` argument is
    `user-pinned`.
12. **Coalescing amplification for `cat_ranges` that the backend coalesces
    itself** is computed from the plain `coalesce_ranges` plan with the
    backend's hints (what the backend does today); planned splits record
    the page-aligned spans actually requested.
13. **`fsf --record PATH`** writes one trace per filesystem built by the
    command (`PATH`, then `PATH.2`, ...), with paths as ordinals. Python
    has the same hook: `fsfast.tuning.record(PATH, keep_paths=False)` (a
    context manager; also `start_recording`/`stop_recording`, and
    `FSFAST_RECORD=PATH` at import for unmodified programs) wraps every
    filesystem *built* while it is active, with the same file naming.
    Writer-side compression is gzip for a `.gz` path (`flate2`, pure-Rust
    backend, already in the dependency tree), not zstd: zstd would add a
    C library to every wheel. Stopping writes each `End` line; events of
    handles still open after that are dropped (`Recorder` writes nothing
    after `End`). A forked child neither writes to the parent's traces nor
    records new filesystems.
14. **SMB and SFTP handles keep negotiated hints (step 4).** Both
    filesystems hold their fs-level `io_hints()` in a `TunedHints`, but
    their handles still report the hints derived from the negotiated
    shape (SMB `IoShape::hints()` from the negotiated read/write sizes and
    credits; SFTP from the lease's chunk size). Those values come from the
    server per connection, not from the client's knobs, so a live
    `TunedHints` value would be wrong for them. They join the live path
    when A1 tunes them, through a `HintOverrides` built from the
    negotiated shape.
15. **Range planner additions (step 2).** `RangePolicy::coalesce(gap,
    max_len)` is a `const fn` with exactly `coalesce_ranges`'s semantics
    (`max_len` not clamped), so the `coalesce_ranges` wrapper is
    byte-identical even for `max_len == 0`. `RangePolicy::plain(&hints)`
    clamps `max_coalesced` to at least 1, as every old call site did. The
    guard's floor is the public constant `range::GUARD_MIN_BRIDGED` (64
    KiB, the old fsfast-py `MIN_BRIDGED_GAP`).
16. **The guard's byte budget saturates (F-a0-015).** The old fsfast-py
    planner added `useful + want` unchecked and panicked in debug builds
    (wrapped in release) for open-ended ranges such as `cat_ranges([p,
    p], [0, 0], [None, None])` (two `0..u64::MAX` reads). `plan_ranges`
    uses `saturating_add`. That is the only output difference from the
    old function, and it applies only to inputs on which the old function
    overflowed. The proptest oracle reproduces the old function with
    `checked_add` and skips (`prop_assume`) exactly those inputs.
17. **Kani (step 2): harnesses written, not tractable, not in CI.**
    `range::kani_proofs` holds `plan_ranges_two` and `plan_ranges_three`,
    which assert the §9 properties for fully symbolic ranges and policy.
    With Kani 0.68 / CBMC 6.11 on a 4-core machine, neither finished:
    `plan_ranges_three` ran more than 50 min, and `plan_ranges_two` more
    than 24 CPU-min even with kissat. A variant that limited every value
    to `0..=6` or the last three values below `u64::MAX` (two ranges) also
    ran more than 28 min. Because bounding the values did not help, the
    cost is symbolic execution and not the solver: most likely
    `sort_by_key` over a `Vec` whose length is symbolic after the
    empty-range filter. The same properties are covered by the
    `range_planner.rs` proptests, which were checked by planting bugs.
    Making Kani tractable (stub the sort with a verified small-N model
    under `-Z stubbing`, as the SMB2 harnesses do for other std code) is
    left open. `fsfast-core` is not in the Kani CI matrix.
18. **`MemLocalIo` model choices (step 3).** The umask is a fixed 0o022.
    New files are 0o666 and directories 0o777 before the umask, or the
    `OpenOptions::mode` / `create_dir_all_mode` mode when one is given.
    Only a symlink as the *final* path component is followed or refused
    (`no_follow` gives `ELOOP`). A symlink anywhere in a parent component
    gives `Unsupported`, so a world cannot silently depend on unmodelled
    behaviour. Symlink chains stop after 40 hops with `ELOOP`. A
    symlink's own mode is 0o777 with no umask, as Linux reports it
    (`extension_on_the_real_disk` checks the real disk; the model first
    gave 0o755, fixed in review). The root
    reports owner 0 and mode 0o755. `MemLocalIo::set_current_uid`,
    `set_owner` and `set_mode` let worlds model a foreign owner and
    group-writable files.
19. **The `localio::read_dir` seam sorts in both paths.** The real-disk
    path and the sim path both sort by the name's encoded bytes, so
    callers never depend on a `LocalIo` implementation's order. New
    `LocalIo` methods have defaults: `read_dir` returns `Unsupported`,
    `symlink_metadata` delegates to `metadata`, `create_dir_all_mode`
    ignores the mode and `current_uid` returns `None`. Existing
    implementers keep compiling. `fsfast-sim`'s `ProbedLocalIo` uses
    these defaults for now (DST track follow-up: forward the four
    methods).
20. **Azure `cat_file` reads its part size from the hints snapshot.** The
    old code read `cfg.request_size`, and the snapshot holds that same
    value until A1 changes it, so the change has no effect in A0b.
21. **Handles take one `HintsView::snapshot()` per operation.** Inside
    `fetch_window`/`get_file`/`cat_file`, the part size and concurrency
    passed to `read_parallel`/`read_parallel_into` come from that one
    snapshot, so a whole operation sees one set of values. The internal
    `RangeReader`s get a `HintsView::new(base, HintOverrides::default())`
    over the same live base (not a frozen copy); they read no hints while
    serving `read_at`, so only their informational `io_hints()` could
    differ if A1a changes the base mid-operation. (Review correction: an
    earlier wording said the readers were built from the snapshot.) `TunedHints::set` is
    `pub(crate)` with no caller until A1a.
22. **`open_part_size`: the `open('wb')` part size is its own knob**
    (A0c follow-up, 2026-12-12). Since A0c, a default Python
    `S3FileSystem` uploads `open('wb')` in 32 MiB parts (the class
    `default_block_size`, forwarded per open as a default), while the
    backend's `part_size` (16 MiB) sizes only `put`/`put_file`/`pipe_file`.
    `knobs["part_size"]` therefore described the wrong size for
    `open('wb')`. The fix is report-only and additive:
    `Knob::OpenPartSize` (`"open_part_size"`) in `tune::pins`; the Python
    class registers the value it forwards with
    `RustFileSystem.set_open_part_size(value, default, user_pinned)` at
    construction, on every write `open()` and in `fs.stats()` (so a later
    `fs.default_block_size = ...` is reported too), and `stats()` lists it
    under `tuner.knobs` with `value`, `default` (the class default the
    instance started from) and source `user-pinned` when the user gave the
    filesystem the size (constructor option or a later assignment; the
    per-open label for that case is `instance`, which the Rust side counts
    as `default`, as for reads) or `default`. `open_write` also counts its
    per-open source in `tuner.opens["open_part_size"]` (`user-pinned` for
    `open(..., block_size=...)`). `part_size` keeps its meaning. GCS and
    Azure were checked and have no such mismatch, so they register
    nothing: GCS forwards its class default (16 MiB), equal to the
    backend's `upload_chunk_size`, and the constructor `block_size` sets
    both; Azure forwards a size only when `blocksize` was given, which the
    backend's `upload_chunk_size` reports as `user-pinned`. (Only a
    post-construction attribute assignment or a subclass attribute can make
    them diverge; they can opt in through the same `_open_part_size` hook.)
    No effective value or request changes
    (`tests/python/test_a0c_s3_block_size.py`).

## A1a implementation notes (deviations from this ADR, with reasons)

A1a (packages 1 to 6, `docs/autotune/a1a-status.md`) built the tuner
framework and the first three loops. Where it differs from the text above:

1. **Controller state is per host, not per endpoint entry.** The transport
   only knows the URL host, and limiter sharing is A2b, so the `HostTuner`
   lives next to the host limiter (`EndpointRegistry::host_with`) instead of
   on the `EndpointEntry` (§4 puts the governor there).
2. **`LiveKnobs`** carries the readahead maximum from the tuners to the
   readers: one value per host tuner plus the instance's own, the effective
   value is the largest tuner value, else the instance's. A tuner publishes
   nothing while its value equals the default and withdraws it on drop.
3. **Loop 7 is formula-driven** (2 x r1 x min TTFB), bounded below by the
   readahead default and above by 128 MiB. It is not probed: readahead
   fetches are speculative, so the paired test cannot judge them.
4. **`Knob::RequestRate`** is the throttle governor's knob (a request rate
   in requests per second, `Reason::Throttle`); the bounds oracle of the DST
   world checks the limit and readahead knobs against their bounds and the
   rate only for being logged.
5. **Option semantics:** `autotune=True` and `"online"` both run the online
   loops; `"profile"` is accepted and moves nothing; `autotune_profile` and
   `autotune_equal_parts` return `Unsupported`. `FSFAST_AUTOTUNE=0`
   overrides an explicit option. Unset keeps today's behaviour; an explicit
   `False` sets the slow start threshold to 0 (the kill switch).
6. **With a tuner attached the limiter's own growth and slow start are off**
   (`set_external_growth`); its multiplicative decrease on throttle or
   timeout stays.
7. **DST:** the `tune` world (`crates/fsfast-sim/src/worlds/tune.rs`,
   `PerfModel` in `src/perf.rs`) exercises all of the above end to end under
   virtual time; its oracles and the open findings (F-a1a-1, -2, -3)
   are in the status doc and `docs/autotune/findings.md`.
8. **An epoch with too few TTFB samples is carried, not dropped**
   (bounded at 16 epochs): on slow requests at a low limit no single epoch
   held enough samples, so the tuner (which owns growth) held on
   `NoSamples` for ever and the limiter's cuts ratcheted the limit down.
9. **A freeze hands growth back to the limiter** until it releases (and
   lifts a loss cut that took the limit below an `autotune_bounds` range);
   an `autotune_bounds` range clamps the limiter's starting limit and a
   range below the limiter's maximum keeps growth with the tuner.
10. **Timeouts are quieter than throttles:** a timeout reaches the governor
    only as the third of the last 50 requests (an explicit 429/503 always
    does) and an epoch counts as throttled only above 1 failure in 50, so
    the noise of a 1% timeout endpoint neither cuts the rate nor stops
    growth.
11. **Planted-controller seam:** `HostTuner::plant_limit_ctl` (feature
    `sim`) lets the `tune` world reach the regret guard's revert, which the
    real controller never needs (F-a1a-3).

## Appendix A: findings raised while writing this ADR

Moved to [`docs/autotune/findings.md`](../autotune/findings.md) (F-a0-001,
F-a0-002, F-a0-003) when that file was created in A0b.
