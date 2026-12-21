#import <AppKit/AppKit.h>

// Two independently launched processes keep their own PTYs, views and undo stacks.
// Explicit tab moves use the separate local channel in transfer.m.
extern void tabt_workspace_height(const void *, double);

@interface TabTWorkspaces : NSObject
@property(weak) NSWindow *window;
@property const void *owner;
@property(strong) NSView *bar;
@property(strong) NSSegmentedControl *tabs;
@property(strong) NSRunningApplication *peer;
@property(copy) NSString *channel;
@property BOOL second;
@property BOOL hidden;
@property BOOL switchAfterFullscreen;
@property(strong) NSTimer *drag;
@property NSRect originalFrame;
@property pid_t pending;
@end

@implementation TabTWorkspaces
- (void)start {
    self.channel = [NSBundle.mainBundle.bundleIdentifier stringByAppendingString:@".workspaces"];
    [NSDistributedNotificationCenter.defaultCenter addObserver:self selector:@selector(receive:)
        name:self.channel object:nil suspensionBehavior:NSNotificationSuspensionBehaviorDeliverImmediately];
    NSNotificationCenter *center = NSNotificationCenter.defaultCenter;
    [center addObserver:self selector:@selector(exitedFullscreen:) name:NSWindowDidExitFullScreenNotification object:self.window];
    [center addObserver:self selector:@selector(moving:) name:NSWindowWillMoveNotification object:self.window];
    [center addObserver:self selector:@selector(closing:) name:NSWindowWillCloseNotification object:self.window];
    [center addObserver:self selector:@selector(closing:) name:NSApplicationWillTerminateNotification object:nil];
    [center addObserver:self selector:@selector(becameKey:) name:NSWindowDidBecomeKeyNotification object:self.window];
    [NSWorkspace.sharedWorkspace.notificationCenter addObserver:self selector:@selector(terminated:)
        name:NSWorkspaceDidTerminateApplicationNotification object:nil];
}

- (void)send:(NSString *)command to:(pid_t)pid {
    if (pid <= 0) return;
    NSDictionary *info = @{@"pid":@(getpid()), @"command":command, @"frame":NSStringFromRect(self.window.frame)};
    [NSDistributedNotificationCenter.defaultCenter postNotificationName:self.channel
        object:@(pid).stringValue userInfo:info deliverImmediately:YES];
}

- (void)moving:(NSNotification *)note {
    if (self.peer || self.drag || !(NSEvent.pressedMouseButtons & 1)
        || self.window.attachedSheet || (self.window.styleMask & NSWindowStyleMaskFullScreen)) return;
    self.originalFrame = self.window.frame;
    self.drag = [NSTimer timerWithTimeInterval:0.05 target:self selector:@selector(trackMove:) userInfo:nil repeats:YES];
    [NSRunLoop.mainRunLoop addTimer:self.drag forMode:NSRunLoopCommonModes];
}

- (void)trackMove:(NSTimer *)timer {
    if (NSEvent.pressedMouseButtons & 1) return;
    [timer invalidate];
    self.drag = nil;
    if (self.peer || NSEqualPoints(self.originalFrame.origin, self.window.frame.origin)) return;
    // Find the frontmost normal window under the release point, ignoring the
    // dragged window. Only window bounds and owner PIDs are needed.
    NSPoint point = NSEvent.mouseLocation;
    point.y = NSMaxY(NSScreen.screens.firstObject.frame) - point.y;
    NSArray *windows = CFBridgingRelease(CGWindowListCopyWindowInfo(
        kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, kCGNullWindowID));
    for (NSDictionary *item in windows) {
        if ([item[(id)kCGWindowLayer] intValue] != 0) continue;
        pid_t pid = [item[(id)kCGWindowOwnerPID] intValue];
        if (pid == getpid()) continue;
        CGRect bounds;
        if (!CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)item[(id)kCGWindowBounds], &bounds)
            || !CGRectContainsPoint(bounds, point)) continue;
        NSRunningApplication *other = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
        if (point.y - bounds.origin.y < 90 && [other.bundleIdentifier isEqual:NSBundle.mainBundle.bundleIdentifier]) {
            self.pending = pid;
            [self send:@"join" to:pid];
            dispatch_after(dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC), dispatch_get_main_queue(), ^{
                self.pending = 0;
            });
        }
        break;
    }
}

- (void)attach:(NSRunningApplication *)peer second:(BOOL)second {
    self.peer = peer;
    self.second = second;
    NSView *root = self.window.contentView;
    NSRect bounds = root.bounds;
    // The unified toolbar already has bottom padding. Let the large control
    // use that space while keeping a small gap above the workspace content.
    const CGFloat stripHeight = 36, overlap = 6, bottomInset = 6;
    CGFloat y = NSMaxY(self.window.contentLayoutRect) - stripHeight;
    self.bar = [[NSView alloc] initWithFrame:NSMakeRect(0, y, NSWidth(bounds), stripHeight + overlap)];
    self.bar.autoresizingMask = NSViewWidthSizable | NSViewMinYMargin;
    self.tabs = [NSSegmentedControl segmentedControlWithLabels:@[@"Workspace 1", @"Workspace 2"]
        trackingMode:NSSegmentSwitchTrackingSelectOne target:self action:@selector(switchTab:)];
    self.tabs.segmentStyle = NSSegmentStyleSeparated;
    self.tabs.selectedSegment = second ? 1 : 0;
    self.tabs.controlSize = NSControlSizeLarge;
    self.tabs.font = [NSFont systemFontOfSize:14 weight:NSFontWeightMedium];
    self.tabs.frame = NSMakeRect(8, bottomInset, NSWidth(bounds) - 52, NSHeight(self.bar.bounds) - bottomInset);
    self.tabs.autoresizingMask = NSViewWidthSizable;
    [self.bar addSubview:self.tabs];
    NSButton *detach = [NSButton buttonWithImage:[NSImage imageWithSystemSymbolName:@"rectangle.on.rectangle"
        accessibilityDescription:@"Separate Windows"] target:self action:@selector(detach:)];
    detach.toolTip = @"Separate Windows";
    detach.bordered = NO;
    detach.frame = NSMakeRect(NSWidth(bounds) - 38, NSMidY(self.tabs.frame) - 16, 30, 32);
    detach.autoresizingMask = NSViewMinXMargin;
    [self.bar addSubview:detach];
    [root addSubview:self.bar];
    tabt_workspace_height(self.owner, stripHeight);
}

- (void)switchTab:(NSSegmentedControl *)tabs {
    if (tabs.selectedSegment == self.second) return;
    if (self.window.styleMask & NSWindowStyleMaskFullScreen) {
        tabs.selectedSegment = self.second;
        [self.window toggleFullScreen:nil];
        self.switchAfterFullscreen = YES;
        return;
    }
    tabs.selectedSegment = self.second;
    [self send:@"show" to:self.peer.processIdentifier];
}

- (void)exitedFullscreen:(NSNotification *)note {
    if (!self.switchAfterFullscreen) return;
    self.switchAfterFullscreen = NO;
    [self send:@"show" to:self.peer.processIdentifier];
}

- (void)showAt:(NSRect)frame {
    self.hidden = NO;
    [self.window setFrame:frame display:YES];
    [self.window makeKeyAndOrderFront:nil];
    [NSApp activateIgnoringOtherApps:YES];
}

- (void)becameKey:(NSNotification *)note {
    if (!self.peer || !self.hidden) return;
    self.hidden = NO;
    [self send:@"shown" to:self.peer.processIdentifier];
}

- (void)receive:(NSNotification *)note {
    if (![note.object isEqual:@(getpid()).stringValue]) return;
    NSDictionary *info = note.userInfo;
    if (![info[@"pid"] isKindOfClass:NSNumber.class] || ![info[@"frame"] isKindOfClass:NSString.class]) return;
    pid_t pid = [info[@"pid"] intValue];
    NSRunningApplication *other = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
    if (pid == getpid() || ![other.bundleIdentifier isEqual:NSBundle.mainBundle.bundleIdentifier]) return;
    NSString *command = info[@"command"];
    NSRect frame = NSRectFromString(info[@"frame"]);
    if (NSIsEmptyRect(frame)) return;
    if (!self.peer) {
        if (self.window.attachedSheet || !self.window.visible || (self.window.styleMask & NSWindowStyleMaskFullScreen)) return;
        if ([command isEqual:@"join"]) {
            [self attach:other second:NO];
            [self send:@"joined" to:pid];
        } else if ([command isEqual:@"joined"] && self.pending == pid) {
            self.pending = 0;
            [self attach:other second:YES];
            [self showAt:frame];
            [self send:@"shown" to:pid];
        }
        return;
    }
    if (pid != self.peer.processIdentifier) return;
    if ([command isEqual:@"show"]) {
        [self showAt:frame];
        [self send:@"shown" to:pid];
    } else if ([command isEqual:@"shown"]) {
        self.hidden = YES;
        [self.window orderOut:nil];
        [self.window setFrame:frame display:NO];
    } else if ([command isEqual:@"detach"]) {
        [self separate];
        [self showAt:NSOffsetRect(frame, 36, -36)];
    } else if ([command isEqual:@"closed"]) {
        BOOL reveal = self.hidden;
        [self separate];
        if (reveal) [self showAt:frame];
    }
}

- (void)separate {
    self.peer = nil;
    self.hidden = NO;
    [self.bar removeFromSuperview];
    self.tabs = nil;
    self.bar = nil;
    tabt_workspace_height(self.owner, 0);
}

- (void)detach:(id)sender {
    [self send:@"detach" to:self.peer.processIdentifier];
    [self separate];
}

- (void)closing:(NSNotification *)note {
    if (!self.peer) return;
    [self send:@"closed" to:self.peer.processIdentifier];
    [self separate];
}

- (void)terminated:(NSNotification *)note {
    NSRunningApplication *app = note.userInfo[NSWorkspaceApplicationKey];
    if (!self.peer || app.processIdentifier != self.peer.processIdentifier) return;
    BOOL reveal = self.hidden;
    [self separate];
    if (reveal) [self showAt:self.window.frame];
}
@end

static TabTWorkspaces *group;

void tabt_start_workspaces(NSWindow *window, const void *owner) {
    group = [TabTWorkspaces new];
    group.window = window;
    group.owner = owner;
    [group start];
}

// A joined workspace is ordered out, so its visible segment is its drop target.
pid_t tabt_other_segment(NSPoint screen) {
    if (!group.peer || group.hidden) return 0;
    NSPoint p = [group.tabs convertPoint:[group.window convertPointFromScreen:screen] fromView:nil];
    if (!NSPointInRect(p, group.tabs.bounds)) return 0;
    BOOL second = p.x >= NSMidX(group.tabs.bounds);
    return second == group.second ? 0 : group.peer.processIdentifier;
}

BOOL tabt_peer_hidden(pid_t pid) {
    return group.hidden && group.peer.processIdentifier == pid;
}

void tabt_reveal_receiver(pid_t pid) {
    if (pid == group.peer.processIdentifier) [group send:@"show" to:pid];
}
