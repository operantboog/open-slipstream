#import <AppKit/AppKit.h>
#import <pthread/qos.h>

// The calling user is waiting for the AX response. Keep this below the
// emergency interrupt monitor and let the kernel choose the actual priority.
void SlipstreamConfigureAccessibilityWorker(void) {
    (void)pthread_set_qos_class_self_np(QOS_CLASS_USER_INITIATED, 0);
}

// This thread handles physical takeover and Escape, never inference or capture.
// A scheduling hint only. Failure leaves normal system scheduling in place.
void SlipstreamConfigureInterruptMonitor(void) {
    (void)pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
}

// Posting directly to a PID bypasses WindowServer hit testing. A bare CGEvent
// reaches NSApplication with windowNumber == 0 and never reaches the button.
// Create a window-addressed event, leaving posting and the lease checks in Rust.
CGEventRef SlipstreamCreateWindowMouseEvent(CGWindowID window, CGPoint offset,
                                           uint32_t type, int64_t clicks, uint64_t flags) {
    @autoreleasepool {
        // In a different process AppKit cannot look up the NSWindow. The
        // NSEvent -> CGEvent bridge flips Y about the main display. The
        // recipient interprets the resulting point from its window's top left.
        CGFloat height = CGDisplayBounds(CGMainDisplayID()).size.height;
        NSPoint point = NSMakePoint(offset.x, height - offset.y);
        BOOL down = type == NSEventTypeLeftMouseDown || type == NSEventTypeRightMouseDown;
        NSEvent *event = [NSEvent mouseEventWithType:(NSEventType)type
                                          location:point
                                     modifierFlags:(NSEventModifierFlags)flags
                                         timestamp:NSProcessInfo.processInfo.systemUptime
                                      windowNumber:window
                                           context:nil
                                       eventNumber:0
                                        clickCount:clicks
                                          pressure:down ? 1 : 0];
        CGEventRef raw = event.CGEvent;
        if (!raw || event.windowNumber != window ||
            !CGPointEqualToPoint(CGEventGetLocation(raw), offset)) {
            return NULL;
        }
        CGEventRef copy = CGEventCreateCopy(raw);
        if (copy) CGEventSetFlags(copy, (CGEventFlags)flags);
        return copy;
    }
}
