#import <AppKit/AppKit.h>

void tabt_launcher_error(const char *message) {
    NSAlert *alert = [NSAlert new];
    alert.messageText = @(message);
    [alert runModal];
}

@interface TabTLauncherForm : NSObject
@property NSMutableDictionary<NSString *, NSTextField *> *fields;
@property NSMutableArray<NSButton *> *icons;
@property NSString *icon;
@end

@implementation TabTLauncherForm
- (void)choose:(NSButton *)sender {
    self.icon = sender.identifier;
    for (NSButton *button in self.icons) {
        button.state = button == sender;
        button.contentTintColor = button == sender ? NSColor.controlAccentColor : nil;
        button.layer.borderWidth = button == sender ? 1.5 : 0;
        button.layer.borderColor = NSColor.controlAccentColor.CGColor;
    }
}
- (void)fill:(NSPopUpButton *)popup {
    NSArray *template = popup.selectedItem.representedObject;
    if (!template) return;
    self.fields[@"name"].stringValue = template[0];
    self.fields[@"program"].stringValue = template[1];
    for (NSButton *button in self.icons) {
        if ([button.identifier isEqual:template[2]]) { [self choose:button]; break; }
    }
    [popup selectItemAtIndex:0];
}
@end

static NSTextField *label(NSView *view, NSString *text, CGFloat y) {
    NSTextField *field = [NSTextField labelWithString:text];
    field.frame = NSMakeRect(0, y + 2, 96, 20);
    [view addSubview:field];
    return field;
}

// Return an owned UTF-8 JSON string. Rust frees it after decoding.
char *tabt_edit_launcher(const char *initial, const char *error) {
    @autoreleasepool {
        NSMutableDictionary *tool = [NSJSONSerialization JSONObjectWithData:[@(initial) dataUsingEncoding:NSUTF8StringEncoding]
            options:NSJSONReadingMutableContainers error:NULL];
        BOOL existing = [tool[@"key"] length] > 0;
        NSAlert *alert = [NSAlert new];
        alert.messageText = existing ? @"Edit Launcher" : @"New Launcher";
        alert.informativeText = *error ? @(error) : @"Separate arguments with spaces. Use ${cwd} and ${project} for the current directory and project root.";
        [alert addButtonWithTitle:existing ? @"Save" : @"Add to Toolbar"];
        [alert addButtonWithTitle:@"Cancel"].keyEquivalent = @"\033";
        if (existing) {
            [alert addButtonWithTitle:@"Save a Copy"];
            [alert addButtonWithTitle:@"Delete…"];
        }
        NSView *view = [[NSView alloc] initWithFrame:NSMakeRect(0, 0, 476, 390)];
        TabTLauncherForm *form = [TabTLauncherForm new];
        form.fields = [NSMutableDictionary dictionary];
        form.icons = [NSMutableArray array];
        form.icon = tool[@"icon"];
        NSArray *fields = @[
            @[@"name", @"Name", @"Codex Review"],
            @[@"program", @"Program", @"codex or an absolute executable path"],
            @[@"args", @"Arguments", @"--profile review"],
            @[@"env", @"Environment", @"MODE=dev  PROJECT=\"My App\""],
            @[@"cwd", @"Directory", @"Absolute path or blank for current directory"]
        ];
        CGFloat y = 361;
        for (NSArray *spec in fields) {
            label(view, spec[1], y);
            NSTextField *field = [NSTextField textFieldWithString:tool[spec[0]] ?: @""];
            field.placeholderString = spec[2];
            field.usesSingleLineMode = YES;
            field.frame = NSMakeRect(104, y, (y == 361 ? 246 : 370), 24);
            form.fields[spec[0]] = field;
            [view addSubview:field];
            y -= 33;
        }
        NSPopUpButton *templates = [[NSPopUpButton alloc] initWithFrame:NSMakeRect(354, 359, 124, 27) pullsDown:NO];
        [templates addItemWithTitle:@"Template"];
        for (NSArray *item in @[@[@"Codex", @"codex", @"openai"], @[@"Claude", @"claude", @"claude"],
                @[@"Gemini", @"gemini", @"sparkles"], @[@"Aider", @"aider", @"wand.and.stars"],
                @[@"Cursor", @"cursor-agent", @"cursorarrow.rays"]]) {
            [templates addItemWithTitle:item[0]];
            templates.lastItem.representedObject = item;
        }
        templates.target = form;
        templates.action = @selector(fill:);
        [view addSubview:templates];
        label(view, @"Launch", y);
        NSSegmentedControl *mode = [NSSegmentedControl segmentedControlWithLabels:@[@"New Session", @"Current Session", @"Insert Only"]
            trackingMode:NSSegmentSwitchTrackingSelectOne target:nil action:nil];
        mode.frame = NSMakeRect(102, y, 370, 25);
        mode.selectedSegment = [tool[@"insert_only"] boolValue] ? 2 : ([tool[@"new_session"] boolValue] ? 0 : 1);
        [view addSubview:mode];
        label(view, @"Icon", 155);
        NSArray *symbols = @[@"openai", @"claude", @"sparkles", @"wand.and.stars", @"cursorarrow.rays",
            @"terminal", @"chevron.left.forwardslash.chevron.right", @"command", @"bolt", @"play.fill",
            @"hammer", @"wrench.and.screwdriver", @"gearshape", @"ant", @"ladybug", @"cpu", @"memorychip",
            @"server.rack", @"externaldrive", @"network", @"globe", @"cloud", @"tray", @"folder",
            @"doc.text", @"book", @"magnifyingglass", @"bubble.left", @"star", @"heart", @"flag",
            @"bookmark", @"paperplane", @"flame", @"leaf", @"moon", @"sun.max", @"lightbulb",
            @"cube", @"shippingbox"];
        NSInteger i = 0;
        for (NSString *symbol in symbols) {
            NSImage *image;
            if ([symbol isEqual:@"openai"] || [symbol isEqual:@"claude"]) {
                image = [[NSImage imageNamed:symbol] copy];
                image.template = YES;
                image.size = NSMakeSize(17, 17);
            } else {
                image = [NSImage imageWithSystemSymbolName:symbol accessibilityDescription:symbol];
            }
            if (!image) continue;
            NSButton *button = [NSButton buttonWithImage:image target:form action:@selector(choose:)];
            button.identifier = symbol;
            button.toolTip = symbol;
            button.bezelStyle = NSBezelStyleRegularSquare;
            [button setButtonType:NSButtonTypePushOnPushOff];
            button.frame = NSMakeRect(104 + (i%10)*37, 154 - (i/10)*32, 34, 29);
            button.wantsLayer = YES;
            button.layer.cornerRadius = 6;
            [form.icons addObject:button];
            [view addSubview:button];
            i++;
        }
        for (NSButton *button in form.icons) {
            if ([button.identifier isEqual:form.icon]) { [form choose:button]; break; }
        }
        NSTextField *note = [NSTextField wrappingLabelWithString:@"Variables apply only to this command. Settings are plain text and commands may appear in shell history. Keep passwords and keys out of these fields."];
        note.font = [NSFont systemFontOfSize:11];
        note.textColor = NSColor.secondaryLabelColor;
        note.frame = NSMakeRect(0, 0, 472, 40);
        [view addSubview:note];
        alert.accessoryView = view;
        alert.window.initialFirstResponder = form.fields[@"name"];
        NSInteger answer = [alert runModal];
        if (answer == NSAlertThirdButtonReturn + 1) {
            NSAlert *confirm = [NSAlert new];
            confirm.messageText = [NSString stringWithFormat:@"Delete “%@”?", tool[@"name"]];
            confirm.informativeText = @"Open sessions will stay active.";
            [confirm addButtonWithTitle:@"Cancel"];
            [confirm addButtonWithTitle:@"Delete"];
            if ([confirm runModal] != NSAlertSecondButtonReturn) return NULL;
            tool[@"key"] = @"delete";
        } else if (answer == NSAlertThirdButtonReturn) {
            tool[@"key"] = @"";
            if ([form.fields[@"name"].stringValue isEqual:tool[@"name"]])
                form.fields[@"name"].stringValue = [tool[@"name"] stringByAppendingString:@" Copy"];
        } else if (answer != NSAlertFirstButtonReturn) return NULL;
        for (NSString *key in form.fields) {
            tool[key] = [form.fields[key].stringValue stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet];
        }
        tool[@"icon"] = form.icon;
        tool[@"insert_only"] = [NSNumber numberWithBool:mode.selectedSegment == 2];
        tool[@"new_session"] = [NSNumber numberWithBool:mode.selectedSegment == 0];
        NSData *data = [NSJSONSerialization dataWithJSONObject:tool options:0 error:NULL];
        return data ? strdup([[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding].UTF8String) : NULL;
    }
}
