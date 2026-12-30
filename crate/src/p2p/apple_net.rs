//! Event-driven kernel routing & interface-change watcher for macOS and iOS (`PF_ROUTE`).
//!
//! Eliminates polling lag when users toggle Wi-Fi, connect Ethernet dongles, or start/stop
//! `utun*` interfaces (Tailscale, EasyTier, WireGuard, Surge, Shadowrocket, ClashX). An
//! unprivileged `AF_ROUTE` (`PF_ROUTE`) raw socket blocks at 0% CPU inside XNU until the kernel
//! emits `RTM_ADD` / `RTM_DELETE` / `RTM_CHANGE` / `RTM_NEWADDR` / `RTM_DELADDR` / `RTM_IFINFO`,
//! coalesces bursts and rechecks the topology before waking [`super::env::NetworkEnvManager`] subscribers.

use std::sync::OnceLock;

static WATCHER_STARTED: OnceLock<()> = OnceLock::new();

/// Ensures the background OS route-change listener is running on macOS/iOS (idempotent, no-op on
/// other platforms).
pub fn ensure_apple_route_watcher_started() {
    WATCHER_STARTED.get_or_init(|| {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            let _ = std::thread::Builder::new()
                .name("kuku-apple-route".into())
                .spawn(run_apple_pf_route_loop);
        }
    });
}

#[cfg(any(target_os = "macos", target_os = "ios", test))]
fn contains_topology_update(mut buf: &[u8]) -> bool {
    const RTM_ADD: u8 = 0x1;
    const RTM_DELETE: u8 = 0x2;
    const RTM_CHANGE: u8 = 0x3;
    const RTM_NEWADDR: u8 = 0xc;
    const RTM_DELADDR: u8 = 0xd;
    const RTM_IFINFO: u8 = 0xe;
    while buf.len() >= 4 {
        let len = u16::from_ne_bytes([buf[0], buf[1]]) as usize;
        if len < 4 || len > buf.len() {
            break;
        }
        match buf[3] {
            RTM_NEWADDR | RTM_DELADDR | RTM_IFINFO => return true,
            RTM_ADD | RTM_DELETE | RTM_CHANGE if len >= 12 => {
                // Darwin rt_msghdr.rtm_flags is a native int at offset 8.
                let flags = i32::from_ne_bytes([buf[8], buf[9], buf[10], buf[11]]);
                if !super::topology::darwin_route_is_cache_entry(flags) {
                    return true;
                }
            }
            _ => {}
        }
        buf = &buf[len..];
    }
    false
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
fn run_apple_pf_route_loop() {
    use std::time::{Duration, Instant};

    let fd = unsafe { libc::socket(libc::PF_ROUTE, libc::SOCK_RAW, libc::AF_UNSPEC) };
    if fd < 0 {
        return;
    }
    unsafe {
        let _ = libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
    }

    let mut buf = [0u8; 4096];
    let mut last_notify = Instant::now() - Duration::from_secs(10);

    loop {
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast::<libc::c_void>(), buf.len()) };
        if n <= 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        let valid = (n as usize).min(buf.len());
        let relevant = contains_topology_update(&buf[..valid]);
        if relevant && last_notify.elapsed() >= Duration::from_millis(45) {
            // Brief 25ms coalesce so multi-route batch updates (e.g. utun bring-up) settle into one epoch.
            std::thread::sleep(Duration::from_millis(25));
            // Drain any immediately queued follow-up messages in non-blocking mode.
            unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFL, 0);
                if flags >= 0 {
                    let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                    while libc::read(fd, buf.as_mut_ptr().cast::<libc::c_void>(), buf.len()) > 0 {}
                    let _ = libc::fcntl(fd, libc::F_SETFL, flags);
                }
            }
            last_notify = Instant::now();
            super::env::NetworkEnvManager::global().refresh_after_apple_route_hint();
        }
    }

    unsafe {
        let _ = libc::close(fd);
    }
}

#[cfg(test)]
mod tests {
    use super::contains_topology_update;

    fn event(kind: u8, flags: i32) -> [u8; 12] {
        let mut msg = [0u8; 12];
        msg[..2].copy_from_slice(&12u16.to_ne_bytes());
        msg[3] = kind;
        msg[8..].copy_from_slice(&flags.to_ne_bytes());
        msg
    }

    #[test]
    fn neighbor_cache_churn_does_not_cancel_transport_backoff() {
        for kind in [1, 2, 3] {
            assert!(!contains_topology_update(&event(kind, 0x405)));
            assert!(!contains_topology_update(&event(kind, 0x20005)));
            assert!(contains_topology_update(&event(kind, 0x803)));
        }
        assert!(!contains_topology_update(&event(4, 0)));
        assert!(!contains_topology_update(&event(1, 0)[..8]));
        assert!(!contains_topology_update(&[0; 12]));
    }

    #[test]
    fn cache_updates_do_not_mask_subsequent_interface_or_route_changes() {
        for kind in [1, 2, 3, 0xc, 0xd, 0xe] {
            let mut batch = event(2, 0x400).to_vec();
            batch.extend_from_slice(&event(kind, 0x3));
            assert!(contains_topology_update(&batch));
        }
    }
}
