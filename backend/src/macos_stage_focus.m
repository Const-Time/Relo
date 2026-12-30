// Keep the recovery local to a remote window. A fullscreen Space and KuKu's
// borderless mode have different entry notifications, but share activation.
#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <objc/runtime.h>

extern int kuku_macos_is_borderless_fullscreen(uintptr_t ns_window_ptr);

static const char kStageFocusKey;

// No event tap or key contents. A switch by keyboard, click, drag or trackpad
// must win over the short recovery window, including during the delayed check.
static BOOL krRecentSwitchInput(void) {
    const CGEventSourceStateID state = kCGEventSourceStateCombinedSessionState;
    const CGEventFlags modifiers = kCGEventFlagMaskCommand | kCGEventFlagMaskControl |
        kCGEventFlagMaskAlternate | kCGEventFlagMaskShift;
    if ((CGEventSourceFlagsState(state) & modifiers) ||
        CGEventSourceButtonState(state, kCGMouseButtonLeft) ||
        CGEventSourceButtonState(state, kCGMouseButtonRight) ||
        CGEventSourceButtonState(state, kCGMouseButtonCenter)) return YES;
    const CGEventType events[] = {
        kCGEventKeyDown, kCGEventKeyUp, kCGEventFlagsChanged, kCGEventScrollWheel,
        kCGEventLeftMouseDown, kCGEventLeftMouseUp, kCGEventLeftMouseDragged,
        kCGEventRightMouseDown, kCGEventRightMouseUp, kCGEventRightMouseDragged,
        kCGEventOtherMouseDown, kCGEventOtherMouseUp, kCGEventOtherMouseDragged
    };
    for (size_t i = 0; i < sizeof(events) / sizeof(events[0]); i++) {
        if (CGEventSourceSecondsSinceLastEventType(state, events[i]) < 0.55) return YES;
    }
    return NO;
}

@interface KRStageFocus : NSObject
@property(nonatomic, weak) NSWindow *window;
@property(nonatomic) NSTimeInterval armedAt;
@property(nonatomic) NSTimeInterval retryAfter;
@property(nonatomic) NSUInteger generation;
@end

@implementation KRStageFocus

- (instancetype)initWithWindow:(NSWindow *)win {
    if ((self = [super init])) {
        _window = win;
        NSNotificationCenter *nc = NSNotificationCenter.defaultCenter;
        [nc addObserver:self selector:@selector(arm:) name:NSWindowDidEnterFullScreenNotification object:win];
        [nc addObserver:self selector:@selector(arm:) name:NSApplicationDidBecomeActiveNotification object:NSApp];
        [nc addObserver:self selector:@selector(blur:) name:NSApplicationDidResignActiveNotification object:NSApp];
        [nc addObserver:self selector:@selector(cancel:) name:NSApplicationWillHideNotification object:NSApp];
        [nc addObserver:self selector:@selector(cancel:) name:NSWindowWillMiniaturizeNotification object:win];
        [nc addObserver:self selector:@selector(cancel:) name:NSWindowWillExitFullScreenNotification object:win];
        [nc addObserver:self selector:@selector(cancel:) name:NSWindowWillCloseNotification object:win];
        [nc addObserver:self selector:@selector(keyChanged:) name:NSWindowDidBecomeKeyNotification object:nil];
    }
    return self;
}

- (void)cancel:(NSNotification *)note {
    _armedAt = 0;
    _generation++;
}

- (BOOL)eligible {
    NSWindow *win = _window;
    if (!win || !win.visible || !win.onActiveSpace || win.miniaturized || win.attachedSheet ||
        NSApp.hidden || NSApp.modalWindow) return NO;
    return (win.styleMask & NSWindowStyleMaskFullScreen) != 0 ||
           kuku_macos_is_borderless_fullscreen((uintptr_t)(__bridge void *)win);
}

- (void)arm:(NSNotification *)note {
    [self cancel:nil];
    NSTimeInterval now = NSProcessInfo.processInfo.systemUptime;
    if (now >= _retryAfter && NSApp.active && _window.keyWindow && [self eligible]) {
        _armedAt = now;
    }
}

- (void)keyChanged:(NSNotification *)note {
    if (note.object == _window) [self arm:note];
    else [self cancel:note];
}

- (void)blur:(NSNotification *)note {
    NSTimeInterval start = _armedAt;
    [self cancel:nil];
    if (!start) return;
    NSTimeInterval age = NSProcessInfo.processInfo.systemUptime - start;
    // Native fullscreen can finish animating after the app has become active.
    // Use the input timestamps above for the longer user-interaction grace period.
    if (age < 0.15 || age > 2.5 || ![self eligible] || krRecentSwitchInput()) return;

    // Wait for hide/Space changes and key-window notifications to settle.
    // Request activation once, never pin the window or fight another app.
    NSUInteger generation = _generation;
    __weak KRStageFocus *weakSelf = self;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 90 * NSEC_PER_MSEC),
                   dispatch_get_main_queue(), ^{
        KRStageFocus *guard = weakSelf;
        if (!guard || generation != guard.generation || NSApp.active ||
            ![guard eligible] || krRecentSwitchInput()) return;
        NSTimeInterval now = NSProcessInfo.processInfo.systemUptime;
        if (now - start > 2.8) return;
        NSRunningApplication *peer = NSWorkspace.sharedWorkspace.frontmostApplication;
        if (!peer || peer.processIdentifier == NSProcessInfo.processInfo.processIdentifier ||
            peer.activationPolicy != NSApplicationActivationPolicyRegular) return;
        guard.retryAfter = now + 10;
        if (@available(macOS 14.0, *)) [NSApp activate];
        else [NSApp activateIgnoringOtherApps:NO];
    });
}
@end

void kuku_macos_stage_focus_changed(uintptr_t ptr) {
    if (!ptr) return;
    dispatch_block_t work = ^{
        for (NSWindow *win in NSApp.windows) {
            if ((uintptr_t)(__bridge void *)win != ptr) continue;
            KRStageFocus *guard = objc_getAssociatedObject(win, &kStageFocusKey);
            if (!guard) {
                guard = [[KRStageFocus alloc] initWithWindow:win];
                objc_setAssociatedObject(win, &kStageFocusKey, guard, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
            }
            [guard arm:nil];
            break;
        }
    };
    if (NSThread.isMainThread) work();
    else dispatch_async(dispatch_get_main_queue(), work);
}
