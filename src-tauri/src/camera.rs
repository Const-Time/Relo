//! The selected camera belongs to one window and one client connection.
//! An explicit renewal from that window is required, even after a webview crash.
use crate::RemoteAppState;
use tauri::State;

#[cfg(all(test, target_os = "macos"))]
mod reconnect_tests;

#[tauri::command]
pub fn set_host_allow_camera_uplink(
    allow: bool,
    state: State<'_, RemoteAppState>,
) -> Result<(), String> {
    #[cfg(all(feature = "role-agent", windows))]
    {
        if allow && !kuku_remote_backend::camera_uplink::supported() {
            return Err("camera_unsupported".into());
        }
        state.agent_backend.set_allow_camera_uplink(allow);
        Ok(())
    }
    #[cfg(not(all(feature = "role-agent", windows)))]
    {
        let _ = (allow, state);
        Err("camera_unsupported".into())
    }
}

#[tauri::command]
pub async fn list_uplink_cameras() -> Result<serde_json::Value, String> {
    #[cfg(target_os = "macos")]
    return tokio::task::spawn_blocking(mac::list)
        .await
        .map_err(|e| e.to_string())?;
    #[cfg(not(target_os = "macos"))]
    Err("camera_unsupported".into())
}

#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Selection {
    device_id: String,
    height: u32,
    remember: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    #[cfg(target_os = "macos")]
    Standby,
    #[cfg(target_os = "macos")]
    Waking,
    #[cfg(target_os = "macos")]
    Live,
    #[cfg(target_os = "macos")]
    Recovering,
    #[cfg(target_os = "macos")]
    Failed,
    Stopped,
}

// None means the current peer has no verified, pinned identity. Never use a
// display name, host id alone, or a credential supplied by the webview.
#[tauri::command]
pub fn camera_uplink_preference(
    state: State<'_, RemoteAppState>,
    host_id: String,
    target_id: String,
    forget: bool,
) -> Result<Option<bool>, String> {
    #[cfg(target_os = "macos")]
    {
        let client = crate::get_client(&state, &host_id)?;
        let Some(path) = mac::preference_path(&state.data_dir, &client, &host_id, &target_id)
        else {
            return Ok(None);
        };
        if forget {
            mac::forget(&path)?;
        }
        Ok(Some(path.is_file()))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (state, host_id, target_id, forget);
        Ok(None)
    }
}

#[tauri::command]
pub async fn start_camera_uplink(
    window: tauri::WebviewWindow,
    state: State<'_, RemoteAppState>,
    host_id: String,
    target_id: String,
    selection: Option<Selection>,
    request: String,
) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let client = crate::get_client(&state, &host_id)?;
        let path = mac::preference_path(&state.data_dir, &client, &host_id, &target_id);
        let desktop = mac::Desktop::new(window.label(), host_id, target_id, &client);
        mac::start(
            &state,
            desktop,
            client,
            request,
            selection,
            path,
            Some(window),
        )
        .await
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (window, state, host_id, target_id, selection, request);
        Err("camera_unsupported".into())
    }
}

#[tauri::command]
pub fn update_camera_uplink(
    window: tauri::Window,
    state: State<'_, RemoteAppState>,
    request: String,
    stop: bool,
) -> Phase {
    #[cfg(target_os = "macos")]
    return mac::renew(window.label(), Some(&request), stop, Some(&state));
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (window, state, request, stop);
        Phase::Stopped
    }
}

#[cfg(target_os = "macos")]
pub fn close_window(label: &str) {
    mac::renew(label, None, true, None);
}

#[cfg(target_os = "macos")]
mod mac {
    use super::{Phase, RemoteAppState, Selection};
    use kuku_remote::{
        KrpRemoteClient,
        camera::{Control, MAX_FRAME, SendState},
    };
    use sha2::{Digest, Sha256};
    use std::{
        ffi::{CStr, CString, c_char, c_void},
        sync::{Arc, Mutex, Weak},
        time::{Duration, Instant},
    };
    use std::{
        fs,
        future::Future,
        io::Write,
        os::unix::fs::OpenOptionsExt,
        path::{Path, PathBuf},
    };

    unsafe extern "C" {
        fn kr_camera_webview_active(view: *mut c_void, token: u64, active: bool);
        fn kr_camera_authorized() -> bool;
        fn kr_camera_list() -> *mut c_char;
        fn kr_camera_free(s: *mut c_char);
        fn kr_camera_open(device: *const c_char, height: i32) -> *mut c_void;
        fn kr_camera_read(
            camera: *mut c_void,
            dest: *mut u8,
            cap: usize,
            key: *mut bool,
            feedback: i32,
        ) -> i32;
        fn kr_camera_close(camera: *mut c_void);
    }

    pub(super) fn list() -> Result<serde_json::Value, String> {
        let json = unsafe { kr_camera_list() };
        if json.is_null() {
            return Err("camera_permission".into());
        }
        let devices = serde_json::from_slice(unsafe { CStr::from_ptr(json) }.to_bytes());
        unsafe { kr_camera_free(json) };
        devices.map_err(|e| e.to_string())
    }

    struct Capture(*mut c_void);
    impl Drop for Capture {
        fn drop(&mut self) {
            unsafe { kr_camera_close(self.0) }
        }
    }

    // Keep the webview's own renewals running. Never replace them with a
    // native heartbeat: a crashed webview must still expire after six seconds.
    struct WindowScheduling(tauri::WebviewWindow, u64);
    impl WindowScheduling {
        fn new(window: tauri::WebviewWindow, owner: &Arc<Reservation>) -> Self {
            let token = owner.0;
            let owner = Arc::downgrade(owner);
            let _ = window.with_webview(move |view| {
                if owner.upgrade().is_some_and(|v| v.active()) {
                    unsafe { kr_camera_webview_active(view.inner(), token, true) };
                }
            });
            Self(window, token)
        }
    }
    impl Drop for WindowScheduling {
        fn drop(&mut self) {
            let token = self.1;
            let _ = self.0.with_webview(move |view| unsafe {
                kr_camera_webview_active(view.inner(), token, false)
            });
        }
    }

    pub(super) fn preference_path(
        root: &Path,
        client: &KrpRemoteClient,
        host: &str,
        target: &str,
    ) -> Option<PathBuf> {
        let key = crate::commands::verified_host_identity(client, host)?;
        Some(grant_path(root, host, &key, target))
    }

    fn grant_path(root: &Path, host: &str, key: &str, target: &str) -> PathBuf {
        let scope = serde_json::to_vec(&(host, key, target)).expect("serialize strings");
        let name = format!("{:x}.json", Sha256::digest(scope));
        root.join("camera-grants").join(name)
    }

    pub(super) fn forget(path: &Path) -> Result<(), String> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err("camera_preference".into()),
        }
    }

    fn save(path: &Path, selection: &Selection) -> std::io::Result<()> {
        fs::create_dir_all(path.parent().unwrap())?;
        let tmp = path.with_extension(format!("{:016x}.tmp", rand::random::<u64>()));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let result = file
            .write_all(&serde_json::to_vec(selection)?)
            .and_then(|()| fs::rename(&tmp, path));
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }

    fn restore(path: Option<&Path>) -> Result<Selection, String> {
        path.and_then(|p| fs::read(p).ok())
            .and_then(|bytes| serde_json::from_slice::<Selection>(&bytes).ok())
            .filter(|s| s.remember)
            .ok_or_else(|| "camera_preference".into())
    }

    pub(super) struct Desktop {
        label: String,
        host: String,
        target: String,
        peer: Weak<KrpRemoteClient>,
    }

    impl Desktop {
        pub(super) fn new(
            label: &str,
            host: String,
            target: String,
            client: &Arc<KrpRemoteClient>,
        ) -> Self {
            Self {
                label: label.to_owned(),
                host,
                target,
                peer: Arc::downgrade(client),
            }
        }

        // A hidden, closing webview can still deliver its timer and IPC events.
        // The window, desktop and actual connection must all still be current.
        fn current(&self, state: &RemoteAppState) -> bool {
            if !state.clients.lock().is_ok_and(|clients| {
                clients.get(&self.host).is_some_and(|client| {
                    client.is_connected() && self.peer.as_ptr() == Arc::as_ptr(client)
                })
            }) {
                return false;
            }
            if crate::is_stage_remote_window_label(&self.label) {
                return state.standalone_windows.lock().is_ok_and(|windows| {
                    windows.get(&self.label).is_some_and(|window| {
                        window.host_id == self.host && window.target_id == self.target
                    })
                });
            }
            state
                .active_window_streams
                .lock()
                .is_ok_and(|streams| streams.get(&self.label) == Some(&self.host))
        }
    }

    struct Owner {
        desktop: Desktop,
        request: String,
        stream: u64,
        expires: Instant,
        phase: Phase,
    }
    static OWNER: Mutex<Option<Owner>> = Mutex::new(None);
    // The UI may reserve a new lease immediately after stop, but the two KRP
    // registrations and their native capture workers must never overlap.
    static SESSION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    const LEASE: Duration = Duration::from_secs(6);

    impl Owner {
        fn claim(
            self,
            slot: &mut Option<Self>,
            current: impl Fn(&Desktop) -> bool,
        ) -> Result<(), String> {
            if !current(&self.desktop) {
                return Err("camera_requires_encrypted_desktop".into());
            }
            if let Some(old) = slot.as_ref()
                && old.active()
                && current(&old.desktop)
            {
                return Err(if old.desktop.host == self.desktop.host
                    && old.desktop.target == self.desktop.target
                {
                    "camera_busy_reconnect"
                } else {
                    "camera_busy_local"
                }
                .into());
            }
            *slot = Some(self);
            Ok(())
        }

        fn active(&self) -> bool {
            self.phase != Phase::Stopped && Instant::now() < self.expires
        }

        fn renew(&mut self, label: &str, request: Option<&str>, stop: bool) -> Phase {
            if label != self.desktop.label
                || request.is_some_and(|r| r != self.request)
                || !self.active()
            {
                return Phase::Stopped;
            }
            if stop {
                self.phase = Phase::Stopped;
            } else {
                self.expires = Instant::now() + LEASE;
            }
            self.phase
        }
    }

    pub(super) fn renew(
        label: &str,
        request: Option<&str>,
        stop: bool,
        state: Option<&RemoteAppState>,
    ) -> Phase {
        OWNER
            .lock()
            .ok()
            .and_then(|mut g| {
                g.as_mut().map(|owner| {
                    let stop = stop || state.is_none_or(|s| !owner.desktop.current(s));
                    owner.renew(label, request, stop)
                })
            })
            .unwrap_or(Phase::Stopped)
    }

    struct Reservation(u64);
    impl Reservation {
        fn ensure_active(&self) -> Result<(), String> {
            self.active()
                .then_some(())
                .ok_or_else(|| "camera_stopped".into())
        }

        fn active(&self) -> bool {
            OWNER
                .lock()
                .is_ok_and(|g| g.as_ref().is_some_and(|o| o.stream == self.0 && o.active()))
        }

        fn phase(&self, phase: Phase) {
            if let Ok(mut guard) = OWNER.lock()
                && let Some(o) = guard.as_mut()
                && o.stream == self.0
                && o.active()
            {
                o.phase = phase;
            }
        }

        fn check(&self, client: &KrpRemoteClient) -> Result<Option<u64>, String> {
            self.ensure_active()?;
            client.camera_requested(self.0)
        }
    }
    impl Drop for Reservation {
        fn drop(&mut self) {
            if let Ok(mut guard) = OWNER.lock()
                && guard.as_ref().is_some_and(|o| o.stream == self.0)
            {
                *guard = None;
            }
        }
    }

    fn retry_delay(failures: u32) -> Duration {
        Duration::from_millis((500 << failures.min(5)).min(15_000))
    }

    // No discovery, AVFoundation session, encoder or blocking thread while idle.
    // Keep checking the lease and demand during backoff. An interrupted phone
    // can return while Windows still has the very same preview open.
    async fn supervise<F: Future<Output = Result<(), String>>>(
        mut requested: impl FnMut() -> Result<Option<u64>, String>,
        mut phase: impl FnMut(Phase),
        mut capture: impl FnMut(u64) -> F,
    ) {
        let mut attempted = None;
        let mut retry_at = None;
        let mut failures = 0;
        let mut previous = None;
        while let Ok(next) = requested() {
            if next != attempted {
                retry_at = None;
                failures = 0;
                attempted = None;
            }
            let status = match next {
                None => Phase::Standby,
                Some(_) if retry_at.is_some() => Phase::Recovering,
                Some(_) if attempted == next => Phase::Failed,
                Some(_) => Phase::Waking,
            };
            if previous != Some(status) {
                phase(status);
                previous = Some(status);
            }
            if let Some(id) = next
                && (attempted != next || retry_at.is_some_and(|at| Instant::now() >= at))
            {
                attempted = next;
                let start = Instant::now();
                let result = capture(id).await;
                // The capture thread may have reported Live in the meantime.
                previous = None;
                retry_at = None;
                match result {
                    Err(reason) if reason == "camera_open" => {
                        if start.elapsed() >= Duration::from_secs(30) {
                            failures = 0;
                        }
                        let delay = retry_delay(failures);
                        retry_at = Some(Instant::now() + delay);
                        if failures == 0 {
                            kuku_proto::record_diag(
                                kuku_proto::DiagLevel::Info,
                                "camera.uplink",
                                "capture interrupted, waiting for renewed demand",
                            );
                        }
                        failures = (failures + 1).min(5);
                    }
                    Err(reason) if reason == "camera_stopped" && requested() == Ok(next) => {
                        // An unacknowledged sender cannot be reused. Release
                        // this registration before the UI restores its grant.
                        break;
                    }
                    _ => {}
                }
                continue;
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    }

    fn capture(
        owner: &Reservation,
        client: &KrpRemoteClient,
        device: &CStr,
        height: u32,
        reader: u64,
    ) -> Result<(), String> {
        if owner.check(client)? != Some(reader) {
            return Ok(());
        }
        client.begin_camera_capture(owner.0, reader)?;
        let handle = unsafe { kr_camera_open(device.as_ptr(), height as i32) };
        if handle.is_null() {
            if !unsafe { kr_camera_authorized() } {
                return Err("camera_permission".into());
            }
            return Err("camera_open".into());
        }
        let capture = Capture(handle);
        let mut bytes = vec![0u8; MAX_FRAME];
        let mut last_frame = Instant::now();
        let started = last_frame;
        let mut feedback = 0;
        let mut confirmed = false;
        while owner.check(client)? == Some(reader) {
            let mut key = false;
            let len = unsafe {
                kr_camera_read(
                    capture.0,
                    bytes.as_mut_ptr(),
                    bytes.len(),
                    &mut key,
                    feedback,
                )
            };
            feedback = 0;
            if len < 0
                || last_frame.elapsed() > Duration::from_secs(6)
                || (!confirmed && started.elapsed() > Duration::from_secs(12))
            {
                return Err("camera_open".into());
            }
            if len == 0 {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            if owner.check(client)? != Some(reader) {
                break;
            }
            last_frame = Instant::now();
            match client.send_camera_frame(reader, &bytes[..len as usize], key)? {
                SendState::Ready => {}
                SendState::ForceKeyframe => feedback = 1,
                SendState::Backpressure => feedback = 2,
            }
            if !confirmed && client.camera_confirmed(reader) {
                confirmed = true;
                owner.phase(Phase::Live);
            }
        }
        Ok(())
    }

    // A fresh connection may reach Windows before it has retired the previous
    // connection. Retry only its busy response, never a rejection of permission.
    async fn arm_when_available<F: Future<Output = Result<(), String>>>(
        active: impl Fn() -> Result<(), String>,
        mut arm: impl FnMut() -> F,
        delays: &[Duration],
    ) -> Result<(), String> {
        let mut delays = delays.iter();
        loop {
            active()?;
            match arm().await {
                Err(reason) if reason == "camera_busy" => {
                    let Some(delay) = delays.next() else {
                        return Err("camera_busy_remote".into());
                    };
                    tokio::time::sleep(*delay).await;
                }
                result => return result,
            }
        }
    }

    pub(super) async fn start(
        state: &RemoteAppState,
        desktop: Desktop,
        client: Arc<KrpRemoteClient>,
        request: String,
        supplied: Option<Selection>,
        path: Option<PathBuf>,
        window: Option<tauri::WebviewWindow>,
    ) -> Result<(), String> {
        let manual = supplied.is_some();
        let selection = match supplied {
            Some(s) => s,
            None => restore(path.as_deref())?,
        };
        if selection.remember && path.is_none() {
            return Err("camera_preference".into());
        }
        let height = selection.height;
        let control = Control {
            stream: rand::random::<u64>().max(1),
            height,
        };
        if !control.valid()
            || height == 0
            || selection.device_id.is_empty()
            || request.is_empty()
            || request.len() > 128
            || desktop.target.is_empty()
        {
            return Err("camera_invalid".into());
        }
        let device = CString::new(selection.device_id.as_str()).map_err(|_| "camera_invalid")?;
        let target = desktop.target.clone();
        let reservation = {
            let mut slot = OWNER.lock().map_err(|_| "camera_stopped")?;
            Owner {
                desktop,
                request,
                stream: control.stream,
                expires: Instant::now() + LEASE,
                phase: Phase::Standby,
            }
            .claim(&mut slot, |d| d.current(state))?;
            Arc::new(Reservation(control.stream))
        };
        let (ready, started) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let scheduling = window.map(|w| WindowScheduling::new(w, &reservation));
            let Ok(_session) = tokio::time::timeout(Duration::from_secs(10), SESSION.lock()).await
            else {
                let _ = ready.send(Err("camera_releasing".into()));
                return;
            };
            if !reservation.active() || ready.is_closed() {
                let _ = ready.send(Err("camera_stopped".into()));
                return;
            }
            let armed = async {
                arm_when_available(
                    || {
                        reservation.ensure_active()?;
                        if !manual && restore(path.as_deref())? != selection {
                            return Err("camera_preference".into());
                        }
                        Ok(())
                    },
                    || client.camera_control(&target, control),
                    &[200, 400, 800, 1200, 1600, 2000].map(Duration::from_millis),
                )
                .await?;
                reservation.check(&client)?;
                if manual && let Some(path) = path.as_deref() {
                    if selection.remember {
                        save(path, &selection).map_err(|_| "camera_preference")?;
                    } else {
                        forget(path)?;
                    }
                }
                Ok::<(), String>(())
            }
            .await;
            let success = armed.is_ok();
            if ready.send(armed).is_ok() && success {
                supervise(
                    || reservation.check(&client),
                    |phase| reservation.phase(phase),
                    |reader| {
                        let active = Arc::clone(&reservation);
                        let peer = Arc::clone(&client);
                        let device = device.clone();
                        async move {
                            tokio::task::spawn_blocking(move || {
                                capture(&active, &peer, &device, height, reader)
                            })
                            .await
                            .unwrap_or_else(|_| Err("camera_failed".into()))
                        }
                    },
                )
                .await;
            }
            drop(scheduling);
            drop(reservation);
            // Keep _session until the matching stop reply. A new lease may be
            // pending in OWNER, but cannot race this stop on either endpoint.
            let _ = client
                .camera_control(
                    &target,
                    Control {
                        height: 0,
                        ..control
                    },
                )
                .await;
        });
        started.await.map_err(|_| "camera_stopped".to_owned())?
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[tokio::test]
        async fn standby_never_opens_and_permission_failures_never_retry_the_same_reader() {
            let mut events = [
                None,
                None,
                Some(11),
                None,
                Some(12),
                Some(13),
                Some(13),
                Some(13),
                None,
                Some(14),
                None,
            ]
            .into_iter();
            let mut phases = Vec::new();
            let mut opened = Vec::new();
            supervise(
                || events.next().ok_or_else(|| "disconnected".into()),
                |phase| phases.push(phase),
                |reader| {
                    opened.push(reader);
                    std::future::ready(Err("camera_permission".into()))
                },
            )
            .await;
            assert_eq!(opened, [11, 12, 13, 14]);
            use Phase::*;
            assert_eq!(
                phases,
                [
                    Standby, Waking, Standby, Waking, Waking, Failed, Standby, Waking, Standby
                ]
            );
        }

        #[tokio::test]
        async fn a_continuous_reader_can_recover_after_a_capture_interruption() {
            let opens = std::cell::Cell::new(0);
            let mut phases = Vec::new();
            let run = supervise(
                || {
                    if opens.get() == 2 {
                        Err("camera_stopped".into())
                    } else {
                        Ok(Some(17))
                    }
                },
                |phase| phases.push(phase),
                |reader| {
                    assert_eq!(reader, 17);
                    opens.set(opens.get() + 1);
                    std::future::ready(Err("camera_open".into()))
                },
            );
            let started = Instant::now();
            tokio::time::timeout(Duration::from_secs(3), run)
                .await
                .unwrap();
            assert!(started.elapsed() >= Duration::from_millis(500));
            assert_eq!(phases, [Phase::Waking, Phase::Recovering]);
            assert_eq!(opens.get(), 2);
            assert_eq!(retry_delay(1), Duration::from_secs(1));
            assert_eq!(retry_delay(50), Duration::from_secs(15));
        }

        #[tokio::test]
        async fn stopping_or_changing_readers_during_backoff_cancels_the_retry() {
            let mut events = [Some(11), Some(11), None, None, Some(12), Some(12)].into_iter();
            let mut phases = Vec::new();
            let mut opened = Vec::new();
            supervise(
                || events.next().ok_or_else(|| "camera_stopped".into()),
                |phase| phases.push(phase),
                |reader| {
                    opened.push(reader);
                    std::future::ready(Err("camera_open".into()))
                },
            )
            .await;
            assert_eq!(opened, [11, 12]);
            use Phase::*;
            assert_eq!(phases, [Waking, Recovering, Standby, Waking, Recovering]);
        }

        fn owner(label: &str, stream: u64) -> Owner {
            Owner {
                request: format!("request-{stream}"),
                desktop: Desktop {
                    label: label.into(),
                    host: "host".into(),
                    target: "primary".into(),
                    peer: Weak::new(),
                },
                stream,
                expires: Instant::now() + LEASE,
                phase: Phase::Standby,
            }
        }

        #[test]
        fn reconnect_can_claim_a_stopped_expired_or_untracked_window_before_drop() {
            for cause in ["stop", "expired", "untracked"] {
                let mut old = owner("old", 1);
                match cause {
                    "stop" => {
                        old.renew("old", None, true);
                    }
                    "expired" => old.expires = Instant::now(),
                    _ => {}
                }
                let mut slot = Some(old);
                owner("new", 2)
                    .claim(&mut slot, |d| cause != "untracked" || d.label != "old")
                    .unwrap();
                let new = slot.as_mut().unwrap();
                assert_eq!(new.renew("old", None, true), Phase::Stopped);
                assert_eq!(new.renew("new", Some("request-1"), true), Phase::Stopped);
                assert!(new.active());
                assert_eq!(new.stream, 2);
            }
        }

        #[test]
        fn a_late_start_or_another_desktop_never_preempts_a_valid_lease() {
            let mut slot = Some(owner("current", 1));
            assert_eq!(
                owner("gone", 2)
                    .claim(&mut slot, |d| d.label != "gone")
                    .unwrap_err(),
                "camera_requires_encrypted_desktop"
            );
            assert_eq!(
                owner("next", 3).claim(&mut slot, |_| true).unwrap_err(),
                "camera_busy_reconnect"
            );
            for phase in [Phase::Standby, Phase::Waking, Phase::Live] {
                slot.as_mut().unwrap().phase = phase;
                let mut other = owner("other", 4);
                other.desktop.host = "other-host".into();
                assert_eq!(
                    other.claim(&mut slot, |_| true).unwrap_err(),
                    "camera_busy_local"
                );
                assert_eq!(slot.as_ref().unwrap().stream, 1);
            }
        }

        #[tokio::test]
        async fn only_transient_receiver_contention_retries_and_cancel_is_final() {
            use std::cell::Cell;
            for (reason, expected, attempts) in [
                ("camera_busy", "camera_busy_remote", 3),
                ("camera_disabled", "camera_disabled", 1),
                ("camera_failed", "camera_failed", 1),
                ("cancel", "camera_stopped", 1),
            ] {
                let count = Cell::new(0);
                let result = arm_when_available(
                    || {
                        if reason == "cancel" && count.get() > 0 {
                            Err("camera_stopped".to_owned())
                        } else {
                            Ok(())
                        }
                    },
                    || {
                        count.set(count.get() + 1);
                        let result = if reason == "cancel" {
                            "camera_busy"
                        } else {
                            reason
                        };
                        std::future::ready(Err(result.to_owned()))
                    },
                    &[Duration::ZERO; 2],
                )
                .await;
                assert_eq!(result.unwrap_err(), expected);
                assert_eq!(count.get(), attempts);
            }
        }

        #[test]
        fn only_the_owning_window_can_renew_and_stops_are_final() {
            let mut owner = owner("desktop", 1);
            owner.request = "request".into();
            let start = owner.expires;
            assert_eq!(owner.renew("other", Some("request"), false), Phase::Stopped);
            assert_eq!(owner.renew("desktop", Some("old"), true), Phase::Stopped);
            assert_eq!(owner.expires, start);
            assert_eq!(
                owner.renew("desktop", Some("request"), false),
                Phase::Standby
            );
            owner.phase = Phase::Live;
            assert_eq!(owner.renew("desktop", None, true), Phase::Stopped);
            assert!(!owner.active());
            assert_eq!(
                owner.renew("desktop", Some("request"), false),
                Phase::Stopped
            );
            owner.phase = Phase::Live;
            owner.expires = Instant::now() - Duration::from_secs(1);
            assert_eq!(
                owner.renew("desktop", Some("request"), false),
                Phase::Stopped
            );
            assert!(!owner.active());
        }

        #[test]
        fn remembered_device_is_private_scoped_and_revocable() {
            use std::os::unix::fs::PermissionsExt;
            let root = std::env::temp_dir().join(format!("kuku-grant-{:x}", rand::random::<u64>()));
            let path = grant_path(&root, "host", "key", "primary");
            assert!(restore(None).is_err());
            assert!(restore(Some(&path)).is_err());
            let mut choice = Selection {
                device_id: "phone".into(),
                height: 720,
                remember: true,
            };
            save(&path, &choice).unwrap();
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            let restored = restore(Some(&path)).unwrap();
            assert_eq!(
                (restored.device_id.as_str(), restored.height),
                ("phone", 720)
            );
            for other in [
                grant_path(&root, "another", "key", "primary"),
                grant_path(&root, "host", "changed", "primary"),
                grant_path(&root, "host", "key", "other"),
            ] {
                assert!(restore(Some(&other)).is_err());
            }
            choice.remember = false;
            save(&path, &choice).unwrap();
            assert!(restore(Some(&path)).is_err());
            fs::write(&path, b"{}").unwrap();
            assert!(restore(Some(&path)).is_err());
            forget(&path).unwrap();
            forget(&path).unwrap();
            assert!(!path.exists());
            fs::remove_dir_all(root).unwrap();
        }
    }
}
