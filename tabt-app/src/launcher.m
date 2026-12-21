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
    field.frame = NSMakeRect(0, y + 2, 86, 20);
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
        alert.messageText = existing ? @"编辑启动工具" : @"新建启动工具";
        alert.informativeText = *error ? @(error) : @"参数用空格分隔，含空格的值用引号包裹。";
        [alert addButtonWithTitle:existing ? @"保存" : @"添加到工具栏"];
        [alert addButtonWithTitle:@"取消"].keyEquivalent = @"\033";
        if (existing) {
            [alert addButtonWithTitle:@"另存副本"];
            [alert addButtonWithTitle:@"删除…"];
        }
        NSView *view = [[NSView alloc] initWithFrame:NSMakeRect(0, 0, 456, 390)];
        TabTLauncherForm *form = [TabTLauncherForm new];
        form.fields = [NSMutableDictionary dictionary];
        form.icons = [NSMutableArray array];
        form.icon = tool[@"icon"];
        NSArray *fields = @[
            @[@"name", @"名称", @"例如 Codex Review"],
            @[@"program", @"程序", @"codex 或可执行文件的完整路径"],
            @[@"args", @"启动参数", @"例如 --profile review"],
            @[@"env", @"环境变量", @"MODE=dev  PROJECT=\"My App\""],
            @[@"cwd", @"工作目录", @"留空沿用当前目录，或输入绝对路径"]
        ];
        CGFloat y = 361;
        for (NSArray *spec in fields) {
            label(view, spec[1], y);
            NSTextField *field = [NSTextField textFieldWithString:tool[spec[0]] ?: @""];
            field.placeholderString = spec[2];
            field.usesSingleLineMode = YES;
            field.frame = NSMakeRect(84, y, (y == 361 ? 246 : 370), 24);
            form.fields[spec[0]] = field;
            [view addSubview:field];
            y -= 33;
        }
        NSPopUpButton *templates = [[NSPopUpButton alloc] initWithFrame:NSMakeRect(334, 359, 124, 27) pullsDown:NO];
        [templates addItemWithTitle:@"套用模板"];
        for (NSArray *item in @[@[@"Codex", @"codex", @"openai"], @[@"Claude", @"claude", @"claude"],
                @[@"Gemini", @"gemini", @"sparkles"], @[@"Aider", @"aider", @"wand.and.stars"],
                @[@"Cursor", @"cursor-agent", @"cursorarrow.rays"]]) {
            [templates addItemWithTitle:item[0]];
            templates.lastItem.representedObject = item;
        }
        templates.target = form;
        templates.action = @selector(fill:);
        [view addSubview:templates];
        label(view, @"打开方式", y);
        NSSegmentedControl *mode = [NSSegmentedControl segmentedControlWithLabels:@[@"新建会话", @"当前会话"]
            trackingMode:NSSegmentSwitchTrackingSelectOne target:nil action:nil];
        mode.frame = NSMakeRect(82, y, 215, 25);
        mode.selectedSegment = [tool[@"new_session"] boolValue] ? 0 : 1;
        [view addSubview:mode];
        label(view, @"工具图标", 155);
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
            button.frame = NSMakeRect(84 + (i%10)*37, 154 - (i/10)*32, 34, 29);
            button.wantsLayer = YES;
            button.layer.cornerRadius = 6;
            [form.icons addObject:button];
            [view addSubview:button];
            i++;
        }
        for (NSButton *button in form.icons) {
            if ([button.identifier isEqual:form.icon]) { [form choose:button]; break; }
        }
        NSTextField *note = [NSTextField wrappingLabelWithString:@"环境变量仅用于本次命令。配置以明文保存，命令可能进入终端历史，请勿填写密钥或密码。"];
        note.font = [NSFont systemFontOfSize:11];
        note.textColor = NSColor.secondaryLabelColor;
        note.frame = NSMakeRect(0, 0, 452, 40);
        [view addSubview:note];
        alert.accessoryView = view;
        alert.window.initialFirstResponder = form.fields[@"name"];
        NSInteger answer = [alert runModal];
        if (answer == NSAlertThirdButtonReturn + 1) {
            NSAlert *confirm = [NSAlert new];
            confirm.messageText = [NSString stringWithFormat:@"删除工具“%@”？", tool[@"name"]];
            confirm.informativeText = @"已打开的会话不受影响。";
            [confirm addButtonWithTitle:@"取消"];
            [confirm addButtonWithTitle:@"删除"];
            if ([confirm runModal] != NSAlertSecondButtonReturn) return NULL;
            tool[@"key"] = @"delete";
        } else if (answer == NSAlertThirdButtonReturn) {
            tool[@"key"] = @"";
            if ([form.fields[@"name"].stringValue isEqual:tool[@"name"]])
                form.fields[@"name"].stringValue = [tool[@"name"] stringByAppendingString:@" 副本"];
        } else if (answer != NSAlertFirstButtonReturn) return NULL;
        for (NSString *key in form.fields) {
            tool[key] = [form.fields[key].stringValue stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet];
        }
        tool[@"icon"] = form.icon;
        tool[@"new_session"] = [NSNumber numberWithBool:mode.selectedSegment == 0];
        NSData *data = [NSJSONSerialization dataWithJSONObject:tool options:0 error:NULL];
        return data ? strdup([[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding].UTF8String) : NULL;
    }
}
