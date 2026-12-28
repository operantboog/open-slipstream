// Standalone Objective-C fixture. Compile this file alone with ARC, AppKit
// and Carbon. No general pasteboard entry point is compiled into the fixture.
#define SLIPSTREAM_PRIVATE_PASTEBOARD_TEST 1
#import "../src/clipboard.m"
#include <string.h>

#define CHECK(condition) do { if (!(condition)) return __LINE__; } while (0)

static BOOL putText(NSString *text) {
    [privateBoard clearContents];
    return [privateBoard writeObjects:@[text]];
}

static int remaining;
static uint8_t current(const void *unused) {
    (void)unused;
    return --remaining >= 0;
}

static size_t readText(int64_t expected, uint8_t *output, size_t capacity) {
    remaining = 4;
    return slipstream_copied_text(expected, output, capacity, current, NULL);
}

static int replaceAt, calls;
static uint8_t replaceDuringStage(const void *unused) {
    (void)unused;
    if (++calls == replaceAt && !putText(@"new external item")) return 0;
    return 1;
}

static int stagingChecks(NSString *sample) {
    const uint8_t *source = (const uint8_t *)sample.UTF8String;
    const size_t size = [sample lengthOfBytesUsingEncoding:NSUTF8StringEncoding];
    uint8_t output[128] = {0};
    CHECK(putText(@"untouched"));
    int64_t old = slipstream_paste_generation();
    CHECK(old >= 0);
    remaining = 0;
    CHECK(slipstream_stage_paste(old, source, size, current, NULL) < 0);
    remaining = 32;
    CHECK(slipstream_stage_paste(old, source, 0, current, NULL) < 0);
    CHECK(slipstream_stage_paste(old, source, 8193, current, NULL) < 0);
    CHECK(slipstream_stage_paste(old, source, size - 1, current, NULL) < 0); // split UTF-8
    CHECK(slipstream_paste_generation() == old);

    CHECK(putText(@"copied before staging"));
    CHECK(slipstream_stage_paste(old, source, size, current, NULL) < 0);
    old = slipstream_paste_generation();
    CHECK(old >= 0 && readText(old, output, sizeof(output)) == strlen("copied before staging"));
    CHECK(memcmp(output, "copied before staging", strlen("copied before staging")) == 0);

    remaining = 6;
    int64_t staged = slipstream_stage_paste(old, source, size, current, NULL);
    CHECK(staged == old + 1 && slipstream_paste_generation() == staged);
    CHECK(readText(staged, output, sizeof(output)) == size && memcmp(output, source, size) == 0);
    CHECK(putText(@"newer"));
    CHECK(slipstream_paste_generation() != staged);

    // Replace the item in either callback at all three boundaries. Even
    // the last cancellation check can overlap another process's Copy.
    for (replaceAt = 1; replaceAt <= 6; ++replaceAt) {
        calls = 0;
        old = slipstream_paste_generation();
        CHECK(slipstream_stage_paste(old, source, size, replaceDuringStage, NULL) < 0);
        CHECK(calls >= replaceAt);
        CHECK(readText(slipstream_paste_generation(), output, sizeof(output)) == strlen("new external item"));
        CHECK(memcmp(output, "new external item", strlen("new external item")) == 0);
    }
    for (int checks = 0; checks < 6; ++checks) {
        remaining = checks;
        old = slipstream_paste_generation();
        CHECK(slipstream_stage_paste(old, source, size, current, NULL) < 0);
        if (checks < 2) CHECK(slipstream_paste_generation() == old);
    }
    return 0;
}

int main(void) {
    @autoreleasepool {
        if (IsSecureEventInputEnabled()) return 77;
        privateBoard = [NSPasteboard pasteboardWithUniqueName];
        CHECK(privateBoard.name.length && ![privateBoard.name isEqualToString:NSPasteboardNameGeneral]);
        @try {
            uint8_t output[65536] = {0};
            NSString *sample = @"café\t東京\n🧭";
            int error = stagingChecks(sample);
            if (error) return error;
            CHECK(putText(sample));
            int64_t first = slipstream_clipboard_generation();
            CHECK(first >= 0);
            size_t n = readText(first, output, sizeof(output));
            CHECK(n == [sample lengthOfBytesUsingEncoding:NSUTF8StringEncoding]);
            CHECK(memcmp(output, sample.UTF8String, n) == 0);

            for (int checks = 0; checks < 4; ++checks) {
                remaining = checks;
                uint8_t untouched[128] = {0};
                CHECK(slipstream_copied_text(first, untouched, sizeof(untouched), current, NULL) == 0);
                CHECK(untouched[0] == 0);
            }
            CHECK(putText(@"replacement"));
            CHECK(slipstream_clipboard_generation() == first + 1);
            CHECK(readText(first, output, sizeof(output)) == 0);
            CHECK(memcmp(output, sample.UTF8String, n) == 0);

            // 32,768 two-byte characters. Test bytes rather than UTF-16 length.
            NSString *exact = [@"" stringByPaddingToLength:32768 withString:@"é" startingAtIndex:0];
            CHECK(putText(exact));
            CHECK(readText(slipstream_clipboard_generation(), output,
                                         sizeof(output)) == sizeof(output));
            CHECK(putText([exact stringByAppendingString:@"x"]));
            CHECK(readText(slipstream_clipboard_generation(), output,
                                         sizeof(output)) == 0);
            [privateBoard clearContents];
            CHECK(readText(slipstream_clipboard_generation(), output,
                                         sizeof(output)) == 0);
            NSArray *multiple = @[@"first", @"second"];
            CHECK([privateBoard writeObjects:multiple]);
            CHECK(readText(slipstream_clipboard_generation(), output,
                                         sizeof(output)) == 0);
        } @finally {
            [privateBoard releaseGlobally];
            privateBoard = nil;
        }
    }
    return 0;
}
