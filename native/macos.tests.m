// Standalone AppKit integration checks. All clipboard tests use a private named pasteboard.
// Build: clang -fobjc-arc -fblocks native/macos.tests.m -framework AppKit -framework Foundation -framework ApplicationServices -framework AVFoundation -framework Carbon -o /tmp/saytype-macos-tests
#import <Carbon/Carbon.h>
#import "macos/chrome_editor.m"
#import "macos/text_input.m"
#import "macos/runtime.m"
#import "macos/overlay.m"
#include <stdio.h>

static void require(BOOL ok, NSString *message) {
    if (!ok) {
        fprintf(stderr, "FAIL: %s\n", message.UTF8String);
        exit(1);
    }
}

struct hotkey_events {
    int count;
    UInt32 kinds[2];
};

static OSStatus on_hotkey(EventHandlerCallRef next, EventRef event, void *context) {
    struct hotkey_events *events = context;
    if (events->count < 2) events->kinds[events->count++] = GetEventKind(event);
    return noErr;
}

// Post to this process's own event queue, never to the system keyboard.
static void test_event_pump(void) {
    EventTypeSpec events[] = {
        { kEventClassKeyboard, kEventHotKeyPressed },
        { kEventClassKeyboard, kEventHotKeyReleased }
    };
    struct hotkey_events received = {0};
    EventHandlerRef handler;
    require(InstallEventHandler(GetApplicationEventTarget(), on_hotkey, 2, events, &received, &handler) == noErr,
        @"install hotkey test handler");
    for (int i = 0; i < 2; i++) {
        EventRef event;
        require(CreateEvent(NULL, kEventClassKeyboard, events[i].eventKind, GetCurrentEventTime(), 0, &event) == noErr,
            @"create local hotkey event");
        EventHotKeyID key = { 'stts', 1 };
        SetEventParameter(event, kEventParamDirectObject, typeEventHotKeyID, sizeof(key), &key);
        require(PostEventToQueue(GetMainEventQueue(), event, kEventPriorityStandard) == noErr, @"enqueue local hotkey");
        ReleaseEvent(event);
    }
    NSTimeInterval end = NSProcessInfo.processInfo.systemUptime + 0.5;
    while (received.count < 2 && NSProcessInfo.processInfo.systemUptime < end) st_mac_pump();
    RemoveEventHandler(handler);
    require(received.count == 2 && received.kinds[0] == kEventHotKeyPressed && received.kinds[1] == kEventHotKeyReleased,
        @"pump delivers hotkey press and release");
}

static void test_clipboard(void) {
    require(text_matches(@"测试测试", @"测试测试\n", YES), @"web editor terminal paragraph marker is not user text");
    require(!text_matches(@"测试测试", @"测试测试\n", NO), @"native text uses exact comparison");
    require(!text_matches(@"测试测试", @"测试\n测试", YES), @"preserve internal line breaks");
    require(!text_matches(@"测试测试", @" 测试测试", YES), @"preserve user whitespace");
    require(!text_matches(@"old clipboard", @"测试测试\n", YES), @"reject unrelated clipboard text");
    NSPasteboard *board = [NSPasteboard pasteboardWithUniqueName];
    NSPasteboardItem *first = [NSPasteboardItem new];
    NSString *externalType = @"dev.saytype.original-format";
    NSData *payload = [@"data" dataUsingEncoding:NSUTF8StringEncoding];
    [first setString:@"原剪贴板" forType:NSPasteboardTypeString];
    [first setData:payload forType:externalType];
    NSPasteboardItem *second = [NSPasteboardItem new];
    [second setString:@"second" forType:NSPasteboardTypeString];
    require([board writeObjects:@[first, second]], @"fixture clipboard");
    NSArray *before = snapshot_board(board);
    require(before.count == 2, @"snapshot two independent items");
    [board clearContents];
    [board setString:@"transcript" forType:NSPasteboardTypeString];
    restore_board(board, board.changeCount, before);
    require(board.pasteboardItems.count == 2, @"restore both items");
    require([[board.pasteboardItems[0] dataForType:externalType] isEqual:payload], @"preserve custom format");
    require([[board.pasteboardItems[1] stringForType:NSPasteboardTypeString] isEqual:@"second"], @"preserve item order");

    before = snapshot_board(board);
    [board clearContents];
    [board setString:@"transcript" forType:NSPasteboardTypeString];
    NSInteger owner = board.changeCount;
    [board clearContents];
    [board setString:@"new copy" forType:NSPasteboardTypeString];
    restore_board(board, owner, before);
    require([[board stringForType:NSPasteboardTypeString] isEqual:@"new copy"], @"preserve concurrent copy");
    preserve_pending_paste(board, owner, @"late transcript");
    require([[board stringForType:NSPasteboardTypeString] isEqual:@"new copy"], @"unconfirmed paste also preserves concurrent copy");
    preserve_pending_paste(board, board.changeCount, @"late transcript");
    require([[board stringForType:NSPasteboardTypeString] isEqual:@"late transcript"], @"unconfirmed paste keeps concrete transcript data");
    [board releaseGlobally];
}

static void test_lazy_paste(NSString *executable) {
    NSPasteboard *board = [NSPasteboard pasteboardWithUniqueName];
    STPastePayload *provider = [STPastePayload new];
    provider.text = @"这是识别结果";
    NSPasteboardItem *item = [NSPasteboardItem new];
    [item setDataProvider:provider forTypes:@[NSPasteboardTypeString]];
    [board writeObjects:@[item]];
    NSInteger owner = board.changeCount;
    NSTask *reader = [NSTask new];
    reader.executableURL = [NSURL fileURLWithPath:executable];
    reader.arguments = @[@"--read-private-board", board.name];
    require([reader launchAndReturnError:nil], @"start isolated clipboard reader");
    NSTimeInterval deadline = NSProcessInfo.processInfo.systemUptime + 3;
    while (reader.running && NSProcessInfo.processInfo.systemUptime < deadline)
        [[NSRunLoop currentRunLoop] runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.01]];
    if (reader.running) [reader terminate];
    [reader waitUntilExit];
    require(reader.terminationStatus == 0 && provider.fetched, @"serve lazy transcript to separate process");
    require(!wait_for_paste(provider, board, owner, NULL, nil, NO), @"clipboard fetch alone never confirms insertion");
    require(owner == board.changeCount, @"serving text preserves clipboard ownership");
    [board releaseGlobally];
}

static void test_overlay(void) {
    void *raw = st_mac_overlay_new();
    require(raw != NULL, @"create panel");
    STAudioPanel *panel = (__bridge STAudioPanel *)raw;
    require(!panel.canBecomeKeyWindow && !panel.canBecomeMainWindow && panel.ignoresMouseEvents,
        @"overlay cannot receive keyboard or mouse input");
    pid_t before = NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier;
    STTarget *target = [STTarget new];
    target.screen = NSScreen.screens.lastObject;
    NSRect visible = target.screen.visibleFrame;
    st_mac_overlay_show(raw, (__bridge void *)target, false);
    st_mac_pump();
    require(panel.visible && !panel.keyWindow, @"nonactivating panel is visible");
    require(fabs(NSMidX(panel.frame) - NSMidX(visible)) <= 1 && NSMinY(panel.frame) > NSMinY(visible),
        @"bottom-centered on the target display");
    pid_t after = NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier;
    // The user can independently switch apps while this check is running.
    require(before == getpid() || after != getpid(), [NSString stringWithFormat:@"overlay stole focus (before=%d, after=%d, this=%d)", before, after, getpid()]);
    STAudioView *meter = (STAudioView *)panel.contentView;
    st_mac_overlay_level(raw, 0);
    CGFloat quiet = [[meter valueForKey:@"envelope"] doubleValue];
    [NSThread sleepForTimeInterval:0.04];
    st_mac_overlay_level(raw, 1);
    CGFloat loud = [[meter valueForKey:@"envelope"] doubleValue];
    [NSThread sleepForTimeInterval:0.04];
    st_mac_overlay_level(raw, 0);
    CGFloat falling = [[meter valueForKey:@"envelope"] doubleValue];
    require(quiet < loud && falling > 0 && falling < loud, @"meter follows real level with decay");
    NSRect recordingFrame = panel.frame;
    st_mac_overlay_show(raw, NULL, true);
    st_mac_pump();
    require(panel.visible && !panel.keyWindow, @"transcribing panel stays visible without activation");
    require(fabs(NSMidX(panel.frame) - NSMidX(recordingFrame)) <= 1
        && NSMinY(panel.frame) == NSMinY(recordingFrame), @"state transition preserves display and position");
    NSTextField *label = [meter valueForKey:@"statusLabel"];
    NSTimer *spinner = [meter valueForKey:@"spinnerTimer"];
    NSRect spinnerFrame = [[meter valueForKey:@"spinnerFrame"] rectValue];
    require(!label.hidden && [label.stringValue isEqual:@"正在转写…"] && spinner.valid,
        @"transcribing shows a readable label and spinner");
    require(NSContainsRect(meter.bounds, label.frame) && NSContainsRect(meter.bounds, spinnerFrame)
        && !NSIntersectsRect(label.frame, spinnerFrame), @"transcribing content fits without overlap");
    NSUInteger initialStep = [[meter valueForKey:@"spinnerStep"] unsignedIntegerValue];
    NSTimeInterval deadline = NSProcessInfo.processInfo.systemUptime + 0.5;
    while ([[meter valueForKey:@"spinnerStep"] unsignedIntegerValue] == initialStep
           && NSProcessInfo.processInfo.systemUptime < deadline) st_mac_pump();
    require([[meter valueForKey:@"spinnerStep"] unsignedIntegerValue] != initialStep,
        @"spinner animates while waiting without microphone samples");
    after = NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier;
    require(before == getpid() || after != getpid(), @"transcribing did not steal input focus");
    NSRect transcribingFrame = panel.frame;
    st_mac_overlay_show(raw, NULL, 2);
    st_mac_pump();
    require(panel.visible && !panel.keyWindow && NSEqualRects(panel.frame, transcribingFrame),
        @"translation keeps the same nonactivating panel and position");
    require(!label.hidden && [label.stringValue isEqual:@"正在翻译…"]
        && [[meter valueForKey:@"spinnerTimer"] isValid], @"translation shows its own label and spinner");
    require(NSContainsRect(meter.bounds, label.frame), @"translation label fits");
    spinner = [meter valueForKey:@"spinnerTimer"];
    st_mac_overlay_hide(raw);
    require(!panel.visible && !spinner.valid, @"hide panel and stop animation on completion");
    st_mac_overlay_show(raw, (__bridge void *)target, false);
    require(label.hidden && [meter valueForKey:@"spinnerTimer"] == nil
        && NSWidth(panel.frame) == NSWidth(recordingFrame),
        @"next recording resets busy content and restores the compact meter");
    st_mac_overlay_hide(raw);
    st_mac_release(raw);
}

@interface STUnreliableTextView : NSTextView
@property BOOL delayWrite;
@end
@implementation STUnreliableTextView
- (void)setAccessibilitySelectedText:(NSString *)text {
    if (self.delayWrite) {
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 180 * NSEC_PER_MSEC), dispatch_get_main_queue(), ^{
            [super setAccessibilitySelectedText:text];
        });
    }
    // Otherwise acknowledge the AX setter but deliberately drop the write.
}
@end

// A separate AppKit process exposes real AX controls while remaining behind the
// user's foreground app. No system key events or general clipboard writes occur.
static int background_fixture(NSString *directory) {
    st_mac_init();
    NSWindow *window = [[NSWindow alloc] initWithContentRect:NSMakeRect(40, 40, 400, 460)
        styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:NO];
    window.title = @"SayType background insertion test";
    NSTextView *first = [[NSTextView alloc] initWithFrame:NSMakeRect(10, 150, 380, 90)];
    first.string = @"左old右";
    first.accessibilityIdentifier = @"original";
    NSTextView *second = [[NSTextView alloc] initWithFrame:NSMakeRect(10, 50, 380, 90)];
    second.string = @"另一个输入框";
    second.accessibilityIdentifier = @"other";
    NSTextField *plain = [[NSTextField alloc] initWithFrame:NSMakeRect(10, 10, 380, 28)];
    plain.stringValue = @"XoldY";
    plain.accessibilityIdentifier = @"plain";
    STUnreliableTextView *dropped = [[STUnreliableTextView alloc] initWithFrame:NSMakeRect(10, 260, 380, 80)];
    dropped.string = @"before";
    dropped.accessibilityIdentifier = @"dropped";
    STUnreliableTextView *delayed = [[STUnreliableTextView alloc] initWithFrame:NSMakeRect(10, 350, 380, 80)];
    delayed.string = @"before";
    [delayed setSelectedRange:NSMakeRange(0, 0)];
    delayed.delayWrite = YES;
    delayed.accessibilityIdentifier = @"delayed";
    [window.contentView addSubview:first];
    [window.contentView addSubview:second];
    [window.contentView addSubview:plain];
    [window.contentView addSubview:dropped];
    [window.contentView addSubview:delayed];
    [window orderBack:nil];
    [window makeFirstResponder:first];
    [first setSelectedRange:NSMakeRange(1, 3)];
    [@"ready" writeToFile:[directory stringByAppendingPathComponent:@"ready"]
        atomically:YES encoding:NSUTF8StringEncoding error:nil];
    NSTimeInterval deadline = NSProcessInfo.processInfo.systemUptime + 15;
    while (NSProcessInfo.processInfo.systemUptime < deadline) {
        st_mac_pump();
        NSString *commandPath = [directory stringByAppendingPathComponent:@"command"];
        NSString *command = [NSString stringWithContentsOfFile:commandPath encoding:NSUTF8StringEncoding error:nil];
        if (command) {
            [NSFileManager.defaultManager removeItemAtPath:commandPath error:nil];
            if ([command isEqual:@"plain"]) {
                [window makeFirstResponder:plain];
                [(NSTextView *)window.firstResponder setSelectedRange:NSMakeRange(1, 3)];
            } else if ([command isEqual:@"other"]) {
                [window makeFirstResponder:second];
            } else if ([command isEqual:@"quit"]) {
                return 0;
            }
            NSString *responder = window.firstResponder == first ? @"original"
                : window.firstResponder == second ? @"other" : @"field-editor";
            [responder writeToFile:[directory stringByAppendingPathComponent:@"responder"]
                atomically:YES encoding:NSUTF8StringEncoding error:nil];
            [command writeToFile:[directory stringByAppendingPathComponent:@"ack"]
                atomically:YES encoding:NSUTF8StringEncoding error:nil];
        }
        [NSThread sleepForTimeInterval:0.002];
    }
    return 1;
}

static id find_fixture_element(AXUIElementRef root, NSString *identifier, NSUInteger depth) {
    if ([ax_attribute(root, CFSTR("AXIdentifier")) isEqual:identifier]) return (__bridge id)root;
    if (depth == 0) return nil;
    for (id child in ax_attribute(root, kAXChildrenAttribute)) {
        id found = find_fixture_element((__bridge AXUIElementRef)child, identifier, depth - 1);
        if (found) return found;
    }
    return nil;
}

static void fixture_command(NSString *directory, NSString *command) {
    NSString *ack = [directory stringByAppendingPathComponent:@"ack"];
    [NSFileManager.defaultManager removeItemAtPath:ack error:nil];
    [command writeToFile:[directory stringByAppendingPathComponent:@"command"]
        atomically:YES encoding:NSUTF8StringEncoding error:nil];
    NSTimeInterval deadline = NSProcessInfo.processInfo.systemUptime + 2;
    while (NSProcessInfo.processInfo.systemUptime < deadline) {
        st_mac_pump();
        NSString *value = [NSString stringWithContentsOfFile:ack encoding:NSUTF8StringEncoding error:nil];
        if ([value isEqual:command]) return;
        [NSThread sleepForTimeInterval:0.002];
    }
    require(NO, @"background fixture acknowledged command");
}

static void test_background_insertion(NSString *executable) {
    if (!AXIsProcessTrusted()) {
        puts("SKIP: background AX integration requires Accessibility permission");
        return;
    }
    NSString *directory = [NSTemporaryDirectory() stringByAppendingPathComponent:NSUUID.UUID.UUIDString];
    require([NSFileManager.defaultManager createDirectoryAtPath:directory withIntermediateDirectories:NO
        attributes:nil error:nil], @"create fixture command directory");
    NSTask *fixture = [NSTask new];
    fixture.executableURL = [NSURL fileURLWithPath:executable];
    fixture.arguments = @[@"--background-fixture", directory];
    pid_t foreground = NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier;
    NSInteger clipboard = NSPasteboard.generalPasteboard.changeCount;
    require([fixture launchAndReturnError:nil], @"start background AX fixture");
    NSTimeInterval deadline = NSProcessInfo.processInfo.systemUptime + 3;
    while (![NSFileManager.defaultManager fileExistsAtPath:[directory stringByAppendingPathComponent:@"ready"]]
           && NSProcessInfo.processInfo.systemUptime < deadline) st_mac_pump();
    AXUIElementRef app = AXUIElementCreateApplication(fixture.processIdentifier);
    AXUIElementSetMessagingTimeout(app, 0.5);
    id first = find_fixture_element(app, @"original", 8);
    id second = find_fixture_element(app, @"other", 8);
    require(first != nil && second != nil, @"find both real background text views");
    STTarget *target = [STTarget new];
    target.element = first;
    target.pid = fixture.processIdentifier;
    remember_selection(target);
    fixture_command(directory, @"other");
    const char *error = st_mac_insert((__bridge void *)target, (const uint8_t *)"声写", strlen("声写"));
    require(error == NULL, [NSString stringWithFormat:@"background text view insertion: %s", error ?: ""]);
    require([ax_attribute((__bridge AXUIElementRef)first, kAXValueAttribute) isEqual:@"左声写右"],
        @"replace selection in original background field");
    require([ax_attribute((__bridge AXUIElementRef)second, kAXValueAttribute) isEqual:@"另一个输入框"],
        @"leave the newly focused field unchanged");
    fixture_command(directory, @"check");
    require([[NSString stringWithContentsOfFile:[directory stringByAppendingPathComponent:@"responder"]
        encoding:NSUTF8StringEncoding error:nil] isEqual:@"other"], @"preserve new field focus");

    fixture_command(directory, @"plain");
    id plain = find_fixture_element(app, @"plain", 8);
    require(plain != nil, @"find plain text field");
    target.element = plain;
    remember_selection(target);
    fixture_command(directory, @"other");
    error = st_mac_insert((__bridge void *)target, (const uint8_t *)"声写", strlen("声写"));
    require(error == NULL, [NSString stringWithFormat:@"background plain field insertion: %s", error ?: ""]);
    require([ax_attribute((__bridge AXUIElementRef)plain, kAXValueAttribute) isEqual:@"X声写Y"],
        [NSString stringWithFormat:@"plain field preserves selection (%ld,%ld; value=%@)",
            target.selectionAtCapture.location, target.selectionAtCapture.length,
            ax_attribute((__bridge AXUIElementRef)plain, kAXValueAttribute)]);
    fixture_command(directory, @"check");
    require([[NSString stringWithContentsOfFile:[directory stringByAppendingPathComponent:@"responder"]
        encoding:NSUTF8StringEncoding error:nil] isEqual:@"other"], @"plain field write preserves focus");
    require(NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier == foreground,
        @"background insertion never activates the original app");
    require(NSPasteboard.generalPasteboard.changeCount == clipboard, @"background insertion leaves clipboard intact");
    id dropped = find_fixture_element(app, @"dropped", 8);
    target.element = dropped;
    remember_selection(target);
    error = st_mac_insert((__bridge void *)target, (const uint8_t *)"test", 4);
    require(error != NULL, @"AX success without a text change is an insertion failure");
    require([ax_attribute((__bridge AXUIElementRef)dropped, kAXValueAttribute) isEqual:@"before"],
        @"unconfirmed write is not retried via a second insertion path");
    NSPasteboard *testBoard = [NSPasteboard pasteboardWithUniqueName];
    [testBoard setString:@"test" forType:NSPasteboardTypeString];
    STPastePayload *fetched = [STPastePayload new];
    fetched.fetched = YES;
    CFRange moved = CFRangeMake(1, 0);
    AXValueRef movedValue = AXValueCreate(kAXValueCFRangeType, &moved);
    AXUIElementSetAttributeValue((__bridge AXUIElementRef)dropped, kAXSelectedTextRangeAttribute, movedValue);
    CFRelease(movedValue);
    require(!wait_for_paste(fetched, testBoard, testBoard.changeCount,
        (__bridge AXUIElementRef)dropped, @"testbefore", NO),
        @"clipboard fetch plus caret movement cannot confirm unchanged or unrelated text");
    [testBoard releaseGlobally];
    id delayed = find_fixture_element(app, @"delayed", 8);
    target.element = delayed;
    remember_selection(target);
    error = st_mac_insert((__bridge void *)target, (const uint8_t *)"test", 4);
    require(error == NULL, @"wait for asynchronous text changes before confirming insertion");
    require([ax_attribute((__bridge AXUIElementRef)delayed, kAXValueAttribute) isEqual:@"testbefore"],
        @"delayed insertion occurs exactly once");
    [fixture terminate];
    [fixture waitUntilExit];
    require(background_insert(target, @"gone") != NULL, @"closed target cannot accept text");
    CFRelease(app);
    [NSFileManager.defaultManager removeItemAtPath:directory error:nil];
    puts("macOS background AX insertion, delayed/dropped writes, clipboard/caret false confirmation, focus preservation: passed");
}

int main(int argc, const char **argv) {
    @autoreleasepool {
        if (argc == 3 && strcmp(argv[1], "--background-fixture") == 0)
            return background_fixture(@(argv[2]));
        if (argc == 3 && strcmp(argv[1], "--read-private-board") == 0) {
            NSPasteboard *board = [NSPasteboard pasteboardWithName:@(argv[2])];
            [NSApplication sharedApplication];
            NSTextView *view = [[NSTextView alloc] initWithFrame:NSMakeRect(0, 0, 320, 90)];
            view.string = @"左替换右";
            [view setSelectedRange:NSMakeRange(1, 2)];
            require([view readSelectionFromPasteboard:board type:NSPasteboardTypeString], @"paste into text view selection");
            require([view.string isEqual:@"左这是识别结果右"], @"replace selected range");
            [view setSelectedRange:NSMakeRange(0, 0)];
            require([view readSelectionFromPasteboard:board type:NSPasteboardTypeString], @"insert at text view caret");
            require([view.string isEqual:@"这是识别结果左这是识别结果右"], @"insert without replacing other content");
            return 0;
        }
        pid_t initialFront = NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier;
        require(st_mac_init() == NULL, @"initialize AppKit event loop");
        pid_t currentFront = NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier;
        require(initialFront == getpid() || currentFront != getpid(), @"CLI took focus during startup");
        test_event_pump();
        test_clipboard();
        test_lazy_paste(@(argv[0]));
        test_overlay();
        test_background_insertion(@(argv[0]));
        puts("macOS hotkey dispatch, clipboard round trip, concurrent copy, cross-process insertion and selection replacement, overlay focus/position/meter: passed");
        return 0;
    }
}
