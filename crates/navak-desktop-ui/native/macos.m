#include "window.h"
#import <AppKit/AppKit.h>
#import <dispatch/dispatch.h>
#include <stdio.h>

@interface NavakWindow : NSObject <NSWindowDelegate, NSApplicationDelegate>
@property(strong) NSWindow *window;
@property(strong) NSButton *choose;
@property(strong) NSButton *sendButton;
@property(strong) NSButton *stopButton;
@property(strong) NSButton *resetButton;
@property(strong) NSTextField *projectLabel;
@property(strong) NSTextField *entry;
@property(strong) NSTextView *transcript;
@property(strong) NSTimer *timer;
@property(copy) NSString *folder;
@property BOOL smoke;
@property int turns;
@property int result;
@end

@implementation NavakWindow
- (void)applicationWillTerminate:(NSNotification *)notification {
    [self.timer invalidate];
    navak_clear();
}
- (void)controls:(BOOL)busy {
    self.choose.enabled = !busy;
    self.resetButton.enabled = !busy && self.folder.length > 0;
    self.entry.enabled = self.resetButton.enabled;
    self.sendButton.enabled = self.resetButton.enabled;
    self.stopButton.enabled = busy;
}
- (void)append:(NSString *)speaker text:(NSString *)message {
    NSTextStorage *storage = self.transcript.textStorage;
    NSDictionary *header = @{
        NSFontAttributeName : [NSFont boldSystemFontOfSize:13],
        NSForegroundColorAttributeName : NSColor.labelColor
    };
    NSDictionary *body = @{
        NSFontAttributeName : [NSFont systemFontOfSize:14],
        NSForegroundColorAttributeName : NSColor.textColor
    };
    [storage appendAttributedString:[[NSAttributedString alloc]
                                        initWithString:[speaker stringByAppendingString:@"\n"]
                                            attributes:header]];
    [storage appendAttributedString:[[NSAttributedString alloc]
                                        initWithString:[message stringByAppendingString:@"\n\n"]
                                            attributes:body]];
    [self.transcript scrollRangeToVisible:NSMakeRange(storage.length, 0)];
}
- (void)reset:(id)sender {
    navak_clear();
    self.transcript.string = @"";
    [self.window makeFirstResponder:self.entry];
}
- (void)setProject:(NSString *)folder {
    self.folder = folder;
    self.projectLabel.stringValue = folder;
    [self controls:NO];
    [self reset:nil];
}
- (void)selectFolder:(id)sender {
    NSOpenPanel *panel = [NSOpenPanel openPanel];
    panel.canChooseFiles = NO;
    panel.canChooseDirectories = YES;
    panel.allowsMultipleSelection = NO;
    panel.prompt = @"Choose project";
    [panel beginSheetModalForWindow:self.window
                  completionHandler:^(NSModalResponse response) {
                    if (response == NSModalResponseOK)
                        [self setProject:panel.URL.path];
                  }];
}
- (void)endLoop {
    [NSApp stop:nil];
    // Wake the top-level event loop even if it is between input events.
    NSEvent *event = [NSEvent otherEventWithType:NSEventTypeApplicationDefined
                                        location:NSZeroPoint
                                   modifierFlags:0
                                       timestamp:0
                                    windowNumber:0
                                         context:nil
                                         subtype:0
                                           data1:0
                                           data2:0];
    [NSApp postEvent:event atStart:NO];
}
- (void)send:(id)sender {
    if (self.timer)
        return;
    NSString *prompt = self.entry.stringValue;
    char *error = navak_compose(self.folder.fileSystemRepresentation, prompt.UTF8String);
    if (error) {
        [self append:@"Navak" text:[NSString stringWithUTF8String:error]];
        if (self.smoke)
            fprintf(stderr, "Navak smoke turn %d could not start: %s\n", self.turns + 1, error);
        navak_release_text(error);
        if (self.smoke)
            [self endLoop];
        return;
    }
    [self append:@"You" text:prompt];
    self.entry.stringValue = @"";
    [self controls:YES];
    self.timer = [NSTimer scheduledTimerWithTimeInterval:0.1
                                                  target:self
                                                selector:@selector(receive:)
                                                userInfo:nil
                                                 repeats:YES];
}
- (void)receive:(NSTimer *)timer {
    int ok = 0;
    char *bytes = navak_receive(&ok);
    if (!bytes)
        return;
    NSString *message = [NSString stringWithUTF8String:bytes];
    navak_release_text(bytes);
    [timer invalidate];
    self.timer = nil;
    [self append:ok ? @"Codex" : @"Navak" text:message];
    [self controls:NO];
    [self.window makeFirstResponder:self.entry];
    if (!self.smoke)
        return;
    NSString *expected = self.turns == 0 ? @"Navak fixture reply" : @"Navak resumed reply";
    BOOL replyMatches = [message isEqualToString:expected];
    BOOL rendered = [self.transcript.string containsString:expected];
    if (!ok || !replyMatches || !rendered) {
        if (!ok)
            fprintf(stderr, "Navak smoke turn %d controller error: %s\n", self.turns + 1,
                    message.UTF8String);
        else
            fprintf(stderr, "Navak smoke turn %d reply matches=%d, rendered=%d\n",
                    self.turns + 1, (int)replyMatches, (int)rendered);
        [self endLoop];
    } else if (++self.turns == 2) {
        self.result = 0;
        [self endLoop];
    } else {
        self.entry.stringValue = @"Continue smoke conversation";
        [self send:nil];
    }
}
- (void)stop:(id)sender {
    navak_interrupt();
    [self.timer invalidate];
    self.timer = nil;
    [self append:@"Navak" text:@"Turn stopped."];
    [self controls:NO];
    [self.window makeFirstResponder:self.entry];
}
- (BOOL)windowShouldClose:(NSWindow *)sender {
    [self endLoop];
    return YES;
}
- (void)show {
    NSWindowStyleMask style = NSWindowStyleMaskTitled | NSWindowStyleMaskClosable |
                              NSWindowStyleMaskMiniaturizable | NSWindowStyleMaskResizable;
    self.window = [[NSWindow alloc] initWithContentRect:NSMakeRect(0, 0, 740, 520)
                                              styleMask:style
                                                backing:NSBackingStoreBuffered
                                                  defer:NO];
    self.window.title = @"Navak";
    self.window.minSize = NSMakeSize(430, 300);
    self.window.releasedWhenClosed = NO;
    self.window.delegate = self;
    self.choose = [NSButton buttonWithTitle:@"Project…"
                                     target:self
                                     action:@selector(selectFolder:)];
    self.resetButton = [NSButton buttonWithTitle:@"New chat" target:self action:@selector(reset:)];
    self.choose.keyEquivalent = @"o";
    self.choose.keyEquivalentModifierMask = NSEventModifierFlagCommand;
    self.resetButton.keyEquivalent = @"n";
    self.resetButton.keyEquivalentModifierMask = NSEventModifierFlagCommand;
    self.projectLabel = [NSTextField labelWithString:@"Choose a project to start"];
    self.projectLabel.lineBreakMode = NSLineBreakByTruncatingMiddle;
    [self.projectLabel setContentHuggingPriority:200
                                  forOrientation:NSLayoutConstraintOrientationHorizontal];
    NSStackView *header =
        [NSStackView stackViewWithViews:@[ self.choose, self.projectLabel, self.resetButton ]];
    header.spacing = 10;
    self.transcript = [[NSTextView alloc] initWithFrame:NSZeroRect];
    self.transcript.editable = NO;
    self.transcript.selectable = YES;
    self.transcript.textContainerInset = NSMakeSize(12, 10);
    self.transcript.verticallyResizable = YES;
    self.transcript.autoresizingMask = NSViewWidthSizable;
    self.transcript.textContainer.widthTracksTextView = YES;
    [self.transcript setAccessibilityLabel:@"Conversation"];
    NSScrollView *scroll = [[NSScrollView alloc] initWithFrame:NSZeroRect];
    scroll.hasVerticalScroller = YES;
    scroll.documentView = self.transcript;
    self.entry = [NSTextField textFieldWithString:@""];
    self.entry.placeholderString = @"Message Codex";
    self.entry.target = self;
    self.entry.action = @selector(send:);
    [self.entry setAccessibilityLabel:@"Message Codex"];
    [self.entry setContentHuggingPriority:200
                           forOrientation:NSLayoutConstraintOrientationHorizontal];
    self.sendButton = [NSButton buttonWithTitle:@"Send" target:self action:@selector(send:)];
    self.stopButton = [NSButton buttonWithTitle:@"Stop" target:self action:@selector(stop:)];
    self.stopButton.keyEquivalent = @"\033";
    self.stopButton.keyEquivalentModifierMask = 0;
    NSStackView *footer =
        [NSStackView stackViewWithViews:@[ self.entry, self.sendButton, self.stopButton ]];
    footer.spacing = 8;
    NSView *root = self.window.contentView;
    for (NSView *child in @[ header, scroll, footer ]) {
        child.translatesAutoresizingMaskIntoConstraints = NO;
        [root addSubview:child];
        [child.leadingAnchor constraintEqualToAnchor:root.leadingAnchor constant:16].active = YES;
        [child.trailingAnchor constraintEqualToAnchor:root.trailingAnchor constant:-16].active =
            YES;
    }
    [header.topAnchor constraintEqualToAnchor:root.topAnchor constant:14].active = YES;
    [scroll.topAnchor constraintEqualToAnchor:header.bottomAnchor constant:12].active = YES;
    [footer.topAnchor constraintEqualToAnchor:scroll.bottomAnchor constant:12].active = YES;
    [footer.bottomAnchor constraintEqualToAnchor:root.bottomAnchor constant:-14].active = YES;
    [self controls:NO];
    if (!self.smoke) {
        [self.window center];
        [self.window makeKeyAndOrderFront:nil];
        [NSApp activateIgnoringOtherApps:YES];
    }
}
@end

static void install_menu(void) {
    NSMenu *main = [NSMenu new];
    NSMenuItem *app = [main addItemWithTitle:@"Navak" action:nil keyEquivalent:@""];
    app.submenu = [NSMenu new];
    [app.submenu addItemWithTitle:@"Quit Navak" action:@selector(terminate:) keyEquivalent:@"q"];
    NSMenuItem *edit = [main addItemWithTitle:@"Edit" action:nil keyEquivalent:@""];
    edit.submenu = [[NSMenu alloc] initWithTitle:@"Edit"];
    [edit.submenu addItemWithTitle:@"Cut" action:@selector(cut:) keyEquivalent:@"x"];
    [edit.submenu addItemWithTitle:@"Copy" action:@selector(copy:) keyEquivalent:@"c"];
    [edit.submenu addItemWithTitle:@"Paste" action:@selector(paste:) keyEquivalent:@"v"];
    [edit.submenu addItemWithTitle:@"Select All" action:@selector(selectAll:) keyEquivalent:@"a"];
    NSApp.mainMenu = main;
}

int navak_window_main(int smoke) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:smoke ? NSApplicationActivationPolicyProhibited
                                         : NSApplicationActivationPolicyRegular];
        if (!smoke)
            install_menu();
        NavakWindow *controller = [NavakWindow new];
        NSApp.delegate = controller;
        controller.smoke = smoke;
        controller.result = smoke ? 1 : 0;
        [controller show];
        if (smoke) {
            dispatch_async(dispatch_get_main_queue(), ^{
              [controller
                  setProject:NSProcessInfo.processInfo.environment[@"NAVAK_SMOKE_WORKSPACE"]];
              controller.entry.stringValue = @"Start smoke conversation";
              [controller send:nil];
            });
            dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 40 * NSEC_PER_SEC),
                           dispatch_get_main_queue(), ^{
                             if (controller.turns < 2) {
                                 fprintf(stderr, "Navak smoke timed out after %d turns\n", controller.turns);
                                 [controller endLoop];
                             }
                           });
        }
        [NSApp run];
        [controller.timer invalidate];
        navak_clear();
        if (smoke && controller.result == 0)
            puts("NAVAK_DESKTOP_SMOKE_OK");
        return controller.result;
    }
}
