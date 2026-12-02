// Standalone AppKit integration checks. All clipboard tests use a private named pasteboard.
// Build: clang -fobjc-arc -fblocks native/macos.tests.m -framework AppKit -framework Foundation -framework ApplicationServices -framework AVFoundation -framework Carbon -o /tmp/saytype-macos-tests
#import "macos.m"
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
    require(wait_for_paste(provider, board, owner, NULL, NULL), @"acknowledge request before restoring clipboard");
    NSTimeInterval deadline = NSProcessInfo.processInfo.systemUptime + 3;
    while (reader.running && NSProcessInfo.processInfo.systemUptime < deadline)
        [[NSRunLoop currentRunLoop] runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.01]];
    if (reader.running) [reader terminate];
    [reader waitUntilExit];
    require(reader.terminationStatus == 0 && provider.fetched, @"serve lazy transcript to separate process");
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
    st_mac_overlay_hide(raw);
    require(!panel.visible && !spinner.valid, @"hide panel and stop animation on completion");
    st_mac_overlay_show(raw, (__bridge void *)target, false);
    require(label.hidden && [meter valueForKey:@"spinnerTimer"] == nil
        && NSWidth(panel.frame) == NSWidth(recordingFrame),
        @"next recording resets busy content and restores the compact meter");
    st_mac_overlay_hide(raw);
    st_mac_release(raw);
}

int main(int argc, const char **argv) {
    @autoreleasepool {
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
        puts("macOS hotkey dispatch, clipboard round trip, concurrent copy, cross-process insertion and selection replacement, overlay focus/position/meter: passed");
        return 0;
    }
}
