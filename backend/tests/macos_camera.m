// Deterministic native encoder test. No capture hardware or camera access.
#import "../src/macos_camera.m"
#include <assert.h>

static void feed(KRCamera *cam, int height, int index) {
    CVPixelBufferRef pixels = NULL;
    NSDictionary *attrs = @{(NSString *)kCVPixelBufferIOSurfacePropertiesKey:@{}};
    assert(CVPixelBufferCreate(NULL, height*16/9, height,
        kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
        (__bridge CFDictionaryRef)attrs, &pixels) == kCVReturnSuccess);
    assert(CVPixelBufferLockBaseAddress(pixels, 0) == kCVReturnSuccess);
    for (int i = 0; i < 2; i++) {
        size_t len = CVPixelBufferGetBytesPerRowOfPlane(pixels,i) * CVPixelBufferGetHeightOfPlane(pixels,i);
        memset(CVPixelBufferGetBaseAddressOfPlane(pixels,i), i ? 128 : 16 + index * 6, len);
    }
    CVPixelBufferUnlockBaseAddress(pixels, 0);
    CMVideoFormatDescriptionRef format = NULL;
    assert(!CMVideoFormatDescriptionCreateForImageBuffer(NULL,pixels,&format));
    CMSampleTimingInfo timing = { CMTimeMake(1,30), CMTimeMake(index,30), kCMTimeInvalid };
    CMSampleBufferRef sample = NULL;
    assert(!CMSampleBufferCreateReadyWithImageBuffer(NULL,pixels,format,&timing,&sample));
    [cam encode:sample];
    assert(!VTCompressionSessionCompleteFrames(cam->_encoder,kCMTimeInvalid));
    CFRelease(sample);
    CFRelease(format);
    CVPixelBufferRelease(pixels);
}

// Use the same retained handle and close function as the Rust capture guard.
// A new caller must get an IDR and the old encoder must not keep its owner alive.
static void check_restarts(int height) {
    for (int cycle = 0; cycle < 10; cycle++) {
        __weak KRCamera *old = nil;
        @autoreleasepool {
            KRCamera *cam = [KRCamera new];
            old = cam;
            assert(KRSetupEncoder(cam, height));
            feed(cam, height, 0);
            assert(cam->_key && cam->_frame.length > 4);
            void *handle = (__bridge_retained void *)cam;
            cam = nil;
            kr_camera_close(handle);
        }
        assert(old == nil);
    }
}

int main(int argc, const char **argv) {
    @autoreleasepool {
        assert(argc == 2);
        int height = atoi(argv[1]);
        assert(height == 720 || height == 1080);
        check_restarts(height);
        KRCamera *cam = [KRCamera new];
        assert(KRSetupEncoder(cam, height));
        int frames = 0, keys = 0;
        for (int i = 0; i < 30; i++) {
            if (i == 15) cam->_force = YES;
            feed(cam, height, i);
            @synchronized(cam) {
                assert(!cam->_failed);
                if (!cam->_frame) continue;
                assert(cam->_frame.length > 4);
                assert(!memcmp(cam->_frame.bytes, "\x00\x00\x00\x01", 4));
                if (cam->_key) {
                    assert((((const uint8_t *)cam->_frame.bytes)[4] & 31) == 7);
                    keys++;
                }
                assert(fwrite(cam->_frame.bytes,1,cam->_frame.length,stdout) == cam->_frame.length);
                cam->_frame = nil;
                frames++;
            }
        }
        [cam close];
        fprintf(stderr,"%dp: %d frames, %d keyframes\n",height,frames,keys);
        assert(frames == 24 && keys >= 2);
    }
    return 0;
}
