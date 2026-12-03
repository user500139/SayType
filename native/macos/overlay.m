#import "desktop.h"
#include <math.h>

static NSScreen *fallback_screen(void) {
    NSPoint mouse = NSEvent.mouseLocation;
    for (NSScreen *screen in NSScreen.screens)
        if (NSPointInRect(mouse, screen.frame)) return screen;
    return NSScreen.mainScreen;
}

static const NSUInteger STBars = 11;
@interface STAudioView : NSView {
    CGFloat _history[11];
    CGFloat _envelope;
    NSTimeInterval _lastSample;
    BOOL _transcribing;
    NSTimer *_spinnerTimer;
    NSUInteger _spinnerStep;
    NSRect _spinnerFrame;
    NSTextField *_statusLabel;
}
- (void)resetMeter;
- (void)acceptLevel:(float)value;
- (void)setState:(uint32_t)state;
- (void)advanceSpinner;
@end

@implementation STAudioView
- (instancetype)initWithFrame:(NSRect)frame {
    self = [super initWithFrame:frame];
    if (self) {
        _statusLabel = [NSTextField labelWithString:@"正在转写…"];
        _statusLabel.font = [NSFont systemFontOfSize:13 weight:NSFontWeightMedium];
        _statusLabel.textColor = NSColor.whiteColor;
        [_statusLabel sizeToFit];
        [self addSubview:_statusLabel];
        [self setState:0];
    }
    return self;
}
- (void)setState:(uint32_t)state {
    BOOL transcribing = state != 0;
    _transcribing = transcribing;
    _statusLabel.stringValue = state == 2 ? @"正在翻译…" : @"正在转写…";
    [_statusLabel sizeToFit];
    [_spinnerTimer invalidate];
    _spinnerTimer = nil;
    _spinnerStep = 0;
    _statusLabel.hidden = !transcribing;
    if (transcribing) {
        CGFloat left = round((NSWidth(self.bounds) - 16 - 8 - NSWidth(_statusLabel.frame)) / 2);
        _spinnerFrame = NSMakeRect(left, round((NSHeight(self.bounds) - 16) / 2), 16, 16);
        [_statusLabel setFrameOrigin:NSMakePoint(left + 24,
            round((NSHeight(self.bounds) - NSHeight(_statusLabel.frame)) / 2))];
        __weak STAudioView *weakSelf = self;
        _spinnerTimer = [NSTimer scheduledTimerWithTimeInterval:0.08 repeats:YES block:^(NSTimer *timer) {
            (void)timer;
            [weakSelf advanceSpinner];
        }];
    }
    self.needsDisplay = YES;
}
- (void)advanceSpinner {
    _spinnerStep = (_spinnerStep + 1) % 12;
    self.needsDisplay = YES;
}
- (void)dealloc {
    [_spinnerTimer invalidate];
}
- (void)resetMeter {
    memset(_history, 0, sizeof(_history));
    _envelope = 0;
    _lastSample = 0;
    self.needsDisplay = YES;
}
- (void)acceptLevel:(float)value {
    if (_transcribing) return;
    NSTimeInterval now = NSProcessInfo.processInfo.systemUptime;
    if (now - _lastSample < 1.0 / 30.0) return;
    _lastSample = now;
    CGFloat level = isfinite(value) ? fminf(1, fmaxf(0, value)) : 0;
    _envelope += (level - _envelope) * (level > _envelope ? 0.85 : 0.38);
    memmove(_history, _history + 1, sizeof(CGFloat) * (STBars - 1));
    _history[STBars - 1] = _envelope;
    self.needsDisplay = YES;
}
- (void)drawRect:(NSRect)dirtyRect {
    NSRect bounds = self.bounds;
    [[NSColor colorWithWhite:0.12 alpha:0.93] setFill];
    [[NSBezierPath bezierPathWithRoundedRect:bounds xRadius:16 yRadius:16] fill];
    if (_transcribing) {
        for (NSUInteger i = 0; i < 12; i++) {
            CGFloat angle = i * 2 * M_PI / 12;
            NSUInteger fade = (_spinnerStep + 12 - i) % 12;
            [[NSColor colorWithWhite:1 alpha:1 - fade * 0.065] setFill];
            CGFloat x = NSMidX(_spinnerFrame) + sin(angle) * 6 - 1;
            CGFloat y = NSMidY(_spinnerFrame) + cos(angle) * 6 - 1;
            [[NSBezierPath bezierPathWithOvalInRect:NSMakeRect(x, y, 2, 2)] fill];
        }
        return;
    }
    [NSColor.whiteColor setFill];
    CGFloat step = 6, width = 3.2;
    CGFloat left = NSMidX(bounds) - (step * (STBars - 1) + width) / 2;
    for (NSUInteger i = 0; i < STBars; i++) {
        CGFloat height = 3.5 + 19.5 * _history[i];
        NSRect bar = NSMakeRect(left + i * step, NSMidY(bounds) - height / 2, width, height);
        [[NSBezierPath bezierPathWithRoundedRect:bar xRadius:width / 2 yRadius:width / 2] fill];
    }
}
@end

@interface STAudioPanel : NSPanel
@end
@implementation STAudioPanel
- (BOOL)canBecomeKeyWindow { return NO; }
- (BOOL)canBecomeMainWindow { return NO; }
@end

void *st_mac_overlay_new(void) {
    @autoreleasepool {
        STAudioPanel *panel = [[STAudioPanel alloc] initWithContentRect:NSMakeRect(0, 0, 104, 34)
            styleMask:NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel
            backing:NSBackingStoreBuffered defer:NO];
        panel.releasedWhenClosed = NO;
        panel.hidesOnDeactivate = NO;
        panel.opaque = NO;
        panel.hasShadow = YES;
        panel.backgroundColor = NSColor.clearColor;
        panel.level = NSStatusWindowLevel;
        panel.ignoresMouseEvents = YES;
        panel.collectionBehavior = NSWindowCollectionBehaviorCanJoinAllSpaces
            | NSWindowCollectionBehaviorFullScreenAuxiliary | NSWindowCollectionBehaviorIgnoresCycle;
        panel.contentView = [[STAudioView alloc] initWithFrame:NSMakeRect(0, 0, 104, 34)];
        return (void *)CFBridgingRetain(panel);
    }
}

void st_mac_overlay_show(void *raw, void *focus, uint32_t state) {
    @autoreleasepool {
        STAudioPanel *panel = (__bridge STAudioPanel *)raw;
        CGFloat center, bottom;
        if (panel.visible) {
            // Keep the transition on the recording display even if focus or
            // the pointer moved while the user was speaking.
            center = NSMidX(panel.frame);
            bottom = NSMinY(panel.frame);
        } else {
            NSScreen *screen = st_mac_target_screen(focus);
            if (!screen || ![NSScreen.screens containsObject:screen]) screen = fallback_screen();
            if (!screen) return;
            center = NSMidX(screen.visibleFrame);
            bottom = NSMinY(screen.visibleFrame) + 18;
        }
        CGFloat width = state != 0 ? 144 : 104;
        [panel setFrame:NSMakeRect(round(center - width / 2), bottom, width, 34) display:NO];
        STAudioView *view = (STAudioView *)panel.contentView;
        [view resetMeter];
        [view setState:state];
        [panel orderFrontRegardless];
    }
}

void st_mac_overlay_level(void *raw, float level) {
    @autoreleasepool {
        STAudioPanel *panel = (__bridge STAudioPanel *)raw;
        if (panel.visible) [(STAudioView *)panel.contentView acceptLevel:level];
    }
}

void st_mac_overlay_hide(void *raw) {
    @autoreleasepool {
        STAudioPanel *panel = (__bridge STAudioPanel *)raw;
        [(STAudioView *)panel.contentView setState:0];
        [panel orderOut:nil];
    }
}
