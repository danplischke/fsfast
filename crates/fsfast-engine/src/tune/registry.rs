//! The endpoint registry: learned per-host and per-endpoint state as an
//! injected value (ADR-0004 §4, PLAN §4.9 "Structure").
//!
//! * A [`HostKey`] (`scheme://host:port`) owns the resource the connection
//!   pool and the server share, so the host's [`AimdLimiter`] lives here:
//!   one owner per resource. Two buckets on one S3 host share it.
//! * An [`EndpointKey`] (protocol, host, namespace, prefix) owns
//!   per-namespace state ([`EndpointEntry`]): today its statistics and the
//!   negotiated HTTP version; from A1a the controllers.
//!
//! **No behaviour change in A0b.** Every HTTP client gets its own
//! [`EndpointRegistry::legacy`] registry through
//! [`TuneContext::for_new_client`], which reproduces the per-client limiter
//! map that `HttpClient` had before: the same keys, the same 1,024-host
//! threshold, idle limiters dropped together when it is reached, a returning
//! host restarting at the configured initial limit. What is new is that the
//! learned state of an evicted limiter goes to a bounded cold store instead
//! of being lost ([`RegistryConfig::restore_cold`] decides, from A2b,
//! whether a returning host starts from it), and that a simulator can inject
//! a registry.
//!
//! Determinism: `BTreeMap`s only, eviction order by a logical insertion
//! ordinal (never by time), one mutex held for map operations only (never
//! across an await or a callback).

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use parking_lot::Mutex;

use crate::aimd::{AimdConfig, AimdLearned, AimdLimiter};
use crate::budget::MemoryBudget;
use crate::stats::{HttpVersion, Stats};
use crate::tune::pins::{ConcurrencyPins, DEFAULT_CONCURRENCY_PINS};

/// What owns the connection pool and the in-flight requests to one server.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HostKey {
    /// URL scheme (`https`).
    pub scheme: String,
    /// Host name or address as it appears in the URL.
    pub host: String,
    /// Port (the scheme's default when the URL has none; 0 if unknown).
    pub port: u16,
}

impl HostKey {
    /// A key from its parts.
    pub fn new(scheme: impl Into<String>, host: impl Into<String>, port: u16) -> Self {
        HostKey {
            scheme: scheme.into(),
            host: host.into(),
            port,
        }
    }
}

impl fmt::Display for HostKey {
    /// `scheme://host:port`, the key format of the limiter map before A0b.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}://{}:{}", self.scheme, self.host, self.port)
    }
}

/// What owns tuned hints, stats, the throttle governor (A2b), the decision
/// log and the profile (A3): one namespace on one host.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EndpointKey {
    /// Canonical fsspec protocol (`"s3"`).
    pub protocol: &'static str,
    /// The host.
    pub host: HostKey,
    /// Bucket, container or share.
    pub namespace: Option<String>,
    /// Key prefix (depth 0, `None`, by default).
    pub prefix: Option<String>,
}

/// Configuration of an [`EndpointRegistry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryConfig {
    /// Hot hosts before idle ones are evicted (the former
    /// `MAX_TRACKED_HOSTS`).
    pub max_hot_hosts: usize,
    /// Cold (evicted) learned states kept; the oldest-inserted is dropped
    /// first.
    pub max_cold: usize,
    /// Whether a re-created limiter starts from its cold state (A2b) or
    /// from `AimdConfig::initial_limit` (A0b: false, the behaviour before).
    pub restore_cold: bool,
    /// Evict an idle limiter only when the registry holds the only
    /// reference to it (default `true`). `false` is the rule from before
    /// A0b (idle = nothing in flight), which can drop a limiter a waiter
    /// still holds or has just been granted a permit on, so the next lookup
    /// creates a second limiter for the same host and the per-host limit is
    /// exceeded (F-a0-002, docs/autotune/findings.md).
    pub evict_only_unshared: bool,
}

impl Default for RegistryConfig {
    /// The legacy configuration (see [`EndpointRegistry::legacy`]).
    fn default() -> Self {
        RegistryConfig {
            max_hot_hosts: 1024,
            max_cold: 4096,
            restore_cold: false,
            evict_only_unshared: true,
        }
    }
}

/// Values an [`EndpointEntry`] is created with.
#[derive(Debug, Clone, Default)]
pub struct EntryInit {
    /// The statistics the entry publishes (the instance's wire stats).
    pub stats: Arc<Stats>,
}

/// Per-namespace state of one endpoint.
#[derive(Debug)]
pub struct EndpointEntry {
    /// The endpoint.
    pub key: EndpointKey,
    /// Its request statistics.
    pub stats: Arc<Stats>,
    http_version: AtomicU8,
}

impl EndpointEntry {
    /// The HTTP version learned from the endpoint's responses.
    pub fn http_version(&self) -> HttpVersion {
        version_from_u8(self.http_version.load(Ordering::Relaxed))
    }

    /// Record the HTTP version of a response.
    pub fn set_http_version(&self, v: HttpVersion) {
        self.http_version.store(version_to_u8(v), Ordering::Relaxed);
    }
}

fn version_to_u8(v: HttpVersion) -> u8 {
    match v {
        HttpVersion::NotHttp => 0,
        HttpVersion::Http1 => 1,
        HttpVersion::Http2 => 2,
    }
}

fn version_from_u8(v: u8) -> HttpVersion {
    match v {
        1 => HttpVersion::Http1,
        2 => HttpVersion::Http2,
        _ => HttpVersion::NotHttp,
    }
}

/// A host's limiter and what the registry learned about the host, as
/// handed to a client for one request.
#[derive(Debug, Clone)]
pub struct HostHandle {
    /// The host's concurrency limiter.
    pub limiter: AimdLimiter,
    version: Arc<AtomicU8>,
}

impl HostHandle {
    /// Record the HTTP version of a response from the host (cheap: one
    /// relaxed store, only when it changes).
    pub fn note_http_version(&self, v: HttpVersion) {
        let b = version_to_u8(v);
        if self.version.load(Ordering::Relaxed) != b {
            self.version.store(b, Ordering::Relaxed);
        }
    }

    /// The host's HTTP version as last seen.
    pub fn http_version(&self) -> HttpVersion {
        version_from_u8(self.version.load(Ordering::Relaxed))
    }
}

struct Hot {
    limiter: AimdLimiter,
    version: Arc<AtomicU8>,
}

#[derive(Default)]
struct State {
    hosts: BTreeMap<HostKey, Hot>,
    entries: BTreeMap<EndpointKey, Arc<EndpointEntry>>,
    /// Learned state of evicted limiters, with its insertion ordinal.
    cold: BTreeMap<HostKey, (u64, AimdLearned)>,
    /// Ordinal -> host, for dropping the oldest cold state first.
    cold_order: BTreeMap<u64, HostKey>,
    next_ordinal: u64,
    /// Limiters evicted so far.
    evictions: u64,
}

impl State {
    fn put_cold(&mut self, key: HostKey, learned: AimdLearned, max_cold: usize) {
        let ord = self.next_ordinal;
        self.next_ordinal += 1;
        if let Some((old, _)) = self.cold.insert(key.clone(), (ord, learned)) {
            self.cold_order.remove(&old);
        }
        self.cold_order.insert(ord, key);
        while self.cold.len() > max_cold {
            let Some((_, k)) = self.cold_order.pop_first() else {
                break;
            };
            self.cold.remove(&k);
        }
    }
}

/// One host limiter as reported by [`EndpointRegistry::snapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSnapshot {
    /// `scheme://host:port`.
    pub key: String,
    /// The HTTP version last seen.
    pub http_version: HttpVersion,
    /// Current AIMD limit.
    pub limit: usize,
    /// Requests in flight.
    pub in_flight: usize,
    /// Permits available right now.
    pub available: usize,
}

/// A consistent copy of the registry's state, sorted by key.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegistrySnapshot {
    /// Hot host limiters.
    pub hosts: Vec<HostSnapshot>,
    /// Endpoint entries.
    pub entries: usize,
    /// Cold learned states kept.
    pub cold: usize,
    /// Limiters evicted so far.
    pub evictions: u64,
    /// Whether this registry is private to one client (`"client"`) or
    /// shared (`"shared"`), see [`EndpointRegistry::owner`].
    pub owner: &'static str,
}

/// The registry. See the module docs.
pub struct EndpointRegistry {
    cfg: RegistryConfig,
    state: Mutex<State>,
    owner: &'static str,
}

impl fmt::Debug for EndpointRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let st = self.state.lock();
        f.debug_struct("EndpointRegistry")
            .field("cfg", &self.cfg)
            .field("hosts", &st.hosts.len())
            .field("entries", &st.entries.len())
            .field("cold", &st.cold.len())
            .finish()
    }
}

impl EndpointRegistry {
    /// A registry shared by whoever is handed it.
    pub fn new(cfg: RegistryConfig) -> Arc<Self> {
        Arc::new(EndpointRegistry {
            cfg,
            state: Mutex::new(State::default()),
            owner: "shared",
        })
    }

    /// The configuration that reproduces the per-client limiter map from
    /// before A0b: 1,024 hot hosts, idle unreferenced ones dropped when the
    /// threshold is reached, no restoring. Reported with owner `"client"`.
    /// (Unlike before A0b, a limiter that a task still references is kept:
    /// the F-a0-002 fix.)
    pub fn legacy() -> Arc<Self> {
        Arc::new(EndpointRegistry {
            cfg: RegistryConfig::default(),
            state: Mutex::new(State::default()),
            owner: "client",
        })
    }

    /// The process-wide registry, created on first use with
    /// [`RegistryConfig::default`]. Never used by default in A0b (every
    /// client gets its own [`EndpointRegistry::legacy`]); from A2b the
    /// shared default of instances with autotuning on.
    ///
    /// # Panics
    ///
    /// Under feature `sim`, when called on a thread that runs a simulated
    /// world (`fsfast_core::sim::in_world`): world code must inject its
    /// own registry, or state would leak between worlds.
    pub fn process_default() -> Arc<Self> {
        #[cfg(feature = "sim")]
        assert!(
            !fsfast_core::sim::in_world(),
            "world code reached the process-default registry"
        );
        // dst-allow(global-state): the allow-listed registry default (PLAN §4.9); panics inside a world under sim
        static DEFAULT: std::sync::OnceLock<Arc<EndpointRegistry>> = std::sync::OnceLock::new();
        DEFAULT
            .get_or_init(|| EndpointRegistry::new(RegistryConfig::default()))
            .clone()
    }

    /// The registry a constructor uses when none is passed explicitly: the
    /// one a simulator installed on this thread ([`install`], feature
    /// `sim`), else [`EndpointRegistry::process_default`]. Resolved once at
    /// construction, never per request.
    pub fn ambient() -> Arc<Self> {
        #[cfg(feature = "sim")]
        if let Some(r) = ambient_slot::current() {
            return r;
        }
        EndpointRegistry::process_default()
    }

    /// The configuration.
    pub fn config(&self) -> &RegistryConfig {
        &self.cfg
    }

    /// `"client"` for a registry private to one client
    /// ([`EndpointRegistry::legacy`]), `"shared"` otherwise.
    pub fn owner(&self) -> &'static str {
        self.owner
    }

    /// The host's limiter, created with `cfg` on first use.
    pub fn limiter(&self, key: &HostKey, cfg: &AimdConfig) -> AimdLimiter {
        self.host(key, cfg).limiter
    }

    /// The host's limiter and version cell, created with `cfg` on first
    /// use. When the registry tracks `max_hot_hosts` hosts, idle limiters
    /// are evicted first (all of them at once, as before A0b) and their
    /// learned state moves to the cold store.
    pub fn host(&self, key: &HostKey, cfg: &AimdConfig) -> HostHandle {
        let mut st = self.state.lock();
        if let Some(h) = st.hosts.get(key) {
            return HostHandle {
                limiter: h.limiter.clone(),
                version: h.version.clone(),
            };
        }
        if st.hosts.len() >= self.cfg.max_hot_hosts {
            let only_unshared = self.cfg.evict_only_unshared;
            let evict: Vec<HostKey> = st
                .hosts
                .iter()
                .filter(|(_, h)| {
                    h.limiter.in_flight() == 0 && (!only_unshared || h.limiter.is_unshared())
                })
                .map(|(k, _)| k.clone())
                .collect();
            for k in evict {
                if let Some(h) = st.hosts.remove(&k) {
                    let learned = h.limiter.learned();
                    st.evictions += 1;
                    st.put_cold(k, learned, self.cfg.max_cold);
                }
            }
        }
        let mut cfg = cfg.clone();
        if let Some((ord, learned)) = st.cold.remove(key) {
            st.cold_order.remove(&ord);
            if self.cfg.restore_cold {
                cfg.initial_limit = learned.limit;
            }
            // A host that decreased before (in this or an earlier life) is
            // known to congest: resume additively instead of doubling past
            // the congestion point, whether it restarts from the learned
            // limit or from `initial_limit` (legacy registry). Setting the
            // threshold to 0 also makes the next eviction record
            // `slow_start_over`, so this holds across any number of cycles.
            if learned.slow_start_over {
                cfg.slow_start_threshold = 0;
            }
        }
        let hot = Hot {
            limiter: AimdLimiter::new(cfg),
            version: Arc::new(AtomicU8::new(0)),
        };
        let handle = HostHandle {
            limiter: hot.limiter.clone(),
            version: hot.version.clone(),
        };
        st.hosts.insert(key.clone(), hot);
        handle
    }

    /// The learned state kept for an evicted host, if any.
    pub fn cold_state(&self, key: &HostKey) -> Option<AimdLearned> {
        self.state.lock().cold.get(key).map(|(_, l)| *l)
    }

    /// Hot hosts currently tracked.
    pub fn hot_hosts(&self) -> usize {
        self.state.lock().hosts.len()
    }

    /// The endpoint's entry, created on first use.
    pub fn entry(&self, key: &EndpointKey, init: impl FnOnce() -> EntryInit) -> Arc<EndpointEntry> {
        let mut st = self.state.lock();
        if let Some(e) = st.entries.get(key) {
            return e.clone();
        }
        let init = init();
        let e = Arc::new(EndpointEntry {
            key: key.clone(),
            stats: init.stats,
            http_version: AtomicU8::new(0),
        });
        st.entries.insert(key.clone(), e.clone());
        e
    }

    /// A consistent copy of the state, sorted by key (used by `stats()` and
    /// by DST end-of-world checks).
    pub fn snapshot(&self) -> RegistrySnapshot {
        let st = self.state.lock();
        RegistrySnapshot {
            hosts: st
                .hosts
                .iter()
                .map(|(k, h)| HostSnapshot {
                    key: k.to_string(),
                    http_version: version_from_u8(h.version.load(Ordering::Relaxed)),
                    limit: h.limiter.limit(),
                    in_flight: h.limiter.in_flight(),
                    available: h.limiter.available(),
                })
                .collect(),
            entries: st.entries.len(),
            cold: st.cold.len(),
            evictions: st.evictions,
            owner: self.owner,
        }
    }

    /// After `fork()`, in the child: replace the live limiters (their
    /// in-flight counts belong to the parent's tasks) and keep the cold
    /// learned state. Moves every live limiter's learned state to the cold
    /// store first. Not called in A0b, where every client has its own
    /// registry and fsfast-py rebuilds network clients after a fork.
    ///
    /// # Safety
    ///
    /// Call only in a forked child, before any other thread of the child
    /// can use the registry. If the registry's lock was held by a parent
    /// thread at the moment of the fork, it is force-unlocked (that thread
    /// does not exist in the child) and the possibly half-updated state is
    /// leaked unread and replaced by an empty one.
    pub unsafe fn after_fork(&self) {
        let mut st = match self.state.try_lock() {
            Some(g) => g,
            None => {
                // SAFETY: the caller guarantees we are the only thread of a
                // forked child; the guard's owner existed only in the
                // parent, so no live thread can be inside the critical
                // section we unlock.
                unsafe { self.state.force_unlock() };
                let mut g = self.state.lock();
                // The state may be torn: move it out bitwise and leak it
                // without traversing it.
                std::mem::forget(std::mem::take(&mut *g));
                tracing::warn!(
                    target: "fsfast::tune",
                    "endpoint registry was locked at fork; learned state dropped in the child"
                );
                return;
            }
        };
        let hosts = std::mem::take(&mut st.hosts);
        for (k, h) in hosts {
            let learned = h.limiter.learned();
            st.put_cold(k, learned, self.cfg.max_cold);
        }
        st.entries.clear();
    }
}

/// Everything a backend constructor needs from the tuner side.
#[derive(Clone, Debug)]
pub struct TuneContext {
    /// Where host limiters and endpoint entries live.
    pub registry: Arc<EndpointRegistry>,
    /// The memory budget of readers and uploads. `None` keeps
    /// `MemoryBudget::global()` (DST Phase 1 replaces it with this).
    pub budget: Option<MemoryBudget>,
    /// Exact pins or ceilings for user-set concurrency limits (PLAN
    /// decision 8, open; see [`crate::tune::pins`]).
    pub concurrency_pins: ConcurrencyPins,
}

impl TuneContext {
    /// The context a client gets when none is passed: in A0b a fresh
    /// [`EndpointRegistry::legacy`] per client (no sharing, the behaviour
    /// before A0b). From A2b, with autotuning on, the ambient registry.
    pub fn for_new_client() -> Self {
        TuneContext {
            registry: EndpointRegistry::legacy(),
            budget: None,
            concurrency_pins: DEFAULT_CONCURRENCY_PINS,
        }
    }

    /// A context sharing `registry` (tests, simulated worlds).
    pub fn with_registry(registry: Arc<EndpointRegistry>) -> Self {
        TuneContext {
            registry,
            budget: None,
            concurrency_pins: DEFAULT_CONCURRENCY_PINS,
        }
    }
}

impl Default for TuneContext {
    fn default() -> Self {
        TuneContext::for_new_client()
    }
}

/// Make [`EndpointRegistry::ambient`] return `reg` on this thread until the
/// guard is dropped (feature `sim`; a simulated world calls it next to
/// `fsfast_core::sim::Hooks::install`).
#[cfg(feature = "sim")]
pub fn install(reg: Arc<EndpointRegistry>) -> fsfast_core::sim::HookGuard {
    ambient_slot::install(reg)
}

#[cfg(feature = "sim")]
mod ambient_slot {
    use std::cell::RefCell;
    use std::sync::Arc;

    use super::EndpointRegistry;

    // dst-allow(thread-local): sim-only ambient registry slot, cleared by the world's guard
    thread_local! {
        static SLOT: RefCell<Option<Arc<EndpointRegistry>>> = const { RefCell::new(None) };
    }

    pub(super) fn current() -> Option<Arc<EndpointRegistry>> {
        SLOT.try_with(|s| s.borrow().clone()).ok().flatten()
    }

    pub(super) fn install(reg: Arc<EndpointRegistry>) -> fsfast_core::sim::HookGuard {
        let prev = SLOT.with(|s| s.replace(Some(reg)));
        fsfast_core::sim::HookGuard::new(move || {
            let _ = SLOT.try_with(|s| *s.borrow_mut() = prev);
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(i: usize) -> HostKey {
        HostKey::new("https", format!("h{i}.example"), 443)
    }

    fn cfg(initial: usize) -> AimdConfig {
        AimdConfig {
            initial_limit: initial,
            max_limit: 64,
            latency_tolerance: None,
            ..AimdConfig::default()
        }
    }

    #[test]
    fn same_host_same_limiter() {
        let r = EndpointRegistry::legacy();
        let a = r.limiter(&key(1), &cfg(4));
        let b = r.limiter(&key(1), &cfg(9));
        let _p = a.try_acquire().unwrap();
        assert_eq!(b.in_flight(), 1, "one limiter per host");
        assert_eq!(b.limit(), 4, "config of the first use");
        assert_eq!(r.hot_hosts(), 1);
        assert_eq!(key(1).to_string(), "https://h1.example:443");
    }

    /// The legacy rule: at 1,024 hosts every unreferenced limiter with
    /// nothing in flight is dropped at once (as the HashMap `retain` did),
    /// the busy and still-referenced ones stay (F-a0-002 fix), and a
    /// returning host restarts at the initial limit.
    #[test]
    fn eviction_matches_the_old_rule_and_keeps_learned_state() {
        let r = EndpointRegistry::legacy();
        let busy = r.limiter(&key(0), &cfg(4));
        let permit = busy.try_acquire().unwrap();
        let mut held_idle = None;
        for i in 1..1024 {
            let l = r.limiter(&key(i), &cfg(4));
            if i == 7 {
                // Teach host 7 a decrease: its learned state must survive.
                l.try_acquire().unwrap().throttled();
            }
            if i == 3 {
                // A clone held elsewhere with nothing in flight (a task
                // between lookup and acquire): kept since the F-a0-002 fix.
                held_idle = Some(l);
            }
        }
        assert_eq!(r.hot_hosts(), 1024);
        // Host 1,025 triggers the eviction of every idle limiter.
        r.limiter(&key(5000), &cfg(4));
        assert_eq!(
            r.hot_hosts(),
            3,
            "busy host 0, referenced host 3 and the new host"
        );
        assert!(
            r.cold_state(&key(3)).is_none(),
            "F-a0-002: an idle limiter that is still referenced is not evicted"
        );
        drop(held_idle);
        let snap = r.snapshot();
        assert_eq!(snap.cold, 1022);
        assert_eq!(snap.evictions, 1022);
        assert_eq!(snap.owner, "client");
        let cold7 = r.cold_state(&key(7)).unwrap();
        assert_eq!(cold7.limit, 2, "4 * 0.7 kept in the cold store");
        assert_eq!(cold7.decreases, 1);
        // A returning host restarts at the initial limit (restore_cold off).
        let again = r.limiter(&key(7), &cfg(4));
        assert_eq!(again.limit(), 4);
        assert!(r.cold_state(&key(7)).is_none(), "hot again");
        // The busy limiter is the same object.
        assert_eq!(r.limiter(&key(0), &cfg(4)).in_flight(), 1);
        drop(permit);
    }

    #[test]
    fn restore_cold_and_cold_bound() {
        let r = EndpointRegistry::new(RegistryConfig {
            max_hot_hosts: 2,
            max_cold: 2,
            restore_cold: true,
            evict_only_unshared: true,
        });
        let l = r.limiter(&key(1), &cfg(10));
        l.try_acquire().unwrap().throttled();
        drop(l);
        r.limiter(&key(2), &cfg(10));
        let l3 = r.limiter(&key(3), &cfg(10)); // evicts 1 and 2
        assert_eq!(r.snapshot().cold, 2);
        l3.try_acquire().unwrap().throttled();
        drop(l3);
        r.limiter(&key(4), &cfg(10)); // hot: 3, 4
        r.limiter(&key(5), &cfg(10)); // evicts 3 and 4; cold keeps the newest 2
        let s = r.snapshot();
        assert_eq!(s.cold, 2);
        assert!(r.cold_state(&key(1)).is_none(), "oldest dropped first");
        assert!(r.cold_state(&key(2)).is_none(), "oldest dropped first");
        assert_eq!(r.cold_state(&key(3)).unwrap().limit, 7);
        assert_eq!(s.owner, "shared");
        // Re-creating host 3 starts from its learned limit.
        assert_eq!(r.limiter(&key(3), &cfg(3)).limit(), 7);
    }

    /// A host restored from the cold store resumes in slow start only if
    /// it never saw a decrease: its learned limit already reflects the
    /// congestion it met, so doubling from there would overshoot it.
    #[test]
    fn restored_host_slow_starts_only_without_a_decrease() {
        let r = EndpointRegistry::new(RegistryConfig {
            max_hot_hosts: 2,
            max_cold: 4,
            restore_cold: true,
            evict_only_unshared: true,
        });
        let ss = |initial| AimdConfig {
            slow_start_threshold: usize::MAX,
            ..cfg(initial)
        };
        let throttled = r.limiter(&key(1), &ss(10));
        assert!(throttled.in_slow_start());
        throttled.try_acquire().unwrap().throttled();
        drop(throttled);
        r.limiter(&key(2), &ss(10)).try_acquire().unwrap().success();
        r.limiter(&key(3), &ss(10)); // evicts 1 and 2
        let back1 = r.limiter(&key(1), &ss(10));
        assert_eq!(back1.limit(), 7);
        assert!(!back1.in_slow_start(), "decreased before: additive");
        let back2 = r.limiter(&key(2), &ss(10));
        assert!(back2.in_slow_start(), "never decreased: still slow start");
    }

    /// Review regression: a restored host that resumed additively must keep
    /// doing so after a second evict/restore cycle without a new throttle.
    /// The restored limiter's own decrease epoch is 0, so the cold state must
    /// carry "slow start is over" rather than rely on `decreases`.
    #[test]
    fn second_restore_remembers_the_earlier_decrease() {
        let r = EndpointRegistry::new(RegistryConfig {
            max_hot_hosts: 1,
            max_cold: 4,
            restore_cold: true,
            evict_only_unshared: true,
        });
        let ss = AimdConfig {
            slow_start_threshold: usize::MAX,
            ..cfg(10)
        };
        let l = r.limiter(&key(1), &ss);
        l.try_acquire().unwrap().throttled();
        drop(l);
        drop(r.limiter(&key(2), &ss)); // evicts 1
        let back = r.limiter(&key(1), &ss);
        assert_eq!(back.limit(), 7);
        assert!(!back.in_slow_start(), "decreased before: additive");
        drop(back);
        drop(r.limiter(&key(2), &ss)); // evicts 1 again
        let again = r.limiter(&key(1), &ss);
        assert!(
            !again.in_slow_start(),
            "second restore forgot the decrease: slow start re-enabled at limit {}",
            again.limit()
        );
    }

    /// Review regression: with the default registry (`restore_cold: false`)
    /// a re-created host starts from `initial_limit`, but one that throttled
    /// before its eviction must not slow-start again (PLAN §4.9: no burst
    /// on a host known to congest).
    #[test]
    fn legacy_registry_remembers_a_decrease_across_eviction() {
        let r = EndpointRegistry::new(RegistryConfig {
            max_hot_hosts: 2,
            ..RegistryConfig::default()
        });
        let ss = AimdConfig {
            slow_start_threshold: 64,
            ..cfg(16)
        };
        let l = r.limiter(&key(1), &ss);
        l.try_acquire().unwrap().throttled();
        drop(l);
        drop(r.limiter(&key(2), &ss));
        drop(r.limiter(&key(3), &ss)); // evicts 1 and 2
        let back = r.limiter(&key(1), &ss);
        assert_eq!(back.limit(), 16, "legacy: starts from initial_limit");
        assert!(!back.in_slow_start(), "throttled before: additive");
        let fresh = r.limiter(&key(2), &ss);
        assert!(fresh.in_slow_start(), "never throttled: slow start");
    }

    /// F-a0-002 regression: with the default (legacy) registry, a limiter
    /// whose permit has just been handed to a queued waiter (not yet polled,
    /// so `in_flight` reads 0) must not be evicted; otherwise the next
    /// lookup creates a second limiter and the per-host limit is exceeded.
    #[test]
    fn f_a0_002_waiter_granted_permit_keeps_its_limiter() {
        use std::future::Future;
        use std::task::{Context, Poll};

        let r = EndpointRegistry::legacy();
        let a = r.limiter(&key(0), &cfg(1));
        let p1 = a.try_acquire().unwrap();
        // A task between lookup and acquire: it holds a clone and waits.
        let waiter_handle = r.limiter(&key(0), &cfg(1));
        let mut waiter = std::pin::pin!(waiter_handle.acquire());
        let waker = futures::task::noop_waker();
        let mut cx = Context::from_waker(&waker);
        assert!(waiter.as_mut().poll(&mut cx).is_pending());
        for i in 1..1024 {
            r.limiter(&key(i), &cfg(1));
        }
        // The permit passes to the waiter; `in_flight` drops to 0 until the
        // waiter is polled again.
        drop(p1);
        assert_eq!(a.in_flight(), 0);
        // Host 1,025 triggers eviction of idle limiters.
        r.limiter(&key(5000), &cfg(1));
        let again = r.limiter(&key(0), &cfg(1));
        let second = again.try_acquire();
        let Poll::Ready(p2) = waiter.as_mut().poll(&mut cx) else {
            panic!("waiter was granted the permit");
        };
        assert!(
            second.is_none(),
            "two permits held for host 0 with limit 1 (F-a0-002)"
        );
        assert_eq!(again.in_flight(), 1, "same limiter as the waiter's");
        drop(p2);
    }

    #[test]
    fn unshared_rule_keeps_limiters_that_a_waiter_holds() {
        let r = EndpointRegistry::new(RegistryConfig {
            max_hot_hosts: 1,
            evict_only_unshared: true,
            ..RegistryConfig::default()
        });
        let held = r.limiter(&key(1), &cfg(1));
        r.limiter(&key(2), &cfg(1));
        assert_eq!(r.hot_hosts(), 2, "host 1 is still referenced");
        drop(held);
        r.limiter(&key(3), &cfg(1));
        assert!(r.cold_state(&key(1)).is_some());
    }

    #[test]
    fn entries_and_versions() {
        let r = EndpointRegistry::legacy();
        let k = EndpointKey {
            protocol: "s3",
            host: key(1),
            namespace: Some("bucket".into()),
            prefix: None,
        };
        let e = r.entry(&k, EntryInit::default);
        let e2 = r.entry(&k, || panic!("created once"));
        assert!(Arc::ptr_eq(&e, &e2));
        e.set_http_version(HttpVersion::Http2);
        assert_eq!(e2.http_version(), HttpVersion::Http2);
        let h = r.host(&key(1), &cfg(2));
        h.note_http_version(HttpVersion::Http1);
        let s = r.snapshot();
        assert_eq!(s.entries, 1);
        assert_eq!(s.hosts[0].http_version, HttpVersion::Http1);
        assert_eq!(s.hosts[0].limit, 2);
        assert_eq!(s.hosts[0].available, 2);
    }

    #[test]
    fn after_fork_keeps_learned_state() {
        let r = EndpointRegistry::legacy();
        let l = r.limiter(&key(1), &cfg(8));
        l.try_acquire().unwrap().throttled();
        // SAFETY: test thread; nothing else uses this registry.
        unsafe { r.after_fork() };
        assert_eq!(r.hot_hosts(), 0);
        assert_eq!(r.cold_state(&key(1)).unwrap().limit, 5);
    }

    #[test]
    fn contexts() {
        let a = TuneContext::for_new_client();
        let b = TuneContext::for_new_client();
        assert!(!Arc::ptr_eq(&a.registry, &b.registry), "no sharing in A0b");
        assert_eq!(a.registry.owner(), "client");
        let shared = EndpointRegistry::new(RegistryConfig::default());
        let c = TuneContext::with_registry(shared.clone());
        assert!(Arc::ptr_eq(&c.registry, &shared));
        assert_eq!(a.concurrency_pins, DEFAULT_CONCURRENCY_PINS);
    }

    #[cfg(not(feature = "sim"))]
    #[test]
    fn process_default_is_one_registry() {
        let a = EndpointRegistry::process_default();
        let b = EndpointRegistry::ambient();
        assert!(Arc::ptr_eq(&a, &b));
    }

    #[cfg(feature = "sim")]
    #[test]
    fn ambient_slot_and_world_guard() {
        let reg = EndpointRegistry::new(RegistryConfig::default());
        {
            let _g = install(reg.clone());
            assert!(Arc::ptr_eq(&EndpointRegistry::ambient(), &reg));
        }
        // Not in a world: the process default is reachable.
        let d = EndpointRegistry::ambient();
        assert!(!Arc::ptr_eq(&d, &reg));
    }

    /// Canary `canary-ambient-registry` (ADR-0004 §4): world code that
    /// reaches the process default fails loudly.
    #[cfg(feature = "sim")]
    #[test]
    #[should_panic(expected = "world code reached the process-default registry")]
    fn canary_ambient_registry() {
        struct Clock;
        impl fsfast_core::clock::WallClock for Clock {
            fn now(&self) -> std::time::SystemTime {
                std::time::UNIX_EPOCH
            }
        }
        let _g = fsfast_core::clock::install_wall_clock(Arc::new(Clock));
        let _ = EndpointRegistry::process_default();
    }
}
