#import "desktop.h"
#import "chrome_editor.h"
#import <Carbon/Carbon.h>
#import <ApplicationServices/ApplicationServices.h>

// AppKit calls and the lifetime of these objects are confined to the CLI's main thread.
@interface STTarget : NSObject
@property (strong) id element;
@property (strong) STChromeEditor *chromeEditor;
@property (copy) NSString *chromeStatus;
@property pid_t pid;
@property (strong) NSScreen *screen;
@property (copy) NSString *valueAtCapture;
@property CFRange selectionAtCapture;
@property BOOL hasSelectionAtCapture;
@property (copy) NSString *insertionRoute;
@property BOOL webField;
@end
@implementation STTarget
@end

static id ax_attribute(AXUIElementRef element, CFStringRef name) {
    CFTypeRef value = NULL;
    if (!element || AXUIElementCopyAttributeValue(element, name, &value) != kAXErrorSuccess)
        return nil;
    return CFBridgingRelease(value);
}

static BOOL ax_writable(AXUIElementRef element, CFStringRef name) {
    Boolean writable = false;
    return AXUIElementIsAttributeSettable(element, name, &writable) == kAXErrorSuccess && writable;
}

static id focused_element(void) {
    AXUIElementRef system = AXUIElementCreateSystemWide();
    // A hung foreground application must not stall shortcut processing indefinitely.
    AXUIElementSetMessagingTimeout(system, 0.25f);
    id result = ax_attribute(system, kAXFocusedUIElementAttribute);
    CFRelease(system);
    return result;
}

static BOOL editable(AXUIElementRef element) {
    NSNumber *enabled = ax_attribute(element, kAXEnabledAttribute);
    if ([enabled isEqual:@NO]) return NO;
    NSNumber *editableFlag = ax_attribute(element, CFSTR("AXEditable"));
    if ([editableFlag isKindOfClass:NSNumber.class]) return editableFlag.boolValue;

    // AXValue is writable on sliders and checkboxes too. Require a text role
    // or a writable text selection before considering a value editable.
    if (ax_writable(element, kAXSelectedTextAttribute)) return YES;
    NSString *role = ax_attribute(element, kAXRoleAttribute);
    BOOL textRole = [role isEqual:(__bridge NSString *)kAXTextFieldRole]
        || [role isEqual:(__bridge NSString *)kAXTextAreaRole]
        || [role isEqual:(__bridge NSString *)kAXComboBoxRole];
    return textRole && ax_writable(element, kAXValueAttribute);
}

static BOOL selected_range(AXUIElementRef element, CFRange *range) {
    id value = ax_attribute(element, kAXSelectedTextRangeAttribute);
    return value && CFGetTypeID((__bridge CFTypeRef)value) == AXValueGetTypeID()
        && AXValueGetValue((__bridge AXValueRef)value, kAXValueCFRangeType, range);
}

static void remember_selection(STTarget *target) {
    AXUIElementRef element = (__bridge AXUIElementRef)target.element;
    target.webField = NO;
    id ancestor = target.element;
    for (NSUInteger depth = 0; ancestor && depth < 48; depth++) {
        AXUIElementRef node = (__bridge AXUIElementRef)ancestor;
        if ([ax_attribute(node, kAXRoleAttribute) isEqual:@"AXWebArea"]) {
            target.webField = YES;
            break;
        }
        ancestor = ax_attribute(node, kAXParentAttribute);
    }
    id value = ax_attribute(element, kAXValueAttribute);
    if ([value isKindOfClass:NSString.class] && [value length] <= 1024 * 1024)
        target.valueAtCapture = value;
    CFRange selection;
    target.hasSelectionAtCapture = selected_range(element, &selection)
        && selection.location >= 0 && selection.length >= 0;
    if (target.hasSelectionAtCapture) target.selectionAtCapture = selection;
}

static NSRect element_frame(AXUIElementRef element) {
    id position = ax_attribute(element, kAXPositionAttribute);
    id size = ax_attribute(element, kAXSizeAttribute);
    if (!position || !size || CFGetTypeID((__bridge CFTypeRef)position) != AXValueGetTypeID()
        || CFGetTypeID((__bridge CFTypeRef)size) != AXValueGetTypeID()) return NSZeroRect;
    CGPoint point;
    CGSize extent;
    if (!AXValueGetValue((__bridge AXValueRef)position, kAXValueCGPointType, &point)
        || !AXValueGetValue((__bridge AXValueRef)size, kAXValueCGSizeType, &extent))
        return NSZeroRect;
    // AX uses a top-left origin on the primary display; AppKit uses bottom-left.
    CGFloat primaryTop = NSMaxY(NSScreen.screens.firstObject.frame);
    return NSMakeRect(point.x, primaryTop - point.y - extent.height, extent.width, extent.height);
}

static NSScreen *screen_for_rect(NSRect frame) {
    NSScreen *best = nil;
    CGFloat bestArea = 0;
    for (NSScreen *screen in NSScreen.screens) {
        NSRect overlap = NSIntersectionRect(frame, screen.frame);
        CGFloat area = NSWidth(overlap) * NSHeight(overlap);
        if (area > bestArea) {
            best = screen;
            bestArea = area;
        }
    }
    return best;
}

static NSScreen *screen_for_element(AXUIElementRef element) {
    if (!element) return nil;
    NSScreen *screen = screen_for_rect(element_frame(element));
    if (!screen) {
        id window = ax_attribute(element, kAXWindowAttribute);
        if (window) screen = screen_for_rect(element_frame((__bridge AXUIElementRef)window));
    }
    return screen;
}

NSScreen *st_mac_target_screen(void *raw) {
    return ((__bridge STTarget *)raw).screen;
}

static const char *capture_ax(STTarget *target) {
    id focused = focused_element();
    if (!focused || CFGetTypeID((__bridge CFTypeRef)focused) != AXUIElementGetTypeID())
        return "Cannot identify the focused control";
    AXUIElementRef element = (__bridge AXUIElementRef)focused;
    AXUIElementSetMessagingTimeout(element, 0.25f);
    if (!editable(element)) return "Focused control does not expose text editing";
    pid_t pid = 0;
    if (AXUIElementGetPid(element, &pid) != kAXErrorSuccess || pid <= 0)
        return "Cannot identify the focused application";
    target.element = focused;
    target.pid = pid;
    remember_selection(target);
    target.screen = screen_for_element(element);
    return NULL;
}

const char *st_mac_capture(void **out, const char *chromeScript) {
    @autoreleasepool {
        *out = NULL;
        NSRunningApplication *front = NSWorkspace.sharedWorkspace.frontmostApplication;
        STTarget *target = [STTarget new];
        BOOL trusted = AXIsProcessTrusted();
        if ([front.bundleIdentifier isEqual:@"com.google.Chrome"]) {
            NSString *status = nil;
            target.chromeEditor = [STChromeEditor captureInProcess:front.processIdentifier script:chromeScript status:&status];
            target.chromeStatus = status;
            if (target.chromeEditor) {
                // Preserve the native paste path when both Chrome and AX still
                // identify the same active editor at delivery time.
                if (trusted && (capture_ax(target) || target.pid != front.processIdentifier || !target.webField))
                    target.element = nil;
                target.pid = front.processIdentifier;
                target.webField = YES;
                *out = (void *)CFBridgingRetain(target);
                return NULL;
            }
            if (NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier != front.processIdentifier)
                return "Focus changed while capturing the Chrome editor";
        }
        const char *error = trusted ? capture_ax(target) : "Accessibility permission required in Privacy & Security";
        if (!error && [front.bundleIdentifier isEqual:@"com.google.Chrome"] && target.pid != front.processIdentifier)
            return "Focused application changed while capturing the original field";
        if (error) {
            if (!trusted) {
                static dispatch_once_t permissionRequest;
                dispatch_once(&permissionRequest, ^{
                    NSDictionary *options = @{(__bridge NSString *)kAXTrustedCheckOptionPrompt: @YES};
                    AXIsProcessTrustedWithOptions((__bridge CFDictionaryRef)options);
                });
            }
            return error;
        }
        *out = (void *)CFBridgingRetain(target);
        return NULL;
    }
}

static BOOL still_focused(STTarget *target) {
    if (!target.element || NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier != target.pid) return NO;
    id current = focused_element();
    if (!current || !CFEqual((__bridge CFTypeRef)current, (__bridge CFTypeRef)target.element)) return NO;
    return editable((__bridge AXUIElementRef)current);
}

// Materialize all pasteboard items and representations before taking ownership.
// If a lazy representation is unavailable, leave the user's clipboard intact.
static NSArray<NSPasteboardItem *> *snapshot_board(NSPasteboard *board) {
    NSMutableArray *copies = [NSMutableArray array];
    NSArray *items = board.pasteboardItems;
    if (!items.count && board.types.count) return nil;
    for (NSPasteboardItem *source in items) {
        NSPasteboardItem *copy = [NSPasteboardItem new];
        for (NSPasteboardType type in source.types) {
            NSData *data = [source dataForType:type];
            if (!data || ![copy setData:data forType:type]) return nil;
        }
        [copies addObject:copy];
    }
    return copies;
}

static void restore_board(NSPasteboard *board, NSInteger owner, NSArray<NSPasteboardItem *> *copies) {
    if (board.changeCount != owner) return;
    [board clearContents];
    if (copies.count) [board writeObjects:copies];
}

static void preserve_pending_paste(NSPasteboard *board, NSInteger owner, NSString *text) {
    // Publish concrete data before the temporary lazy provider is released.
    // A copy performed by the user in the meantime always takes precedence.
    if (board.changeCount == owner) [board setString:text forType:NSPasteboardTypeString];
}

@interface STPastePayload : NSObject <NSPasteboardItemDataProvider>
@property (copy) NSString *text;
@property (atomic) BOOL fetched;
@end
@implementation STPastePayload
- (void)pasteboard:(NSPasteboard *)board item:(NSPasteboardItem *)item provideDataForType:(NSPasteboardType)type {
    self.fetched = [item setString:self.text forType:type];
}
@end

// AX setters can acknowledge an asynchronous request without changing the editor.
// Only the resulting text, not a moved caret or a clipboard read, confirms a write.
static NSString *replacement_value(id before, CFRange selection, NSString *text) {
    if (![before isKindOfClass:NSString.class] || selection.location < 0 || selection.length < 0
        || (NSUInteger)selection.location > [before length]
        || (NSUInteger)selection.length > [before length] - (NSUInteger)selection.location) return nil;
    return [before stringByReplacingCharactersInRange:NSMakeRange(selection.location, selection.length)
        withString:text];
}

static BOOL text_matches(id actual, NSString *expected, BOOL webField) {
    if (![actual isKindOfClass:NSString.class] || !expected) return NO;
    if ([actual isEqual:expected]) return YES;
    // Web editors can expose their final empty paragraph as a trailing LF in
    // AXValue, then omit that sentinel once text is entered. Compare the text
    // modulo this one terminal marker, never strip user whitespace generally.
    if (!webField) return NO;
    NSString *actualText = actual;
    if ([actualText hasSuffix:@"\n"]) actualText = [actualText substringToIndex:actualText.length - 1];
    if ([expected hasSuffix:@"\n"]) expected = [expected substringToIndex:expected.length - 1];
    return [actualText isEqual:expected];
}

static BOOL wait_for_value(AXUIElementRef element, NSString *expected, BOOL webField) {
    NSTimeInterval deadline = NSProcessInfo.processInfo.systemUptime + 1.5;
    do {
        if (text_matches(ax_attribute(element, kAXValueAttribute), expected, webField)) return YES;
        [[NSRunLoop currentRunLoop] runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.025]];
    } while (NSProcessInfo.processInfo.systemUptime < deadline);
    return NO;
}

static const char *direct_insert(STTarget *target, NSString *text) {
    AXUIElementRef element = (__bridge AXUIElementRef)target.element;
    target.insertionRoute = @"foreground-selected-text";
    if (!still_focused(target)) return "Focus changed before insertion";
    CFRange range;
    NSString *expected = selected_range(element, &range)
        ? replacement_value(ax_attribute(element, kAXValueAttribute), range, text) : nil;
    if (!expected) return "Cannot verify text in the original field";
    if (ax_writable(element, kAXSelectedTextAttribute)
        && AXUIElementSetAttributeValue(element, kAXSelectedTextAttribute, (__bridge CFStringRef)text) == kAXErrorSuccess)
        return wait_for_value(element, expected, target.webField) ? NULL : "Selected-text write was not reflected in the original field";
    return "Could not use the clipboard or insert into the selected text";
}

// Address the retained accessibility element directly. Never send a paste key
// to a background application: it may now have a different focused control.
static const char *background_insert(STTarget *target, NSString *text) {
    target.insertionRoute = @"background-selected-text";
    AXUIElementRef element = (__bridge AXUIElementRef)target.element;
    pid_t pid = 0;
    if (AXUIElementGetPid(element, &pid) != kAXErrorSuccess || pid != target.pid || !editable(element))
        return "Original text field is no longer available or editable";
    id current = ax_attribute(element, kAXValueAttribute);
    CFRange currentSelection = CFRangeMake(-1, 0);
    BOOL hasSelection = selected_range(element, &currentSelection)
        && currentSelection.location >= 0 && currentSelection.length >= 0;
    CFRange selection = currentSelection;
    // Single-line fields often discard their selection when their shared field
    // editor moves elsewhere. Retain the captured range while the text matches.
    if (target.hasSelectionAtCapture && [current isKindOfClass:NSString.class]
        && [current isEqual:target.valueAtCapture]) {
        selection = target.selectionAtCapture;
    } else if ([current isKindOfClass:NSString.class] && [current length] == 0) {
        selection = CFRangeMake(0, 0);
    } else if (!hasSelection) {
        return "Cannot locate the original text insertion point";
    }
    if (selection.location < 0 || selection.length < 0)
        return "Original text selection is unavailable";
    NSString *updated = replacement_value(current, selection, text);
    if (!updated) return "Cannot verify text or selection in the original field";
    BOOL canReplaceSelection = ax_writable(element, kAXSelectedTextAttribute);
    if (canReplaceSelection) {
        if (!hasSelection || selection.location != currentSelection.location
            || selection.length != currentSelection.length) {
            AXValueRef range = AXValueCreate(kAXValueCFRangeType, &selection);
            AXError error = AXUIElementSetAttributeValue(element, kAXSelectedTextRangeAttribute, range);
            CFRelease(range);
            canReplaceSelection = error == kAXErrorSuccess;
            CFRange restored;
            canReplaceSelection = canReplaceSelection && selected_range(element, &restored)
                && restored.location == selection.location && restored.length == selection.length;
        }
    }
    if (canReplaceSelection) {
        if (![ax_attribute(element, kAXValueAttribute) isEqual:current])
            return "Original text changed while preparing background insertion";
        AXError error = AXUIElementSetAttributeValue(element, kAXSelectedTextAttribute, (__bridge CFStringRef)text);
        if (error != kAXErrorSuccess) return "Original text field rejected background insertion";
        return wait_for_value(element, updated, target.webField) ? NULL : "Background selected-text write was not reflected in the original field";
    }
    // Some plain text fields expose only a writable value. Preserve both sides
    // of their selection instead of replacing the entire field with the dictation.
    if (![current isKindOfClass:NSString.class] || !ax_writable(element, kAXValueAttribute))
        return "Original text field does not support background insertion";
    target.insertionRoute = @"background-value";
    if (![ax_attribute(element, kAXValueAttribute) isEqual:current])
        return "Original text changed while preparing background insertion";
    AXError error = AXUIElementSetAttributeValue(element, kAXValueAttribute, (__bridge CFStringRef)updated);
    if (error != kAXErrorSuccess) return "Original text field rejected its updated value";
    if (!wait_for_value(element, updated, target.webField)) return "Background value write was not reflected in the original field";
    if (ax_writable(element, kAXSelectedTextRangeAttribute)) {
        CFRange caret = CFRangeMake(selection.location + (CFIndex)text.length, 0);
        AXValueRef value = AXValueCreate(kAXValueCFRangeType, &caret);
        AXUIElementSetAttributeValue(element, kAXSelectedTextRangeAttribute, value);
        CFRelease(value);
    }
    return NULL;
}

static BOOL wait_for_paste(STPastePayload *payload, NSPasteboard *board, NSInteger owner,
                          AXUIElementRef element, NSString *expected, BOOL webField) {
    NSTimeInterval start = NSProcessInfo.processInfo.systemUptime;
    NSTimeInterval nextCheck = start;
    while (board.changeCount == owner) {
        NSTimeInterval now = NSProcessInfo.processInfo.systemUptime;
        if (now - start >= 1.5) break;
        if (payload.fetched && now >= nextCheck) {
            if (text_matches(ax_attribute(element, kAXValueAttribute), expected, webField)) return YES;
            nextCheck = now + 0.035;
        }
        [[NSRunLoop currentRunLoop] runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.01]];
    }
    return NO;
}

const char *st_mac_insert(void *raw, const uint8_t *utf8, size_t length) {
    @autoreleasepool {
        STTarget *target = (__bridge STTarget *)raw;
        NSString *text = [[NSString alloc] initWithBytes:utf8 length:length encoding:NSUTF8StringEncoding];
        if (!text) return "Invalid UTF-8 text";
        // Chrome can briefly report the old AX focus after the page has moved
        // to another field. Confirm focus in the page before using native paste.
        BOOL focused = still_focused(target);
        if (target.chromeEditor && !(focused && target.chromeEditor.isFocused)) {
            target.insertionRoute = @"chrome-apple-events";
            return [target.chromeEditor insertText:text];
        }
        if (!focused) return background_insert(target, text);
        if (@available(macOS 10.15, *)) {
            if (!CGPreflightPostEventAccess()) return direct_insert(target, text);
        }

        NSPasteboard *board = NSPasteboard.generalPasteboard;
        NSInteger baseline = board.changeCount;
        NSArray *copies = snapshot_board(board);
        if (!copies || baseline != board.changeCount) return direct_insert(target, text);

        CGEventRef down = CGEventCreateKeyboardEvent(NULL, kVK_ANSI_V, true);
        CGEventRef up = CGEventCreateKeyboardEvent(NULL, kVK_ANSI_V, false);
        if (!down || !up) {
            if (down) CFRelease(down);
            if (up) CFRelease(up);
            return direct_insert(target, text);
        }
        CGEventSetFlags(down, kCGEventFlagMaskCommand);
        CGEventSetFlags(up, kCGEventFlagMaskCommand);
        const char *error = NULL;
        BOOL restoreClipboard = YES;
        target.insertionRoute = @"foreground-paste";
        STPastePayload *payload = [STPastePayload new];
        payload.text = text;
        NSPasteboardItem *item = [NSPasteboardItem new];
        [item setDataProvider:payload forTypes:@[NSPasteboardTypeString]];
        AXUIElementRef element = (__bridge AXUIElementRef)target.element;
        CFRange selection;
        BOOL hasSelection = selected_range(element, &selection);
        NSString *expected = hasSelection
            ? replacement_value(ax_attribute(element, kAXValueAttribute), selection, text) : nil;
        if (!expected) {
            error = "Cannot verify text or selection before paste";
        } else if (!still_focused(target) || baseline != board.changeCount) {
            error = "Focus or clipboard changed while preparing to paste";
        } else {
            NSInteger owner = [board clearContents];
            if (![board writeObjects:@[item]]) {
                error = "Could not publish text to the clipboard";
            } else {
                owner = board.changeCount;
                if (still_focused(target)) {
                    CGEventPostToPid(target.pid, down);
                    CGEventPostToPid(target.pid, up);
                    // A fixed sleep can restore the previous contents before a slow
                    // application fetches the string. Serve the actual paste request.
                    if (!wait_for_paste(payload, board, owner, element, expected, target.webField)) {
                        // A queued paste may still arrive. Restoring an old clipboard
                        // here could make that paste insert unrelated previous text.
                        restoreClipboard = NO;
                        preserve_pending_paste(board, owner, text);
                        error = "Paste unconfirmed; transcript left on clipboard unless it was changed externally";
                    }
                } else {
                    error = "Focus changed before paste";
                }
            }
            if (restoreClipboard) restore_board(board, owner, copies);
        }
        CFRelease(down);
        CFRelease(up);
        return error;
    }
}

// Borrowed until the next call on this thread; Rust copies this immediately.
const char *st_mac_target_diagnostics(void *raw) {
    static NSString *diagnostics;
    STTarget *target = (__bridge STTarget *)raw;
    NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:target.pid];
    diagnostics = [NSString stringWithFormat:@"app=%@ role=%@ web=%d route=%@ chrome=%@", app.bundleIdentifier ?: @"unknown",
        target.chromeEditor ? @"web-editor" : (ax_attribute((__bridge AXUIElementRef)target.element, kAXRoleAttribute) ?: @"unknown"),
        target.webField, target.insertionRoute ?: @"captured", target.chromeStatus ?: @"n/a"];
    return diagnostics.UTF8String;
}
