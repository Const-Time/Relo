//! In-process COM media source for the Windows Camera Frame Server. This
//! module runs as Local Service. It has no UI, network access or H.264 parser.
#![allow(non_snake_case)]
use crate::{CLASS, DURATION, FPS, Format, HEIGHT, PIPE_ID};
use std::{
    ffi::c_void,
    ptr,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use windows::{
    Win32::{
        Foundation::*,
        Media::{
            KernelStreaming::{
                IKsControl, IKsControl_Impl, KSCAMERAPROFILE_Legacy, KSIDENTIFIER,
                PINNAME_VIDEO_CAPTURE,
            },
            MediaFoundation::*,
        },
        System::Com::{IClassFactory, IClassFactory_Impl, StructuredStorage::PROPVARIANT},
    },
    core::{
        BOOL, ComObject, GUID, HRESULT, IUnknown, Interface, PCWSTR, PWSTR, Ref, Result, Weak,
        implement, w,
    },
};

mod attributes;
mod samples;
#[cfg(test)]
mod tests;

static OBJECTS: AtomicUsize = AtomicUsize::new(0);
struct Lifetime;
impl Lifetime {
    fn new() -> Self {
        OBJECTS.fetch_add(1, Ordering::Relaxed);
        Self
    }
}
impl Drop for Lifetime {
    fn drop(&mut self) {
        OBJECTS.fetch_sub(1, Ordering::Release);
    }
}

#[unsafe(no_mangle)]
extern "system" fn DllCanUnloadNow() -> HRESULT {
    if OBJECTS.load(Ordering::Acquire) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}

#[unsafe(no_mangle)]
unsafe extern "system" fn DllGetClassObject(
    clsid: *const GUID,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() || iid.is_null() || clsid.is_null() {
        return E_POINTER;
    }
    unsafe {
        *out = ptr::null_mut();
        if *clsid != CLASS {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let factory: IClassFactory = Factory {
            _lifetime: Lifetime::new(),
        }
        .into();
        factory.query(iid, out)
    }
}

#[implement(IClassFactory)]
struct Factory {
    _lifetime: Lifetime,
}

fn attributes() -> Result<IMFAttributes> {
    let mut store = None;
    unsafe {
        MFCreateAttributes(&mut store, 8)?;
    }
    store.ok_or(E_FAIL.into())
}

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<IUnknown>,
        iid: *const GUID,
        out: *mut *mut c_void,
    ) -> Result<()> {
        if out.is_null() || iid.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            *out = ptr::null_mut();
        }
        if !outer.is_null() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let activate: IMFActivate = Activate {
            store: attributes()?,
            active: Mutex::new(None),
            _lifetime: Lifetime::new(),
        }
        .into();
        unsafe { activate.query(iid, out).ok() }
    }
    fn LockServer(&self, lock: BOOL) -> Result<()> {
        if lock.as_bool() {
            OBJECTS.fetch_add(1, Ordering::Relaxed);
        } else {
            OBJECTS.fetch_sub(1, Ordering::Release);
        }
        Ok(())
    }
}

#[implement(IMFActivate)]
struct Activate {
    store: IMFAttributes,
    active: Mutex<Option<IMFMediaSourceEx>>,
    _lifetime: Lifetime,
}

impl IMFActivate_Impl for Activate_Impl {
    fn ActivateObject(&self, iid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        if out.is_null() || iid.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            *out = ptr::null_mut();
        }
        let mut current = self.active.lock().map_err(|_| E_FAIL)?;
        if current.is_none() {
            *current = Some(create_source(&self.store)?);
        }
        unsafe { current.as_ref().ok_or(E_FAIL)?.query(iid, out).ok() }
    }
    fn ShutdownObject(&self) -> Result<()> {
        let source = self.active.lock().map_err(|_| E_FAIL)?.take();
        if let Some(source) = source {
            unsafe {
                source.Shutdown()?;
            }
        }
        Ok(())
    }
    fn DetachObject(&self) -> Result<()> {
        self.active.lock().map_err(|_| E_FAIL)?.take();
        Ok(())
    }
}

#[implement(IMFMediaSourceEx, IMFGetService, IMFSampleAllocatorControl, IKsControl)]
struct Source {
    events: IMFMediaEventQueue,
    attrs: IMFAttributes,
    descriptor: IMFPresentationDescriptor,
    stream: ComObject<Stream>,
    running: Mutex<bool>,
    shutdown: AtomicBool,
    _lifetime: Lifetime,
}

#[implement(IMFMediaStream2)]
struct Stream {
    events: IMFMediaEventQueue,
    parent: OnceLock<Weak<IMFMediaSource>>,
    descriptor: IMFStreamDescriptor,
    format: Format,
    id: GUID,
    worker: Mutex<Option<samples::Worker>>,
    shutdown: AtomicBool,
    _lifetime: Lifetime,
}

fn create_source(activation: &IMFAttributes) -> Result<IMFMediaSourceEx> {
    unsafe {
        let format = Format::new(activation.GetUINT32(&HEIGHT)?).ok_or(E_INVALIDARG)?;
        let id = activation.GetGUID(&PIPE_ID)?;
        let attrs = attributes()?;
        activation.CopyAllItems(&attrs)?;
        let profile = MFCreateSensorProfile(&KSCAMERAPROFILE_Legacy, 0, PCWSTR::null())?;
        profile.AddProfileFilter(0, w!("((RES==;FRT<=30,1;SUT==))"))?;
        let profiles = MFCreateSensorProfileCollection()?;
        profiles.AddProfile(&profile)?;
        attrs.SetUnknown(&MF_DEVICEMFT_SENSORPROFILE_COLLECTION, &profiles)?;

        let ty = MFCreateMediaType()?;
        ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        ty.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        ty.SetUINT64(&MF_MT_FRAME_SIZE, format.size())?;
        ty.SetUINT64(&MF_MT_FRAME_RATE, ((FPS as u64) << 32) | 1)?;
        ty.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
        ty.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        ty.SetUINT32(&MF_MT_DEFAULT_STRIDE, format.width)?;
        ty.SetUINT32(&MF_MT_FIXED_SIZE_SAMPLES, 1)?;
        ty.SetUINT32(&MF_MT_SAMPLE_SIZE, format.bytes() as u32)?;
        ty.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        ty.SetUINT32(&MF_MT_AVG_BITRATE, format.bytes() as u32 * 8 * FPS)?;
        let desc = MFCreateStreamDescriptor(0, &[Some(ty.clone())])?;
        desc.GetMediaTypeHandler()?.SetCurrentMediaType(&ty)?;
        desc.SetGUID(&MF_DEVICESTREAM_STREAM_CATEGORY, &PINNAME_VIDEO_CAPTURE)?;
        desc.SetUINT32(&MF_DEVICESTREAM_STREAM_ID, 0)?;
        desc.SetUINT32(&MF_DEVICESTREAM_FRAMESERVER_SHARED, 1)?;
        desc.SetUINT32(
            &MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES,
            MFFrameSourceTypes_Color.0 as u32,
        )?;
        let descriptor = MFCreatePresentationDescriptor(Some(&[Some(desc.clone())]))?;
        descriptor.SelectStream(0)?;
        let stream = ComObject::new(Stream {
            events: MFCreateEventQueue()?,
            parent: OnceLock::new(),
            descriptor: desc,
            format,
            id,
            worker: Mutex::new(None),
            shutdown: AtomicBool::new(false),
            _lifetime: Lifetime::new(),
        });
        let source = ComObject::new(Source {
            events: MFCreateEventQueue()?,
            attrs,
            descriptor,
            stream,
            running: Mutex::new(false),
            shutdown: AtomicBool::new(false),
            _lifetime: Lifetime::new(),
        });
        let iface = source.to_interface::<IMFMediaSourceEx>();
        let parent: IMFMediaSource = iface.cast()?;
        source
            .stream
            .parent
            .set(parent.downgrade()?)
            .map_err(|_| E_FAIL)?;
        Ok(iface)
    }
}

macro_rules! events {
    ($ty:ty) => {
        impl IMFMediaEventGenerator_Impl for $ty {
            fn GetEvent(
                &self,
                flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS,
            ) -> Result<IMFMediaEvent> {
                unsafe { self.events.GetEvent(flags.0 as u32) }
            }
            fn BeginGetEvent(&self, cb: Ref<IMFAsyncCallback>, state: Ref<IUnknown>) -> Result<()> {
                unsafe { self.events.BeginGetEvent(cb.ok()?, state.as_ref()) }
            }
            fn EndGetEvent(&self, result: Ref<IMFAsyncResult>) -> Result<IMFMediaEvent> {
                unsafe { self.events.EndGetEvent(result.ok()?) }
            }
            fn QueueEvent(
                &self,
                event: u32,
                ext: *const GUID,
                status: HRESULT,
                value: *const PROPVARIANT,
            ) -> Result<()> {
                unsafe { self.events.QueueEventParamVar(event, ext, status, value) }
            }
        }
    };
}
events!(Source_Impl);
events!(Stream_Impl);

fn event(events: &IMFMediaEventQueue, kind: MF_EVENT_TYPE) -> Result<()> {
    unsafe { events.QueueEventParamVar(kind.0 as u32, &GUID::zeroed(), S_OK, ptr::null()) }
}

impl Source {
    fn check(&self) -> Result<()> {
        if self.shutdown.load(Ordering::Acquire) {
            Err(MF_E_SHUTDOWN.into())
        } else {
            Ok(())
        }
    }
}

impl IMFMediaSource_Impl for Source_Impl {
    fn GetCharacteristics(&self) -> Result<u32> {
        self.check()?;
        Ok(MFMEDIASOURCE_IS_LIVE.0 as u32)
    }
    fn CreatePresentationDescriptor(&self) -> Result<IMFPresentationDescriptor> {
        self.check()?;
        unsafe { self.descriptor.Clone() }
    }
    fn Start(
        &self,
        descriptor: Ref<IMFPresentationDescriptor>,
        time_format: *const GUID,
        _position: *const PROPVARIANT,
    ) -> Result<()> {
        let mut running = self.running.lock().map_err(|_| E_FAIL)?;
        self.check()?;
        unsafe {
            if !time_format.is_null() && *time_format != GUID::zeroed() {
                return Err(MF_E_UNSUPPORTED_TIME_FORMAT.into());
            }
            let mut selected = BOOL::default();
            let mut desc = None;
            descriptor
                .ok()?
                .GetStreamDescriptorByIndex(0, &mut selected, &mut desc)?;
            let desc = desc.ok_or(E_INVALIDARG)?;
            if !selected.as_bool() || desc.GetStreamIdentifier()? != 0 {
                return Err(E_INVALIDARG.into());
            }
            let ty = desc.GetMediaTypeHandler()?.GetCurrentMediaType()?;
            if ty.GetGUID(&MF_MT_SUBTYPE)? != MFVideoFormat_NV12
                || ty.GetUINT64(&MF_MT_FRAME_SIZE)? != self.stream.format.size()
            {
                return Err(MF_E_INVALIDMEDIATYPE.into());
            }
            self.stream.running(true)?;
            let stream = self.stream.to_interface::<IMFMediaStream2>();
            let kind = if *running {
                MEUpdatedStream
            } else {
                MENewStream
            };
            self.events
                .QueueEventParamUnk(kind.0 as u32, &GUID::zeroed(), S_OK, &stream)?;
            event(&self.stream.events, MEStreamStarted)?;
            event(&self.events, MESourceStarted)?;
            *running = true;
        }
        Ok(())
    }
    fn Stop(&self) -> Result<()> {
        let mut running = self.running.lock().map_err(|_| E_FAIL)?;
        self.check()?;
        self.stream.running(false)?;
        *running = false;
        event(&self.stream.events, MEStreamStopped)?;
        event(&self.events, MESourceStopped)
    }
    fn Pause(&self) -> Result<()> {
        Err(MF_E_INVALID_STATE_TRANSITION.into())
    }
    fn Shutdown(&self) -> Result<()> {
        let _guard = self.running.lock().map_err(|_| E_FAIL)?;
        if !self.shutdown.swap(true, Ordering::AcqRel) {
            self.stream.shutdown.store(true, Ordering::Release);
            self.stream.running(false)?;
            unsafe {
                let _ = self.stream.events.Shutdown();
                self.events.Shutdown()?;
            }
        }
        Ok(())
    }
}

impl IMFMediaSourceEx_Impl for Source_Impl {
    fn GetSourceAttributes(&self) -> Result<IMFAttributes> {
        self.check()?;
        Ok(self.attrs.clone())
    }
    fn GetStreamAttributes(&self, id: u32) -> Result<IMFAttributes> {
        self.check()?;
        if id != 0 {
            return Err(MF_E_INVALIDSTREAMNUMBER.into());
        }
        self.stream.descriptor.cast()
    }
    fn SetD3DManager(&self, _manager: Ref<IUnknown>) -> Result<()> {
        Ok(())
    }
}

// Frame Server queries IKsControl even for cameras with no hardware controls.
fn no_controls(returned: *mut u32) -> Result<()> {
    if !returned.is_null() {
        unsafe {
            *returned = 0;
        }
    }
    Err(HRESULT::from_win32(ERROR_SET_NOT_FOUND.0).into())
}

impl IKsControl_Impl for Source_Impl {
    fn KsProperty(
        &self,
        _: *const KSIDENTIFIER,
        _: u32,
        _: *mut c_void,
        _: u32,
        n: *mut u32,
    ) -> Result<()> {
        no_controls(n)
    }
    fn KsMethod(
        &self,
        _: *const KSIDENTIFIER,
        _: u32,
        _: *mut c_void,
        _: u32,
        n: *mut u32,
    ) -> Result<()> {
        no_controls(n)
    }
    fn KsEvent(
        &self,
        _: *const KSIDENTIFIER,
        _: u32,
        _: *mut c_void,
        _: u32,
        n: *mut u32,
    ) -> Result<()> {
        no_controls(n)
    }
}

impl IMFGetService_Impl for Source_Impl {
    fn GetService(&self, _: *const GUID, _: *const GUID, out: *mut *mut c_void) -> Result<()> {
        if !out.is_null() {
            unsafe {
                *out = ptr::null_mut();
            }
        }
        Err(MF_E_UNSUPPORTED_SERVICE.into())
    }
}
impl IMFSampleAllocatorControl_Impl for Source_Impl {
    fn SetDefaultAllocator(&self, _: u32, _: Ref<IUnknown>) -> Result<()> {
        Ok(())
    }
    fn GetAllocatorUsage(
        &self,
        id: u32,
        input: *mut u32,
        usage: *mut MFSampleAllocatorUsage,
    ) -> Result<()> {
        if id != 0 {
            return Err(MF_E_INVALIDSTREAMNUMBER.into());
        }
        if usage.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            if !input.is_null() {
                *input = 0;
            }
            *usage = MFSampleAllocatorUsage_UsesCustomAllocator;
        }
        Ok(())
    }
}

impl Stream {
    fn running(&self, enable: bool) -> Result<()> {
        let mut worker = self.worker.lock().map_err(|_| E_FAIL)?;
        if enable {
            if self.shutdown.load(Ordering::Acquire) {
                return Err(MF_E_SHUTDOWN.into());
            }
            if worker.is_none() {
                *worker = Some(samples::Worker::new(
                    self.events.clone(),
                    self.id,
                    self.format,
                )?);
            }
        } else {
            *worker = None;
        }
        Ok(())
    }
}

impl IMFMediaStream_Impl for Stream_Impl {
    fn GetMediaSource(&self) -> Result<IMFMediaSource> {
        self.parent
            .get()
            .and_then(Weak::upgrade)
            .ok_or(MF_E_SHUTDOWN.into())
    }
    fn GetStreamDescriptor(&self) -> Result<IMFStreamDescriptor> {
        if self.shutdown.load(Ordering::Acquire) {
            return Err(MF_E_SHUTDOWN.into());
        }
        Ok(self.descriptor.clone())
    }
    fn RequestSample(&self, token: Ref<IUnknown>) -> Result<()> {
        self.worker
            .lock()
            .map_err(|_| E_FAIL)?
            .as_ref()
            .ok_or(MF_E_INVALIDREQUEST)?
            .request(token.cloned())
    }
}
impl IMFMediaStream2_Impl for Stream_Impl {
    fn SetStreamState(&self, state: MF_STREAM_STATE) -> Result<()> {
        match state {
            MF_STREAM_STATE_STOPPED => self.running(false),
            MF_STREAM_STATE_RUNNING => self.running(true),
            _ => Err(MF_E_INVALID_STATE_TRANSITION.into()),
        }
    }
    fn GetStreamState(&self) -> Result<MF_STREAM_STATE> {
        if self.shutdown.load(Ordering::Acquire) {
            return Err(MF_E_SHUTDOWN.into());
        }
        Ok(if self.worker.lock().map_err(|_| E_FAIL)?.is_some() {
            MF_STREAM_STATE_RUNNING
        } else {
            MF_STREAM_STATE_STOPPED
        })
    }
}
