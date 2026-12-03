// Opt-in integration test with a real Chrome window and local-only test pages.
// From the repo root: clang -fobjc-arc -fblocks native/macos.chrome.tests.m -framework AppKit -framework Carbon -framework ApplicationServices -framework AVFoundation -o /tmp/saytype-chrome-test && /tmp/saytype-chrome-test
#import "macos/chrome_editor.m"
#import "macos/text_input.m"
#import "macos/runtime.m"

static void check(BOOL ok, NSString *message) {
    if (!ok) [NSException raise:@"TestFailure" format:@"%@", message];
}

static NSAppleEventDescriptor *apple(NSString *source) {
    NSDictionary *error;
    NSAppleEventDescriptor *reply = [[[NSAppleScript alloc] initWithSource:source] executeAndReturnError:&error];
    check(reply != nil, [NSString stringWithFormat:@"Chrome fixture setup: %@", error[NSAppleScriptErrorNumber]]);
    return reply;
}

static NSString *page(NSAppleEventDescriptor *windowID, NSAppleEventDescriptor *tabID, NSString *code) {
    NSString *status;
    NSAppleEventDescriptor *reply = chrome_command(windowID, tabID, code, &status);
    check(reply != nil, [NSString stringWithFormat:@"Chrome page command failed (%@)", status]);
    return [reply descriptorAtIndex:3].stringValue;
}

static STTarget *capture(NSString *source, NSAppleEventDescriptor *windowID, NSAppleEventDescriptor *tabID) {
    // Scope the capture to the test's own tab even during window animations.
    NSString *marker = NSUUID.UUID.UUIDString;
    page(windowID, tabID, [NSString stringWithFormat:@"globalThis.sayTypeTestTab = '%@'", marker]);
    NSString *scoped = [NSString stringWithFormat:@"(token => globalThis.sayTypeTestTab === '%@' ? (%@)(token) : 'unavailable')", marker, source];
    NSString *reason = @"Chrome fixture is not frontmost";
    for (int i = 0; i < 20; i++) {
        if ([NSWorkspace.sharedWorkspace.frontmostApplication.bundleIdentifier isEqual:@"com.google.Chrome"] &&
            [page(windowID, tabID, @"document.hasFocus()") isEqual:@"true"]) {
            void *raw = NULL;
            const char *error = st_mac_capture(&raw, scoped.UTF8String);
            STTarget *target = raw ? CFBridgingRelease(raw) : nil;
            if (target.chromeEditor) return target;
            reason = error ? @(error) : target.chromeStatus;
        }
        [[NSRunLoop currentRunLoop] runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.1]];
    }
    check(NO, [NSString stringWithFormat:@"could not focus and capture the fixture (%@)", reason]);
    return nil;
}

static const char *insert(STTarget *target, NSString *text) {
    check(target.chromeEditor && !target.chromeEditor.isFocused, @"test requires a captured background editor");
    const char *result = st_mac_insert((__bridge void *)target, (const uint8_t *)text.UTF8String,
        [text lengthOfBytesUsingEncoding:NSUTF8StringEncoding]);
    check([target.insertionRoute isEqual:@"chrome-apple-events"], @"background route");
    return result;
}

int main(int argc, const char **argv) {
    @autoreleasepool {
        NSString *source = [NSString stringWithContentsOfFile:@"native/macos/chrome_editor.js"
            encoding:NSUTF8StringEncoding error:nil];
        check(source != nil, @"run from the repo root");
        check(st_mac_init() == NULL, @"initialize accessory app");
        NSRunningApplication *previous = NSWorkspace.sharedWorkspace.frontmostApplication;
        NSAppleEventDescriptor *windowID = nil;
        int result = 0;
        @try {
            NSAppleEventDescriptor *ids = apple(@"tell application id \"com.google.Chrome\"\n"
                "activate\nset w to make new window\nreturn {id of w, id of active tab of w}\nend tell");
            windowID = [ids descriptorAtIndex:1];
            NSAppleEventDescriptor *tabID = [ids descriptorAtIndex:2];
            NSString *html = @"<meta charset=utf-8><input autofocus id=a value='leftOLDright'><textarea id=b>keep</textarea>"
                "<div contenteditable=true id=c><p>leftOLDrich</p></div><textarea id=d></textarea>"
                "<script>document.addEventListener('input',e=>document.body.dataset.edited=e.target.id)</script>";
            NSString *url = [@"data:text/html;base64," stringByAppendingString:
                [[html dataUsingEncoding:NSUTF8StringEncoding] base64EncodedStringWithOptions:0]];
            apple([NSString stringWithFormat:@"tell application id \"com.google.Chrome\" to set URL of tab id %@ of window id %@ to \"%@\"",
                tabID.stringValue, windowID.stringValue, url]);
            for (int i = 0; i < 70; i++) {
                if ([page(windowID, tabID, @"!!document.querySelector('#a')") isEqual:@"true"]) break;
                [NSThread sleepForTimeInterval:0.05];
            }
            NSString *focusA = @"a.focus(); a.setSelectionRange(4,7); document.hasFocus()";
            NSString *focusC = @"c.focus(); {const s=getSelection(); s.setBaseAndExtent(c.firstChild.firstChild,4,c.firstChild.firstChild,7)}; document.hasFocus()";
            apple([NSString stringWithFormat:@"tell application id \"com.google.Chrome\"\nset index of window id %@ to 1\nactivate\nend tell", windowID.stringValue]);
            for (int i = 0; i < 50 && ![page(windowID, tabID, focusA) isEqual:@"true"]; i++)
                [[NSRunLoop currentRunLoop] runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.05]];
            check([page(windowID, tabID, focusA) isEqual:@"true"], @"fixture page focus");
            STTarget *target = capture(source, windowID, tabID);
            page(windowID, tabID, @"b.focus(); b.setSelectionRange(1,3)");
            NSString *text = @"声'\"\\${literal}🙂";
            const char *err = insert(target, text);
            check(!err, err ? @(err) : @"plain insert");
            check([page(windowID, tabID, @"a.value") isEqual:[NSString stringWithFormat:@"left%@right", text]], @"plain text replacement");
            check([page(windowID, tabID, @"[document.activeElement.id,b.value,b.selectionStart,b.selectionEnd,document.body.dataset.edited].join('/')")
                isEqual:@"b/keep/1/3/a"], @"other field selection and input event");
            check(insert(target, text) != NULL, @"duplicate callback refused");

            check([page(windowID, tabID, focusC) isEqual:@"true"], @"rich editor focus");
            target = capture(source, windowID, tabID);
            page(windowID, tabID, @"b.focus()");
            err = insert(target, @"新文");
            check(!err, err ? @(err) : @"rich insert");
            check([page(windowID, tabID, @"[c.innerText,document.activeElement.id,document.body.dataset.edited].join('/')")
                isEqual:@"left新文rich/b/c"], @"rich range, input event and other field focus");

            page(windowID, tabID, @"d.focus()");
            target = capture(source, windowID, tabID);
            apple([NSString stringWithFormat:@"tell application id \"com.google.Chrome\" to make new tab at end of tabs of window id %@ with properties {URL:\"about:blank\"}",windowID.stringValue]);
            err = insert(target, @"一\n二");
            check(!err, err ? @(err) : @"background tab");
            check([page(windowID, tabID, @"d.value") isEqual:@"一\n二"], @"background tab multiline write");

            apple([NSString stringWithFormat:@"tell application id \"com.google.Chrome\" to set active tab index of window id %@ to 1",windowID.stringValue]);
            page(windowID, tabID, @"d.focus(); d.addEventListener('input',()=>{d.value='restored'}, {once:true})");
            target = capture(source, windowID, tabID);
            page(windowID, tabID, @"b.focus()");
            check(insert(target, @"rejected") != NULL && [page(windowID, tabID, @"d.value") isEqual:@"restored"], @"editor rollback detected");
            page(windowID, tabID, focusA);
            target = capture(source, windowID, tabID);
            page(windowID, tabID, @"a.value='user edit';b.focus()");
            check(insert(target, @"overwrite") != NULL && [page(windowID, tabID, @"a.value") isEqual:@"user edit"], @"concurrent edit preserved");
            page(windowID, tabID, focusA);
            target = capture(source, windowID, tabID);
            page(windowID, tabID, @"a.replaceWith(a.cloneNode(true));b.focus()");
            check(insert(target, @"stale") != NULL && [page(windowID, tabID, @"a.value") isEqual:@"user edit"], @"replaced node refused");
            page(windowID, tabID, focusA);
            target = capture(source, windowID, tabID);
            apple([NSString stringWithFormat:@"tell application id \"com.google.Chrome\" to reload tab id %@ of window id %@",tabID.stringValue,windowID.stringValue]);
            [NSThread sleepForTimeInterval:0.35];
            check(insert(target, @"stale") != NULL && [page(windowID, tabID, @"a.value") isEqual:@"leftOLDright"], @"reloaded document refused");
            page(windowID, tabID, @"d.value=''; d.focus()");
            target = capture(source, windowID, tabID);
            apple(@"tell application id \"com.apple.finder\" to activate");
            NSInteger finder = [NSRunningApplication runningApplicationsWithBundleIdentifier:@"com.apple.finder"].firstObject.processIdentifier;
            for (int i = 0; i < 40 && NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier != finder; i++)
                [[NSRunLoop currentRunLoop] runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.05]];
            check(finder && NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier == finder, @"Finder became active");
            err = insert(target, @"后台");
            check(!err && [page(windowID, tabID, @"d.value") isEqual:@"后台"], @"insert with another app active");
            check(NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier == finder, @"preserve system focus");
            apple([NSString stringWithFormat:@"tell application id \"com.google.Chrome\" to close tab id %@ of window id %@",tabID.stringValue, windowID.stringValue]);
            check(insert(target, @"closed") != NULL, @"closed tab refused");
            puts("Chrome background input, selection, rich text, input events, duplicate, stale document and concurrent edits: passed");
        } @catch (NSException *exception) {
            fprintf(stderr, "FAIL: %s\n", exception.reason.UTF8String);
            result = 1;
        } @finally {
            if (windowID) apple([NSString stringWithFormat:@"tell application id \"com.google.Chrome\" to close window id %@",windowID.stringValue]);
            [previous activateWithOptions:0];
        }
        return result;
    }
}
