//! Exercise the real encrypted control connection with a standby-only test host.
//! Holding back the first stop reply makes the old-window race deterministic.
use super::{Phase, RemoteAppState, Selection, close_window, mac};
use kuku_proto::{KrpInputPacket, RemoteAppEntry, RemoteTargetSummary};
use kuku_remote::{
    KrpRemoteClient, RemoteHostBackend,
    camera::{Control, Demand, Watch},
    spawn_krp_host_server,
};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};
use tokio::sync::watch;

const HOST: &str = "camera-reconnect-test";
const TARGET: &str = "display-0";
const OLD: &str = "remote-vm-old";
const NEW: &str = "remote-vm-new";

struct StandbyHost {
    live: Mutex<Option<(u64, watch::Sender<Demand>)>>,
    stop_gate: Mutex<Option<mpsc::Receiver<()>>>,
    busy_once: AtomicBool,
    events: tokio::sync::mpsc::UnboundedSender<Control>,
}

impl RemoteHostBackend for StandbyHost {
    fn camera_control(&self, _: &str, _: &str, command: Control) -> Result<Option<Watch>, String> {
        self.events.send(command).unwrap();
        if command.height == 0 {
            if let Some(gate) = self.stop_gate.lock().unwrap().take() {
                gate.recv_timeout(Duration::from_secs(4)).unwrap();
            }
            let mut live = self.live.lock().unwrap();
            if live
                .as_ref()
                .is_some_and(|(stream, _)| *stream == command.stream)
            {
                *live = None;
            }
            return Ok(None);
        }
        let mut live = self.live.lock().unwrap();
        if live.is_some() || self.busy_once.swap(false, Ordering::SeqCst) {
            return Err("camera_busy".into());
        }
        let (tx, rx) = watch::channel(Demand::Standby);
        *live = Some((command.stream, tx));
        Ok(Some(rx))
    }

    fn host_identity(&self) -> (String, String, String) {
        (HOST.into(), "Test".into(), "windows".into())
    }

    fn requires_pin(&self) -> bool {
        true
    }
    fn verify_pin(&self, pin: Option<&str>) -> bool {
        pin == Some("654321")
    }
    fn verify_pin_channel_bound(&self, tid: &[u8; 32], proof: &str) -> Option<bool> {
        Some(kuku_remote::e2ee::verify_exact_pin_channel_binding(
            tid, proof, "654321",
        ))
    }
    fn staging_dir(&self) -> PathBuf {
        std::env::temp_dir()
    }
    fn list_targets(&self) -> Vec<RemoteTargetSummary> {
        vec![RemoteTargetSummary {
            id: TARGET.into(),
            name: "Test display".into(),
            status: "online".into(),
            resolution: (1280, 720),
            refresh_rate: 60,
            android_api: None,
            capabilities: kuku_proto::TargetCapabilities::for_desktop_host(
                kuku_proto::RemoteNodeKind::WindowsDesktop,
                1,
                60,
            ),
            battery_percent: None,
        }]
    }
    fn start_target(&self, _: &str) -> Result<(), String> {
        unreachable!()
    }
    fn stop_target(&self, _: &str) -> Result<(), String> {
        unreachable!()
    }
    fn clone_target(&self, _: &str, _: Option<&str>) -> Result<String, String> {
        unreachable!()
    }
    fn list_apps(&self, _: &str) -> Result<Vec<RemoteAppEntry>, String> {
        Ok(vec![])
    }
    fn launch_app(&self, _: &str, _: &str, _: bool, _: Option<&str>) -> Result<String, String> {
        unreachable!()
    }
    fn install_staged_package(
        &self,
        _: &str,
        _: &Path,
        _: bool,
    ) -> Result<(Option<String>, String), String> {
        unreachable!()
    }
    fn latest_frame_seq(&self, _: &str) -> Option<u32> {
        None
    }
    fn latest_rgba_frame(&self, _: &str) -> Option<(u32, u32, u32, u16, Arc<Vec<u8>>)> {
        None
    }
    fn dispatch_input(&self, _: &str, _: KrpInputPacket) -> Result<(), String> {
        Ok(())
    }
}

fn track(state: &RemoteAppState, label: &str, client: &Arc<KrpRemoteClient>) -> mac::Desktop {
    state
        .clients
        .lock()
        .unwrap()
        .insert(HOST.into(), Arc::clone(client));
    state.standalone_windows.lock().unwrap().insert(
        label.into(),
        crate::StandaloneWindowBinding {
            slot_key: label.into(),
            host_id: HOST.into(),
            target_id: TARGET.into(),
            tabs: vec![crate::StageTabEntry {
                host_id: HOST.into(),
                target_id: TARGET.into(),
                title: "test".into(),
            }],
            active_index: 0,
            building: false,
            dedicated_slot: false,
            last_focused_seq: 1,
        },
    );
    mac::Desktop::new(label, HOST.into(), TARGET.into(), client)
}

async fn connect(port: u16) -> Arc<KrpRemoteClient> {
    let client = KrpRemoteClient::connect(
        &format!("127.0.0.1:{port}"),
        "Mac",
        "macos",
        Some("654321".into()),
        None,
    )
    .await
    .unwrap();
    client.subscribe_stream(TARGET, 30).await.unwrap();
    client
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconnect_same_desktop_waits_for_old_stop_and_rejects_late_renewals() {
    let dir = std::env::temp_dir().join(format!("kuku-camera-{}", uuid::Uuid::new_v4()));
    let state = RemoteAppState::with_data_dir_headless_mcp(dir.clone());
    let grant = dir.join("test-grant.json");
    let (events, mut log) = tokio::sync::mpsc::unbounded_channel();
    let (allow_stop, wait) = mpsc::channel();
    let backend = Arc::new(StandbyHost {
        live: Mutex::new(None),
        stop_gate: Mutex::new(Some(wait)),
        busy_once: AtomicBool::new(false),
        events,
    });
    let (shutdown, rx) = watch::channel(false);
    let port = spawn_krp_host_server("127.0.0.1:0", backend.clone(), rx).unwrap();
    let first = connect(port).await;
    let old = track(&state, OLD, &first);
    let selection = Selection {
        device_id: "synthetic-only".into(),
        height: 720,
        remember: true,
    };
    mac::start(
        &state,
        old,
        first.clone(),
        "old".into(),
        Some(selection),
        Some(grant.clone()),
        None,
    )
    .await
    .unwrap();
    let start = log.recv().await.unwrap();
    assert_eq!(start.height, 720);
    assert_eq!(
        mac::renew(OLD, Some("old"), false, Some(&state)),
        Phase::Standby
    );
    close_window(OLD);
    state.standalone_windows.lock().unwrap().remove(OLD);
    let next = connect(port).await;
    // A user cancels a pending start before the previous window is gone.
    // Neither its registration nor a late stop should reach the new client.
    let canceled = mac::start(
        &state,
        track(&state, NEW, &next),
        next.clone(),
        "cancel".into(),
        None,
        Some(grant.clone()),
        None,
    );
    tokio::pin!(canceled);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut canceled)
            .await
            .is_err()
    );
    assert_eq!(mac::renew(NEW, Some("cancel"), true, None), Phase::Stopped);
    let desktop = track(&state, NEW, &next);
    let reconnect = mac::start(
        &state,
        desktop,
        next.clone(),
        "new".into(),
        None,
        Some(grant.clone()),
        None,
    );
    tokio::pin!(reconnect);
    // No new registration may reach the host before the first stop is acknowledged.
    let stop = tokio::time::timeout(Duration::from_secs(2), log.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stop, Control { height: 0, ..start });
    assert!(
        tokio::time::timeout(Duration::from_millis(120), &mut reconnect)
            .await
            .is_err()
    );
    assert!(log.try_recv().is_err());
    assert_eq!(
        mac::renew(OLD, Some("old"), false, Some(&state)),
        Phase::Stopped
    );
    // Even after acknowledging Stop, the receiver may need one more attempt.
    backend.busy_once.store(true, Ordering::SeqCst);
    allow_stop.send(()).unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), &mut canceled)
            .await
            .unwrap()
            .unwrap_err(),
        "camera_stopped"
    );
    tokio::time::timeout(Duration::from_secs(3), &mut reconnect)
        .await
        .unwrap()
        .unwrap();
    let new_start = log.recv().await.unwrap();
    assert_ne!(new_start.stream, start.stream);
    assert_eq!(new_start.height, 720);
    assert_eq!(log.recv().await.unwrap(), new_start);
    close_window(OLD);
    assert_eq!(mac::renew(NEW, Some("old"), true, None), Phase::Stopped);
    assert_eq!(
        mac::renew(NEW, Some("new"), false, Some(&state)),
        Phase::Standby
    );
    // Lose the old webview without a JS stop. Reuse the same KRP connection.
    state.standalone_windows.lock().unwrap().remove(NEW);
    let reopened = track(&state, OLD, &next);
    mac::start(
        &state,
        reopened,
        next.clone(),
        "third".into(),
        None,
        Some(grant.clone()),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        log.recv().await.unwrap(),
        Control {
            height: 0,
            ..new_start
        }
    );
    let third = log.recv().await.unwrap();
    assert_eq!(third.height, 720);
    assert_eq!(
        mac::renew(OLD, Some("third"), false, Some(&state)),
        Phase::Standby
    );
    // Switching Spaces pauses the local renderer, not the desktop subscription.
    // Stay hidden longer than both timeouts and repeat the foreground subscribe.
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_millis(650)).await;
        assert_eq!(
            mac::renew(OLD, Some("third"), false, Some(&state)),
            Phase::Standby
        );
    }
    next.subscribe_stream(TARGET, 30).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(log.try_recv().is_err());
    assert_eq!(
        mac::renew(OLD, Some("third"), false, Some(&state)),
        Phase::Standby
    );
    // A completely suspended webview still expires. Restoring on return must
    // use a new token and the saved grant, never revive the old reservation.
    let expired = tokio::time::timeout(Duration::from_secs(9), log.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(expired, Control { height: 0, ..third });
    assert_eq!(
        mac::renew(OLD, Some("third"), false, Some(&state)),
        Phase::Stopped
    );
    mac::start(
        &state,
        track(&state, OLD, &next),
        next.clone(),
        "resumed".into(),
        None,
        Some(grant.clone()),
        None,
    )
    .await
    .unwrap();
    let resumed = log.recv().await.unwrap();
    assert_ne!(resumed.stream, third.stream);
    assert_eq!(resumed.height, 720);
    assert_eq!(
        mac::renew(OLD, Some("third"), true, Some(&state)),
        Phase::Stopped
    );
    assert_eq!(
        mac::renew(OLD, Some("resumed"), false, Some(&state)),
        Phase::Standby
    );
    close_window(OLD);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), log.recv())
            .await
            .unwrap()
            .unwrap(),
        Control {
            height: 0,
            ..resumed
        }
    );
    assert!(grant.is_file());
    first.disconnect();
    next.disconnect();
    let _ = shutdown.send(true);
    let _ = std::fs::remove_dir_all(dir);
}
