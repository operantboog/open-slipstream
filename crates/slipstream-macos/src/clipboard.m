#import <AppKit/AppKit.h>
#import <Carbon/Carbon.h>
#include <time.h>

// The standalone fixture supplies only its own private board. Its translation
// unit contains no code that obtains the general pasteboard.
#ifdef SLIPSTREAM_PRIVATE_PASTEBOARD_TEST
static NSPasteboard *privateBoard;
#endif

static BOOL silentAccess(NSPasteboard *board) {
    if (!board || IsSecureEventInputEnabled()) return NO;
#ifdef SLIPSTREAM_PRIVATE_PASTEBOARD_TEST
    return board == privateBoard && ![board.name isEqualToString:NSPasteboardNameGeneral];
#else
#if __MAC_OS_X_VERSION_MAX_ALLOWED >= 150400
    if (@available(macOS 15.4, *)) {
        return board.accessBehavior == NSPasteboardAccessBehaviorAlwaysAllow;
    }
#endif
    // .default and .ask may prompt, and older systems have no such preflight.
    return NO;
#endif
}

static NSPasteboard *copySource(void) {
    if (IsSecureEventInputEnabled()) return nil;
#ifdef SLIPSTREAM_PRIVATE_PASTEBOARD_TEST
    return privateBoard;
#else
    return NSPasteboard.generalPasteboard;
#endif
}

int64_t slipstream_clipboard_generation(void) {
    @autoreleasepool {
        @try {
            NSPasteboard *board = copySource();
            return silentAccess(board) ? board.changeCount : -1;
        } @catch (NSException *exception) {
            return -1;
        }
    }
}

// Bind the item before asking for its string. NSPasteboardItem becomes stale
// when the owner changes. Never retry on a new item or combine multiple items.
typedef uint8_t (*CopyActive)(const void *);
size_t slipstream_copied_text(int64_t expected, uint8_t *output, size_t capacity,
                              CopyActive active, const void *context) {
    if (!active || !active(context) || expected < 0 || !output || !capacity || capacity > 65536) return 0;
    @autoreleasepool {
        @try {
            const uint64_t deadline = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) + 200000000;
            NSPasteboard *board = copySource();
            if (!silentAccess(board) || board.changeCount != expected ||
                clock_gettime_nsec_np(CLOCK_UPTIME_RAW) >= deadline || !active(context)) return 0;
            NSArray<NSPasteboardItem *> *items = board.pasteboardItems;
            if (items.count != 1 || !silentAccess(board) || board.changeCount != expected ||
                clock_gettime_nsec_np(CLOCK_UPTIME_RAW) >= deadline || !active(context)) return 0;
            NSString *text = [items.firstObject stringForType:NSPasteboardTypeString];
            if (!text.length || text.length > capacity) return 0;
            NSUInteger length = [text lengthOfBytesUsingEncoding:NSUTF8StringEncoding];
            if (!length || length > capacity) return 0;
            NSData *bytes = [text dataUsingEncoding:NSUTF8StringEncoding allowLossyConversion:NO];
            if (bytes.length != length || !silentAccess(board) || board.changeCount != expected ||
                clock_gettime_nsec_np(CLOCK_UPTIME_RAW) >= deadline || !active(context)) return 0;
            [bytes getBytes:output length:length];
            return length;
        } @catch (NSException *exception) {
            return 0;
        }
    }
}

// The ledger writer only reads changeCount. Never read, save or restore other items.
int64_t slipstream_paste_generation(void) {
    @autoreleasepool {
        @try {
            NSPasteboard *board = copySource();
            return board ? board.changeCount : -1;
        } @catch (NSException *exception) {
            return -1;
        }
    }
}

static BOOL stageCurrent(NSPasteboard *board, int64_t generation, uint64_t deadline,
                         CopyActive active, const void *context) {
    // The activity callback can block while another process copies. Sample
    // again after it. Never rely on a count observed before that callback.
    return board && active(context) && !IsSecureEventInputEnabled() &&
           board.changeCount == generation &&
           clock_gettime_nsec_np(CLOCK_UPTIME_RAW) < deadline && active(context) &&
           board.changeCount == generation && !IsSecureEventInputEnabled() &&
           clock_gettime_nsec_np(CLOCK_UPTIME_RAW) < deadline;
}

// Synchronous and single-shot. No detached writer or error cleanup can erase
// a later copy. The system has no atomic compare-and-swap on the pasteboard.
int64_t slipstream_stage_paste(int64_t expected, const uint8_t *input, size_t length,
                              CopyActive active, const void *context) {
    if (!active || expected < 0 || expected == INT64_MAX ||
        !input || !length || length > 8192) return -1;
    @autoreleasepool {
        @try {
            const uint64_t deadline = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) + 600000000;
            NSString *text = [[NSString alloc] initWithBytes:input length:length
                                                    encoding:NSUTF8StringEncoding];
            NSPasteboardItem *item = [[NSPasteboardItem alloc] init];
            if (!text.length || ![item setString:text forType:NSPasteboardTypeString]) return -1;
            NSPasteboard *board = copySource();
            if (!stageCurrent(board, expected, deadline, active, context)) return -1;
            NSInteger generation = [board prepareForNewContentsWithOptions:NSPasteboardContentsCurrentHostOnly];
            if (generation != expected + 1 ||
                !stageCurrent(board, generation, deadline, active, context)) return -1;
            if (![board writeObjects:@[item]] ||
                !stageCurrent(board, generation, deadline, active, context)) return -1;
            return generation;
        } @catch (NSException *exception) {
            return -1;
        }
    }
}
