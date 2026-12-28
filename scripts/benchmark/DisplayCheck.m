// Optional, interactive Mac check. Both windows belong to this process.
// Keep pixels in memory and report only the outcome of each assertion.
#import <AppKit/AppKit.h>
#import "../../crates/slipstream-macos/src/window_capture.m"

typedef enum { green, red, black } Swatch;

static BOOL sample(CGImageRef image, CGSize space, CGPoint point, Swatch expected) {
    CGRect pixel = CGRectMake(floor(point.x * CGImageGetWidth(image) / space.width),
                              floor(point.y * CGImageGetHeight(image) / space.height), 1, 1);
    CGImageRef crop = CGImageCreateWithImageInRect(image, pixel);
    if (!crop) return NO;
    uint8_t rgb[4] = {};
    CGColorSpaceRef colors = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    CGContextRef context = CGBitmapContextCreate(rgb, 1, 1, 8, 4, colors,
                                                 (CGBitmapInfo)kCGImageAlphaPremultipliedLast);
    CGColorSpaceRelease(colors);
    if (context) {
        CGContextDrawImage(context, CGRectMake(0, 0, 1, 1), crop);
        CGContextRelease(context);
    }
    CGImageRelease(crop);
    if (!context) return NO;
    if (expected == green) return rgb[1] > MAX(rgb[0], rgb[2]) + 55;
    if (expected == red) return rgb[0] > MAX(rgb[1], rgb[2]) + 55;
    return MAX(rgb[0], MAX(rgb[1], rgb[2])) < 12;
}

static CGImageRef decodeFrame(CFDataRef jpeg) {
    if (!jpeg) return NULL;
    CGImageSourceRef source = CGImageSourceCreateWithData(jpeg, NULL);
    CFRelease(jpeg);
    if (!source) return NULL;
    CGImageRef image = CGImageSourceCreateImageAtIndex(source, 0, NULL);
    CFRelease(source);
    return image;
}

static BOOL check(CGDirectDisplayID display, CGRect bounds, ScreenWindow parent,
                  ScreenWindow child, BOOL includeChild) {
    ScreenWindow frontToBack[] = {child, parent};
    uint8_t status = CaptureSecureInput;
    CGImageRef image = decodeFrame(SlipstreamCopyDisplayJPEG(display, bounds.origin, bounds.size,
        includeChild ? frontToBack : &parent, includeChild ? 2 : 1, &status));
    if (!image) return NO;
    CGFloat y = parent.origin.y + parent.size.height / 2;
    // The child straddles the right edge. Test both the overlap (inside
    // the parent's approved rectangle) and the portion outside the parent.
    BOOL correct = status == CaptureNone &&
        sample(image, bounds.size, CGPointMake(parent.origin.x + 40, y), green) &&
        sample(image, bounds.size, CGPointMake(child.origin.x + 40, y), includeChild ? red : green) &&
        sample(image, bounds.size, CGPointMake(child.origin.x + 140, y), includeChild ? red : black);
    CGImageRelease(image);
    return correct;
}

static int exercise(CGDirectDisplayID display, CGRect bounds, ScreenWindow parent,
                    ScreenWindow child, ScreenWindow translucent) {
    if (!check(display, bounds, parent, child, NO)) return 3;
    if (!check(display, bounds, parent, child, YES)) return 4;
    if (!check(display, bounds, parent, child, NO)) return 5;
    ScreenWindow moved = parent, other = parent, duplicate[] = {parent, parent};
    moved.origin.x += 1;
    other.owner++;
    uint8_t status = CaptureNone;
    if (SlipstreamCopyDisplayJPEG(display, bounds.origin, bounds.size, &moved, 1, &status)) return 6;
    if (SlipstreamCopyDisplayJPEG(display, bounds.origin, bounds.size, &other, 1, &status)) return 7;
    if (SlipstreamCopyDisplayJPEG(display, bounds.origin, bounds.size, duplicate, 2, &status)) return 8;
    if (SlipstreamCopyDisplayJPEG(display, bounds.origin, bounds.size, NULL, 0, &status)) return 9;
    status = CaptureDenied;
    CGImageRef image = decodeFrame(SlipstreamCopyWindowFrame(
        parent.wid, parent.owner, 1, parent.origin, parent.size, NULL, &status));
    if (!image) return 11;
    BOOL isolated = sample(image, parent.size, CGPointMake(160, 50), green);
    CGImageRelease(image);
    if (!isolated || status) return 12;
    GridSize grid = {};
    NSData *rgba = CFBridgingRelease(SlipstreamCopyWindowFrame(
        parent.wid, parent.owner, 1, parent.origin, parent.size, &grid, &status));
    if (status || grid.width != 200 || grid.height != 100 || rgba.length != 200 * 100 * 4) return 13;
    const uint8_t *p = (const uint8_t *)rgba.bytes + (50 * grid.width + 160) * 4;
    if (p[1] <= MAX(p[0], p[2]) + 55 || p[3] != 255) return 14;
    NSData *partial = CFBridgingRelease(SlipstreamCopyWindowFrame(
        translucent.wid, translucent.owner, 1, translucent.origin, translucent.size, &grid, &status));
    if (status || grid.width != 200 || grid.height != 100 || partial.length != 200 * 100 * 4) return 15;
    const uint8_t *blue = (const uint8_t *)partial.bytes + (50 * grid.width + 100) * 4;
    if (blue[2] <= MAX(blue[0], blue[1]) + 55 || blue[3] < 100 || blue[3] > 155) return 16;
    return 0;
}

int main(void) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        if (!CGPreflightScreenCaptureAccess() || !AXIsProcessTrusted() || IsSecureEventInputEnabled()) {
            fprintf(stderr, "Existing screen and accessibility access required. Secure Input must be off.\n");
            return 2;
        }
        CGDirectDisplayID display = CGMainDisplayID();
        CGRect bounds = CGDisplayBounds(display);
        NSMutableArray<NSPanel *> *panels = [NSMutableArray array];
        ScreenWindow scene[3];
        for (int i = 0; i < 3; i++) {
            NSRect rect = NSMakeRect(i == 2 ? 380 : 30 + 120 * i, 100, 200, 100);
            NSPanel *panel = [[NSPanel alloc] initWithContentRect:rect
                styleMask:NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel
                backing:NSBackingStoreBuffered defer:NO];
            panel.backgroundColor = i == 0 ? NSColor.greenColor : NSColor.redColor;
            panel.opaque = i != 2;
            if (i == 2) panel.backgroundColor = [NSColor.blueColor colorWithAlphaComponent:0.5];
            panel.hasShadow = NO;
            panel.floatingPanel = NO;
            panel.hidesOnDeactivate = NO;
            panel.level = NSNormalWindowLevel;
            [panels addObject:panel];
            [panel orderFrontRegardless];
            [panel displayIfNeeded];
            scene[i] = (ScreenWindow){(CGWindowID)panel.windowNumber, getpid(),
                {NSMinX(panel.frame), bounds.size.height - NSMaxY(panel.frame)}, panel.frame.size};
        }
        [panels[0] addChildWindow:panels[1] ordered:NSWindowAbove];
        ScreenWindow parent = scene[0], child = scene[1], translucent = scene[2];
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 500 * NSEC_PER_MSEC),
                       dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
            int result = exercise(display, bounds, parent, child, translucent);
            dispatch_async(dispatch_get_main_queue(), ^{
                for (NSPanel *panel in panels) [panel orderOut:nil];
                if (result) fprintf(stderr, "Display check failed at step %d\n", result);
                else puts("Parent and child isolated. Alpha preserved. Missing, duplicate, moved and wrong-owner windows rejected.");
                exit(result);
            });
        });
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{
            fprintf(stderr, "Display check timed out.\n");
            exit(10);
        });
        [NSApp run];
    }
    return 1;
}
