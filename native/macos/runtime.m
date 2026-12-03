#import "desktop.h"
#import <AVFoundation/AVFoundation.h>

const char *st_mac_init(void) {
    @autoreleasepool {
        if (!NSThread.isMainThread) return "AppKit must be initialized on the main thread";
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        [NSApp finishLaunching];
        // Dispatch pending launch events before creating the panel. Delivering
        // them after its first orderFront can activate a newly launched CLI.
        st_mac_pump();
        return NULL;
    }
}

void st_mac_pump(void) {
    @autoreleasepool {
        // Carbon hotkeys are delivered through NSApplication's normal event dispatch.
        for (int i = 0; i < 64; i++) {
            NSEvent *event = [NSApp nextEventMatchingMask:NSEventMaskAny untilDate:NSDate.distantPast
                inMode:NSDefaultRunLoopMode dequeue:YES];
            if (!event) break;
            [NSApp sendEvent:event];
        }
        CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.0001, true);
        [NSApp updateWindows];
    }
}

const char *st_mac_microphone_ready(void) {
    @autoreleasepool {
        if (@available(macOS 10.14, *)) {
            switch ([AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio]) {
                case AVAuthorizationStatusAuthorized: return NULL;
                case AVAuthorizationStatusNotDetermined:
                    [AVCaptureDevice requestAccessForMediaType:AVMediaTypeAudio completionHandler:^(BOOL granted) {
                        (void)granted;
                    }];
                    return "Microphone permission requested; allow access, then press the shortcut again";
                default: return "Microphone access is unavailable; check Privacy & Security > Microphone";
            }
        }
        return NULL;
    }
}

void st_mac_release(void *object) {
    @autoreleasepool {
        if (object) CFRelease(object);
    }
}
