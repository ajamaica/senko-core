#import <Foundation/Foundation.h>
#import "NativeOffloadUtils.h"
#import "Senko-Swift.h"
// Same app-owned registry boundary, without booting the legacy kernel or UI.
int noff_register_handler(const char *name, noff_handler_func handler) {
    return [RustNativeRegistry registerName:[NSString stringWithUTF8String:name]
        handler:^int32_t(int32_t argc, char **argv, int32_t input, int32_t output, int32_t error) {
            return handler(argc, argv, input, output, error);
        }];
}
int noff_register_abort_handler(const char *name, noff_abort_func handler) {
    return [RustNativeRegistry setAbortName:[NSString stringWithUTF8String:name] handler:^BOOL(int32_t signal) {
        return handler(signal);
    }];
}
BOOL noff_task_cancelled(void) { return RustNativeInvocation.current.isCancelled; }
