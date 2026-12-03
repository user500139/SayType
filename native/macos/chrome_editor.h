#import <AppKit/AppKit.h>

@interface STChromeEditor : NSObject
+ (instancetype)captureInProcess:(pid_t)pid script:(const char *)script status:(NSString **)status;
- (BOOL)isFocused;
- (const char *)insertText:(NSString *)text;
@end
