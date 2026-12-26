#import <Cocoa/Cocoa.h>
#import <mach/mach.h>

bool tachyon_reduced_motion(void) {
    return NSWorkspace.sharedWorkspace.accessibilityDisplayShouldReduceMotion;
}

uint64_t tachyon_total_memory(void) {
    return NSProcessInfo.processInfo.physicalMemory;
}

// Count reclaimable inactive pages alongside free pages for the diagnostics log.
uint64_t tachyon_available_memory(void) {
    mach_port_t host = mach_host_self();
    vm_statistics64_data_t stats = {0};
    mach_msg_type_number_t count = HOST_VM_INFO64_COUNT;
    kern_return_t result = host_statistics64(host, HOST_VM_INFO64, (host_info64_t)&stats, &count);
    mach_port_deallocate(mach_task_self(), host);
    if (result != KERN_SUCCESS) return 0;
    return ((uint64_t)stats.free_count + stats.inactive_count) * vm_page_size;
}

// CEF queries these selectors on NSApp during nested event dispatch. Instantiate
// the subclass before winit obtains the shared application and installs its delegate.
@protocol CrAppProtocol
- (BOOL)isHandlingSendEvent;
@end
@protocol CrAppControlProtocol <CrAppProtocol>
- (void)setHandlingSendEvent:(BOOL)handling;
@end
@protocol CefAppProtocol <CrAppControlProtocol>
@end

@interface TachyonApplication : NSApplication <CefAppProtocol>
@property(nonatomic, getter=isHandlingSendEvent) BOOL handlingSendEvent;
@end

static void (*request_quit)(void);

@implementation TachyonApplication
- (void)sendEvent:(NSEvent *)event {
    BOOL previous = self.isHandlingSendEvent;
    self.handlingSendEvent = YES;
    @try {
        [super sendEvent:event];
    } @finally {
        self.handlingSendEvent = previous;
    }
}
- (void)terminate:(id)sender {
    // Quit saves all windows, including when mainWindow is nil.
    request_quit();
}
@end

void tachyon_prepare_app(void (*quit)(void)) {
    request_quit = quit;
    [TachyonApplication sharedApplication];
}

bool tachyon_reparent_view(void *handle, void *target) {
    NSView *child = (__bridge NSView *)handle;
    NSView *parent = (__bridge NSView *)target;
    if (child && parent && child.superview != parent) {
        [child removeFromSuperview];
        [parent addSubview:child];
    }
    return child && parent && child.superview == parent;
}

// Slint uses physical pixels measured down from the primary screen's top edge.
static void screen_position(NSPoint p, CGFloat scale, int *x, int *y) {
    *x = (int)round(p.x * scale);
    *y = (int)round((NSMaxY(NSScreen.screens.firstObject.frame) - p.y) * scale);
}

// The inverse of screen_position.
static NSPoint cocoa_point(int x, int y, CGFloat scale) {
    return NSMakePoint(x / scale, NSMaxY(NSScreen.screens.firstObject.frame) - y / scale);
}

bool tachyon_pointer(int *x, int *y) {
    NSPoint p = NSEvent.mouseLocation;
    NSScreen *screen = NSScreen.mainScreen;
    for (NSScreen *s in NSScreen.screens) {
        if (NSPointInRect(p, s.frame)) { screen = s; break; }
    }
    screen_position(p, screen.backingScaleFactor ?: 1, x, y);
    return (NSEvent.pressedMouseButtons & 1) != 0;
}

void tachyon_work_area(int x, int y, int *rect) {
    NSScreen *screen = NSScreen.mainScreen;
    for (NSScreen *s in NSScreen.screens) {
        CGFloat scale = s.backingScaleFactor ?: 1;
        if (NSPointInRect(cocoa_point(x, y, scale), s.frame)) { screen = s; break; }
    }
    NSRect area = screen.visibleFrame;
    CGFloat scale = screen.backingScaleFactor ?: 1;
    screen_position(NSMakePoint(NSMinX(area), NSMaxY(area)), scale, &rect[0], &rect[1]);
    screen_position(NSMakePoint(NSMaxX(area), NSMinY(area)), scale, &rect[2], &rect[3]);
}

int tachyon_window_origin(void *handle, int *x, int *y) {
    NSView *view = (__bridge NSView *)handle;
    NSRect rect = [view.window convertRectToScreen:[view convertRect:view.bounds toView:nil]];
    CGFloat scale = view.window.backingScaleFactor ?: 1;
    screen_position(NSMakePoint(NSMinX(rect), NSMaxY(rect)), scale, x, y);
    return (int)round(NSWidth(rect) * scale);
}

int tachyon_drop_target(int x, int y, void *above, void *const *ours, size_t count) {
    NSWindow *dragged = ((__bridge NSView *)above).window;
    for (NSWindow *window in NSApp.orderedWindows) {
        if (window == dragged || !window.isVisible || window.isMiniaturized) continue;
        CGFloat scale = window.backingScaleFactor ?: 1;
        if (!NSPointInRect(cocoa_point(x, y, scale), window.frame)) continue;
        for (size_t i = 0; i < count; ++i) {
            if (((__bridge NSView *)ours[i]).window == window) return (int)i;
        }
        break;
    }
    return -1;
}

void tachyon_remove_view(void *handle) {
    @autoreleasepool {
        NSView *child = (__bridge NSView *)handle;
        [child removeFromSuperview];
    }
}

// Chromium reports a hidden NSView to the page as hidden and runs no animation
// frames in it. A page that must keep drawing stays unhidden at its current
// size, parked left of the window, where it can be neither seen nor clicked.
// A tab that was never shown keeps the size it was created with.
void tachyon_layout_view(void *handle, int x, int y, int width, int height, bool shown,
                         bool drawing) {
    NSView *child = (__bridge NSView *)handle;
    NSView *parent = child.superview;
    if (!child || !parent) return;
    if (shown) {
        CGFloat scale = child.window.backingScaleFactor ?: 1;
        NSRect rect = NSMakeRect(x / scale, y / scale, width / scale, height / scale);
        if (!parent.isFlipped) rect.origin.y = NSHeight(parent.bounds) - NSMaxY(rect);
        child.frame = rect;
    } else if (drawing) {
        NSRect outside = [parent convertRect:child.frame toView:nil];
        outside.origin.x = -NSWidth(outside) - 1;
        child.frame = [parent convertRect:outside fromView:nil];
        // Keys belong to what is on screen, as they would if the view were hidden.
        NSResponder *focus = child.window.firstResponder;
        if ([focus isKindOfClass:NSView.class] && [(NSView *)focus isDescendantOf:child])
            [child.window makeFirstResponder:parent];
    }
    child.hidden = !shown && !drawing;
}

void tachyon_focus_view(void *handle) {
    NSView *view = (__bridge NSView *)handle;
    [view.window makeFirstResponder:view];
}

bool tachyon_raise_window(void *handle) {
    NSView *view = (__bridge NSView *)handle;
    [view.window makeKeyAndOrderFront:nil];
    return view.window.isKeyWindow;
}

bool tachyon_ctrl_down(void) {
    return (NSEvent.modifierFlags & NSEventModifierFlagCommand) != 0;
}

void *tachyon_foreground_window(void) {
    return (__bridge void *)NSApp.keyWindow.contentView;
}
