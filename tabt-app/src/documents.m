#import <AppKit/AppKit.h>
#import <WebKit/WebKit.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>
#include <stdbool.h>

extern NSString *tabt_markdown_html(NSString *source) NS_RETURNS_RETAINED;

static __weak NSWindow *terminalWindow;

static const void *controller;
extern void tabt_document_changed(const void *, uint64_t, NSString *, NSString *, bool);
extern void tabt_document_closed(const void *, uint64_t);

void tabt_set_terminal_window(NSWindow *window, const void *owner) {
    controller = owner;
    terminalWindow = window;
    window.tabbingMode = NSWindowTabbingModeDisallowed;
}

void tabt_refresh_markdown_handler(NSButton *button) {
    NSURL *app = [NSWorkspace.sharedWorkspace URLForApplicationToOpenContentType:
                  [UTType typeWithFilenameExtension:@"md"]];
    BOOL current = [app.URLByResolvingSymlinksInPath.URLByStandardizingPath
                    isEqual:NSBundle.mainBundle.bundleURL.URLByResolvingSymlinksInPath.URLByStandardizingPath];
    NSString *name = [NSBundle.mainBundle objectForInfoDictionaryKey:@"CFBundleName"];
    button.title = [NSString stringWithFormat:current ? @"%@ is the Default" : @"Set %@ as Default…", name];
    button.toolTip = @"Default macOS app for all .md and .markdown files";
    button.enabled = !current;
}

void tabt_set_markdown_handler(NSButton *button) {
    button.enabled = NO;
    [NSWorkspace.sharedWorkspace setDefaultApplicationAtURL:NSBundle.mainBundle.bundleURL
        toOpenContentType:[UTType typeWithFilenameExtension:@"md"] completionHandler:^(NSError *error) {
            dispatch_async(dispatch_get_main_queue(), ^{
                tabt_refresh_markdown_handler(button);
                if (error && !([error.domain isEqual:NSCocoaErrorDomain] && error.code == NSUserCancelledError))
                    [NSApp presentError:error];
            });
        }];
}

void tabt_new_instance(void) {
    NSWorkspaceOpenConfiguration *config = NSWorkspaceOpenConfiguration.configuration;
    config.createsNewApplicationInstance = YES;
    [NSWorkspace.sharedWorkspace openApplicationAtURL:NSBundle.mainBundle.bundleURL
        configuration:config completionHandler:^(NSRunningApplication *__unused app, NSError *error) {
            if (error) dispatch_async(dispatch_get_main_queue(), ^{ [NSApp presentError:error]; });
        }];
}

void tabt_new_markdown(void) {
    [NSDocumentController.sharedDocumentController newDocument:nil];
}

void tabt_open_document(void) {
    [NSDocumentController.sharedDocumentController openDocument:nil];
}

bool tabt_close_document_window(void) {
    NSWindow *window = NSApp.keyWindow;
    if (!window.windowController.document) return false;
    [window performClose:nil];
    return true;
}

@interface TabTQuitReview : NSObject
@end
@implementation TabTQuitReview
+ (void)documentController:(NSDocumentController *)controller didCloseAll:(BOOL)closed contextInfo:(void *)context {
    [NSApp replyToApplicationShouldTerminate:closed];
}
@end

bool tabt_review_documents(void) {
    NSDocumentController *docs = NSDocumentController.sharedDocumentController;
    if (!docs.hasEditedDocuments) return false;
    dispatch_async(dispatch_get_main_queue(), ^{
        [docs closeAllDocumentsWithDelegate:TabTQuitReview.class
            didCloseAllSelector:@selector(documentController:didCloseAll:contextInfo:) contextInfo:NULL];
    });
    return true;
}

static NSWindow *documentWindow(void) {
    NSWindow *window = [[NSWindow alloc] initWithContentRect:NSMakeRect(0, 0, 960, 640)
        styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable | NSWindowStyleMaskMiniaturizable |
                  NSWindowStyleMaskResizable backing:NSBackingStoreBuffered defer:NO];
    window.contentMinSize = NSMakeSize(420, 280);
    [window center];
    return window;
}

// WebKit cannot read adjacent files from loadHTMLString. Serve only images
// inside this document's directory, including after resolving symlinks.
@interface TabTLocalImages : NSObject <WKURLSchemeHandler>
@property(weak) NSDocument *document;
@end

@implementation TabTLocalImages
- (void)webView:(WKWebView *)view startURLSchemeTask:(id<WKURLSchemeTask>)task {
    NSURL *url = task.request.URL;
    NSURL *root = self.document.fileURL.URLByDeletingLastPathComponent.URLByResolvingSymlinksInPath;
    NSURL *file = [root URLByAppendingPathComponent:url.path].URLByStandardizingPath.URLByResolvingSymlinksInPath;
    UTType *type = url.pathExtension.length ? [UTType typeWithFilenameExtension:url.pathExtension] : nil;
    if (root && [file.path hasPrefix:[root.path stringByAppendingString:@"/"]] &&
        [type conformsToType:UTTypeImage]) {
        NSData *bytes = [NSData dataWithContentsOfURL:file options:NSDataReadingMappedIfSafe error:nil];
        if (bytes) {
            [task didReceiveResponse:[[NSURLResponse alloc] initWithURL:url MIMEType:type.preferredMIMEType
                expectedContentLength:bytes.length textEncodingName:nil]];
            [task didReceiveData:bytes];
            [task didFinish];
            return;
        }
    }
    [task didFailWithError:[NSError errorWithDomain:NSURLErrorDomain code:NSURLErrorFileDoesNotExist userInfo:nil]];
}

- (void)webView:(WKWebView *)view stopURLSchemeTask:(id<WKURLSchemeTask>)task {}
@end

@interface TabTMarkdownDocument : NSDocument <NSTextViewDelegate, WKNavigationDelegate>
@property(copy) NSString *source;
@property(strong) NSTextView *editor;
@property(strong) WKWebView *preview;
@property(strong) NSSplitViewItem *sourceItem;
@property BOOL previewReady;
@property uint64_t sidebarID;
@property(strong) NSSplitViewController *panes;
@property BOOL positioned;
- (void)notifySidebar:(BOOL)activate;
@end

void tabt_hide_document(void);
static __weak TabTMarkdownDocument *activeMarkdown;
static uint64_t nextDocument = 1ULL << 62;
static NSColor *background, *foreground, *card, *accent;
static NSFont *editorFont;

static NSString *cssColor(NSColor *color) {
    return [NSString stringWithFormat:@"rgb(%.0f,%.0f,%.0f)", color.redComponent * 255,
            color.greenComponent * 255, color.blueComponent * 255];
}

@implementation TabTMarkdownDocument
- (BOOL)readFromData:(NSData *)data ofType:(NSString *)type error:(NSError **)error {
    NSString *source = [[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding];
    if (!source) {
        if (error) *error = [NSError errorWithDomain:NSCocoaErrorDomain code:NSFileReadInapplicableStringEncodingError userInfo:nil];
        return NO;
    }
    self.source = source;
    if (self.editor) {
        self.editor.string = source;
        [self refreshPreview];
    }
    return YES;
}

- (NSData *)dataOfType:(NSString *)type error:(NSError **)error {
    return [(self.editor.string ?: self.source ?: @"") dataUsingEncoding:NSUTF8StringEncoding];
}

- (void)makeWindowControllers {
    if (self.panes) return;
    self.sidebarID = nextDocument++;
    NSSplitViewController *panes = [NSSplitViewController new];
    NSSplitView *split = panes.splitView;
    self.panes = panes;
    split.frame = terminalWindow.contentView.bounds;
    split.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
    split.vertical = YES;
    split.dividerStyle = NSSplitViewDividerStyleThin;
    NSRect pane = split.bounds;
    pane.size.width /= 2;
    NSScrollView *scroll = [[NSScrollView alloc] initWithFrame:pane];
    scroll.hasVerticalScroller = YES;
    scroll.autohidesScrollers = YES;
    self.editor = [[NSTextView alloc] initWithFrame:scroll.contentView.bounds];
    self.editor.richText = NO;
    self.editor.allowsUndo = YES;
    self.editor.automaticQuoteSubstitutionEnabled = NO;
    self.editor.automaticDashSubstitutionEnabled = NO;
    self.editor.automaticTextReplacementEnabled = NO;
    self.editor.font = [NSFont monospacedSystemFontOfSize:14 weight:NSFontWeightRegular];
    self.editor.textContainerInset = NSMakeSize(12, 12);
    self.editor.autoresizingMask = NSViewWidthSizable;
    self.editor.textContainer.widthTracksTextView = YES;
    self.editor.verticallyResizable = YES;
    self.editor.maxSize = NSMakeSize(CGFLOAT_MAX, CGFLOAT_MAX);
    self.editor.string = self.source ?: @"";
    self.editor.delegate = self;
    scroll.documentView = self.editor;
    WKWebViewConfiguration *config = [WKWebViewConfiguration new];
    TabTLocalImages *images = [TabTLocalImages new];
    images.document = self;
    [config setURLSchemeHandler:images forURLScheme:@"tabt-image"];
    self.preview = [[WKWebView alloc] initWithFrame:pane configuration:config];
    self.preview.navigationDelegate = self;
    NSViewController *sourceController = [NSViewController new];
    sourceController.view = scroll;
    NSViewController *previewController = [NSViewController new];
    previewController.view = self.preview;
    self.sourceItem = [NSSplitViewItem splitViewItemWithViewController:sourceController];
    self.sourceItem.canCollapse = YES;
    self.sourceItem.minimumThickness = 180;
    NSSplitViewItem *previewItem = [NSSplitViewItem splitViewItemWithViewController:previewController];
    previewItem.minimumThickness = 180;
    [panes addSplitViewItem:self.sourceItem];
    [panes addSplitViewItem:previewItem];
    [self applyTheme];
}

// NSDocumentController owns the document. Its view lives in the shared terminal
// host, so no NSWindowController may own or close the application window.
- (void)showWindows {
    if (!self.panes) [self makeWindowControllers];
    [self notifySidebar:YES];
    [terminalWindow makeKeyAndOrderFront:nil];
}

- (NSWindow *)windowForSheet { return terminalWindow; }
- (NSUndoManager *)undoManagerForTextView:(NSTextView *)view { return self.undoManager; }

- (void)notifySidebar:(BOOL)activate {
    if (!self.sidebarID) return;
    NSString *name = self.fileURL.lastPathComponent ?: self.displayName;
    if (self.isDocumentEdited) name = [@"• " stringByAppendingString:name];
    tabt_document_changed(controller, self.sidebarID, name, self.fileURL.path ?: @"Markdown", activate);
}

- (void)updateChangeCount:(NSDocumentChangeType)change {
    BOOL edited = self.isDocumentEdited;
    [super updateChangeCount:change];
    if (edited != self.isDocumentEdited) [self notifySidebar:NO];
}

- (void)updateChangeCountWithToken:(id)token forSaveOperation:(NSSaveOperationType)operation {
    [super updateChangeCountWithToken:token forSaveOperation:operation];
    [self notifySidebar:NO];
}

- (void)setFileURL:(NSURL *)url {
    [super setFileURL:url];
    if (self.panes) {
        [self notifySidebar:NO];
        [self loadPreview];
    }
}

- (void)close {
    uint64_t identifier = self.sidebarID;
    self.sidebarID = 0;
    if (activeMarkdown == self) tabt_hide_document();
    [super close];
    if (identifier) tabt_document_closed(controller, identifier);
}

- (void)document:(NSDocument *)document shouldClose:(BOOL)close contextInfo:(void *)context {
    if (close) [document close];
}

- (void)applyTheme {
    self.editor.font = editorFont;
    self.editor.backgroundColor = background;
    self.editor.enclosingScrollView.backgroundColor = background;
    self.editor.textColor = foreground;
    self.editor.insertionPointColor = accent;
    self.preview.underPageBackgroundColor = background;
    [self loadPreview];
}

- (void)textDidChange:(NSNotification *)notification {
    [NSObject cancelPreviousPerformRequestsWithTarget:self selector:@selector(refreshPreview) object:nil];
    [self performSelector:@selector(refreshPreview) withObject:nil afterDelay:0.15];
}

- (void)loadPreview {
    NSString *head = @"<!doctype html><meta charset=utf-8><meta name=color-scheme content='light dark'>"
        "<meta http-equiv='Content-Security-Policy' content=\"default-src 'none'; style-src 'unsafe-inline'; img-src data: tabt-image:\">"
        "<style>body{font:16px/1.55 -apple-system,sans-serif;padding:0 20px;overflow-wrap:anywhere}"
        "pre{overflow:auto;padding:12px;background:#8882}img{max-width:100%}table{border-collapse:collapse}"
        "td,th{padding:4px 8px;border:1px solid #8886}blockquote{border-left:3px solid #8886;padding-left:12px}</style>";
    NSString *style = [NSString stringWithFormat:
        @"<style>html{background:%@;color:%@}body{max-width:52rem;margin:auto;font-size:%.0fpx}"
        "pre,code,th{background:%@}pre{border-radius:8px}pre code{background:none}"
        "a,blockquote{border-color:%@}a{color:%@}</style>",
        cssColor(background), cssColor(foreground), editorFont.pointSize + 2,
        cssColor(card), cssColor(accent), cssColor(accent)];
    NSString *page = [NSString stringWithFormat:@"%@%@<main>%@</main>", head, style,
                      tabt_markdown_html(self.editor.string)];
    self.previewReady = NO;
    [self.preview loadHTMLString:page baseURL:[NSURL URLWithString:@"tabt-image://document/"]];
}

- (void)webView:(WKWebView *)webView didFinishNavigation:(WKNavigation *)navigation {
    self.previewReady = YES;
    [self refreshPreview];
}

- (void)refreshPreview {
    if (!self.previewReady) return;
    NSString *html = tabt_markdown_html(self.editor.string);
    [self.preview callAsyncJavaScript:@"document.querySelector('main').innerHTML = html; return true;"
        arguments:@{@"html":html} inFrame:nil inContentWorld:WKContentWorld.defaultClientWorld completionHandler:nil];
}

- (void)toggleMarkdownPreview:(id)sender {
    self.sourceItem.collapsed = !self.sourceItem.collapsed;
    [self.preview.window makeFirstResponder:self.sourceItem.collapsed ? self.preview : self.editor];
}

- (void)webView:(WKWebView *)webView decidePolicyForNavigationAction:(WKNavigationAction *)action
        decisionHandler:(void (^)(WKNavigationActionPolicy))decisionHandler {
    decisionHandler(action.navigationType == WKNavigationTypeOther ? WKNavigationActionPolicyAllow : WKNavigationActionPolicyCancel);
}
@end

static TabTMarkdownDocument *documentForID(uint64_t identifier) {
    for (TabTMarkdownDocument *doc in NSDocumentController.sharedDocumentController.documents) {
        if ([doc isKindOfClass:TabTMarkdownDocument.class] && doc.sidebarID == identifier) return doc;
    }
    return nil;
}

void tabt_hide_document(void) {
    [activeMarkdown.panes.view removeFromSuperview];
    activeMarkdown = nil;
}

void tabt_focus_document(void) {
    [terminalWindow makeFirstResponder:activeMarkdown.sourceItem.collapsed ? activeMarkdown.preview : activeMarkdown.editor];
}

void tabt_show_document(uint64_t identifier, NSView *host, double band) {
    TabTMarkdownDocument *doc = documentForID(identifier);
    if (!doc) return;
    if (activeMarkdown != doc) tabt_hide_document();
    activeMarkdown = doc;
    NSView *split = doc.panes.view;
    split.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
    split.frame = NSMakeRect(0, 0, NSWidth(host.bounds), MAX(0, NSHeight(host.bounds) - band));
    if (!split.superview) [host addSubview:split];
    if (!doc.positioned) {
        [split layoutSubtreeIfNeeded];
        [doc.panes.splitView setPosition:NSWidth(split.bounds) / 2 ofDividerAtIndex:0];
        doc.positioned = YES;
    }
    tabt_focus_document();
}

void tabt_save_markdown(void) {
    if (NSApp.keyWindow != terminalWindow) return;
    [activeMarkdown.editor breakUndoCoalescing];
    [activeMarkdown saveDocument:nil];
}

void tabt_toggle_preview(void) {
    if (NSApp.keyWindow == terminalWindow) [activeMarkdown toggleMarkdownPreview:nil];
}

void tabt_close_markdown(uint64_t identifier) {
    TabTMarkdownDocument *doc = documentForID(identifier);
    if (doc.isDocumentEdited && activeMarkdown != doc) [doc showWindows];
    [doc canCloseDocumentWithDelegate:doc shouldCloseSelector:@selector(document:shouldClose:contextInfo:) contextInfo:NULL];
}

void tabt_document_theme(NSColor *bg, NSColor *fg, NSColor *panel, NSColor *highlight, NSFont *font) {
    background = bg;
    foreground = fg;
    card = panel;
    accent = highlight;
    editorFont = font;
    for (NSDocument *doc in NSDocumentController.sharedDocumentController.documents) {
        if ([doc isKindOfClass:TabTMarkdownDocument.class])
            [(TabTMarkdownDocument *)doc applyTheme];
    }
}

@interface TabTImageDocument : NSDocument
@property(strong) NSImage *image;
@end

@implementation TabTImageDocument
- (BOOL)readFromURL:(NSURL *)url ofType:(NSString *)type error:(NSError **)error {
    self.image = [[NSImage alloc] initWithContentsOfURL:url];
    if (self.image.valid) return YES;
    if (error) *error = [NSError errorWithDomain:NSCocoaErrorDomain code:NSFileReadCorruptFileError
        userInfo:@{NSURLErrorKey:url}];
    return NO;
}
- (void)makeWindowControllers {
    NSWindow *window = documentWindow();
    NSImageView *view = [[NSImageView alloc] initWithFrame:window.contentView.bounds];
    view.image = self.image;
    view.imageScaling = NSImageScaleProportionallyUpOrDown;
    window.contentView = view;
    [self addWindowController:[[NSWindowController alloc] initWithWindow:window]];
}
@end

extern bool tabt_send_tab(pid_t, const void *, size_t, int, bool);

bool tabt_move_markdown(uint64_t identifier, pid_t pid) {
    TabTMarkdownDocument *doc = documentForID(identifier);
    if (!doc || (doc.fileURL && !doc.fileURL.isFileURL)) return false;
    [doc.editor breakUndoCoalescing];
    NSRange selection = doc.editor.selectedRange;
    NSMutableDictionary *state = [@{@"text":doc.editor.string, @"path":doc.fileURL.path ?: @"",
        @"edited":@(doc.isDocumentEdited), @"selection":NSStringFromRange(selection),
        @"preview":@(doc.sourceItem.collapsed)} mutableCopy];
    if (doc.fileModificationDate) state[@"modified"] = doc.fileModificationDate;
    NSData *bytes = [NSPropertyListSerialization dataWithPropertyList:state
        format:NSPropertyListBinaryFormat_v1_0 options:0 error:nil];
    if (!bytes || !tabt_send_tab(pid, bytes.bytes, bytes.length, -1, true)) return false;
    [doc close];
    return true;
}

BOOL tabt_accept_markdown(NSData *data) {
    NSDictionary *state = [NSPropertyListSerialization propertyListWithData:data options:0 format:nil error:nil];
    if (![state isKindOfClass:NSDictionary.class] || ![state[@"text"] isKindOfClass:NSString.class]
        || ![state[@"path"] isKindOfClass:NSString.class]) return NO;
    NSDocumentController *docs = NSDocumentController.sharedDocumentController;
    NSString *path = state[@"path"];
    NSURL *url = path.length ? [NSURL fileURLWithPath:path] : nil;
    // Never replace an independent document already open in the destination.
    if (url && [docs documentForURL:url]) return NO;
    TabTMarkdownDocument *doc = [[TabTMarkdownDocument alloc] initWithType:@"net.daringfireball.markdown" error:nil];
    if (!doc) return NO;
    doc.source = state[@"text"];
    doc.fileURL = url;
    if (state[@"modified"]) doc.fileModificationDate = state[@"modified"];
    if ([state[@"edited"] boolValue]) [doc updateChangeCount:NSChangeDone];
    [docs addDocument:doc];
    [doc makeWindowControllers];
    [doc notifySidebar:YES];
    NSRange range = NSRangeFromString(state[@"selection"]);
    if (range.location <= doc.source.length && range.length <= doc.source.length - range.location) {
        doc.editor.selectedRange = range;
        [doc.editor scrollRangeToVisible:range];
    }
    if ([state[@"preview"] boolValue]) [doc toggleMarkdownPreview:nil];
    return YES;
}
