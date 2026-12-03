#import "chrome_editor.h"
#import <Carbon/Carbon.h>

// Script source is fixed. Page JavaScript travels as an Apple Event argument,
// never as interpolated AppleScript. Tab references use IDs, not array indices.
static NSAppleEventDescriptor *chrome_command(NSAppleEventDescriptor *windowID, NSAppleEventDescriptor *tabID,
                                               NSString *javascript, NSString **status) {
    static NSAppleScript *script;
    if (!script) {
        script = [[NSAppleScript alloc] initWithSource:
            @"on editTab(w, t, js)\n"
             " with timeout of 2 seconds\n"
             "  if application id \"com.google.Chrome\" is not running then return {}\n"
             "  tell application id \"com.google.Chrome\"\n"
             "   if w is missing value then\n"
             "    set w to id of front window\n"
             "    set t to id of active tab of window id w\n"
             "   end if\n"
             "   set answer to execute (tab id t of window id w) javascript js\n"
             "   return {w, t, answer}\n"
             "  end tell\n"
             " end timeout\n"
             "end editTab"];
    }
    NSAppleEventDescriptor *args = [NSAppleEventDescriptor listDescriptor];
    NSAppleEventDescriptor *missing = [NSAppleEventDescriptor descriptorWithTypeCode:cMissingValue];
    [args insertDescriptor:windowID ?: missing atIndex:1];
    [args insertDescriptor:tabID ?: missing atIndex:2];
    [args insertDescriptor:[NSAppleEventDescriptor descriptorWithString:javascript] atIndex:3];
    NSAppleEventDescriptor *event = [NSAppleEventDescriptor appleEventWithEventClass:kASAppleScriptSuite
        eventID:kASSubroutineEvent targetDescriptor:nil returnID:kAutoGenerateReturnID transactionID:kAnyTransactionID];
    [event setParamDescriptor:[NSAppleEventDescriptor descriptorWithString:@"edittab"] forKeyword:keyASSubroutineName];
    [event setParamDescriptor:args forKeyword:keyDirectObject];
    NSDictionary *error;
    NSAppleEventDescriptor *reply = [script executeAppleEvent:event error:&error];
    if (reply.numberOfItems != 3) {
        if (status) *status = [NSString stringWithFormat:@"apple-event-%ld", (long)[error[NSAppleScriptErrorNumber] integerValue]];
        return nil;
    }
    return reply;
}

static NSString *arguments_json(NSArray *values) {
    NSData *encoded = [NSJSONSerialization dataWithJSONObject:values options:0 error:nil];
    return [[NSString alloc] initWithData:encoded encoding:NSUTF8StringEncoding];
}

@implementation STChromeEditor {
    pid_t _pid;
    NSAppleEventDescriptor *_windowID;
    NSAppleEventDescriptor *_tabID;
    NSString *_token;
}

+ (instancetype)captureInProcess:(pid_t)pid script:(const char *)source status:(NSString **)status {
    if (!source || NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier != pid) return nil;
    NSString *token = NSUUID.UUID.UUIDString;
    NSString *js = [NSString stringWithFormat:@"%@(...%@)", @(source), arguments_json(@[token])];
    NSAppleEventDescriptor *reply = chrome_command(nil, nil, js, status);
    if (!reply) return nil;
    NSString *result = [reply descriptorAtIndex:3].stringValue;
    if (![result isEqual:@"captured"]) {
        if (status) *status = [result isEqual:@"page-unfocused"] ? result : @"editor-unavailable";
        return nil;
    }
    STChromeEditor *editor = [STChromeEditor new];
    editor->_pid = pid;
    editor->_windowID = [reply descriptorAtIndex:1];
    editor->_tabID = [reply descriptorAtIndex:2];
    editor->_token = token;
    if (status) *status = @"captured";
    return editor;
}

- (NSString *)run:(NSString *)operation text:(NSString *)text {
    NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:_pid];
    if (![app.bundleIdentifier isEqual:@"com.google.Chrome"]) return nil;
    NSString *js = [NSString stringWithFormat:
        @"globalThis[Symbol.for('dev.saytype.chrome-editor')]?.(...%@) ?? 'stale'",
        arguments_json(@[_token, operation, text])];
    return [chrome_command(_windowID, _tabID, js, nil) descriptorAtIndex:3].stringValue;
}

- (BOOL)isFocused {
    return [[self run:@"focus" text:@""] isEqual:@"focused"];
}

- (const char *)insertText:(NSString *)text {
    NSString *result = [self run:@"insert" text:text];
    if ([result isEqual:@"stale"] || [result isEqual:@"changed"])
        return "Chrome page, original editor, or draft changed before insertion";
    if ([result isEqual:@"unsupported"]) return "Original Chrome field cannot accept this text";
    if (![result isEqual:@"attempted"]) return "Chrome did not confirm the editing request";
    // Give controlled editors a turn to reconcile the input before checking it.
    [NSThread sleepForTimeInterval:0.10];
    return [[self run:@"verify" text:@""] isEqual:@"verified"] ? NULL : "Chrome editor did not retain the expected text";
}

- (void)dealloc {
    [self run:@"release" text:@""];
}
@end
