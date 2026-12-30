// Continuity Camera is a normal AVFoundation input. Never select a replacement
// when a user's explicitly chosen phone disappears.
#import <AVFoundation/AVFoundation.h>
#import <VideoToolbox/VideoToolbox.h>
#import <WebKit/WebKit.h>
#import <objc/runtime.h>

// Invoked on the webview's main thread. Only the window renewing the camera
// lease needs its timer to keep running when macOS switches full-screen Spaces.
void kr_camera_webview_active(void *ptr, uint64_t token, bool active) {
    if (@available(macOS 14.0, *)) {
        static char originalKey, ownerKey;
        WKWebView *view = (__bridge WKWebView *)ptr;
        if (!view || ![NSThread isMainThread]) return;
        WKPreferences *prefs = view.configuration.preferences;
        NSNumber *original = objc_getAssociatedObject(view, &originalKey);
        if (active) {
            if (!original) {
                objc_setAssociatedObject(view, &originalKey, @(prefs.inactiveSchedulingPolicy),
                                         OBJC_ASSOCIATION_RETAIN_NONATOMIC);
            }
            objc_setAssociatedObject(view, &ownerKey, @(token), OBJC_ASSOCIATION_RETAIN_NONATOMIC);
            prefs.inactiveSchedulingPolicy = WKInactiveSchedulingPolicyNone;
        } else if (original && [objc_getAssociatedObject(view, &ownerKey) isEqual:@(token)]) {
            prefs.inactiveSchedulingPolicy = (WKInactiveSchedulingPolicy)original.integerValue;
            objc_setAssociatedObject(view, &originalKey, nil, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
            objc_setAssociatedObject(view, &ownerKey, nil, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
        }
    }
}

bool kr_camera_authorized(void) {
    return [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeVideo] == AVAuthorizationStatusAuthorized;
}

static NSArray<AVCaptureDevice *> *KRCameras(void) {
    NSArray *types;
    if (@available(macOS 14.0, *)) {
        types = @[AVCaptureDeviceTypeContinuityCamera, AVCaptureDeviceTypeBuiltInWideAngleCamera,
                  AVCaptureDeviceTypeExternal];
    } else {
        types = @[AVCaptureDeviceTypeExternalUnknown, AVCaptureDeviceTypeBuiltInWideAngleCamera];
    }
    return [AVCaptureDeviceDiscoverySession discoverySessionWithDeviceTypes:types
        mediaType:AVMediaTypeVideo position:AVCaptureDevicePositionUnspecified].devices;
}

// Called only on a background thread after the user opens the camera chooser.
char *kr_camera_list(void) {
    @autoreleasepool {
        AVAuthorizationStatus status = [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeVideo];
        if (status == AVAuthorizationStatusNotDetermined) {
            dispatch_semaphore_t wait = dispatch_semaphore_create(0);
            [AVCaptureDevice requestAccessForMediaType:AVMediaTypeVideo completionHandler:^(BOOL granted) {
                dispatch_semaphore_signal(wait);
            }];
            dispatch_semaphore_wait(wait, dispatch_time(DISPATCH_TIME_NOW, 60 * NSEC_PER_SEC));
            status = [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeVideo];
        }
        if (status != AVAuthorizationStatusAuthorized) return NULL;
        NSMutableArray *devices = [NSMutableArray array];
        for (AVCaptureDevice *d in KRCameras()) {
            BOOL phone = NO;
            if (@available(macOS 13.0, *)) phone = d.isContinuityCamera;
            [devices addObject:@{@"id": d.uniqueID, @"name": d.localizedName, @"iphone": @(phone)}];
        }
        NSData *json = [NSJSONSerialization dataWithJSONObject:devices options:0 error:nil];
        return json ? strndup(json.bytes, json.length) : NULL;
    }
}
void kr_camera_free(char *s) { free(s); }

@interface KRCamera : NSObject <AVCaptureVideoDataOutputSampleBufferDelegate> {
@public
    AVCaptureSession *_session;
    AVCaptureDevice *_device;
    AVCaptureVideoDataOutput *_output;
    dispatch_queue_t _queue;
    VTCompressionSessionRef _encoder;
    CMTime _next;
    int _appliedBitrate;
    NSData *_frame;
    BOOL _key;
    BOOL _force;
    BOOL _failed;
    int _bitrate;
    int _maxBitrate;
    NSUInteger _successes;
}
- (void)encode:(CMSampleBufferRef)sample;
- (void)close;
@end

// VideoToolbox produces length-prefixed NAL units. Emit one Annex B access
// unit, including the parameter sets at each IDR so a decoder can resync.
static NSData *KRAnnexB(CMSampleBufferRef sample, BOOL key) {
    static const uint8_t start[] = {0,0,0,1};
    NSMutableData *out = [NSMutableData data];
    CMFormatDescriptionRef desc = CMSampleBufferGetFormatDescription(sample);
    size_t sets = 0;
    int prefix = 0;
    if (!desc || CMVideoFormatDescriptionGetH264ParameterSetAtIndex(desc,0,NULL,NULL,&sets,&prefix)
        || prefix != 4) return nil;
    if (key) {
        for (size_t i = 0; i < sets; ++i) {
            const uint8_t *bytes = NULL;
            size_t len = 0;
            if (CMVideoFormatDescriptionGetH264ParameterSetAtIndex(desc,i,&bytes,&len,NULL,NULL))
                return nil;
            [out appendBytes:start length:4];
            [out appendBytes:bytes length:len];
        }
    }
    CMBlockBufferRef buf = CMSampleBufferGetDataBuffer(sample);
    if (!buf) return nil;
    size_t size = CMBlockBufferGetDataLength(buf);
    if (!size || size > 1024*1024) return nil;
    NSMutableData *avcc = [NSMutableData dataWithLength:size];
    if (CMBlockBufferCopyDataBytes(buf,0,size,avcc.mutableBytes)) return nil;
    const uint8_t *data = avcc.bytes;
    for (size_t i = 0; i < size;) {
        if (size - i < 4) return nil;
        uint32_t n;
        memcpy(&n,data+i,4);
        n = CFSwapInt32BigToHost(n);
        i += 4;
        if (!n || n > size - i) return nil;
        [out appendBytes:start length:4];
        [out appendBytes:data+i length:n];
        i += n;
    }
    return out;
}

static void KREncoded(void *opaque, void *source, OSStatus status, VTEncodeInfoFlags flags,
                      CMSampleBufferRef sample) {
    @autoreleasepool {
        KRCamera *cam = (__bridge KRCamera *)opaque;
        if (status || !sample || !CMSampleBufferDataIsReady(sample)) {
            @synchronized(cam) { cam->_force = YES; }
            return;
        }
        NSArray *attachments = (__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample, false);
        BOOL key = ![attachments.firstObject[(__bridge NSString *)kCMSampleAttachmentKey_NotSync] boolValue];
        NSData *data = KRAnnexB(sample, key);
        @synchronized(cam) {
            if (!data || data.length > 1024*1024 || (cam->_frame && !key)) {
                cam->_force = YES;
                return;
            }
            cam->_frame = data;
            cam->_key = key;
        }
    }
}

@implementation KRCamera
- (void)captureOutput:(AVCaptureOutput *)output didOutputSampleBuffer:(CMSampleBufferRef)sample
       fromConnection:(AVCaptureConnection *)connection {
    [self encode:sample];
}

- (void)encode:(CMSampleBufferRef)sample {
    @autoreleasepool {
        CMTime time = CMSampleBufferGetPresentationTimeStamp(sample);
        // Keep a running deadline. A relative 1/24 s cutoff would halve a 30 Hz camera to 15 fps.
        if (!CMTIME_IS_NUMERIC(time)) return;
        if (!CMTIME_IS_VALID(_next) || fabs(CMTimeGetSeconds(CMTimeSubtract(time, _next))) > 0.5)
            _next = time;
        if (CMTimeCompare(time, _next) < 0) return;
        _next = CMTimeAdd(_next, CMTimeMake(1,24));
        BOOL force;
        int rate;
        @synchronized(self) {
            if (_frame) return; // Only encode when the transport has drained the last frame.
            force = _force;
            _force = NO;
            rate = _bitrate;
        }
        if (_appliedBitrate != rate) {
            VTSessionSetProperty(_encoder,kVTCompressionPropertyKey_AverageBitRate,(__bridge CFNumberRef)@(rate));
            _appliedBitrate = rate;
        }
        NSDictionary *options = force ? @{(__bridge NSString *)kVTEncodeFrameOptionKey_ForceKeyFrame:@YES} : nil;
        CVImageBufferRef image = CMSampleBufferGetImageBuffer(sample);
        if (!image || VTCompressionSessionEncodeFrame(_encoder,image,time,kCMTimeInvalid,
                (__bridge CFDictionaryRef)options,NULL,NULL)) {
            @synchronized(self) { _failed = YES; }
        }
    }
}
- (void)close {
    [_output setSampleBufferDelegate:nil queue:NULL];
    [_session stopRunning];
    if (_queue) dispatch_sync(_queue, ^{});
    if (_encoder) {
        VTCompressionSessionInvalidate(_encoder);
        CFRelease(_encoder);
        _encoder = NULL;
    }
}
@end

static BOOL KRSetupEncoder(KRCamera *cam, int height) {
    cam->_next = kCMTimeInvalid;
    cam->_force = YES;
    cam->_bitrate = cam->_maxBitrate = height == 1080 ? 3500000 : 1800000;
    if (VTCompressionSessionCreate(NULL,height * 16 / 9,height,kCMVideoCodecType_H264,
        NULL,NULL,NULL,KREncoded,(__bridge void *)cam,&cam->_encoder)) return NO;
    NSDictionary *props = @{
        (__bridge NSString *)kVTCompressionPropertyKey_RealTime:@YES,
        (__bridge NSString *)kVTCompressionPropertyKey_AllowFrameReordering:@NO,
        (__bridge NSString *)kVTCompressionPropertyKey_ProfileLevel:(__bridge NSString *)kVTProfileLevel_H264_Baseline_AutoLevel,
        (__bridge NSString *)kVTCompressionPropertyKey_ExpectedFrameRate:@24,
        (__bridge NSString *)kVTCompressionPropertyKey_MaxKeyFrameInterval:@48
    };
    if (VTSessionSetProperties(cam->_encoder,(__bridge CFDictionaryRef)props) ||
        VTCompressionSessionPrepareToEncodeFrames(cam->_encoder)) {
        [cam close]; return NO;
    }
    return YES;
}

void *kr_camera_open(const char *identifier, int height) {
    @autoreleasepool {
        if ((height != 720 && height != 1080) || !kr_camera_authorized())
            return NULL;
        KRCamera *cam = [KRCamera new];
        NSString *uid = [NSString stringWithUTF8String:identifier];
        for (AVCaptureDevice *device in KRCameras()) {
            if ([device.uniqueID isEqual:uid]) { cam->_device = device; break; }
        }
        if (!cam->_device || !cam->_device.connected) return NULL;
        AVCaptureDeviceInput *input = [AVCaptureDeviceInput deviceInputWithDevice:cam->_device error:nil];
        AVCaptureSession *session = cam->_session = [AVCaptureSession new];
        if (!input || ![session canAddInput:input]) return NULL;
        [session addInput:input];
        AVCaptureSessionPreset preset = height == 1080 ? AVCaptureSessionPreset1920x1080 : AVCaptureSessionPreset1280x720;
        if (![session canSetSessionPreset:preset]) return NULL;
        session.sessionPreset = preset;
        AVCaptureVideoDataOutput *out = cam->_output = [AVCaptureVideoDataOutput new];
        out.videoSettings = @{(NSString *)kCVPixelBufferPixelFormatTypeKey:
            @(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange)};
        out.alwaysDiscardsLateVideoFrames = YES;
        if (![session canAddOutput:out]) return NULL;
        [session addOutput:out];
        cam->_queue = dispatch_queue_create("com.kukuvm.remote.camera",DISPATCH_QUEUE_SERIAL);
        if (!KRSetupEncoder(cam, height)) return NULL;
        [out setSampleBufferDelegate:cam queue:cam->_queue];
        [session startRunning];
        if (!session.running) { [cam close]; return NULL; }
        return (__bridge_retained void *)cam;
    }
}

// A bounded handoff; the Rust owner polls on its blocking capture thread.
int kr_camera_read(void *handle, uint8_t *dest, size_t capacity, bool *key, int feedback) {
    @autoreleasepool {
        KRCamera *cam = (__bridge KRCamera *)handle;
        if (!cam->_device.connected || !cam->_session.running || cam->_device.suspended) return -1;
        @synchronized(cam) {
            if (cam->_failed) return -1;
            if (feedback) {
                cam->_force = YES;
                cam->_successes = 0;
                if (feedback == 2) cam->_bitrate = MAX(450000,cam->_bitrate * 3 / 4);
            }
            size_t count = cam->_frame.length;
            if (!count) return 0;
            if (count > capacity) return -1;
            if (++cam->_successes == 72) {
                cam->_bitrate = MIN(cam->_maxBitrate, cam->_bitrate + 120000);
                cam->_successes = 0;
            }
            memcpy(dest,cam->_frame.bytes,count);
            *key = cam->_key;
            cam->_frame = nil;
            return (int)count;
        }
    }
}

void kr_camera_close(void *handle) {
    @autoreleasepool {
        KRCamera *cam = (__bridge_transfer KRCamera *)handle;
        [cam close];
    }
}
