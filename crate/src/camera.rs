//! Camera uplink v2. The RPC arms a virtual camera for one subscribed desktop.
//! Only a live reader request authorizes capture. Reader ids are never reused.
use kuku_proto::KrpBinaryExtPacket;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

pub const SCHEMA: &str = "krp.camera.h264.v2";
pub const DEMAND: u16 = 0x0303;
pub const HEARTBEAT: Duration = Duration::from_secs(2);
pub const FRAME: u16 = 0x0301;
pub const ACK: u16 = 0x0302;
pub const MAX_FRAME: usize = 1024 * 1024;
pub const FPS: u32 = 24;
const HEADER: usize = 13; // LE u64 stream, LE u32 sequence, u8 keyframe (or ACK status)
const WINDOW: u32 = 4;

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Control {
    pub stream: u64,
    /// 720 or 1080, zero stops the matching stream.
    pub height: u32,
}

impl Control {
    pub fn valid(self) -> bool {
        self.stream != 0 && matches!(self.height, 0 | 720 | 1080)
    }
}

/// A Windows reader owns a separate frame sequence, decoder and capture id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Demand {
    Standby,
    Capture(u64),
    Closed,
}

pub type Watch = tokio::sync::watch::Receiver<Demand>;

impl Demand {
    pub(crate) fn packet(self, arm: u64) -> Option<Vec<u8>> {
        let (flag, id) = match self {
            Self::Standby => (0, 0),
            Self::Capture(0) => return None,
            Self::Capture(id) => (1, id),
            Self::Closed => (2, 0),
        };
        let mut payload = arm.to_le_bytes().to_vec();
        payload.push(flag);
        payload.extend_from_slice(&id.to_le_bytes());
        KrpBinaryExtPacket {
            flags: 0,
            ext_id: DEMAND,
            payload,
        }
        .encode()
        .ok()
    }

    fn decode(data: &[u8]) -> Option<(u64, Self)> {
        let arm = u64::from_le_bytes(data.get(..8)?.try_into().ok()?);
        let id = u64::from_le_bytes(data.get(9..)?.try_into().ok()?);
        let demand = match (data[8], id) {
            (0, 0) => Self::Standby,
            (1, 1..) => Self::Capture(id),
            (2, 0) => Self::Closed,
            _ => return None,
        };
        (arm != 0).then_some((arm, demand))
    }
}

/// Register before sending the RPC. The first demand notification can precede
/// the RPC result. A heartbeat refreshes the lease without resetting the encoder.
pub(crate) struct Uplink {
    pub arm: u64,
    pub sender: Option<Sender>,
    last_notice: Instant,
    closed: bool,
}

impl Uplink {
    pub fn new(arm: u64) -> Self {
        Self {
            arm,
            sender: None,
            last_notice: Instant::now(),
            closed: false,
        }
    }

    pub fn receive(&mut self, ext_id: u16, bytes: &[u8]) {
        if self.closed || self.last_notice.elapsed() >= HEARTBEAT * 3 {
            self.closed = true;
            self.sender = None;
            return;
        }
        if ext_id == ACK {
            if let Some(sender) = self.sender.as_mut() {
                sender.feedback(bytes);
            }
            return;
        }
        if ext_id != DEMAND {
            return;
        }
        let Some((arm, demand)) = Demand::decode(bytes) else {
            return;
        };
        if self.arm != arm {
            return;
        }
        self.last_notice = Instant::now();
        match demand {
            Demand::Standby => self.sender = None,
            Demand::Capture(id) => {
                if self.sender.as_ref().is_none_or(|s| !s.matches(id)) {
                    self.sender = Some(Sender::new(id));
                }
            }
            Demand::Closed => {
                self.closed = true;
                self.sender = None;
            }
        }
    }

    pub fn requested(&self) -> Result<Option<u64>, String> {
        if self.closed || self.last_notice.elapsed() >= HEARTBEAT * 3 {
            return Err("camera_stopped".into());
        }
        Ok(self
            .sender
            .as_ref()
            .filter(|s| !s.stopped)
            .map(|s| s.stream))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Feedback {
    Accepted = 0,
    Keyframe = 1,
    Stopped = 2,
    /// Frame queued, still waiting for the first successful decode.
    Starting = 3,
}

#[derive(Debug, Clone, Copy)]
pub struct Frame<'a> {
    pub stream: u64,
    pub seq: u32,
    pub keyframe: bool,
    pub data: &'a [u8],
}

fn packet(ext_id: u16, stream: u64, seq: u32, flag: u8, data: &[u8]) -> Result<Vec<u8>, String> {
    let mut payload = Vec::with_capacity(HEADER + data.len());
    payload.extend_from_slice(&stream.to_le_bytes());
    payload.extend_from_slice(&seq.to_le_bytes());
    payload.push(flag);
    payload.extend_from_slice(data);
    KrpBinaryExtPacket {
        flags: 0,
        ext_id,
        payload,
    }
    .encode()
    .map_err(|e| e.to_string())
}

fn parse_header(bytes: &[u8]) -> Option<(u64, u32, u8)> {
    let stream = u64::from_le_bytes(bytes.get(..8)?.try_into().ok()?);
    let seq = u32::from_le_bytes(bytes.get(8..12)?.try_into().ok()?);
    (stream != 0 && seq != 0).then_some((stream, seq, *bytes.get(12)?))
}

impl<'a> Frame<'a> {
    pub fn decode(bytes: &'a [u8]) -> Option<Self> {
        let (stream, seq, key) = parse_header(bytes)?;
        let data = &bytes[HEADER..];
        if key > 1 || !(5..=MAX_FRAME).contains(&data.len()) || !data.starts_with(&[0, 0, 0, 1]) {
            return None;
        }
        Some(Self {
            stream,
            seq,
            keyframe: key != 0,
            data,
        })
    }

    pub fn feedback(self, status: Feedback) -> Result<Vec<u8>, String> {
        packet(ACK, self.stream, self.seq, status as u8, &[])
    }
}

/// At most WINDOW unacknowledged frames can enter the shared writer. After a
/// drop only an IDR is safe. Never replay camera state on a new connection.
pub(crate) struct Sender {
    stream: u64,
    sent: u32,
    ack: u32,
    last_progress: Instant,
    need_idr: bool,
    stopped: bool,
    decoded: bool,
    // Sequence numbers are shared across encoder restarts for one reader.
    previous_capture_end: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendState {
    Ready,
    ForceKeyframe,
    Backpressure,
}

impl Sender {
    pub fn new(stream: u64) -> Self {
        Self {
            stream,
            sent: 0,
            ack: 0,
            last_progress: Instant::now(),
            need_idr: true,
            stopped: false,
            decoded: false,
            previous_capture_end: 0,
        }
    }

    pub fn matches(&self, stream: u64) -> bool {
        self.stream == stream
    }

    pub fn confirmed(&self) -> bool {
        self.decoded && !self.stopped
    }

    fn stalled(&self) -> bool {
        self.sent != self.ack && self.last_progress.elapsed() > Duration::from_secs(5)
    }

    pub fn begin_capture(&mut self) -> Result<(), String> {
        if self.stopped || self.stalled() {
            return Err("camera_stopped".into());
        }
        self.need_idr = true;
        self.decoded = false;
        self.previous_capture_end = self.sent;
        Ok(())
    }

    pub fn feedback(&mut self, bytes: &[u8]) {
        if bytes.len() != HEADER {
            return;
        }
        let Some((stream, seq, status)) = parse_header(bytes) else {
            return;
        };
        if stream != self.stream
            || seq <= self.ack
            || seq > self.sent
            || status > Feedback::Starting as u8
        {
            return;
        }
        self.last_progress = Instant::now();
        self.ack = seq;
        self.decoded |= seq > self.previous_capture_end && status == Feedback::Accepted as u8;
        self.need_idr |= status == Feedback::Keyframe as u8;
        self.stopped |= status == Feedback::Stopped as u8;
    }

    pub fn send(
        &mut self,
        data: &[u8],
        keyframe: bool,
        enqueue: impl FnOnce(Vec<u8>) -> Result<(), String>,
    ) -> Result<SendState, String> {
        if self.stopped || self.stalled() {
            return Err("camera_stopped".into());
        }
        if self.sent - self.ack >= WINDOW {
            self.need_idr = true;
            return Ok(SendState::Backpressure);
        }
        if data.len() > MAX_FRAME || (self.need_idr && !keyframe) {
            self.need_idr = true;
            return Ok(SendState::ForceKeyframe);
        }
        if data.len() < 5 || !data.starts_with(&[0, 0, 0, 1]) {
            return Err("invalid camera frame".into());
        }
        let seq = self
            .sent
            .checked_add(1)
            .ok_or("camera sequence exhausted")?;
        enqueue(packet(FRAME, self.stream, seq, keyframe as u8, data)?)?;
        if self.sent == self.ack {
            self.last_progress = Instant::now();
        }
        self.sent = seq;
        self.need_idr = false;
        Ok(SendState::Ready)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const DATA: &[u8] = &[0, 0, 0, 1, 0x65, 1, 2, 3];

    fn notice(arm: u64, next: Demand) -> Vec<u8> {
        let packet = next.packet(arm).unwrap();
        let ext = KrpBinaryExtPacket::decode(&packet).unwrap();
        assert_eq!(ext.ext_id, DEMAND);
        ext.payload
    }

    #[test]
    fn malformed_unrelated_or_late_demand_never_opens_a_camera() {
        let mut control = Uplink::new(22);
        assert_eq!(control.requested(), Ok(None));
        assert!(Demand::Capture(0).packet(22).is_none());
        let valid = notice(22, Demand::Capture(45));
        for n in 0..valid.len() {
            control.receive(DEMAND, &valid[..n]);
        }
        let mut trailing = valid.clone();
        trailing.push(1);
        control.receive(DEMAND, &trailing);
        for (index, value) in [(8, 3), (8, 0), (8, 2), (9, 0)] {
            let mut invalid = valid.clone();
            invalid[index] = value;
            control.receive(DEMAND, &invalid);
        }
        control.receive(DEMAND, &notice(23, Demand::Capture(45)));
        control.receive(ACK, &valid);
        assert_eq!(control.requested(), Ok(None));
        control.receive(DEMAND, &valid);
        assert_eq!(control.requested(), Ok(Some(45)));
        control.receive(DEMAND, &notice(22, Demand::Closed));
        control.receive(DEMAND, &valid);
        assert!(control.requested().is_err());
        assert!(control.sender.is_none());
    }

    #[test]
    fn only_current_reader_heartbeats_preserve_state_and_expiry_is_final() {
        let mut control = Uplink::new(12);
        let demand = notice(12, Demand::Capture(44));
        control.receive(DEMAND, &demand);
        control
            .sender
            .as_mut()
            .unwrap()
            .send(DATA, true, |_| Ok(()))
            .unwrap();
        let ack = packet(ACK, 44, 1, Feedback::Accepted as u8, &[]).unwrap();
        control.receive(ACK, &KrpBinaryExtPacket::decode(&ack).unwrap().payload);
        control.receive(DEMAND, &demand);
        assert!(control.sender.as_ref().unwrap().confirmed());
        control.receive(DEMAND, &notice(12, Demand::Standby));
        assert_eq!(control.requested(), Ok(None));
        assert!(control.sender.is_none());
        control.receive(DEMAND, &notice(12, Demand::Capture(45)));
        assert!(!control.sender.as_ref().unwrap().confirmed());
        control.last_notice -= HEARTBEAT * 3;
        assert!(control.requested().is_err());
        control.receive(DEMAND, &demand);
        assert!(control.requested().is_err());
        assert!(control.sender.is_none());
    }

    #[test]
    fn ready_requires_a_decoded_frame_and_stale_feedback_cannot_restart() {
        let mut tx = Sender::new(22);
        tx.send(DATA, true, |_| Ok(())).unwrap();
        let ack = |seq, status: Feedback| {
            let wire = packet(ACK, 22, seq, status as u8, &[]).unwrap();
            KrpBinaryExtPacket::decode(&wire).unwrap().payload
        };
        tx.feedback(&ack(1, Feedback::Starting));
        assert!(!tx.confirmed());
        tx.send(DATA, false, |_| Ok(())).unwrap();
        tx.feedback(&ack(2, Feedback::Accepted));
        assert!(tx.confirmed());
        tx.send(DATA, false, |_| Ok(())).unwrap();
        tx.feedback(&ack(3, Feedback::Stopped));
        tx.feedback(&ack(2, Feedback::Accepted));
        assert!(!tx.confirmed());
        assert!(tx.send(DATA, true, |_| panic!()).is_err());
    }

    #[test]
    fn restarting_capture_needs_a_new_idr_and_ack_but_preserves_flow_control() {
        let mut tx = Sender::new(22);
        let accepted = |seq| {
            let wire = packet(ACK, 22, seq, Feedback::Accepted as u8, &[]).unwrap();
            KrpBinaryExtPacket::decode(&wire).unwrap().payload
        };
        tx.send(DATA, true, |_| Ok(())).unwrap();
        tx.feedback(&accepted(1));
        assert!(tx.confirmed());
        tx.send(DATA, false, |_| Ok(())).unwrap();
        tx.begin_capture().unwrap();
        tx.feedback(&accepted(2));
        assert!(!tx.confirmed());
        tx.last_progress -= Duration::from_secs(12);
        tx.begin_capture().unwrap();
        assert_eq!(
            tx.send(DATA, false, |_| panic!()).unwrap(),
            SendState::ForceKeyframe
        );
        tx.send(DATA, true, |_| Ok(())).unwrap();
        assert_eq!(tx.sent, 3);
        assert!(!tx.confirmed());
        tx.feedback(&accepted(3));
        assert!(tx.confirmed());
        tx.send(DATA, true, |_| Ok(())).unwrap();
        tx.last_progress -= Duration::from_secs(6);
        assert!(tx.begin_capture().is_err());
        assert!(tx.send(DATA, true, |_| panic!()).is_err());
    }

    #[test]
    fn frame_round_trip_is_full_aead_and_media_priority() {
        let bin = packet(FRAME, 9, 1, 1, DATA).unwrap();
        assert!(!crate::e2ee::is_direct_bulk_media_binary(&bin));
        assert_eq!(
            crate::p2p::scheduler::classify_binary_frame(&bin),
            crate::p2p::scheduler::FramePriorityClass::P3RealtimeMedia
        );
        let ext = KrpBinaryExtPacket::decode(&bin).unwrap();
        let frame = Frame::decode(&ext.payload).unwrap();
        assert_eq!(
            (frame.stream, frame.seq, frame.keyframe, frame.data),
            (9, 1, true, DATA)
        );
        for n in 0..HEADER + 5 {
            assert!(Frame::decode(&ext.payload[..n]).is_none());
        }
        for (stream, seq, key) in [(0, 1, 1), (1, 0, 1), (1, 1, 2)] {
            let malformed = packet(FRAME, stream, seq, key, DATA).unwrap();
            assert!(Frame::decode(&malformed[8..]).is_none());
        }
        let huge = packet(FRAME, 1, 1, 1, &vec![1; MAX_FRAME + 1]).unwrap();
        assert!(Frame::decode(&huge[8..]).is_none());
        assert!(
            !Control {
                stream: 1,
                height: 8000
            }
            .valid()
        );
    }

    #[test]
    fn bounded_window_rejects_stale_feedback_and_recovers_at_idr() {
        let mut tx = Sender::new(7);
        for _ in 0..WINDOW {
            assert_eq!(tx.send(DATA, true, |_| Ok(())).unwrap(), SendState::Ready);
        }
        for (stream, seq) in [(8, 1), (7, WINDOW + 1)] {
            tx.feedback(&packet(ACK, stream, seq, 0, &[]).unwrap()[8..]);
            assert_eq!(
                tx.send(DATA, true, |_| panic!()).unwrap(),
                SendState::Backpressure
            );
        }
        tx.feedback(&packet(ACK, 7, 1, 0, &[]).unwrap()[8..]);
        assert_eq!(
            tx.send(DATA, false, |_| panic!()).unwrap(),
            SendState::ForceKeyframe
        );
        assert_eq!(tx.send(DATA, true, |_| Ok(())).unwrap(), SendState::Ready);
        tx.feedback(&packet(ACK, 7, 2, 2, &[]).unwrap()[8..]);
        assert!(tx.send(DATA, true, |_| panic!()).is_err());
    }
}
