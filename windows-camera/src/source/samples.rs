//! Off the Frame Server callback thread, combine complete NV12 frames with
//! consumer requests. Never hold onto the last image when the pipe goes away.
use super::*;
use std::{
    fs::{File, OpenOptions},
    io::Read,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    sync::{
        Arc,
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::System::{
    Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
    Pipes::PeekNamedPipe,
};

// The MF event queue and samples made by MFCreateSample are free-threaded.
// The producer and consumer run in the same COM multithreaded apartment.
struct Events(IMFMediaEventQueue);
unsafe impl Send for Events {}
struct Sample(IMFSample);
unsafe impl Send for Sample {}

pub(super) struct Worker {
    requests: SyncSender<Sample>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Worker {
    pub(super) fn new(events: IMFMediaEventQueue, id: GUID, format: Format) -> Result<Self> {
        let (requests, rx) = mpsc::sync_channel(16);
        let stop = Arc::new(AtomicBool::new(false));
        let exit = stop.clone();
        let events = Events(events);
        let thread = thread::Builder::new()
            .name("kuku-camera-samples".into())
            .spawn(move || events.run(id, format, rx, exit))?;
        Ok(Self {
            requests,
            stop,
            thread: Some(thread),
        })
    }
    pub(super) fn request(&self, token: Option<IUnknown>) -> Result<()> {
        let sample = unsafe { MFCreateSample()? };
        if let Some(token) = token {
            unsafe {
                sample.SetUnknown(&MFSampleExtension_Token, &token)?;
            }
        }
        self.requests
            .try_send(Sample(sample))
            .map_err(|_| MF_E_NOTACCEPTING.into())
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.thread.take() {
            let _ = worker.join();
        }
    }
}

impl Events {
    fn run(self, id: GUID, format: Format, rx: Receiver<Sample>, stop: Arc<AtomicBool>) {
        unsafe {
            if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
                return;
            }
        }
        let mut reader = Reader::new(id, format);
        let interval = Duration::from_nanos(1_000_000_000 / FPS as u64);
        let mut next = Instant::now();
        let mut last_request: Option<Instant> = None;
        while !stop.load(Ordering::Acquire) {
            // Start() and media type enumeration by themselves are not camera use.
            // Connect only for an actual RequestSample, and release a retained
            // stream if an app stops requesting samples without calling Stop().
            let sample = (Instant::now() >= next)
                .then(|| rx.try_recv().ok())
                .flatten();
            if sample.is_some() {
                last_request = Some(Instant::now());
            }
            if last_request.is_none_or(|time| time.elapsed() > Duration::from_secs(1)) {
                if last_request.take().is_some() {
                    reader.disconnect();
                }
                thread::sleep(Duration::from_millis(8));
                continue;
            }
            let busy = reader.poll();
            if let Some(sample) = sample {
                if let Err(e) = self.emit(sample.0, &reader.pixels) {
                    unsafe {
                        let _ = self.0.QueueEventParamVar(
                            MEError.0 as u32,
                            &GUID::zeroed(),
                            e.code(),
                            ptr::null(),
                        );
                    }
                    break;
                }
                next = Instant::now() + interval;
            }
            if !busy {
                thread::sleep(Duration::from_millis(2));
            }
        }
        drop(rx);
        drop(self);
        unsafe {
            CoUninitialize();
        }
    }

    fn emit(&self, sample: IMFSample, pixels: &[u8]) -> Result<()> {
        unsafe {
            let buf = MFCreateMemoryBuffer(pixels.len() as u32)?;
            let mut dst = ptr::null_mut();
            buf.Lock(&mut dst, None, None)?;
            ptr::copy_nonoverlapping(pixels.as_ptr(), dst, pixels.len());
            buf.Unlock()?;
            buf.SetCurrentLength(pixels.len() as u32)?;
            sample.AddBuffer(&buf)?;
            sample.SetSampleTime(MFGetSystemTime())?;
            sample.SetSampleDuration(DURATION)?;
            sample.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
            self.0
                .QueueEventParamUnk(MEMediaSample.0 as u32, &GUID::zeroed(), S_OK, &sample)
        }
    }
}

struct Reader {
    name: String,
    pipe: Option<File>,
    pixels: Vec<u8>,
    incoming: Vec<u8>,
    filled: usize,
    next_open: Instant,
    last_frame: Option<Instant>,
}

impl Reader {
    fn new(id: GUID, format: Format) -> Self {
        let mut reader = Self {
            name: crate::pipe_name(id),
            pipe: None,
            pixels: vec![0; format.bytes()],
            incoming: vec![0; format.bytes()],
            filled: 0,
            next_open: Instant::now(),
            last_frame: None,
        };
        reader.black();
        reader
    }
    fn black(&mut self) {
        let y_end = self.pixels.len() * 2 / 3;
        self.pixels[..y_end].fill(16);
        self.pixels[y_end..].fill(128);
        self.last_frame = None;
    }
    fn poll(&mut self) -> bool {
        if self
            .last_frame
            .is_some_and(|at| at.elapsed() > Duration::from_millis(500))
        {
            self.black();
        }
        if self.pipe.is_none() && Instant::now() >= self.next_open {
            // SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS. No impersonation.
            self.pipe = OpenOptions::new()
                .read(true)
                .custom_flags(0x0010_0000)
                .open(&self.name)
                .ok();
            self.next_open = Instant::now() + Duration::from_millis(200);
        }
        let Some(pipe) = self.pipe.as_mut() else {
            return false;
        };
        let mut available = 0;
        let ok = unsafe {
            PeekNamedPipe(
                HANDLE(pipe.as_raw_handle()),
                None,
                0,
                None,
                Some(&mut available),
                None,
            )
        };
        if ok.is_ok() {
            if available == 0 {
                return false;
            }
            let end = self.incoming.len().min(self.filled + available as usize);
            if let Ok(n) = pipe.read(&mut self.incoming[self.filled..end])
                && n > 0
            {
                self.filled += n;
                if self.filled == self.incoming.len() {
                    std::mem::swap(&mut self.incoming, &mut self.pixels);
                    self.filled = 0;
                    self.last_frame = Some(Instant::now());
                }
                return true;
            }
        }
        self.disconnect();
        false
    }
    fn disconnect(&mut self) {
        self.pipe = None;
        self.filled = 0;
        self.black();
    }
}
