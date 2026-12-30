//! A single, explicitly enabled virtual camera, bound to its controller,
//! desktop target and stream. No native or decode work runs on the KRP reader.
use kuku_remote::camera::{Control, Demand, Feedback, Frame, Watch};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use tokio::sync::{mpsc, oneshot};

#[cfg(windows)]
mod windows;

pub fn supported() -> bool {
    #[cfg(windows)]
    return windows::supported();
    #[cfg(not(windows))]
    false
}

#[cfg_attr(not(windows), allow(dead_code))]
struct AccessUnit {
    reader: u64,
    keyframe: bool,
    data: Vec<u8>,
}

struct Session {
    id: String,
    target: String,
    stream: u64,
    demand: Watch,
    reader: u64,
    seq: u32,
    need_key: bool,
    decoded: Arc<AtomicU64>,
    frames: mpsc::Sender<AccessUnit>,
    // Dropping this sender cancels the worker even if its input queue isn't empty.
    _cancel: oneshot::Sender<()>,
}

impl Session {
    fn push(&mut self, frame: Frame<'_>) -> Feedback {
        if self.frames.is_closed() || *self.demand.borrow() != Demand::Capture(frame.stream) {
            return Feedback::Stopped;
        }
        if self.reader != frame.stream {
            self.reader = frame.stream;
            self.seq = 0;
            self.need_key = true;
        }
        if frame.seq <= self.seq {
            return Feedback::Stopped;
        }
        self.need_key |= frame.seq != self.seq + 1;
        self.seq = frame.seq;
        if self.need_key && !frame.keyframe {
            return Feedback::Keyframe;
        }
        match self.frames.try_reserve() {
            Ok(slot) => {
                slot.send(AccessUnit {
                    reader: frame.stream,
                    keyframe: frame.keyframe,
                    data: frame.data.to_vec(),
                });
                self.need_key = false;
                if self.decoded.load(Ordering::Acquire) == frame.stream {
                    Feedback::Accepted
                } else {
                    Feedback::Starting
                }
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.need_key = true;
                Feedback::Keyframe
            }
            Err(_) => Feedback::Stopped,
        }
    }
}

struct State {
    allowed: bool,
    session: Option<Session>,
}

pub struct CameraUplink(Mutex<State>);

impl CameraUplink {
    pub fn new(allowed: bool) -> Self {
        Self(Mutex::new(State {
            allowed,
            session: None,
        }))
    }

    pub fn allowed(&self) -> bool {
        self.0.lock().is_ok_and(|s| s.allowed)
    }

    pub fn active(&self) -> bool {
        self.0.lock().is_ok_and(|s| {
            s.session.as_ref().is_some_and(|v| {
                !v.frames.is_closed()
                    && v.reader != 0
                    && v.decoded.load(Ordering::Acquire) == v.reader
                    && *v.demand.borrow() == Demand::Capture(v.reader)
            })
        })
    }

    pub fn set_allowed(&self, allowed: bool) {
        if let Ok(mut state) = self.0.lock() {
            state.allowed = allowed;
            if !allowed {
                state.session = None;
            }
        }
    }

    pub fn stop(&self, controller: Option<&str>) {
        if let Ok(mut state) = self.0.lock()
            && state
                .session
                .as_ref()
                .is_some_and(|s| controller.is_none_or(|id| id == s.id))
        {
            state.session = None;
        }
    }

    pub fn control(&self, id: &str, target: &str, cmd: Control) -> Result<Option<Watch>, String> {
        if !cmd.valid() {
            return Err("camera_invalid".into());
        }
        if cmd.height == 0 {
            let mut state = self.0.lock().map_err(|_| "camera_failed")?;
            if state
                .session
                .as_ref()
                .is_some_and(|s| s.id == id && s.target == target && s.stream == cmd.stream)
            {
                state.session = None;
            }
            return Ok(None);
        }
        if !self.allowed() {
            return Err("camera_disabled".into());
        }
        #[cfg(not(windows))]
        return Err("camera_unsupported".into());
        #[cfg(windows)]
        {
            if !supported() {
                return Err("camera_unsupported".into());
            }
            let (tx, rx) = mpsc::channel(4);
            let (requests, demand) = tokio::sync::watch::channel(Demand::Standby);
            let decoded = Arc::new(AtomicU64::new(0));
            let (cancel, stop) = oneshot::channel();
            let (ready, result) = std::sync::mpsc::sync_channel(1);
            {
                let mut state = self.0.lock().map_err(|_| "camera_failed")?;
                if !state.allowed {
                    return Err("camera_disabled".into());
                }
                if state
                    .session
                    .as_ref()
                    .is_some_and(|s| !s.frames.is_closed())
                {
                    return Err("camera_busy".into());
                }
                state.session = Some(Session {
                    id: id.to_owned(),
                    target: target.to_owned(),
                    stream: cmd.stream,
                    demand: demand.clone(),
                    reader: 0,
                    seq: 0,
                    need_key: true,
                    decoded: decoded.clone(),
                    frames: tx,
                    _cancel: cancel,
                });
            }
            let started = std::thread::Builder::new()
                .name("kuku-vcam".into())
                .spawn(move || {
                    if let Err(e) = windows::run(cmd.height, rx, stop, ready, decoded, requests) {
                        tracing::warn!("virtual camera stopped: {e}");
                    }
                })
                .is_ok()
                && result
                    .recv_timeout(std::time::Duration::from_secs(6))
                    .is_ok();
            if started
                && self.0.lock().is_ok_and(|s| {
                    s.session.as_ref().is_some_and(|v| {
                        v.id == id && v.stream == cmd.stream && !v.frames.is_closed()
                    })
                })
            {
                Ok(Some(demand))
            } else {
                self.control(id, target, Control { height: 0, ..cmd })?;
                Err("camera_failed".into())
            }
        }
    }

    pub fn frame(&self, id: &str, target: &str, frame: Frame<'_>) -> Feedback {
        let Ok(mut state) = self.0.lock() else {
            return Feedback::Stopped;
        };
        if !state.allowed {
            return Feedback::Stopped;
        }
        match &mut state.session {
            Some(session) if session.id == id && session.target == target => session.push(frame),
            _ => Feedback::Stopped,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exclusive_owner_revocation_and_backpressure() {
        let manager = CameraUplink::new(false);
        let cmd = Control {
            height: 720,
            stream: 42,
        };
        assert_eq!(
            manager.control("a", "primary", cmd).unwrap_err(),
            "camera_disabled"
        );
        manager.set_allowed(true);
        let (tx, mut rx) = mpsc::channel(1);
        let (cancel, mut stopped) = oneshot::channel();
        let decoded = Arc::new(AtomicU64::new(0));
        let (requests, demand) = tokio::sync::watch::channel(Demand::Standby);
        manager.0.lock().unwrap().session = Some(Session {
            id: "a".into(),
            target: "primary".into(),
            stream: 42,
            demand,
            reader: 0,
            seq: 0,
            need_key: true,
            decoded: decoded.clone(),
            frames: tx,
            _cancel: cancel,
        });
        let mut f = Frame {
            stream: 121,
            seq: 1,
            keyframe: true,
            data: &[0, 0, 0, 1, 0x65],
        };
        assert!(!manager.active());
        assert_eq!(manager.frame("a", "primary", f), Feedback::Stopped);
        assert!(rx.try_recv().is_err());
        requests.send_replace(Demand::Capture(121));
        assert_eq!(manager.frame("b", "primary", f), Feedback::Stopped);
        assert_eq!(manager.frame("a", "other", f), Feedback::Stopped);
        assert_eq!(manager.frame("a", "primary", f), Feedback::Starting);
        decoded.store(f.stream, Ordering::Release);
        f.seq += 1;
        assert_eq!(manager.frame("a", "primary", f), Feedback::Keyframe);
        let first = rx.try_recv().unwrap();
        assert_eq!(first.reader, 121);
        assert!(first.keyframe);
        assert_eq!(first.data, f.data);
        f.seq += 1;
        f.keyframe = false;
        assert_eq!(manager.frame("a", "primary", f), Feedback::Keyframe);
        f.seq += 1;
        f.keyframe = true;
        assert_eq!(manager.frame("a", "primary", f), Feedback::Accepted);
        manager.stop(Some("b"));
        manager
            .control(
                "a",
                "primary",
                Control {
                    stream: 1,
                    height: 0,
                },
            )
            .unwrap();
        assert!(manager.active());
        requests.send_replace(Demand::Standby);
        assert!(!manager.active());
        assert_eq!(manager.frame("a", "primary", f), Feedback::Stopped);
        rx.try_recv().unwrap();
        requests.send_replace(Demand::Capture(122));
        assert_eq!(manager.frame("a", "primary", f), Feedback::Stopped);
        f.stream = 122;
        f.seq = 1;
        f.keyframe = false;
        assert_eq!(manager.frame("a", "primary", f), Feedback::Keyframe);
        f.seq += 1;
        f.keyframe = true;
        // A delayed decoder reset for 121 must not confirm 122's first frame.
        assert_eq!(manager.frame("a", "primary", f), Feedback::Starting);
        assert!(!manager.active());
        assert_eq!(rx.try_recv().unwrap().reader, 122);
        decoded.store(122, Ordering::Release);
        assert!(manager.active());
        manager.set_allowed(false);
        assert!(!manager.active());
        assert_eq!(manager.frame("a", "primary", f), Feedback::Stopped);
        assert!(matches!(
            stopped.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
    }
}
