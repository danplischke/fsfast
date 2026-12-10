//! Installing simulation hooks into the determinism seams (feature `sim`).
//!
//! The five seams ([`crate::clock`], [`crate::entropy`], [`crate::task`],
//! [`crate::blocking`], [`crate::localio`]) each consult a **thread-local**
//! hook slot when the `sim` feature is compiled in. A slot is empty unless a
//! simulator fills it, so a build where Cargo's feature unification switched
//! `sim` on (for example `cargo test --workspace`) behaves exactly like a
//! production build: every seam falls through to its production default.
//!
//! A simulated world runs on one OS thread (docs/DST_PLAN.md section 4.1),
//! so the simulator installs its hooks on that thread before it builds the
//! world's runtime, and again on every helper thread it creates for blocking
//! closures (section 8.6). [`Hooks`] bundles the five so that is one call.
//!
//! Installation is scoped: the returned guard restores whatever was
//! installed before when it is dropped, and it is `!Send` so it cannot be
//! dropped on another thread than the one it changed.

use std::marker::PhantomData;
use std::sync::Arc;

use crate::blocking::BlockingHook;
use crate::clock::WallClock;
use crate::entropy::EntropySource;
use crate::localio::LocalIo;
use crate::task::SpawnHook;

/// Restores one seam's previous hook when dropped (on the installing
/// thread). Returned by the `install_*` functions of each seam module.
#[must_use = "the hook is uninstalled as soon as the guard is dropped"]
pub struct HookGuard {
    restore: Option<Box<dyn FnOnce()>>,
    /// `!Send`/`!Sync`: the slot is thread-local.
    _not_send: PhantomData<*const ()>,
}

impl HookGuard {
    /// A guard that runs `restore` when dropped. Public so that seams
    /// outside core (the engine's ambient endpoint registry, ADR-0004 §4)
    /// return the same guard type and a simulator keeps all of them in one
    /// list.
    pub fn new(restore: impl FnOnce() + 'static) -> Self {
        HookGuard {
            restore: Some(Box::new(restore)),
            _not_send: PhantomData,
        }
    }
}

impl Drop for HookGuard {
    fn drop(&mut self) {
        if let Some(f) = self.restore.take() {
            f();
        }
    }
}

impl std::fmt::Debug for HookGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HookGuard").finish_non_exhaustive()
    }
}

/// Define a thread-local hook slot holding an `Option<Arc<dyn Trait>>`, with
/// `current()` (clone of the installed hook, `None` when empty or during
/// thread teardown) and `install(hook) -> HookGuard`.
macro_rules! hook_slot {
    ($tr:path) => {
        thread_local! {
            static SLOT: std::cell::RefCell<Option<std::sync::Arc<dyn $tr>>> =
                const { std::cell::RefCell::new(None) };
        }

        /// The hook installed on this thread, if any. `None` during thread
        /// teardown (the slot is gone), so a seam used from a thread-local
        /// destructor falls back to its production default.
        #[inline]
        pub(crate) fn current() -> Option<std::sync::Arc<dyn $tr>> {
            SLOT.try_with(|s| s.borrow().clone()).ok().flatten()
        }

        pub(crate) fn install_slot(
            hook: Option<std::sync::Arc<dyn $tr>>,
        ) -> $crate::sim::HookGuard {
            let prev = SLOT.with(|s| s.replace(hook));
            $crate::sim::HookGuard::new(move || {
                // Ignore teardown: the slot (and its value) is going away.
                let _ = SLOT.try_with(|s| *s.borrow_mut() = prev);
            })
        }
    };
}
pub(crate) use hook_slot;

/// Whether any of the five seam hooks is installed on the current thread:
/// the thread runs (part of) a simulated world. Process-wide defaults that
/// must never be reached from world code (the engine's process-default
/// endpoint registry) check this to fail loudly instead of leaking state
/// between worlds.
pub fn in_world() -> bool {
    crate::clock::sim_installed()
        || crate::entropy::sim_installed()
        || crate::task::sim_installed()
        || crate::blocking::sim_installed()
        || crate::localio::sim_installed()
}

/// All five seam hooks of one simulated world. Fields left `None` keep the
/// production default for that seam.
#[derive(Clone, Default)]
pub struct Hooks {
    /// Wall clock ([`crate::clock::wall_now`]).
    pub wall_clock: Option<Arc<dyn WallClock>>,
    /// Random source ([`crate::entropy`]).
    pub entropy: Option<Arc<dyn EntropySource>>,
    /// Task spawn observer and poll gate ([`crate::task`]).
    pub spawn: Option<Arc<dyn SpawnHook>>,
    /// Executor for blocking closures ([`crate::blocking`]).
    pub blocking: Option<Arc<dyn BlockingHook>>,
    /// Local file I/O ([`crate::localio`]).
    pub localio: Option<Arc<dyn LocalIo>>,
}

impl Hooks {
    /// Install every hook that is `Some` on the current thread; the guard
    /// restores the previous hooks (in reverse order) when dropped.
    pub fn install(&self) -> HooksGuard {
        let mut guards = Vec::with_capacity(5);
        if let Some(h) = &self.wall_clock {
            guards.push(crate::clock::install_wall_clock(h.clone()));
        }
        if let Some(h) = &self.entropy {
            guards.push(crate::entropy::install_source(h.clone()));
        }
        if let Some(h) = &self.spawn {
            guards.push(crate::task::install_spawn_hook(h.clone()));
        }
        if let Some(h) = &self.blocking {
            guards.push(crate::blocking::install_hook(h.clone()));
        }
        if let Some(h) = &self.localio {
            guards.push(crate::localio::install(h.clone()));
        }
        HooksGuard { guards }
    }
}

impl std::fmt::Debug for Hooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hooks")
            .field("wall_clock", &self.wall_clock.is_some())
            .field("entropy", &self.entropy.is_some())
            .field("spawn", &self.spawn.is_some())
            .field("blocking", &self.blocking.is_some())
            .field("localio", &self.localio.is_some())
            .finish()
    }
}

/// Restores the hooks that [`Hooks::install`] replaced, when dropped.
#[must_use = "the hooks are uninstalled as soon as the guard is dropped"]
#[derive(Debug)]
pub struct HooksGuard {
    guards: Vec<HookGuard>,
}

impl Drop for HooksGuard {
    fn drop(&mut self) {
        while let Some(g) = self.guards.pop() {
            drop(g);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::VirtualWallClock;
    use crate::entropy::SeededEntropy;
    use std::time::{Duration, SystemTime};

    #[test]
    fn bundle_installs_and_restores() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(42);
        let hooks = Hooks {
            wall_clock: Some(Arc::new(VirtualWallClock::frozen(t))),
            entropy: Some(Arc::new(SeededEntropy::new(1))),
            ..Hooks::default()
        };
        {
            let _g = hooks.install();
            assert_eq!(crate::clock::wall_now(), t);
            let a = crate::entropy::u64();
            drop(_g);
            let _g = hooks.install();
            // Same source object: the stream continues, it does not restart.
            assert_ne!(crate::entropy::u64(), a);
        }
        assert_ne!(crate::clock::wall_now(), t);
        // Nested installs restore the outer one.
        let outer = Hooks {
            wall_clock: Some(Arc::new(VirtualWallClock::frozen(t))),
            ..Hooks::default()
        };
        let t2 = t + Duration::from_secs(1);
        let inner = Hooks {
            wall_clock: Some(Arc::new(VirtualWallClock::frozen(t2))),
            ..Hooks::default()
        };
        let _o = outer.install();
        {
            let _i = inner.install();
            assert_eq!(crate::clock::wall_now(), t2);
        }
        assert_eq!(crate::clock::wall_now(), t);
    }

    #[test]
    fn hooks_are_per_thread() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(7);
        let _g = Hooks {
            wall_clock: Some(Arc::new(VirtualWallClock::frozen(t))),
            ..Hooks::default()
        }
        .install();
        assert_eq!(crate::clock::wall_now(), t);
        let other = std::thread::spawn(crate::clock::wall_now).join().unwrap();
        assert_ne!(other, t);
    }
}
