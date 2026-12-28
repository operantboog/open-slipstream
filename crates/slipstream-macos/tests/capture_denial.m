// Test refusal classification without enumerating or capturing any window.
#import "../src/window_capture.m"

int main(void) {
    @autoreleasepool {
#if __MAC_OS_X_VERSION_MAX_ALLOWED >= 260000 && !defined(SLIPSTREAM_TEST_STREAM_CONFIG)
        // Exercise the actual class and selector lookup without a capture.
        if (@available(macOS 26.0, *)) {
            SCScreenshotConfiguration *config = newWindowScreenshotConfiguration();
            if (!config) return 13;
            config.includeChildWindows = NO;
            config.showsCursor = NO;
            if (config.includeChildWindows || config.showsCursor) return 14;
        }
#endif
        NSError *declined = [NSError errorWithDomain:SCStreamErrorDomain
                                               code:SCStreamErrorUserDeclined
                                           userInfo:nil];
        if (!screenCaptureDenied(declined)) return 1;
        if (screenCaptureDenied(nil)) return 2;
        if (screenCaptureDenied([NSError errorWithDomain:@"Unrelated"
                                                    code:SCStreamErrorUserDeclined
                                                userInfo:nil])) return 3;
        for (NSNumber *code in @[@(SCStreamErrorInternalError), @(SCStreamErrorUserStopped),
                                 @(SCStreamErrorMissingEntitlements), @(SCStreamErrorFailedToStart)]) {
            if (screenCaptureDenied([NSError errorWithDomain:SCStreamErrorDomain
                                                        code:code.integerValue
                                                    userInfo:nil])) return 4;
        }

        // Invalid identity exits before any system or permission call.
        uint8_t status = CaptureSecureInput;
        if (SlipstreamCopyWindowFrame(0, 0, 0, CGPointZero, CGSizeZero, NULL, &status)
            || status != CaptureNone) return 5;
        status = CaptureSecureInput;
        if (SlipstreamCopyDisplayJPEG(0, CGPointZero, CGSizeZero, NULL, 0, &status)
            || status != CaptureNone) return 6;

        // A callback can finish after the waiter has given up. Use an
        // unsignalled semaphore for the expired branch, no timer or OS probe.
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        __block atomic_uchar observation = CaptureNone;
        BOOL (^allowed)(BOOL) = ^(BOOL secure) {
            return imageInputAllowed(secure, &observation);
        };
        if (!allowed(NO) || allowed(YES)) return 12;
        // Clearing the external state does not retract a recorded stop.
        (void)allowed(NO);
        if (finishImage(done, DISPATCH_TIME_NOW, &observation, &status)
            || status != 2) return 7;
        status = CaptureNone;
        dispatch_semaphore_signal(done);
        if (finishImage(done, DISPATCH_TIME_NOW, &observation, &status)
            || status != 2) return 8;
        status = CaptureNone;
        atomic_store(&observation, CaptureDenied);
        if (finishImage(done, DISPATCH_TIME_NOW, &observation, &status)
            || status != 0) return 9;
        dispatch_semaphore_signal(done);
        if (finishImage(done, DISPATCH_TIME_NOW, &observation, &status)
            || status != 1) return 10;
        atomic_store(&observation, CaptureNone);
        dispatch_semaphore_signal(done);
        if (!finishImage(done, DISPATCH_TIME_NOW, &observation, &status)
            || status != 0) return 11;
    }
    return 0;
}
