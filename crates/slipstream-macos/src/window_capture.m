#import <Carbon/Carbon.h>
#import <stdatomic.h>
#import <ApplicationServices/ApplicationServices.h>
#import <Foundation/Foundation.h>
#import <ImageIO/ImageIO.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>

static NSData *encodeFrame(CGImageRef image) {
    NSMutableData *data = [NSMutableData data];
    CGImageDestinationRef dest = CGImageDestinationCreateWithData(
        (__bridge CFMutableDataRef)data, CFSTR("public.jpeg"), 1, NULL);
    if (!dest) return nil;
    NSDictionary *options = @{(__bridge NSString *)kCGImageDestinationLossyCompressionQuality: @0.82};
    CGImageDestinationAddImage(dest, image, (__bridge CFDictionaryRef)options);
    BOOL success = CGImageDestinationFinalize(dest);
    CFRelease(dest);
    return success ? data : nil;
}

typedef struct {
    uint32_t width;
    uint32_t height;
} GridSize;

// Local colour matching needs individual sRGB pixels. Lossy chroma
// subsampling and a subsequent JPEG decode only add uncertainty here.
static NSData *sampleFrame(CGImageRef image, GridSize *out) {
    size_t width = CGImageGetWidth(image), height = CGImageGetHeight(image);
    if (!width || !height) return nil;
    // Legacy captures can exceed the modern screenshot size limit.
    CGFloat scale = MIN(1.0, MIN(1920.0 / width, 3840.0 / height));
    width = MAX(1, lround(width * scale));
    height = MAX(1, lround(height * scale));
    CGColorSpaceRef rgb = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    if (!rgb) return nil;
    NSMutableData *data = [NSMutableData dataWithLength:width * height * 4];
    CGContextRef ctx = CGBitmapContextCreate(data.mutableBytes, width, height, 8,
        width * 4, rgb, (CGBitmapInfo)kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big);
    CGColorSpaceRelease(rgb);
    if (!ctx) return nil;
    CGContextSetBlendMode(ctx, kCGBlendModeCopy);
    CGContextDrawImage(ctx, CGRectMake(0, 0, width, height), image);
    CGContextRelease(ctx);
    *out = (GridSize){(uint32_t)width, (uint32_t)height};
    return data;
}

static CGContextRef newDisplayContext(size_t width, size_t height, CGSize space) {
    CGColorSpaceRef rgb = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    if (!rgb) return NULL;
    CGContextRef ctx = CGBitmapContextCreate(NULL, width, height, 8, 0, rgb,
                                             (CGBitmapInfo)kCGImageAlphaNoneSkipLast);
    CGColorSpaceRelease(rgb);
    if (!ctx) return NULL;
    CGRect bounds = CGRectMake(0, 0, width, height);
    CGContextSetRGBFillColor(ctx, 0, 0, 0, 1);
    CGContextFillRect(ctx, bounds);
    CGContextSetShouldAntialias(ctx, NO);
    CGContextScaleCTM(ctx, width / space.width, height / space.height);
    return ctx;
}

// Flatten transparent desktop regions onto opaque black. In addition to
// the OS inclusion filter, clip to the independently verified rectangles.
// Screen coordinates are top-down; the bitmap context is bottom-up.
static NSData *encodeDisplay(CGImageRef image, NSData *regions, CGSize space) {
    size_t count = regions.length / sizeof(CGRect);
    if (!count || count > 512) return nil;
    size_t width = CGImageGetWidth(image), height = CGImageGetHeight(image);
    CGContextRef ctx = newDisplayContext(width, height, space);
    if (!ctx) return nil;
    CGContextClipToRects(ctx, (const CGRect *)regions.bytes, count);
    CGContextDrawImage(ctx, (CGRect){CGPointZero, space}, image);
    CGImageRef clipped = CGBitmapContextCreateImage(ctx);
    CGContextRelease(ctx);
    if (!clipped) return nil;
    NSData *encoded = encodeFrame(clipped);
    CGImageRelease(clipped);
    return encoded;
}

// Byte values shared with capture.rs. No image and no reason means unavailable.
enum { CaptureNone = 0, CaptureDenied = 1, CaptureSecureInput = 2 };

// Only the waiting thread may touch the caller's status. On timeout we
// can still preserve a Secure Input stop already observed by the block,
// but never accept a late image or publish an unconfirmed denial.
static BOOL finishImage(dispatch_semaphore_t done, dispatch_time_t deadline,
                        atomic_uchar *observation, uint8_t *status) {
    BOOL complete = dispatch_semaphore_wait(done, deadline) == 0;
    uint8_t reason = atomic_load(observation);
    *status = (complete || reason == CaptureSecureInput) ? reason : CaptureNone;
    return complete && reason == CaptureNone;
}

static BOOL imageInputAllowed(BOOL secure, atomic_uchar *observation) {
    if (secure) atomic_store(observation, CaptureSecureInput);
    return !secure;
}

// Only the explicit ScreenCaptureKit denial identifies a permissions failure.
// Never forward framework messages, or infer denial from a missing image.
API_AVAILABLE(macos(12.3))
static BOOL screenCaptureDenied(NSError *error) {
    return [error.domain isEqualToString:SCStreamErrorDomain] &&
        error.code == SCStreamErrorUserDeclined;
}

// Bounded semaphore acquisition: tolerate brief (<40 ms) callback wind-down
// without exceeding the caller's overall capture deadline.
static BOOL acquireCaptureSlot(dispatch_semaphore_t available, dispatch_time_t deadline) {
    dispatch_time_t shortWait = dispatch_time(DISPATCH_TIME_NOW, 40 * NSEC_PER_MSEC);
    dispatch_time_t waitUntil = shortWait < deadline ? shortWait : deadline;
    return dispatch_semaphore_wait(available, waitUntil) == 0;
}

// Only reuse the OS content filter, never pixels, authorization or a hit test.
// Rust checks the current PID/start, ID and rect on both sides of every capture.
// Expire the filter independently of subsequent activity; do not retain a stream.
API_AVAILABLE(macos(14.0))
static SCContentFilter *windowFilter(CGWindowID wid, pid_t owner, uint64_t start,
                                     CGRect expected, dispatch_time_t deadline,
                                     dispatch_semaphore_t available, uint8_t *status) {
    static SCContentFilter *cached;
    static CGWindowID key;
    static pid_t pid;
    static uint64_t processStart;
    static CGRect rect;
    static NSTimeInterval expires;
    @synchronized ([SCContentFilter class]) {
        if (cached && key == wid && pid == owner && processStart == start &&
            CGRectEqualToRect(rect, expected) && NSProcessInfo.processInfo.systemUptime < expires) {
            return cached;
        }
    }
    if (!acquireCaptureSlot(available, deadline)) return nil;
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block SCWindow *match = nil;
    __block BOOL declined = NO;
    [SCShareableContent getShareableContentExcludingDesktopWindows:YES onScreenWindowsOnly:YES
          completionHandler:^(SCShareableContent *content, NSError *error) {
        if (error) {
            declined = screenCaptureDenied(error);
        } else {
            for (SCWindow *window in content.windows) {
                if (window.windowID == wid && window.owningApplication.processID == owner &&
                    window.onScreen && CGRectEqualToRect(window.frame, expected)) {
                    match = window;
                    break;
                }
            }
        }
        dispatch_semaphore_signal(available);
        dispatch_semaphore_signal(done);
    }];
    if (dispatch_semaphore_wait(done, deadline)) return nil;
    if (declined || (match && !CGPreflightScreenCaptureAccess())) {
        *status = CaptureDenied;
        return nil;
    }
    if (!match) return nil;
    SCContentFilter *filter = [[SCContentFilter alloc] initWithDesktopIndependentWindow:match];
    @synchronized ([SCContentFilter class]) {
        cached = filter;
        key = wid;
        pid = owner;
        processStart = start;
        rect = expected;
        expires = NSProcessInfo.processInfo.systemUptime + 5.0;
    }
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 5LL * NSEC_PER_SEC),
                   dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{
        @synchronized ([SCContentFilter class]) {
            if (cached == filter) cached = nil;
        }
    });
    return filter;
}

// Both modes share one outstanding OS operation. A late callback can
// only release this slot, never write to a caller's memory or a file.
static dispatch_semaphore_t captureSlot(void) {
    static dispatch_semaphore_t available;
    static dispatch_once_t once;
    dispatch_once(&once, ^{ available = dispatch_semaphore_create(1); });
    return available;
}

#if __MAC_OS_X_VERSION_MAX_ALLOWED >= 260000 && !defined(SLIPSTREAM_TEST_STREAM_CONFIG)
// The 26.5 SDK can link this 26-only class unconditionally, even inside
// @available. Resolve it at runtime so the engine still loads on Sonoma.
API_AVAILABLE(macos(26.0))
static SCScreenshotConfiguration *newWindowScreenshotConfiguration(void) {
    if (![SCScreenshotManager respondsToSelector:
            @selector(captureScreenshotWithFilter:configuration:completionHandler:)]) return nil;
    return [NSClassFromString(@"SCScreenshotConfiguration") new];
}
#endif

API_AVAILABLE(macos(14.2))
static CGImageRef copyImage(SCContentFilter *filter, CGSize size, BOOL buttonGrid,
                            BOOL display, dispatch_time_t deadline,
                            dispatch_semaphore_t available, uint8_t *status) {
    if (!filter || size.width <= 0 || size.height <= 0) return NULL;
    // The colour grid samples an 8x8 interior of a control at least 12
    // points wide. Retina resolution adds no samples. Keep the higher
    // native resolution for ordinary captures (including text/OCR).
    CGFloat scale = MIN(buttonGrid ? 1.0 : filter.pointPixelScale,
                        MIN(1920.0 / size.width, 3840.0 / size.height));
    if (!(scale > 0) || !isfinite(scale)) return NULL;
    size_t width = MAX(1, lround(size.width * scale));
    size_t height = MAX(1, lround(size.height * scale));
    if (IsSecureEventInputEnabled()) {
        *status = CaptureSecureInput;
        return NULL;
    }
    if (!AXIsProcessTrusted() || !acquireCaptureSlot(available, deadline)) return NULL;
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    // ARC owns this reference until both the request and callback finish.
    // A timed-out caller never lends a stack pointer to the completion block.
    __block id retained = nil;
    __block atomic_uchar observation = CaptureNone;
    void (^finish)(CGImageRef, NSError *) = ^(CGImageRef image, NSError *error) {
        @autoreleasepool {
            if (error) {
                if (screenCaptureDenied(error)) atomic_store(&observation, CaptureDenied);
            } else if (image && CGImageGetWidth(image) == width &&
                       CGImageGetHeight(image) == height &&
                       imageInputAllowed(IsSecureEventInputEnabled(), &observation)) {
                retained = (__bridge id)image;
            }
        }
        dispatch_semaphore_signal(available);
        dispatch_semaphore_signal(done);
    };
    BOOL requested = NO;
#if __MAC_OS_X_VERSION_MAX_ALLOWED >= 260000 && !defined(SLIPSTREAM_TEST_STREAM_CONFIG)
    if (@available(macOS 26.0, *)) {
        // Choose the API before submission. A denied or late request must
        // never start a second capture through the stream path.
        SCScreenshotConfiguration *config = display ? nil : newWindowScreenshotConfiguration();
        if (config) {
            config.width = width;
            config.height = height;
            config.showsCursor = NO;
            config.ignoreShadows = YES;
            config.ignoreClipping = YES;
            config.includeChildWindows = NO;
            config.dynamicRange = SCScreenshotDynamicRangeSDR;
            [SCScreenshotManager captureScreenshotWithFilter:filter configuration:config
                completionHandler:^(SCScreenshotOutput *output, NSError *error) {
                    finish(output.sdrImage, error);
                }];
            requested = YES;
        }
    }
#endif
    if (!requested) {
        SCStreamConfiguration *config = [SCStreamConfiguration new];
        config.width = width;
        config.height = height;
        config.showsCursor = NO;
        config.ignoreShadowsSingleWindow = YES;
        config.ignoreGlobalClipSingleWindow = !display;
        config.ignoreShadowsDisplay = YES;
        config.scalesToFit = YES;
        config.preservesAspectRatio = YES;
        // A button sampled through a translucent layer is not an unambiguous
        // colour match. Keep the original alpha for the local classifier.
        config.shouldBeOpaque = !buttonGrid;
        if (buttonGrid) config.backgroundColor = CGColorGetConstantColor(kCGColorClear);
        if (display) {
            // Keep the output aligned with main-display AX coordinates.
            config.backgroundColor = CGColorGetConstantColor(kCGColorBlack);
            config.sourceRect = CGRectMake(0, 0, size.width, size.height);
        }
        config.includeChildWindows = NO;
        [SCScreenshotManager captureImageWithFilter:filter configuration:config
             completionHandler:finish];
    }
    if (!finishImage(done, deadline, &observation, status)) return NULL;
    return (CGImageRef)CFBridgingRetain(retained);
}

API_AVAILABLE(macos(14.2))
static CFDataRef copyDisplayJPEG(SCContentFilter *filter, CGSize size,
                          NSData *regions, dispatch_time_t deadline,
                          dispatch_semaphore_t available, uint8_t *status) {
    CGImageRef image = copyImage(filter, size, NO, YES, deadline, available, status);
    if (!image) return NULL;
    NSData *encoded = encodeDisplay(image, regions, size);
    CGImageRelease(image);
    return CFBridgingRetain(encoded);
}

#if __MAC_OS_X_VERSION_MIN_REQUIRED < 150000
static BOOL legacyScreenAllowed(atomic_uchar *observation) {
    if (!imageInputAllowed(IsSecureEventInputEnabled(), observation)) return NO;
    if (CGPreflightScreenCaptureAccess()) return YES;
    atomic_store(observation, CaptureDenied);
    return NO;
}
#endif

// Before 14.2 even a desktop-independent ScreenCaptureKit window can
// include a child over the approved rectangle. Only on those two releases,
// use the public CoreGraphics option that requests exactly one window ID.
// This is never a fallback after a permission failure or a failed capture.
static CGImageRef copyLegacyWindow(CGWindowID wid, CGRect rect, dispatch_time_t deadline,
                                   dispatch_semaphore_t available, uint8_t *status) {
    if (@available(macOS 14.2, *)) return NULL;
#if __MAC_OS_X_VERSION_MIN_REQUIRED < 150000
    if (!wid || CGRectIsEmpty(rect) || rect.size.width * rect.size.height > 16777216 ||
        dispatch_time(DISPATCH_TIME_NOW, 0) >= deadline ||
        dispatch_semaphore_wait(available, DISPATCH_TIME_NOW)) return NULL;
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block id retained = nil;
    __block atomic_uchar observation = CaptureNone;
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        @autoreleasepool {
            if (AXIsProcessTrusted() && legacyScreenAllowed(&observation) &&
                dispatch_time(DISPATCH_TIME_NOW, 0) < deadline) {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
                CGImageRef image = CGWindowListCreateImage(rect, kCGWindowListOptionIncludingWindow,
                    wid, kCGWindowImageBoundsIgnoreFraming | kCGWindowImageNominalResolution);
#pragma clang diagnostic pop
                if (image) {
                    if (CGImageGetWidth(image) == rect.size.width &&
                        CGImageGetHeight(image) == rect.size.height &&
                        legacyScreenAllowed(&observation)) {
                        retained = (__bridge id)image;
                    }
                    CGImageRelease(image);
                }
            }
        }
        dispatch_semaphore_signal(available);
        dispatch_semaphore_signal(done);
    });
    if (!finishImage(done, deadline, &observation, status)) return NULL;
    return (CGImageRef)CFBridgingRetain(retained);
#else
    (void)wid; (void)rect; (void)deadline; (void)available; (void)status;
    return NULL;
#endif
}

// Compose approved windows back to front at their verified positions.
// The list is in front-to-back CG order. Share one deadline across all IDs.
API_AVAILABLE(macos(14.0))
static CFDataRef copyIndependentWindows(NSArray<SCWindow *> *windows, CGRect bounds,
                                        dispatch_time_t deadline, dispatch_semaphore_t available,
                                        uint8_t *status) {
    CGFloat scale = MIN(1920.0 / bounds.size.width, 3840.0 / bounds.size.height);
    CGContextRef ctx = newDisplayContext(MAX(1, lround(scale * bounds.size.width)),
                                         MAX(1, lround(scale * bounds.size.height)), bounds.size);
    if (!ctx) return NULL;
    for (SCWindow *window in windows.reverseObjectEnumerator) {
        @autoreleasepool {
            if (dispatch_time(DISPATCH_TIME_NOW, 0) >= deadline || !CGPreflightScreenCaptureAccess()) {
                CGContextRelease(ctx);
                return NULL;
            }
            CGRect rect = window.frame;
            CGImageRef image = copyLegacyWindow(window.windowID, rect, deadline, available, status);
            if (!image) {
                CGContextRelease(ctx);
                return NULL;
            }
            rect.origin.x -= CGRectGetMinX(bounds);
            rect.origin.y = CGRectGetMaxY(bounds) - CGRectGetMaxY(rect);
            // Opaque backing prevents contents of a covered window from
            // leaking through the front window's transparency.
            CGContextFillRect(ctx, rect);
            CGContextDrawImage(ctx, rect, image);
            CGImageRelease(image);
        }
    }
    CGImageRef result = CGBitmapContextCreateImage(ctx);
    CGContextRelease(ctx);
    if (!result) return NULL;
    NSData *encoded = encodeFrame(result);
    CGImageRelease(result);
    return CFBridgingRetain(encoded);
}

// Rust consumes a fresh screen permission check immediately before this call.
// The caller owns the result. Never substitute the display or another window.
// Only block-captured strong references survive a deadline. A late callback
// cannot touch a Rust address or inject pixels into a later request.
// Publish a denial only on the waiting thread after a completed callback.
CFDataRef SlipstreamCopyWindowFrame(CGWindowID wid, pid_t owner, uint64_t start,
                                   CGPoint origin, CGSize size, GridSize *grid, uint8_t *status) {
    if (!status) return NULL;
    *status = CaptureNone;
    @autoreleasepool {
        if (@available(macOS 14.0, *)) {
            if (!wid || !start || owner <= 0 || size.width <= 0 || size.height <= 0 ||
                !AXIsProcessTrusted()) return NULL;
            if (IsSecureEventInputEnabled()) {
                *status = CaptureSecureInput;
                return NULL;
            }
            dispatch_semaphore_t available = captureSlot();
            dispatch_time_t deadline = dispatch_time(DISPATCH_TIME_NOW, 500 * NSEC_PER_MSEC);
            CGRect expected = {origin, size};
            SCContentFilter *filter = windowFilter(wid, owner, start, expected, deadline, available, status);
            if (!filter) return NULL;
            CGImageRef image;
            if (@available(macOS 14.2, *)) {
                image = copyImage(filter, size, grid != NULL, NO, deadline, available, status);
            } else {
                image = copyLegacyWindow(wid, expected, deadline, available, status);
            }
            if (!image) return NULL;
            NSData *encoded = grid ? sampleFrame(image, grid) : encodeFrame(image);
            CGImageRelease(image);
            return CFBridgingRetain(encoded);
        }
        return NULL;
    }
}

typedef struct {
    CGWindowID wid;
    pid_t owner;
    CGPoint origin;
    CGSize size;
} ScreenWindow;

// Capture only the already verified window set at its position on the main
// display. Desktop, overlays, dock and menu bar aren't part of this filter.
// There is no unrestricted display fallback if a match is missing.
CFDataRef SlipstreamCopyDisplayJPEG(CGDirectDisplayID did, CGPoint origin, CGSize size,
                                    const ScreenWindow *windows, size_t count, uint8_t *status) {
    if (!status) return NULL;
    *status = CaptureNone;
    @autoreleasepool {
        if (@available(macOS 14.0, *)) {
            if (!windows || !count || count > 512 || !did || did != CGMainDisplayID() ||
                size.width <= 0 || size.height <= 0 || !AXIsProcessTrusted()) return NULL;
            if (IsSecureEventInputEnabled()) {
                *status = CaptureSecureInput;
                return NULL;
            }
            if (!CGPreflightScreenCaptureAccess()) return NULL;
            CGRect bounds = {origin, size};
            if (!CGRectEqualToRect(CGDisplayBounds(did), bounds)) return NULL;
            dispatch_semaphore_t available = captureSlot();
            dispatch_time_t deadline = dispatch_time(DISPATCH_TIME_NOW, 500 * NSEC_PER_MSEC);
            if (!acquireCaptureSlot(available, deadline)) return NULL;
            dispatch_semaphore_t done = dispatch_semaphore_create(0);
            __block SCShareableContent *shareable = nil;
            [SCShareableContent getShareableContentExcludingDesktopWindows:YES onScreenWindowsOnly:YES
                 completionHandler:^(SCShareableContent *content, NSError *error) {
                if (!error) shareable = content;
                dispatch_semaphore_signal(available);
                dispatch_semaphore_signal(done);
            }];
            if (dispatch_semaphore_wait(done, deadline) || !shareable) return NULL;
            SCDisplay *screen = nil;
            for (SCDisplay *candidate in shareable.displays) {
                if (candidate.displayID == did && CGRectEqualToRect(candidate.frame, bounds)) {
                    screen = candidate;
                    break;
                }
            }
            if (!screen) return NULL;
            NSMutableDictionary<NSNumber *, SCWindow *> *visible = [NSMutableDictionary dictionary];
            for (SCWindow *w in shareable.windows) {
                if (w.onScreen && CGRectIntersectsRect(w.frame, bounds)) {
                    if (visible[@(w.windowID)]) return NULL;
                    visible[@(w.windowID)] = w;
                }
            }
            NSMutableArray<SCWindow *> *included = [NSMutableArray arrayWithCapacity:count];
            NSMutableData *regions = [NSMutableData dataWithCapacity:count * sizeof(CGRect)];
            if (!regions) return NULL;
            for (size_t i = 0; i < count; i++) {
                ScreenWindow item = windows[i];
                SCWindow *w = visible[@(item.wid)];
                CGRect expected = {item.origin, item.size};
                if (!w || !item.wid || item.owner <= 0 ||
                    w.owningApplication.processID != item.owner ||
                    !CGRectEqualToRect(w.frame, expected)) return NULL;
                CGRect clip = CGRectIntersection(expected, bounds);
                if (CGRectIsEmpty(clip) || CGRectIsNull(clip)) return NULL;
                clip.origin.x -= CGRectGetMinX(bounds);
                clip.origin.y = CGRectGetMaxY(bounds) - CGRectGetMaxY(clip);
                [regions appendBytes:&clip length:sizeof(clip)];
                [included addObject:w];
                [visible removeObjectForKey:@(item.wid)];
            }
            if (included.count != count || !CGPreflightScreenCaptureAccess()) return NULL;
            if (@available(macOS 14.2, *)) {
                SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:screen
                                                                   includingWindows:included];
                if (!filter) return NULL;
                filter.includeMenuBar = NO;
                return copyDisplayJPEG(filter, size, regions, deadline, available, status);
            }
            return copyIndependentWindows(included, bounds, deadline, available, status);
        }
        return NULL;
    }
}
