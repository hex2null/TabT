#import <AppKit/AppKit.h>

// Keep the search field as first responder while the arrow keys move the selection.
@interface TabTChooser : NSObject <NSTableViewDataSource, NSTableViewDelegate, NSSearchFieldDelegate>
@property NSArray *items;
@property BOOL output;
@property(copy) NSString *query;
@property NSArray<NSNumber *> *matches;
@property NSTableView *table;
@property NSButton *accept;
@property NSTextField *empty;
@end
@implementation TabTChooser
- (NSInteger)numberOfRowsInTableView:(NSTableView *)table { return self.matches.count; }
- (NSView *)tableView:(NSTableView *)table viewForTableColumn:(NSTableColumn *)column row:(NSInteger)row {
    NSArray *item = self.items[self.matches[row].integerValue];
    NSView *view = [[NSView alloc] initWithFrame:NSMakeRect(0,0,500,45)];
    NSImageView *image = [NSImageView imageViewWithImage:[NSImage imageWithSystemSymbolName:item[2] accessibilityDescription:nil] ?: NSApp.applicationIconImage];
    image.frame = NSMakeRect(6,11,22,22);
    image.contentTintColor = NSColor.controlAccentColor;
    [view addSubview:image];
    for (NSUInteger i=0; i<2; i++) {
        NSTextField *line = [NSTextField labelWithString:item[i]];
        line.frame = NSMakeRect(38, i ? 3 : 22, 452, 18);
        line.lineBreakMode = NSLineBreakByTruncatingMiddle;
        line.autoresizingMask = NSViewWidthSizable;
        line.font = [NSFont systemFontOfSize:i ? 11 : 13 weight:i ? NSFontWeightRegular : NSFontWeightMedium];
        line.textColor = i ? NSColor.secondaryLabelColor : NSColor.labelColor;
        if (!i && self.output && self.query.length) {
            NSRange hit = [item[0] rangeOfString:self.query options:NSCaseInsensitiveSearch];
            if (hit.location != NSNotFound) {
                NSMutableAttributedString *marked = [line.attributedStringValue mutableCopy];
                [marked addAttribute:NSBackgroundColorAttributeName value:[NSColor.systemYellowColor colorWithAlphaComponent:0.4] range:hit];
                line.attributedStringValue = marked;
            }
        }
        line.toolTip = item[i];
        [view addSubview:line];
    }
    return view;
}
- (void)filter:(NSString *)query {
    self.query = query;
    NSMutableArray *matches = [NSMutableArray array];
    NSArray *terms = [query componentsSeparatedByCharactersInSet:NSCharacterSet.whitespaceCharacterSet];
    for (NSUInteger i=0; i<self.items.count; i++) {
        if (self.output || !query.length) {
            if (!query.length || [self.items[i][0] rangeOfString:query options:NSCaseInsensitiveSearch].location != NSNotFound)
                [matches addObject:@(i)];
            continue;
        }
        NSString *text = [self.items[i][0] stringByAppendingFormat:@" %@",self.items[i][1]];
        BOOL ok = YES;
        for (NSString *term in terms) {
            if (term.length && ![text localizedCaseInsensitiveContainsString:term]) { ok = NO; break; }
        }
        if (ok) [matches addObject:@(i)];
    }
    self.matches = matches;
    [self.table reloadData];
    self.empty.hidden = matches.count != 0;
    self.accept.enabled = matches.count != 0;
    if (matches.count) [self select:0];
}
- (void)select:(NSInteger)i {
    if (!self.matches.count) return;
    NSInteger n = self.matches.count;
    i = (i+n)%n;
    [self.table selectRowIndexes:[NSIndexSet indexSetWithIndex:i] byExtendingSelection:NO];
    [self.table scrollRowToVisible:i];
}
- (void)controlTextDidChange:(NSNotification *)note { [self filter:[note.object stringValue]]; }
- (BOOL)control:(NSControl *)control textView:(NSTextView *)view doCommandBySelector:(SEL)sel {
    if (sel == @selector(moveUp:)) [self select:self.table.selectedRow-1];
    else if (sel == @selector(moveDown:)) [self select:self.table.selectedRow+1];
    else if (sel == @selector(insertNewline:)) [self.accept performClick:nil];
    else if (sel == @selector(cancelOperation:)) [NSApp abortModal];
    else return NO;
    return YES;
}
- (void)open:(id)sender { if (self.table.clickedRow >= 0) [self.accept performClick:nil]; }
@end

static char *encodeResult(id value) {
    NSData *data = [NSJSONSerialization dataWithJSONObject:value options:0 error:NULL];
    return data ? strdup([[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding].UTF8String) : NULL;
}
char *tabt_panel(const char *input) {
    @autoreleasepool {
        NSDictionary *spec = [NSJSONSerialization JSONObjectWithData:[@(input) dataUsingEncoding:NSUTF8StringEncoding] options:0 error:NULL];
        NSString *kind = spec[@"kind"];
        if ([kind isEqual:@"file"]) {
            if ([spec[@"save"] boolValue]) {
                NSSavePanel *p = NSSavePanel.savePanel;
                p.nameFieldStringValue = @"TabT.json";
                p.title = spec[@"title"];
                return [p runModal] == NSModalResponseOK ? encodeResult(@[p.URL.path]) : NULL;
            }
            NSOpenPanel *p = NSOpenPanel.openPanel;
            p.title = spec[@"title"];
            p.canChooseDirectories = [spec[@"folder"] boolValue];
            p.canChooseFiles = !p.canChooseDirectories;
            return [p runModal] == NSModalResponseOK ? encodeResult(@[p.URL.path]) : NULL;
        }
        NSAlert *alert = [NSAlert new];
        if (spec[@"symbol"]) {
            NSImage *icon = [NSImage imageWithSystemSymbolName:spec[@"symbol"] accessibilityDescription:nil];
            if (icon) alert.icon = [icon imageWithSymbolConfiguration:[NSImageSymbolConfiguration configurationWithHierarchicalColor:NSColor.controlAccentColor]];
        }
        alert.messageText = spec[@"title"];
        alert.informativeText = spec[@"info"] ?: @"";
        NSButton *ok = [alert addButtonWithTitle:spec[@"ok"] ?: @"Open"];
        [alert addButtonWithTitle:@"Cancel"].keyEquivalent = @"\033";
        if ([spec[@"extra"] isKindOfClass:NSString.class]) [alert addButtonWithTitle:spec[@"extra"]];
        if ([kind isEqual:@"list"]) {
            TabTChooser *chooser = [TabTChooser new];
            chooser.items = spec[@"rows"];
            chooser.output = [spec[@"output"] boolValue];
            chooser.accept = ok;
            NSView *root = [[NSView alloc] initWithFrame:NSMakeRect(0,0,528,342)];
            NSSearchField *search = [[NSSearchField alloc] initWithFrame:NSMakeRect(0,311,528,26)];
            search.placeholderString = spec[@"hint"] ?: @"Search…";
            search.delegate = chooser;
            [root addSubview:search];
            NSScrollView *scroll = [[NSScrollView alloc] initWithFrame:NSMakeRect(0,0,528,300)];
            scroll.hasVerticalScroller = YES;
            scroll.borderType = NSBezelBorder;
            NSTableView *table = [[NSTableView alloc] initWithFrame:scroll.contentView.bounds];
            chooser.table = table;
            table.headerView = nil;
            table.rowHeight = 45;
            table.style = NSTableViewStyleFullWidth;
            table.allowsEmptySelection = NO;
            NSTableColumn *col = [[NSTableColumn alloc] initWithIdentifier:@"item"];
            col.width = 496;
            [table addTableColumn:col];
            table.dataSource = chooser;
            table.delegate = chooser;
            table.target = chooser;
            table.doubleAction = @selector(open:);
            scroll.documentView = table;
            [root addSubview:scroll];
            chooser.empty = [NSTextField labelWithString:@"No matches"];
            chooser.empty.alignment = NSTextAlignmentCenter;
            chooser.empty.textColor = NSColor.secondaryLabelColor;
            chooser.empty.frame = NSMakeRect(0,140,528,22);
            [root addSubview:chooser.empty];
            alert.accessoryView = root;
            alert.window.initialFirstResponder = search;
            [chooser filter:@""];
            NSInteger choice = [alert runModal];
            if (choice == NSAlertThirdButtonReturn) return encodeResult(@[@(-1)]);
            if (choice != NSAlertFirstButtonReturn || table.selectedRow < 0) return NULL;
            NSNumber *selected = chooser.matches[table.selectedRow];
            if (chooser.output && chooser.query.length) {
                NSString *line = chooser.items[selected.integerValue][0];
                NSRange hit = [line rangeOfString:chooser.query options:NSCaseInsensitiveSearch];
                if (hit.location != NSNotFound) return encodeResult(@[selected, @(hit.location), @(hit.length)]);
            }
            return encodeResult(@[selected]);
        }
        NSArray *fields = spec[@"fields"];
        NSView *root = [[NSView alloc] initWithFrame:NSMakeRect(0,0,458,fields.count*35)];
        NSMutableArray *inputs = [NSMutableArray array];
        for (NSArray *row in fields) {
            CGFloat y = (fields.count-1-inputs.count)*35 + 5;
            NSTextField *label = [NSTextField labelWithString:row[0]];
            label.frame = NSMakeRect(0,y+2,112,20);
            [root addSubview:label];
            NSTextField *field = [NSTextField textFieldWithString:row[1]];
            field.usesSingleLineMode = YES;
            field.frame = NSMakeRect(112,y,344,24);
            field.placeholderString = row[2];
            [root addSubview:field];
            [inputs addObject:field];
        }
        alert.accessoryView = root;
        alert.window.initialFirstResponder = inputs.firstObject;
        NSInteger choice = [alert runModal];
        if (choice == NSAlertThirdButtonReturn) return encodeResult(@[]);
        return choice == NSAlertFirstButtonReturn ? encodeResult([inputs valueForKey:@"stringValue"]) : NULL;
    }
}

#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
void tabt_activity(int count, const char *message) {
    NSApp.dockTile.badgeLabel = count > 0 ? @(count).stringValue : nil;
    if (message) {
        NSUserNotification *note = [NSUserNotification new];
        note.title = @"TabT";
        note.informativeText = @(message);
        [NSUserNotificationCenter.defaultUserNotificationCenter deliverNotification:note];
    }
}
#pragma clang diagnostic pop

void tabt_unmount_split(NSView *host) {
    for (NSView *v in host.subviews.copy) {
        if ([v isKindOfClass:NSSplitView.class] && [v.identifier isEqual:@"TabT.Panes"]) {
            for (NSView *child in v.subviews.copy) [child removeFromSuperview];
            [v removeFromSuperview];
        }
    }
}
void tabt_mount_split(NSView *host, NSView *first, NSView *second, double top, bool vertical) {
    NSSplitView *split = [[NSSplitView alloc] initWithFrame:NSMakeRect(0,0,NSWidth(host.bounds),MAX(1,NSHeight(host.bounds)-top))];
    split.identifier = @"TabT.Panes";
    split.vertical = vertical;
    split.dividerStyle = NSSplitViewDividerStyleThin;
    split.autoresizingMask = NSViewWidthSizable|NSViewHeightSizable;
    [host addSubview:split];
    [split addSubview:first];
    [split addSubview:second];
    [split adjustSubviews];
    [split setPosition:(vertical ? NSWidth(split.bounds) : NSHeight(split.bounds))/2 ofDividerAtIndex:0];
}
