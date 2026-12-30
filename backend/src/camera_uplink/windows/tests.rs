use super::*;
use openh264::{encoder::Encoder, formats::YUVBuffer};

#[test]
fn decodes_annex_b_to_packed_nv12() -> Result<()> {
    let _runtime = MediaRuntime::new()?;
    for height in [720, 1080] {
        let format = Format::new(height).unwrap();
        let mut decoder = Decoder::new(format)?;
        let mut encoder = Encoder::new().unwrap();
        let area = format.width as usize * height as usize;
        let mut pixels = vec![83; format.bytes()];
        pixels[area..area + area / 4].fill(101);
        pixels[area + area / 4..].fill(166);
        let frame = YUVBuffer::from_vec(pixels, format.width as usize, height as usize);
        let mut decoded = None;
        for i in 0..24 {
            let data = encoder.encode(&frame).unwrap().to_vec();
            if data.is_empty() {
                continue;
            }
            decoded = decoder.decode(&AccessUnit {
                reader: 1,
                keyframe: i == 0,
                data,
            })?;
            if decoded.is_some() {
                break;
            }
        }
        let nv12 = decoded.expect("no output from Microsoft H.264 decoder");
        assert_eq!(nv12.len(), format.bytes());
        // Check the last Y row as well as both ends of the interleaved UV plane.
        // A padded 1088-line decode must not leak its extra eight rows into UV.
        for (index, expected) in [
            (0, 83),
            (area - 1, 83),
            (area, 101),
            (area + 1, 166),
            (format.bytes() - 2, 101),
            (format.bytes() - 1, 166),
        ] {
            assert!(
                nv12[index].abs_diff(expected) <= 5,
                "pixel {index} was {}",
                nv12[index]
            );
        }
    }
    Ok(())
}

// Even when the phone never supplies a first frame, a reader that closes must
// release its request. Exercise the real pipe without installing a device.
#[tokio::test]
async fn pipe_stops_during_warmup_and_does_not_reuse_a_previous_reader() {
    use tokio::{io::AsyncReadExt, net::windows::named_pipe::ClientOptions, time::timeout};
    let id = GUID::new().unwrap();
    let format = Format::new(720).unwrap();
    let pipe = make_pipe(id).unwrap();
    let (tx, rx) = watch::channel(None);
    let (requests, mut demand) = watch::channel(Demand::Standby);
    let pump = tokio::spawn(serve(pipe, rx, requests, format));
    let limit = Duration::from_secs(4);
    let mut previous = 0;
    for _ in 0..2 {
        assert_eq!(*demand.borrow(), Demand::Standby);
        let mut client = ClientOptions::new()
            .read(true)
            .write(false)
            .open(kuku_camera::pipe_name(id))
            .unwrap();
        timeout(limit, demand.changed()).await.unwrap().unwrap();
        let Demand::Capture(reader) = *demand.borrow_and_update() else {
            panic!("no demand on opening the pipe");
        };
        assert_ne!(reader, previous);
        tx.send_replace(Some((previous, vec![83u8; format.bytes()].into())));
        let mut pixels = vec![0u8; format.bytes()];
        timeout(limit, client.read_exact(&mut pixels))
            .await
            .unwrap()
            .unwrap();
        let (y, uv) = pixels.split_at(format.bytes() * 2 / 3);
        assert!(y.iter().all(|&v| v == 16) && uv.iter().all(|&v| v == 128));
        if previous != 0 {
            tx.send_replace(Some((reader, vec![96u8; format.bytes()].into())));
            timeout(limit, client.read_exact(&mut pixels))
                .await
                .unwrap()
                .unwrap();
            assert!(pixels.iter().all(|&v| v == 96));
        }
        drop(client);
        timeout(limit, demand.changed()).await.unwrap().unwrap();
        assert_eq!(*demand.borrow_and_update(), Demand::Standby);
        previous = reader;
    }
    pump.abort();
}

// Use the freshly registered symbolic link. Never enumerate or open any physical camera.
#[test]
#[ignore = "requires the full KuKu installer and an interactive Windows 11 user"]
fn installed_camera_reads_through_frame_server() -> Result<()> {
    let _runtime = MediaRuntime::new()?;
    let io = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_io()
        .enable_time()
        .build()?;
    for height in [720, 1080] {
        let format = Format::new(height).unwrap();
        let id = GUID::new()?;
        let pipe = {
            let _guard = io.enter();
            make_pipe(id)?
        };
        let mut pixels = vec![128u8; format.bytes()];
        pixels[..format.width as usize * height as usize].fill(83);
        let pixels: Arc<[u8]> = pixels.into();
        let (tx, rx) = watch::channel(None);
        let (requests, demand) = watch::channel(Demand::Standby);
        let pump = io.spawn(serve(pipe, rx, requests, format));
        let mut current = demand.clone();
        let feed = io.spawn(async move {
            loop {
                let reader = *current.borrow_and_update();
                if let Demand::Capture(id) = reader {
                    if tx.send(Some((id, pixels.clone()))).is_err() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(42)).await;
                } else if current.changed().await.is_err() {
                    break;
                }
            }
        });
        let device = register(id, format)?;
        assert_eq!(*demand.borrow(), Demand::Standby);
        for _ in 0..2 {
            unsafe {
                let key = MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK;
                let mut link = vec![0; device.0.GetStringLength(&key)? as usize + 1];
                device.0.GetString(&key, &mut link, None)?;
                let mut attr = None;
                MFCreateAttributes(&mut attr, 2)?;
                let attr = attr.ok_or(E_FAIL)?;
                attr.SetGUID(
                    &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                    &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
                )?;
                attr.SetString(&key, PCWSTR(link.as_ptr()))?;
                let source = MFCreateDeviceSource(&attr)?;
                let result = read_synthetic(&source, format);
                source.Shutdown()?;
                result?;
            }
            let deadline = std::time::Instant::now() + Duration::from_secs(8);
            while *demand.borrow() != Demand::Standby {
                assert!(
                    std::time::Instant::now() < deadline,
                    "reader did not release the camera"
                );
                std::thread::sleep(Duration::from_millis(30));
            }
        }
        feed.abort();
        pump.abort();
    }
    Ok(())
}

fn read_synthetic(source: &IMFMediaSource, format: Format) -> Result<()> {
    unsafe {
        let reader = MFCreateSourceReaderFromMediaSource(source, None)?;
        let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        let ty = reader.GetNativeMediaType(stream, 0)?;
        assert_eq!(ty.GetGUID(&MF_MT_SUBTYPE)?, MFVideoFormat_NV12);
        assert_eq!(ty.GetUINT64(&MF_MT_FRAME_SIZE)?, format.size());
        reader.SetCurrentMediaType(stream, None, &ty)?;
        for _ in 0..120 {
            let mut sample = None;
            let mut flags = 0;
            reader.ReadSample(stream, 0, None, Some(&mut flags), None, Some(&mut sample))?;
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                return Err(E_FAIL.into());
            }
            let Some(sample) = sample else { continue };
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut data = ptr::null_mut();
            let mut len = 0;
            buffer.Lock(&mut data, None, Some(&mut len))?;
            let got_frame = len as usize >= format.bytes() && *data == 83;
            buffer.Unlock()?;
            if got_frame {
                return Ok(());
            }
        }
    }
    Err(E_FAIL.into())
}
