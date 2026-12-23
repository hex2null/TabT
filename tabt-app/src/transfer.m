#import <AppKit/AppKit.h>
#include <libproc.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/stat.h>
#include <fcntl.h>
#include <unistd.h>

// The only public drag feedback is a label. The screen contents, document
// buffer and PTY descriptor travel over a same-user, same-executable socket.
extern void tabt_rollback_terminal(const void *, uint64_t);
extern uint64_t tabt_accept_terminal(const void *, const void *, size_t, int, double);
extern BOOL tabt_accept_markdown(NSData *);
extern BOOL tabt_peer_hidden(pid_t);
extern void tabt_reveal_receiver(pid_t);
static __weak NSView *sidebar;
static const void *controller;
static dispatch_source_t listener;
static struct sockaddr_un address;
// Keep the release point fixed while serializing a long scrollback buffer.
static NSPoint dropPoint;
static const uint64_t maxBytes = 128 * 1024 * 1024;

static BOOL socketAddress(pid_t pid, struct sockaddr_un *addr) {
    char dir[PATH_MAX];
    size_t n = confstr(_CS_DARWIN_USER_TEMP_DIR, dir, sizeof(dir));
    if (!n || n > sizeof(dir)) return NO;
    addr->sun_family = AF_UNIX;
    addr->sun_len = sizeof(*addr);
    int len = snprintf(addr->sun_path, sizeof(addr->sun_path), "%sTabT-%d.sock", dir, pid);
    return len > 0 && (size_t)len < sizeof(addr->sun_path);
}

static void configure(int fd) {
    fcntl(fd, F_SETFD, FD_CLOEXEC);
    int yes = 1;
    setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &yes, sizeof(yes));
    struct timeval timeout = { 3, 0 };
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout));
    setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &timeout, sizeof(timeout));
}

static pid_t trustedPeer(int fd) {
    uid_t uid;
    gid_t gid;
    pid_t pid = 0;
    socklen_t size = sizeof(pid);
    char local[PROC_PIDPATHINFO_MAXSIZE], remote[PROC_PIDPATHINFO_MAXSIZE];
    if (getpeereid(fd, &uid, &gid) || uid != geteuid() ||
        getsockopt(fd, SOL_LOCAL, LOCAL_PEERPID, &pid, &size) || pid <= 0 || pid == getpid() ||
        proc_pidpath(pid, remote, sizeof(remote)) <= 0 ||
        proc_pidpath(getpid(), local, sizeof(local)) <= 0 || strcmp(local, remote)) return 0;
    return pid;
}

static BOOL exchangeBytes(int fd, void *bytes, size_t length, BOOL writing) {
    uint8_t *p = bytes;
    while (length) {
        ssize_t count = writing ? write(fd, p, length) : read(fd, p, length);
        if (count < 0 && errno == EINTR) continue;
        if (count <= 0) return NO;
        p += count;
        length -= count;
    }
    return YES;
}

// SCM_RIGHTS gives the receiver a new reference to the same kernel PTY.
static BOOL transferFD(int socket, int *master, BOOL sending) {
    char byte = 1;
    struct iovec iov = { &byte, 1 };
    union { struct cmsghdr header; char bytes[CMSG_SPACE(sizeof(int))]; } control = {0};
    struct msghdr msg = { .msg_iov = &iov, .msg_iovlen = 1,
        .msg_control = control.bytes, .msg_controllen = sizeof(control.bytes) };
    if (sending) {
        struct cmsghdr *c = CMSG_FIRSTHDR(&msg);
        c->cmsg_level = SOL_SOCKET;
        c->cmsg_type = SCM_RIGHTS;
        c->cmsg_len = CMSG_LEN(sizeof(int));
        memcpy(CMSG_DATA(c), master, sizeof(int));
        return sendmsg(socket, &msg, 0) == 1;
    }
    if (recvmsg(socket, &msg, 0) != 1) return NO;
    struct cmsghdr *c = CMSG_FIRSTHDR(&msg);
    if (!c || c->cmsg_level != SOL_SOCKET || c->cmsg_type != SCM_RIGHTS ||
        c->cmsg_len != CMSG_LEN(sizeof(int))) return NO;
    memcpy(master, CMSG_DATA(c), sizeof(int));
    int flags = fcntl(*master, F_GETFL);
    if (flags < 0 || !(flags & O_NONBLOCK) || !isatty(*master) ||
        fcntl(*master, F_SETFD, FD_CLOEXEC) < 0) {
        close(*master);
        return NO;
    }
    return YES;
}

typedef struct {
    uint32_t version;
    uint32_t kind;
    uint64_t size;
    NSPoint point;
} Offer;
enum { Terminal = 1, LiveTerminal, Markdown };

static void receiveTab(int fd) {
    pid_t pid = trustedPeer(fd);
    Offer offer;
    if (!pid || !exchangeBytes(fd, &offer, sizeof(offer), NO) || offer.version != 2 ||
        !offer.size || offer.size > maxBytes || offer.kind < Terminal || offer.kind > Markdown) return;
    NSWindow *window = sidebar.window;
    if (!window || window.attachedSheet || NSApp.modalWindow) return;
    BOOL paired = tabt_peer_hidden(pid);
    NSPoint location = [sidebar convertPoint:[window convertPointFromScreen:offer.point] fromView:nil];
    if (!paired && (!window.visible || !NSPointInRect(location, sidebar.visibleRect))) return;
    char ready = 1;
    if (!exchangeBytes(fd, &ready, 1, YES)) return;
    NSMutableData *data = [NSMutableData dataWithLength:offer.size];
    if (!exchangeBytes(fd, data.mutableBytes, offer.size, NO)) return;
    int master = -1;
    if (offer.kind == LiveTerminal && !transferFD(fd, &master, NO)) return;
    uint64_t tabID = 0;
    if (offer.kind != Markdown)
        tabID = tabt_accept_terminal(controller, data.bytes, data.length, master, paired ? -1 : location.y);
    BOOL accepted = offer.kind == Markdown ? tabt_accept_markdown(data) : tabID != 0;
    if (!accepted && master >= 0) close(master);
    if (!exchangeBytes(fd, &accepted, 1, YES)) {
        // A sender that timed out resumes its reader. Cancel our copy before
        // returning to the main queue so two views never consume one PTY.
        if (tabID && kill(pid, 0) == 0) tabt_rollback_terminal(controller, tabID);
        return;
    }
    if (accepted && !paired) {
        [window makeKeyAndOrderFront:nil];
        [NSApp activateIgnoringOtherApps:YES];
    }
}

static void cleanup(void) { unlink(address.sun_path); }

void tabt_start_transfers(NSView *view, const void *owner) {
    sidebar = view;
    controller = owner;
    if (!socketAddress(getpid(), &address)) return;
    int server = socket(AF_UNIX, SOCK_STREAM, 0);
    if (server < 0) return;
    configure(server);
    cleanup();
    if (bind(server, (struct sockaddr *)&address, sizeof(address)) ||
        chmod(address.sun_path, 0600) || listen(server, 4) || fcntl(server, F_SETFL, O_NONBLOCK)) {
        close(server);
        cleanup();
        return;
    }
    atexit(cleanup);
    listener = dispatch_source_create(DISPATCH_SOURCE_TYPE_READ, server, 0, dispatch_get_main_queue());
    dispatch_source_set_event_handler(listener, ^{
        int fd = accept(server, NULL, NULL);
        if (fd < 0) return;
        configure(fd);
        fcntl(fd, F_SETFL, 0);
        receiveTab(fd);
        close(fd);
    });
    dispatch_resume(listener);
}

// Both PTY readers run on the main queue. Until the receiver acknowledges
// attachment, the sender keeps its view and master intact and cannot read ahead.
bool tabt_send_tab(pid_t pid, const void *bytes, size_t size, int master, bool markdown) {
    struct sockaddr_un addr = {0};
    if (!size || size > maxBytes || !socketAddress(pid, &addr)) return false;
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0) return false;
    configure(fd);
    Offer offer = { 2, markdown ? Markdown : (master >= 0 ? LiveTerminal : Terminal), size, dropPoint };
    char ready = 0;
    BOOL accepted = NO;
    BOOL ok = !connect(fd, (struct sockaddr *)&addr, sizeof(addr)) && trustedPeer(fd) == pid &&
        exchangeBytes(fd, &offer, sizeof(offer), YES) && exchangeBytes(fd, &ready, 1, NO) && ready &&
        exchangeBytes(fd, (void *)bytes, size, YES) && (master < 0 || transferFD(fd, &master, YES)) &&
        exchangeBytes(fd, &accepted, 1, NO) && accepted;
    close(fd);
    if (ok) tabt_reveal_receiver(pid);
    return ok;
}

extern pid_t tabt_other_segment(NSPoint);
static NSPanel *badge;

static BOOL inSidebar(NSPoint screen) {
    NSPoint local = [sidebar convertPoint:[sidebar.window convertPointFromScreen:screen] fromView:nil];
    return NSPointInRect(local, sidebar.bounds);
}

void tabt_drag_feedback(NSString *title) {
    NSPoint point = [sidebar.window convertPointToScreen:NSApp.currentEvent.locationInWindow];
    if (inSidebar(point)) {
        [badge orderOut:nil];
        return;
    }
    if (!badge) {
        badge = [[NSPanel alloc] initWithContentRect:NSMakeRect(0,0,180,30)
            styleMask:NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel
            backing:NSBackingStoreBuffered defer:NO];
        badge.ignoresMouseEvents = YES;
        badge.level = NSFloatingWindowLevel;
        badge.opaque = NO;
        badge.backgroundColor = NSColor.clearColor;
        badge.contentView.wantsLayer = YES;
        badge.contentView.layer.cornerRadius = 8;
        NSTextField *label = [NSTextField labelWithString:@""];
        label.frame = NSMakeRect(10, 6, 160, 18);
        label.lineBreakMode = NSLineBreakByTruncatingMiddle;
        label.textColor = NSColor.whiteColor;
        [badge.contentView addSubview:label];
    }
    NSTextField *label = badge.contentView.subviews.firstObject;
    label.stringValue = title;
    badge.contentView.layer.backgroundColor = [NSColor.controlAccentColor colorWithAlphaComponent:0.94].CGColor;
    [badge setFrameOrigin:NSMakePoint(point.x + 12, point.y - 40)];
    [badge orderFront:nil];
}

// Zero keeps the in-sidebar reordering path. Negative cancels without moving.
pid_t tabt_drag_end(void) {
    [badge orderOut:nil];
    NSPoint point = [sidebar.window convertPointToScreen:NSApp.currentEvent.locationInWindow];
    dropPoint = point;
    if (inSidebar(point)) return 0;
    pid_t peer = tabt_other_segment(point);
    if (peer > 0) return peer;
    point.y = NSMaxY(NSScreen.screens.firstObject.frame) - point.y;
    NSArray *windows = CFBridgingRelease(CGWindowListCopyWindowInfo(
        kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, kCGNullWindowID));
    for (NSDictionary *item in windows) {
        if ([item[(id)kCGWindowLayer] intValue] != 0) continue;
        CGRect bounds;
        if (!CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)item[(id)kCGWindowBounds], &bounds)
            || !CGRectContainsPoint(bounds, point)) continue;
        pid_t pid = [item[(id)kCGWindowOwnerPID] intValue];
        if (pid == getpid()) return -1;
        NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
        return [app.bundleIdentifier isEqual:NSBundle.mainBundle.bundleIdentifier] ? pid : -1;
    }
    return -1;
}

void tabt_drop_failed(void) {
    NSBeep();
}
