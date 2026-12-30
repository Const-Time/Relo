//! Single-generation (`epoch: u64`) network environment state manager (`p2p::env`).
//!
//! Replaces dozens of scattered 1.5s–10s static `OnceLock` caches across `discovery.rs`, `ws.rs`,
//! `preflight.rs`, and `portmap.rs` with one atomic `Arc<NetworkSnapshot>` source of truth and a
//! reactive `tokio::sync::watch::Receiver<u64>` epoch channel for `SocketMux` and `PathManager`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use super::topology::{NetworkSnapshot, collect_os_network_snapshot};

const SNAPSHOT_REFRESH_TTL: Duration = Duration::from_millis(2_000);

struct CachedSnapshotState {
    captured_at: Instant,
    snapshot: Arc<NetworkSnapshot>,
    dirty: bool,
}

/// Process-wide single-epoch network environment manager.
pub struct NetworkEnvManager {
    epoch_counter: AtomicU64,
    state: RwLock<Option<CachedSnapshotState>>,
    epoch_tx: watch::Sender<u64>,
    #[cfg(test)]
    mock_override: RwLock<Option<Arc<NetworkSnapshot>>>,
}

static GLOBAL_NETWORK_ENV: OnceLock<NetworkEnvManager> = OnceLock::new();

impl NetworkEnvManager {
    /// Returns the process-wide [`NetworkEnvManager`] singleton.
    pub fn global() -> &'static Self {
        GLOBAL_NETWORK_ENV.get_or_init(|| {
            let (epoch_tx, _) = watch::channel(1u64);
            Self {
                epoch_counter: AtomicU64::new(1),
                state: RwLock::new(None),
                epoch_tx,
                #[cfg(test)]
                mock_override: RwLock::new(None),
            }
        })
    }

    /// Returns the current monotonic network topology epoch (`>= 1`).
    #[inline]
    pub fn current_epoch(&self) -> u64 {
        #[cfg(test)]
        if let Some(ref mock) = *self.mock_override.read().unwrap_or_else(|e| e.into_inner()) {
            return mock.epoch;
        }
        self.epoch_counter.load(Ordering::Acquire)
    }

    /// Subscribes to monotonic `epoch` transitions (`SocketMux` socket rebinding, circuit-breaker
    /// resets, and `PathManager` roaming checks).
    pub fn subscribe_epoch(&self) -> watch::Receiver<u64> {
        self.epoch_tx.subscribe()
    }

    /// Returns an immutable `Arc<NetworkSnapshot>` for the current network state, refreshing from
    /// the OS when marked dirty by a route-change event or after the `2s` fallback TTL.
    pub fn current_snapshot(&self) -> Arc<NetworkSnapshot> {
        #[cfg(test)]
        if let Some(ref mock) = *self.mock_override.read().unwrap_or_else(|e| e.into_inner()) {
            return Arc::clone(mock);
        }

        super::apple_net::ensure_apple_route_watcher_started();

        if let Ok(guard) = self.state.read()
            && let Some(ref entry) = *guard
            && !entry.dirty
            && entry.captured_at.elapsed() < SNAPSHOT_REFRESH_TTL
        {
            return Arc::clone(&entry.snapshot);
        }

        self.refresh_snapshot(false, collect_os_network_snapshot)
    }

    /// PF_ROUTE can report transient changes which have already vanished by
    /// the time a batch settles. Sample immediately, but leave live transports
    /// alone when their actual network is unchanged.
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub(super) fn refresh_after_apple_route_hint(&self) {
        crate::discovery::clear_legacy_discovery_caches_internal();
        self.refresh_snapshot(true, collect_os_network_snapshot);
    }

    fn refresh_snapshot(
        &self,
        route_hint: bool,
        collect: impl FnOnce(u64) -> NetworkSnapshot,
    ) -> Arc<NetworkSnapshot> {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        if !route_hint
            && let Some(ref entry) = *guard
            && !entry.dirty
            && entry.captured_at.elapsed() < SNAPSHOT_REFRESH_TTL
        {
            return Arc::clone(&entry.snapshot);
        }

        let cur_epoch = self.epoch_counter.load(Ordering::Acquire);
        let mut fresh = collect(cur_epoch);
        // The compact fingerprint omits interface indices, gateways and MTU.
        // Compare those as well on Apple, including when a TTL refresh wins
        // the race with the watcher. An explicit reset already woke listeners.
        let changed = guard.as_ref().is_some_and(|entry| {
            let previous = &*entry.snapshot;
            if route_hint || cfg!(any(target_os = "macos", target_os = "ios")) {
                previous.epoch == cur_epoch && previous != &fresh
            } else {
                previous.fingerprint != fresh.fingerprint
            }
        });
        if changed {
            let next_epoch = self.epoch_counter.fetch_add(1, Ordering::AcqRel) + 1;
            fresh.epoch = next_epoch;
            let _ = self.epoch_tx.send_replace(next_epoch);
        }
        let arc = Arc::new(fresh);
        *guard = Some(CachedSnapshotState {
            captured_at: Instant::now(),
            snapshot: Arc::clone(&arc),
            dirty: false,
        });
        arc
    }

    /// Explicit network resets and ConnectivityManager signals advance the
    /// epoch immediately and wake all subscribers.
    pub fn notify_os_route_changed(&self, _reason: &str) -> u64 {
        let next_epoch = self.epoch_counter.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(mut guard) = self.state.write()
            && let Some(ref mut entry) = *guard
        {
            entry.dirty = true;
        }
        let _ = self.epoch_tx.send_replace(next_epoch);
        crate::discovery::clear_legacy_discovery_caches_internal();
        next_epoch
    }

    /// Installs a deterministic mock snapshot for unit tests, returning a guard that restores live
    /// OS probing on drop.
    #[cfg(test)]
    pub(crate) fn install_test_snapshot(&self, snapshot: NetworkSnapshot) -> MockSnapshotGuard<'_> {
        static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let mutex_guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *self
            .mock_override
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(snapshot));
        MockSnapshotGuard {
            mgr: self,
            _lock: mutex_guard,
        }
    }
}

#[cfg(test)]
pub(crate) struct MockSnapshotGuard<'a> {
    mgr: &'a NetworkEnvManager,
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl Drop for MockSnapshotGuard<'_> {
    fn drop(&mut self) {
        *self
            .mgr
            .mock_override
            .write()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apple_route_hints_revalidate_even_within_ttl_but_only_wake_for_a_real_change() {
        let (epoch_tx, mut rx) = watch::channel(1u64);
        let mgr = NetworkEnvManager {
            epoch_counter: AtomicU64::new(1),
            state: RwLock::new(None),
            epoch_tx,
            mock_override: RwLock::new(None),
        };
        let sample = |epoch| NetworkSnapshot {
            epoch,
            fingerprint: 42,
            routes: vec![super::super::topology::TopologyRoute {
                dst_network: "0.0.0.0".parse().unwrap(),
                prefix_len: 0,
                if_index: Some(4),
                if_name: "en0".to_string(),
                gateway: Some("192.0.2.1".parse().unwrap()),
                metric: 0,
                is_default_hijack: false,
            }],
            ..NetworkSnapshot::default()
        };
        let first = mgr.refresh_snapshot(false, sample);
        assert_eq!(first.epoch, 1);
        assert!(Arc::ptr_eq(
            &first,
            &mgr.refresh_snapshot(false, |_| panic!("expected cache hit"))
        ));
        for _ in 0..16 {
            assert_eq!(mgr.refresh_snapshot(true, sample).epoch, 1);
        }
        assert!(!rx.has_changed().unwrap());

        // Same addresses and compact fingerprint, different gateway.
        let new_gateway = |epoch| {
            let mut next = sample(epoch);
            next.routes[0].gateway = Some("192.0.2.254".parse().unwrap());
            next
        };
        assert_eq!(mgr.refresh_snapshot(true, new_gateway).epoch, 2);
        assert_eq!(*rx.borrow_and_update(), 2);
        assert_eq!(mgr.refresh_snapshot(true, new_gateway).epoch, 2);
        assert!(!rx.has_changed().unwrap());

        let disconnected = |epoch| NetworkSnapshot {
            epoch,
            ..NetworkSnapshot::default()
        };
        assert_eq!(mgr.refresh_snapshot(true, disconnected).epoch, 3);
        assert_eq!(*rx.borrow_and_update(), 3);
        assert_eq!(mgr.refresh_snapshot(true, disconnected).epoch, 3);
        assert!(!rx.has_changed().unwrap());
        assert_eq!(mgr.refresh_snapshot(true, sample).epoch, 4);
        assert_eq!(*rx.borrow_and_update(), 4);
    }

    #[test]
    fn env_manager_advances_epoch_and_notifies_subscribers() {
        let mgr = NetworkEnvManager::global();
        let mut rx = mgr.subscribe_epoch();
        let snap1 = mgr.current_snapshot();
        let e1 = snap1.epoch;
        let e2 = mgr.notify_os_route_changed("unit_test_wifi_switch");
        assert!(e2 > e1);
        assert_eq!(*rx.borrow_and_update(), e2);
        let snap2 = mgr.current_snapshot();
        assert!(snap2.epoch >= e2);
    }
}
