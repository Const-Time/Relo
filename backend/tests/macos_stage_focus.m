// Exercise the real notification handlers without opening a window, changing
// Spaces, activating an application, reading input or waiting on a timer.
#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <objc/runtime.h>
#include <assert.h>

@interface TestWindow : NSObject
@property(getter=isVisible) BOOL visible;
@property(getter=isOnActiveSpace) BOOL onActiveSpace;
@property(getter=isKeyWindow) BOOL keyWindow;
@property(getter=isMiniaturized) BOOL miniaturized;
@property(nonatomic, weak) NSWindow *attachedSheet;
@property NSWindowStyleMask styleMask;
@end
@implementation TestWindow
@end

@interface TestApp : NSObject
@property BOOL active;
@property BOOL hidden;
@property(nonatomic, weak) NSWindow *modalWindow;
@property(nonatomic, copy) NSArray *windows;
@property NSUInteger activations;
@property NSApplicationActivationPolicy activationPolicy;
@property pid_t processIdentifier;
@end
static TestApp *app;
@implementation TestApp
+ (instancetype)sharedWorkspace { return app; }
- (NSRunningApplication *)frontmostApplication { return (NSRunningApplication *)(id)self; }
- (void)activate { self.activations++; }
- (void)activateIgnoringOtherApps:(BOOL)ignore { assert(!ignore); [self activate]; }
@end

static BOOL borderless;
static CGEventType recentEvent = kCGEventNull;
static CGEventFlags flags;
static BOOL mouseHeld;
static dispatch_block_t pending;
int kuku_macos_is_borderless_fullscreen(uintptr_t ptr) { return ptr && borderless; }
static void enqueue(dispatch_time_t when, dispatch_queue_t queue, dispatch_block_t block) {
    assert(when && queue == dispatch_get_main_queue() && !pending);
    pending = [block copy];
}

#undef NSApp
#define NSApp app
#define NSWorkspace TestApp
#define CGEventSourceFlagsState(s) ((void)(s), flags)
#define CGEventSourceButtonState(s,button) ((void)(s), mouseHeld && (button) == kCGMouseButtonLeft)
#define CGEventSourceSecondsSinceLastEventType(s,t) ((void)(s), (t) == recentEvent ? 0.05 : 60.0)
#define dispatch_after enqueue
#import "../src/macos_stage_focus.m"

static void notify(NSNotificationName name, id object) {
    [NSNotificationCenter.defaultCenter postNotificationName:name object:object];
}

static void resign(KRStageFocus *guard, NSTimeInterval elapsed) {
    assert(guard.armedAt > 0);
    guard.armedAt = NSProcessInfo.processInfo.systemUptime - elapsed;
    app.active = NO;
    notify(NSApplicationDidResignActiveNotification, app);
    assert(!guard.armedAt);
}

static void drain(BOOL expected) {
    assert(pending);
    NSUInteger before = app.activations;
    dispatch_block_t block = pending;
    pending = nil;
    block();
    assert(app.activations == before + (expected ? 1 : 0));
}

static void refocus(void) {
    app.active = YES;
    notify(NSApplicationDidBecomeActiveNotification, app);
}

int main(void) {
    @autoreleasepool {
        app = [TestApp new];
        app.active = YES;
        app.activationPolicy = NSApplicationActivationPolicyRegular;
        app.processIdentifier = NSProcessInfo.processInfo.processIdentifier + 1;
        TestWindow *win = [TestWindow new];
        win.visible = win.keyWindow = win.onActiveSpace = YES;
        app.windows = @[win];
        uintptr_t ptr = (uintptr_t)(__bridge void *)win;
        kuku_macos_stage_focus_changed(ptr);
        KRStageFocus *guard = objc_getAssociatedObject(win, &kStageFocusKey);
        assert(guard && !guard.armedAt);

        // Green button and toolbar share one recovery. Repeated activations
        // during cooldown must not cause a focus tug-of-war.
        win.styleMask = NSWindowStyleMaskFullScreen;
        notify(NSWindowDidEnterFullScreenNotification, win);
        resign(guard, 1.10);
        drain(YES);
        refocus();
        notify(NSWindowDidBecomeKeyNotification, win);
        assert(!guard.armedAt);
        guard.retryAfter = 0;
        win.styleMask = 0;
        borderless = YES;
        kuku_macos_stage_focus_changed(ptr);
        resign(guard, 2.0);
        drain(YES);
        guard.retryAfter = 0;

        for (NSNumber *elapsed in @[@0.03, @3.0]) {
            refocus();
            resign(guard, elapsed.doubleValue);
            assert(!pending);
        }
        for (NSNumber *kind in @[@(kCGEventKeyDown), @(kCGEventKeyUp), @(kCGEventFlagsChanged),
                                  @(kCGEventScrollWheel), @(kCGEventLeftMouseDown),
                                  @(kCGEventRightMouseUp), @(kCGEventOtherMouseDragged)]) {
            refocus();
            recentEvent = kind.unsignedIntValue;
            resign(guard, 1.1);
            assert(!pending);
        }
        recentEvent = kCGEventNull;
        refocus();
        flags = kCGEventFlagMaskCommand;
        resign(guard, 1.1);
        assert(!pending);
        flags = 0;
        refocus();
        mouseHeld = YES;
        resign(guard, 1.1);
        assert(!pending);
        mouseHeld = NO;

        // An explicit switch or window lifecycle event can race the timer.
        for (NSNotificationName name in @[NSWindowWillMiniaturizeNotification,
                                          NSWindowWillExitFullScreenNotification,
                                          NSWindowWillCloseNotification]) {
            refocus();
            resign(guard, 1.1);
            notify(name, win);
            drain(NO);
        }
        refocus(); resign(guard, 1.1); recentEvent = kCGEventKeyDown; drain(NO);
        recentEvent = kCGEventNull;
        refocus(); resign(guard, 1.1); win.onActiveSpace = NO; drain(NO);
        win.onActiveSpace = YES;
        refocus(); resign(guard, 1.1); win.visible = NO; drain(NO);
        win.visible = YES;
        refocus(); resign(guard, 1.1); borderless = NO; drain(NO);
        borderless = YES;
        refocus(); resign(guard, 1.1); notify(NSApplicationWillHideNotification, app); drain(NO);
        refocus(); resign(guard, 1.1); notify(NSWindowDidBecomeKeyNotification, [TestWindow new]); drain(NO);
        refocus(); resign(guard, 1.1); refocus(); drain(NO);
        refocus(); resign(guard, 1.1); app.activationPolicy = NSApplicationActivationPolicyAccessory; drain(NO);
        app.activationPolicy = NSApplicationActivationPolicyRegular;
        refocus(); resign(guard, 1.1); app.processIdentifier--; drain(NO);
        app.processIdentifier++;

        // Moving to another KuKu window or answering a sheet is intentional.
        TestWindow *other = [TestWindow new];
        other.visible = other.onActiveSpace = YES;
        app.windows = @[win, other];
        refocus();
        kuku_macos_stage_focus_changed((uintptr_t)(__bridge void *)other);
        KRStageFocus *second = objc_getAssociatedObject(other, &kStageFocusKey);
        assert(guard.armedAt && second && !second.armedAt);
        win.keyWindow = NO;
        other.keyWindow = YES;
        notify(NSWindowDidBecomeKeyNotification, other);
        assert(!guard.armedAt && second.armedAt);
        resign(second, 1.1);
        other.attachedSheet = (NSWindow *)(id)win;
        drain(NO);
        other.attachedSheet = nil;
        refocus();
        resign(second, 1.1);
        app.modalWindow = (NSWindow *)(id)win;
        drain(NO);
        app.modalWindow = nil;
        refocus();
        resign(second, 1.1);
        app.windows = @[win];
        other = nil;
        drain(NO);
        assert(app.activations == 2);
        puts("Fullscreen recovery, manual switches, cooldown and cancellation passed.");
    }
    return 0;
}
