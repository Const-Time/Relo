//! Windows 11 host. Keep the decoder outside the system Frame Server. Each
//! activation gets a fresh local-only pipe, passed via IMFActivate attributes.
use super::{AccessUnit, Demand};
use ::windows::{
    Win32::{
        Foundation::{E_FAIL, E_INVALIDARG, HLOCAL, LocalFree},
        Media::MediaFoundation::*,
        Security::{Authorization::*, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES},
        System::{Com::*, LibraryLoader::*},
    },
    core::{GUID, HRESULT, Interface, PCWSTR, Result, s, w},
};
use kuku_camera::{DURATION, FPS, Format};
use std::{
    ffi::c_void,
    mem::ManuallyDrop,
    ptr,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::AsyncWriteExt,
    net::windows::named_pipe::{NamedPipeServer, ServerOptions},
    sync::{mpsc, oneshot, watch},
};

// Do not create a hard import of the Windows 11-only entry point. All other
// host features must continue to load on Windows 10.
type CreateVirtualCamera = unsafe extern "system" fn(
    MFVirtualCameraType,
    MFVirtualCameraLifetime,
    MFVirtualCameraAccess,
    PCWSTR,
    PCWSTR,
    *const GUID,
    u32,
    *mut *mut c_void,
) -> HRESULT;

fn factory() -> Option<CreateVirtualCamera> {
    static FACTORY: OnceLock<Option<CreateVirtualCamera>> = OnceLock::new();
    *FACTORY.get_or_init(|| unsafe {
        // Keep the system module loaded for the lifetime of the cached entry point.
        let module =
            LoadLibraryExW(w!("mfsensorgroup.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        let proc = GetProcAddress(module, s!("MFCreateVirtualCamera"))?;
        Some(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            CreateVirtualCamera,
        >(proc))
    })
}

pub(super) fn supported() -> bool {
    factory().is_some()
}

struct MediaRuntime;

impl MediaRuntime {
    fn new() -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
                CoUninitialize();
                return Err(e);
            }
        }
        Ok(Self)
    }
}

impl Drop for MediaRuntime {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

struct Device(IMFVirtualCamera);
impl Drop for Device {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.Stop();
            let _ = self.0.Shutdown();
        }
    }
}

fn register(id: GUID, format: Format) -> Result<Device> {
    unsafe {
        let mut camera = ptr::null_mut();
        factory().ok_or(E_FAIL)?(
            MFVirtualCameraType_SoftwareCameraSource,
            MFVirtualCameraLifetime_Session,
            MFVirtualCameraAccess_CurrentUser,
            w!("KuKu Camera"),
            kuku_camera::CLASS_NAME,
            ptr::null(),
            0,
            &mut camera,
        )
        .ok()?;
        if camera.is_null() {
            return Err(E_FAIL.into());
        }
        let device = Device(IMFVirtualCamera::from_raw(camera));
        device.0.SetGUID(&kuku_camera::PIPE_ID, &id)?;
        device.0.SetUINT32(&kuku_camera::HEIGHT, format.height)?;
        device.0.Start(None)?;
        Ok(device)
    }
}

fn make_pipe(id: GUID) -> Result<NamedPipeServer> {
    unsafe {
        // Only the owner, Local Service (Frame Server) and SYSTEM can open it.
        let mut sd = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("D:P(A;;GA;;;OW)(A;;GR;;;LS)(A;;GR;;;SY)"),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )?;
        let mut sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        let server = ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .access_inbound(false)
            .max_instances(1)
            .out_buffer_size(256 * 1024)
            .create_with_security_attributes_raw(
                kuku_camera::pipe_name(id),
                (&mut sa as *mut SECURITY_ATTRIBUTES).cast(),
            );
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        server.map_err(Into::into)
    }
}

type Picture = (u64, Arc<[u8]>);

// One pipe is shared by all of the Frame Server's clients. A connection starts
// at the first sample request. A closed pipe releases the phone even when
// capture is still warming up and no real picture has arrived yet.
async fn serve(
    mut pipe: NamedPipeServer,
    mut frames: watch::Receiver<Option<Picture>>,
    requests: watch::Sender<Demand>,
    format: Format,
) -> std::io::Result<()> {
    let mut black = vec![128u8; format.bytes()];
    black[..format.bytes() * 2 / 3].fill(16);
    let black: Arc<[u8]> = black.into();
    loop {
        match pipe.connect().await {
            Ok(()) => {}
            // The reader closed between opening the pipe and ConnectNamedPipe.
            Err(e) if e.raw_os_error() == Some(232) => {
                let _ = pipe.disconnect();
                continue;
            }
            Err(e) => return Err(e),
        }
        let reader = rand::random::<u64>().max(1);
        requests.send_replace(Demand::Capture(reader));
        loop {
            let pixels =
                match tokio::time::timeout(Duration::from_millis(300), frames.changed()).await {
                    Ok(Ok(())) => {
                        let Some((id, data)) = frames.borrow_and_update().clone() else {
                            continue;
                        };
                        if id != reader {
                            continue;
                        }
                        data
                    }
                    Ok(Err(_)) => return Ok(()),
                    // This write is local only. It detects a reader disappearing
                    // during phone startup, without sending a single camera frame.
                    Err(_) => black.clone(),
                };
            if !matches!(
                tokio::time::timeout(Duration::from_millis(900), pipe.write_all(&pixels)).await,
                Ok(Ok(()))
            ) {
                break;
            }
        }
        requests.send_replace(Demand::Standby);
        let _ = pipe.disconnect();
    }
}

pub(super) fn run(
    height: u32,
    mut frames: mpsc::Receiver<AccessUnit>,
    mut stop: oneshot::Receiver<()>,
    ready: std::sync::mpsc::SyncSender<()>,
    decoded: Arc<AtomicU64>,
    requests: watch::Sender<Demand>,
) -> Result<()> {
    // Stop() and Shutdown() can outlive the session's cancellation signal.
    // Do not reopen the same MF device until the preceding worker has released it.
    static DEVICE: Mutex<()> = Mutex::new(());
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let _exclusive = loop {
        if !matches!(stop.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
            return Ok(());
        }
        if let Ok(guard) = DEVICE.try_lock() {
            break guard;
        }
        if std::time::Instant::now() >= deadline {
            return Err(E_FAIL.into());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let format = Format::new(height).ok_or(E_INVALIDARG)?;
    let _mf = MediaRuntime::new()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()?;
    runtime.block_on(async {
        let id = GUID::new()?;
        let pipe = make_pipe(id)?;
        let mut decoder: Option<Decoder> = None;
        if !matches!(stop.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
            return Ok(());
        }
        let device = register(id, format)?;
        if ready.send(()).is_err() {
            return Ok(());
        }
        let (tx, rx) = watch::channel(None);
        let mut demand = requests.subscribe();
        let pump = serve(pipe, rx, requests, format);
        tokio::pin!(pump);
        let mut check_lock = tokio::time::interval(Duration::from_millis(500));
        let mut last = None::<std::time::Instant>;
        loop {
            tokio::select! {
                biased;
                _ = &mut stop => break,
                result = &mut pump => { result?; break; }
                result = demand.changed() => {
                    if result.is_err() { break; }
                    // Drop both the reference pictures in the MFT and the last
                    // presented frame before accepting a new reader.
                    decoder = None;
                    last = None;
                    tx.send_replace(None);
                    decoded.store(0, Ordering::Release);
                }
                _ = check_lock.tick() => {
                    if crate::desktop_host::query_session_lock_state().1 {
                        break;
                    }
                    // No reader means no deadline. A stalled decoder, however,
                    // must not keep an active feed frozen indefinitely.
                    if last.is_some_and(|at| at.elapsed() > Duration::from_secs(6)) {
                        // A phone can become unavailable mid-call. Retire its
                        // decoder but leave the device usable by the next call.
                        decoder = None;
                        last = None;
                        tx.send_replace(None);
                        decoded.store(0, Ordering::Release);
                    }
                }
                frame = frames.recv() => {
                    let Some(frame) = frame else { break };
                    if *demand.borrow() != Demand::Capture(frame.reader) {
                        continue;
                    }
                    if decoder.is_none() {
                        if !frame.keyframe { continue; }
                        decoder = Some(Decoder::new(format)?);
                        last = Some(std::time::Instant::now());
                    }
                    if let Some(nv12) = decoder.as_mut().ok_or(E_FAIL)?.decode(&frame)? {
                        last = Some(std::time::Instant::now());
                        tx.send_replace(Some((frame.reader, nv12)));
                        decoded.store(frame.reader, Ordering::Release);
                    }
                }
            }
        }
        drop(device);
        Ok(())
    })
}

struct Decoder {
    mft: IMFTransform,
    format: Format,
    stride: usize,
    lines: usize,
    time: i64,
}

impl Decoder {
    fn new(format: Format) -> Result<Self> {
        unsafe {
            let mft: IMFTransform =
                CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?;
            if let Ok(attrs) = mft.GetAttributes() {
                let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            input.SetUINT64(&MF_MT_FRAME_SIZE, format.size())?;
            input.SetUINT64(&MF_MT_FRAME_RATE, (u64::from(FPS) << 32) | 1)?;
            input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            mft.SetInputType(0, &input, 0)?;
            let mut decoder = Self {
                mft,
                format,
                stride: 0,
                lines: 0,
                time: 0,
            };
            decoder.output_type()?;
            decoder
                .mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            decoder
                .mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(decoder)
        }
    }

    fn output_type(&mut self) -> Result<()> {
        unsafe {
            for index in 0..16 {
                let ty = self.mft.GetOutputAvailableType(0, index)?;
                if ty.GetGUID(&MF_MT_SUBTYPE)? != MFVideoFormat_NV12 {
                    continue;
                }
                let size = ty.GetUINT64(&MF_MT_FRAME_SIZE)?;
                let (width, height) = ((size >> 32) as u32, size as u32);
                let stride = ty.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(width);
                if width != self.format.width
                    || !(self.format.height..=self.format.height.next_multiple_of(16))
                        .contains(&height)
                    || !(width..=4096).contains(&stride)
                    || height % 2 != 0
                {
                    return Err(MF_E_INVALIDMEDIATYPE.into());
                }
                self.stride = stride as usize;
                self.lines = height as usize;
                return self.mft.SetOutputType(0, &ty, 0);
            }
            Err(MF_E_INVALIDMEDIATYPE.into())
        }
    }

    fn decode(&mut self, unit: &AccessUnit) -> Result<Option<Arc<[u8]>>> {
        unsafe {
            let input = MFCreateSample()?;
            let buf = MFCreateMemoryBuffer(unit.data.len() as u32)?;
            let mut dst = ptr::null_mut();
            buf.Lock(&mut dst, None, None)?;
            ptr::copy_nonoverlapping(unit.data.as_ptr(), dst, unit.data.len());
            buf.Unlock()?;
            buf.SetCurrentLength(unit.data.len() as u32)?;
            input.AddBuffer(&buf)?;
            input.SetSampleTime(self.time)?;
            input.SetSampleDuration(DURATION)?;
            input.SetUINT32(&MFSampleExtension_CleanPoint, u32::from(unit.keyframe))?;
            self.time += DURATION;
            self.mft.ProcessInput(0, &input, 0)?;
            let mut latest = None;
            for _ in 0..16 {
                let info = self.mft.GetOutputStreamInfo(0)?;
                let mut output = MFT_OUTPUT_DATA_BUFFER::default();
                if info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 == 0 {
                    let len = (self.stride * self.lines * 3 / 2) as u32;
                    if info.cbSize > 16 * 1024 * 1024 {
                        return Err(E_FAIL.into());
                    }
                    let sample = MFCreateSample()?;
                    let buf = MFCreateAlignedMemoryBuffer(len.max(info.cbSize), 63)?;
                    sample.AddBuffer(&buf)?;
                    output.pSample = ManuallyDrop::new(Some(sample));
                }
                let result = self
                    .mft
                    .ProcessOutput(0, std::slice::from_mut(&mut output), &mut 0);
                let sample = ManuallyDrop::into_inner(output.pSample);
                drop(ManuallyDrop::into_inner(output.pEvents));
                match result {
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(latest),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.output_type()?,
                    Err(e) => return Err(e),
                    Ok(()) => {
                        let buffer = sample.ok_or(E_FAIL)?.ConvertToContiguousBuffer()?;
                        latest = Some(self.copy_nv12(&buffer)?);
                    }
                }
            }
            Err(E_FAIL.into())
        }
    }

    fn copy_nv12(&self, buffer: &IMFMediaBuffer) -> Result<Arc<[u8]>> {
        unsafe {
            let mut data = ptr::null_mut();
            let mut len = 0;
            buffer.Lock(&mut data, None, Some(&mut len))?;
            let w = self.format.width as usize;
            let h = self.format.height as usize;
            // Some decoders pad 1080 lines to a full H.264 macroblock.
            let lines = if len as usize == self.stride * h * 3 / 2 {
                h
            } else {
                self.lines
            };
            if (len as usize) < self.stride * (lines + h / 2) {
                buffer.Unlock()?;
                return Err(MF_E_INVALIDMEDIATYPE.into());
            }
            let src = std::slice::from_raw_parts(data, len as usize);
            let mut out = Vec::with_capacity(self.format.bytes());
            for row in (0..h).chain(lines..lines + h / 2) {
                out.extend_from_slice(&src[row * self.stride..row * self.stride + w]);
            }
            buffer.Unlock()?;
            Ok(out.into())
        }
    }
}

#[cfg(test)]
mod tests;
