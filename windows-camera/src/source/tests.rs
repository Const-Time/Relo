//! In-process Frame Server contract test. Does not install a device, open a
//! physical camera, require elevation, or depend on a logged-in interactive user.
use super::*;
use std::{
    thread,
    time::{Duration, Instant},
};
use tokio::{io::AsyncWriteExt, net::windows::named_pipe::ServerOptions};
use windows::Win32::System::{
    Com::{
        COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize, StructuredStorage::PropVariantClear,
    },
    Variant::VT_UNKNOWN,
};

fn next_event(queue: &IMFMediaEventGenerator, kind: MF_EVENT_TYPE) -> Result<IMFMediaEvent> {
    let start = Instant::now();
    loop {
        match unsafe { queue.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
            Err(e)
                if e.code() == MF_E_NO_EVENTS_AVAILABLE
                    && start.elapsed() < Duration::from_secs(3) =>
            {
                thread::sleep(Duration::from_millis(5))
            }
            Err(e) => return Err(e),
            Ok(evt) => unsafe {
                assert_eq!(evt.GetType()?, kind.0 as u32);
                return Ok(evt);
            },
        }
    }
}

fn value<I: Interface>(evt: IMFMediaEvent) -> Result<I> {
    unsafe {
        let mut value = evt.GetValue()?;
        let body = &value.Anonymous.Anonymous;
        assert_eq!(body.vt, VT_UNKNOWN);
        let result = body.Anonymous.punkVal.as_ref().unwrap().cast();
        PropVariantClear(&mut value)?;
        result
    }
}

#[test]
fn activates_streams_synthetic_nv12_and_shuts_down() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        for height in [720, 1080] {
            exercise(height)?;
        }
        MFShutdown()?;
        CoUninitialize();
    }
    Ok(())
}

fn exercise(height: u32) -> Result<()> {
    let format = Format::new(height).unwrap();
    let id = GUID::new()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_io()
        .enable_time()
        .build()?;
    let mut pipe = {
        let _guard = runtime.enter();
        ServerOptions::new()
            .first_pipe_instance(true)
            .access_inbound(false)
            .reject_remote_clients(true)
            .create(crate::pipe_name(id))?
    };
    let connected = std::sync::Arc::new(AtomicBool::new(false));
    let signal = connected.clone();
    let (probe, check) = tokio::sync::oneshot::channel();
    let (report, released) = std::sync::mpsc::channel();
    let writer = runtime.spawn(async move {
        pipe.connect().await?;
        signal.store(true, Ordering::Release);
        let pixels = vec![83u8; format.bytes()];
        pipe.write_all(&pixels).await?;
        // Leave the virtual device running while requests dry up. A write to
        // this pipe must now fail, even though MF has not issued Stop().
        let _ = check.await;
        let closed = tokio::time::timeout(Duration::from_secs(2), async {
            pipe.write_all(&pixels).await?;
            pipe.write_all(&pixels).await
        })
        .await;
        let _ = report.send(matches!(closed, Ok(Err(_))));
        pipe.disconnect()?;
        pipe.connect().await?;
        pipe.write_all(&vec![96u8; format.bytes()]).await?;
        std::future::pending::<std::io::Result<()>>().await
    });
    unsafe {
        let mut raw = ptr::null_mut();
        DllGetClassObject(&CLASS, &IClassFactory::IID, &mut raw).ok()?;
        let factory = IClassFactory::from_raw(raw);
        let activate: IMFActivate = factory.CreateInstance(None)?;
        activate.SetGUID(&PIPE_ID, &id)?;
        activate.SetUINT32(&HEIGHT, height)?;
        let source: IMFMediaSourceEx = activate.ActivateObject()?;
        source.cast::<IKsControl>()?;
        source.cast::<IMFGetService>()?;
        let descriptor = source.CreatePresentationDescriptor()?;
        let attrs = source.GetStreamAttributes(0)?;
        assert_eq!(attrs.GetUINT32(&MF_DEVICESTREAM_STREAM_ID)?, 0);
        source.Start(&descriptor, ptr::null(), &PROPVARIANT::default())?;
        let stream: IMFMediaStream2 = value(next_event(&source, MENewStream)?)?;
        next_event(&source, MESourceStarted)?;
        next_event(&stream, MEStreamStarted)?;
        assert_eq!(stream.GetStreamState()?, MF_STREAM_STATE_RUNNING);
        assert_eq!(
            stream.GetMediaSource()?.GetCharacteristics()?,
            MFMEDIASOURCE_IS_LIVE.0 as u32
        );
        // Starting the media source does not itself open the phone.
        thread::sleep(Duration::from_millis(150));
        assert!(!connected.load(Ordering::Acquire));
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_frame = false;
        loop {
            stream.RequestSample(None)?;
            let sample: IMFSample = value(next_event(&stream, MEMediaSample)?)?;
            assert_eq!(sample.GetSampleDuration()?, DURATION);
            let buffer = sample.ConvertToContiguousBuffer()?;
            assert_eq!(buffer.GetCurrentLength()? as usize, format.bytes());
            let mut p = ptr::null_mut();
            buffer.Lock(&mut p, None, None)?;
            let pixels = std::slice::from_raw_parts(p, format.bytes());
            let (y, uv) = pixels.split_at(format.bytes() * 2 / 3);
            let matching = pixels.iter().all(|&x| x == 83);
            let black = y.iter().all(|&x| x == 16) && uv.iter().all(|&x| x == 128);
            buffer.Unlock()?;
            assert!(matching || black, "source exposed a partial NV12 frame");
            if saw_frame && black {
                break;
            }
            saw_frame |= matching;
            // The producer deliberately leaves the pipe open after a single
            // frame. A stalled source must stop displaying the last image.
            assert!(
                Instant::now() < deadline,
                "expected a complete frame followed by black, saw_frame={saw_frame}"
            );
        }
        thread::sleep(Duration::from_millis(1500));
        probe.send(()).unwrap();
        assert!(released.recv_timeout(Duration::from_secs(3)).unwrap());
        assert_eq!(stream.GetStreamState()?, MF_STREAM_STATE_RUNNING);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            stream.RequestSample(None)?;
            let sample: IMFSample = value(next_event(&stream, MEMediaSample)?)?;
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut p = ptr::null_mut();
            buffer.Lock(&mut p, None, None)?;
            let first_y = *p;
            buffer.Unlock()?;
            if first_y == 96 {
                break;
            }
            assert_eq!(first_y, 16, "a new reader saw a previous call's frame");
            assert!(Instant::now() < deadline, "stream failed to resume");
        }
        source.Stop()?;
        next_event(&stream, MEStreamStopped)?;
        next_event(&source, MESourceStopped)?;
        assert!(stream.RequestSample(None).is_err());
        activate.ShutdownObject()?;
        assert!(source.CreatePresentationDescriptor().is_err());
    }
    writer.abort();
    Ok(())
}
