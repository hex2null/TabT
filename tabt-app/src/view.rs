//! Rendering view (step 2's dumb rendering + step 3's colored cell rendering).
//!
//! A custom `NSView` subclass:
//!   - uses a GCD dispatch source to pull bytes from the PTY master and feed them to `Grid`;
//!   - in `drawRect:`, draws in segments by cell attributes (foreground/background color, bold, underline, inverse):
//!     adjacent cells with identical attributes are merged into a single run and drawn at once with Core Text; background color and
//!     underline are filled with NSRectFill;
//!   - `keyDown:` writes keystrokes back to the PTY verbatim.
//! The window size is fixed; cols/rows are computed once at creation.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::os::unix::io::RawFd;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{declare_class, msg_send, msg_send_id, mutability, ClassType, DeclaredClass};
use objc2_app_kit::{
    NSBezierPath, NSColor, NSEvent, NSEventModifierFlags, NSFont, NSFontAttributeName, NSFontWeightRegular,
    NSForegroundColorAttributeName, NSImage, NSImageSymbolConfiguration, NSImageSymbolScale,
    NSKernAttributeName, NSLineBreakMode, NSMutableParagraphStyle, NSParagraphStyleAttributeName, NSPasteboard,
    NSPasteboardTypeString, NSRectFill, NSResponder, NSStringDrawing, NSTextInputClient,
    NSTrackingArea, NSTrackingAreaOptions, NSView,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSAttributedString, NSAttributedStringKey, NSInteger,
    NSMutableDictionary, NSNumber, NSObjectProtocol, NSPoint, NSRange, NSRangePointer, NSRect, NSSize,
    NSString, NSUInteger,
};

use tabt_core::{
    char_width, Color, Grid, MouseButton, MouseEvent, MouseMode, MouseMods, BOLD, UNDERLINE,
    WIDE_TRAILER,
};

use crate::settings;
use crate::theme::{self, Rgb, Theme};

/// The modifiers of a mouse event, as the mouse protocol counts them.
///
/// Option maps to the protocol's meta bit. On macOS Option is also the compose key (`é`, `–`), but
/// that only concerns text input: no composition is in flight during a click, so there is nothing
/// for it to conflict with here. Shift, by contrast, never actually reaches an application: it is
/// the "give the mouse back to the terminal" escape hatch, so `mouse_owned_by_app` has already
/// declined the event. The bit is filled in anyway to keep this a faithful reading of the event
/// rather than a function whose result depends on where it is called from.
fn mouse_mods(event: &NSEvent) -> MouseMods {
    let flags = unsafe { event.modifierFlags() };
    MouseMods {
        shift: flags.contains(NSEventModifierFlags::NSEventModifierFlagShift),
        alt: flags.contains(NSEventModifierFlags::NSEventModifierFlagOption),
        ctrl: flags.contains(NSEventModifierFlags::NSEventModifierFlagControl),
    }
}

/// Text padding relative to the view's edges (logical points): the Settings → Appearance →
/// Padding value, read on demand like the font metrics. Changing it changes how many cols/rows
/// fit, so `AppController` reflows every grid and re-sends TIOCSWINSZ after a change.
fn pad() -> f64 {
    settings::pad()
}
/// Thickness of the bar and underline cursors (logical points).
const CARET_W: f64 = 2.0;
/// Extra vertical space added to each row on top of the natural glyph height (line spacing).
/// Glyphs are centered within the taller row, so half the gap sits above and half below.
const LINE_GAP: f64 = 2.0;

/// Callback for the shell exiting on its own (EOF/read error): (context, tab id). The tab and its
/// view are kept alive — TermView shows a "session ended" placeholder (see `mark_ended`) until the
/// user restarts it (`RestartFn`) or closes the tab explicitly. Uses a raw pointer + function
/// pointer rather than depending on the AppController type directly, to avoid a view ↔ app circular
/// dependency.
pub type EndFn = fn(*const c_void, u64);

/// Callback to respawn a fresh shell into an ended tab (context, tab id), fired when the user
/// presses Enter while the tab shows its "session ended" state (see `mark_ended`/`restart`).
pub type RestartFn = fn(*const c_void, u64);

/// Argument-less command callback (e.g. ⌘B to collapse the sidebar).
pub type CmdFn = fn(*const c_void);

/// Callback for a change in what the shell reports *about* the session rather than into it — its
/// OSC title or its OSC 7 cwd — as (context, tab id). Fired only on an actual change, so the
/// controller may treat every call as worth a sidebar refresh (see `on_readable`).
pub type MetaFn = fn(*const c_void, u64);

pub struct TermViewIvars {
    grid: RefCell<Grid>,
    focused: Cell<bool>,
    // Mutable: `restart()` swaps in a fresh fd after the previous shell has ended.
    master_fd: Cell<RawFd>,
    channel: RefCell<std::rc::Weak<io::Channel>>,
    // Font/metrics come from the global crate::settings (changing the font takes effect immediately for all terminals).
    // Multi-tab support: this tab's id + callbacks. When there is no callback (default), end falls back to exiting the whole process.
    tab_id: Cell<u64>,
    close_ctx: Cell<*const c_void>,
    end_fn: Cell<Option<EndFn>>,
    restart_fn: Cell<Option<RestartFn>>,
    toggle_fn: Cell<Option<CmdFn>>, // ⌘B to collapse the sidebar
    meta_fn: Cell<Option<MetaFn>>,  // the shell reported a new title/cwd
    // Last title/cwd handed to `meta_fn`, so a read that changed neither costs two string compares
    // and no allocation. The PTY delivers output continuously; the title changes once in a while.
    last_title: RefCell<String>,
    last_cwd: RefCell<String>,
    // Bumped once per read that produced output. The controller samples it to notice that a
    // background session has printed something; a counter rather than a flag so nothing has to be
    // cleared on the PTY path, which is the hottest one in the app.
    output_seq: Cell<u64>,
    // The shell exited (EOF/read error) and hasn't been restarted yet: input is ignored except
    // Enter, which triggers `restart_fn`. See `mark_ended`/`restart`.
    ended: Cell<bool>,
    // Mouse selection: anchor + current drag point, as (col, virtual-buffer row) — NOT viewport
    // rows, so the highlight stays on the selected text while the scrollback viewport moves. The
    // top viewport row is `Grid::view_base()`; see `Grid::buf_cell`.
    // Equal anchor/head = empty selection.
    search_selection: Cell<bool>,
    sel_anchor: Cell<Option<(usize, usize)>>,
    sel_head: Cell<Option<(usize, usize)>>,
    // IME composition (preedit): the in-progress marked text drawn inline at the cursor.
    // Empty when not composing. Set by setMarkedText:, cleared by insertText:/unmarkText.
    marked_text: RefCell<String>,
    // Leftover trackpad scroll distance (pixels) below one line's worth, carried to the next event
    // so a slow continuous swipe still advances instead of rounding to zero forever.
    scroll_accum: Cell<f64>,
    // ---- Mouse reporting to the application (see `mouse_owned_by_app`) ----
    // The buttons whose press was reported to the application and that are still down, oldest
    // first. A list rather than a single slot because buttons chord: a second one can go down
    // before the first comes up, and each release has to name its own button. The last entry is
    // the one a drag reports, since AppKit delivers `mouseDragged:` without a button of its own.
    mouse_held: RefCell<Vec<MouseButton>>,
    // The last cell a motion report was sent for. Motion events arrive per pixel but the protocol
    // speaks in cells, so a report is only worth sending when the cell actually changes — otherwise
    // one slow drag across a single character floods the shell with identical reports.
    mouse_last_cell: Cell<Option<(usize, usize)>>,
    // Whether `updateTrackingAreas` has installed the area that feeds `mouseMoved:` (mode 1003).
    tracking_added: Cell<bool>,
}

declare_class!(
    pub struct TermView;

    // SAFETY:
    // - The superclass NSView has no special subclassing constraints.
    // - NSView is itself MainThreadOnly; the subclass inherits this.
    // - TermView does not implement Drop.
    unsafe impl ClassType for TermView {
        type Super = NSView;
        type Mutability = mutability::MainThreadOnly;
        const NAME: &'static str = "TermView";
    }

    impl DeclaredClass for TermView {
        type Ivars = TermViewIvars;
    }

    unsafe impl NSObjectProtocol for TermView {}

    unsafe impl TermView {
        #[method(drawRect:)]
        fn draw_rect(&self, _dirty: NSRect) {
            self.render();
        }

        // Origin at top-left, y increasing downward — row numbers map directly to pixels, avoiding coordinate flipping.
        #[method(isFlipped)]
        fn is_flipped(&self) -> bool {
            true
        }

        // Let the view become first responder so it can receive keyDown.
        #[method(acceptsFirstResponder)]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[method(becomeFirstResponder)]
        fn become_first_responder(&self) -> bool {
            self.report_focus(self.window().is_some_and(|w| w.isKeyWindow()));
            true
        }

        #[method(resignFirstResponder)]
        fn resign_first_responder(&self) -> bool {
            self.report_focus(false);
            true
        }

        #[method(keyDown:)]
        fn key_down(&self, event: &NSEvent) {
            // Typing always shows the cursor (and restarts the blink cycle from visible).
            settings::show_cursor_phase();
            // Session already ended: there is no shell to type into. Only Enter/Return means
            // anything here — it restarts a fresh shell in place; every other key is a no-op.
            if self.ivars().ended.get() {
                let keycode = unsafe { event.keyCode() };
                if keycode == 36 || keycode == 76 {
                    if let Some(f) = self.ivars().restart_fn.get() {
                        f(self.ivars().close_ctx.get(), self.ivars().tab_id.get());
                    }
                }
                return;
            }

            let flags = unsafe { event.modifierFlags() };
            let cmd = flags.contains(NSEventModifierFlags::NSEventModifierFlagCommand);
            let ctrl = flags.contains(NSEventModifierFlags::NSEventModifierFlagControl);

            // ⌘B: collapse/expand the sidebar (keyCode 11 = 'b'). Any other ⌘-chord reaching here
            // has no menu item bound to it (bound ones are intercepted by the menu system before
            // keyDown:) and no meaning to a shell — swallow it rather than forward the bare character.
            if cmd {
                if unsafe { event.keyCode() } == 11 {
                    if let Some(f) = self.ivars().toggle_fn.get() {
                        f(self.ivars().close_ctx.get());
                    }
                }
                return;
            }

            // Typing snaps the viewport back to the live bottom: the keystroke goes to the shell,
            // and its echo/response would otherwise appear off-screen below the scrolled-back view.
            // Bound to a local so the RefMut is released before key_seq() borrows the grid again.
            let snapped = self.ivars().grid.borrow_mut().scroll_to_bottom();
            if snapped {
                unsafe { self.setNeedsDisplay(true) };
            }

            // While an IME composition is active, every key belongs to the input system (to select a
            // candidate, extend/cancel the composition, etc.) — route it there unconditionally below.
            let composing = !self.ivars().marked_text.borrow().is_empty();

            if !composing {
                // Special keys (arrows, Tab/⇧Tab, Return, Delete, Esc, function keys) must send precise
                // terminal byte sequences rather than characters() (which yields private-use code points).
                if let Some(seq) = self.key_seq(event) {
                    self.enqueue(seq);
                    return;
                }
                // Control chords: handle BEFORE the input system, otherwise AppKit's emacs-style default
                // key bindings would hijack them (Ctrl+A → move-to-line-start, etc.). macOS already folds
                // Ctrl+letter into the control byte in characters() (Ctrl+C → 0x03, Ctrl+[ → 0x1b, …).
                if ctrl {
                    if let Some(s) = unsafe { event.characters() } {
                        let bytes = s.to_string().into_bytes();
                        if !bytes.is_empty() {
                            self.enqueue(&bytes);
                        }
                    }
                    return;
                }
                // fn+C / fn+V stand in for ⌃C / ⌃V. Only these two: other fn+letter chords belong to
                // the system (fn+E emoji picker, fn+F full screen, …) and must keep reaching it.
                if flags.contains(NSEventModifierFlags::NSEventModifierFlagFunction) {
                    let key = unsafe { event.charactersIgnoringModifiers() }
                        .map(|s| s.to_string().to_ascii_lowercase());
                    match key.as_deref() {
                        Some("c") => return self.enqueue(b"\x03"),
                        Some("v") => return self.enqueue(b"\x16"),
                        _ => {}
                    }
                }
            }

            // Plain text and IME composition flow through the macOS text input system: committed text
            // arrives via insertText:, in-progress composition via setMarkedText:. Option/Alt intentionally
            // falls through here (matches Terminal.app's default: dead keys / é / …), so "Option as Meta"
            // ESC-prefixing is deliberately not emitted.
            let array = NSArray::from_slice(&[event]);
            unsafe { self.interpretKeyEvents(&array) };
        }

        // Window size change: first let the superclass update the frame, then re-lay-out the grid to the new size and notify the PTY.
        #[method(setFrameSize:)]
        fn set_frame_size(&self, size: NSSize) {
            let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
            self.on_resize(size);
        }

        // ---- Mouse: either reported to the application or used for text selection ----
        #[method(mouseDown:)]
        fn mouse_down(&self, event: &NSEvent) {
            self.take_focus();
            if self.report_press(event, MouseButton::Left) {
                // The click went to the application, but it is still a click in this view: a
                // selection left over from before the application took the mouse would otherwise
                // stay painted over its UI for good, and keep being what ⌘C copies.
                if self.ivars().sel_anchor.get().is_some() {
                    self.clear_selection();
                    unsafe { self.setNeedsDisplay(true) };
                }
                return;
            }
            self.ivars().search_selection.set(false);
            let c = self.cell_at(event);
            self.ivars().sel_anchor.set(Some(c));
            self.ivars().sel_head.set(Some(c));
            unsafe { self.setNeedsDisplay(true) };
        }

        #[method(mouseDragged:)]
        fn mouse_dragged(&self, event: &NSEvent) {
            if self.report_drag(event) {
                return;
            }
            self.ivars().sel_head.set(Some(self.cell_at(event)));
            unsafe { self.setNeedsDisplay(true) };
        }

        #[method(mouseUp:)]
        fn mouse_up(&self, event: &NSEvent) {
            self.report_release(event, MouseButton::Left);
        }

        #[method(rightMouseDown:)]
        fn right_mouse_down(&self, event: &NSEvent) {
            self.take_focus();
            self.report_press(event, MouseButton::Right);
        }

        #[method(rightMouseDragged:)]
        fn right_mouse_dragged(&self, event: &NSEvent) {
            self.report_drag(event);
        }

        #[method(rightMouseUp:)]
        fn right_mouse_up(&self, event: &NSEvent) {
            self.report_release(event, MouseButton::Right);
        }

        // Every button past left and right arrives here; only the middle one (button 2) maps to a
        // terminal button, so the rest are dropped rather than guessed at.
        #[method(otherMouseDown:)]
        fn other_mouse_down(&self, event: &NSEvent) {
            if unsafe { event.buttonNumber() } == 2 {
                self.take_focus();
                self.report_press(event, MouseButton::Middle);
            }
        }

        #[method(otherMouseDragged:)]
        fn other_mouse_dragged(&self, event: &NSEvent) {
            if unsafe { event.buttonNumber() } == 2 {
                self.report_drag(event);
            }
        }

        #[method(otherMouseUp:)]
        fn other_mouse_up(&self, event: &NSEvent) {
            if unsafe { event.buttonNumber() } == 2 {
                self.report_release(event, MouseButton::Middle);
            }
        }

        // Button-less motion, needed only by mode 1003. `InVisibleRect` makes the area follow the
        // view's size, so a window or font resize does not need to rebuild it.
        #[method(updateTrackingAreas)]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            if self.ivars().tracking_added.get() {
                return;
            }
            let mtm = MainThreadMarker::new().expect("main thread");
            let opts = NSTrackingAreaOptions::NSTrackingMouseMoved
                | NSTrackingAreaOptions::NSTrackingActiveInKeyWindow
                | NSTrackingAreaOptions::NSTrackingInVisibleRect;
            let owner: &AnyObject = unsafe { &*(self as *const Self as *const AnyObject) };
            let zero = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(mtm.alloc(), zero, opts, Some(owner), None)
            };
            unsafe { self.addTrackingArea(&area) };
            self.ivars().tracking_added.set(true);
        }

        #[method(mouseMoved:)]
        fn mouse_moved(&self, event: &NSEvent) {
            self.report_motion(event, None);
        }

        // ---- Scrollback ----
        #[method(scrollWheel:)]
        fn scroll_wheel(&self, event: &NSEvent) {
            // A trackpad reports precise per-pixel deltas; a mouse wheel reports whole lines.
            // Positive deltaY means the content moves down, revealing older output above — which is
            // exactly the direction `scroll_view` calls positive.
            let dy = unsafe { event.scrollingDeltaY() };
            let lines = if unsafe { event.hasPreciseScrollingDeltas() } {
                let acc = self.ivars().scroll_accum.get() + dy;
                let lines = (acc / settings::line_h()).trunc();
                self.ivars().scroll_accum.set(acc - lines * settings::line_h());
                lines as isize
            } else {
                self.ivars().scroll_accum.set(0.0);
                dy.round() as isize
            };
            if lines == 0 {
                return;
            }
            // An application tracking the mouse wants the wheel as a real report, one per line.
            // The count is capped for the same reason `alt_scroll_keys` caps its own: a fast flick
            // on a trackpad can otherwise deliver a burst far larger than the screen.
            if self.mouse_owned_by_app(event, false) {
                let button = if lines > 0 { MouseButton::WheelUp } else { MouseButton::WheelDown };
                let (col, row) = self.viewport_cell_at(event);
                let mods = mouse_mods(event);
                let grid = self.ivars().grid.borrow();
                let rows = grid.rows;
                let mut out = Vec::new();
                for _ in 0..lines.unsigned_abs().min(rows) {
                    if let Some(b) = grid.mouse_report_bytes(MouseEvent::Press(button), mods, col, row) {
                        out.extend_from_slice(&b);
                    }
                }
                drop(grid);
                self.write_report(&out);
                return;
            }
            // A full-screen application (less, vim, a TUI) owns the whole screen and has no
            // scrollback for the viewport to move through, so the wheel is translated into cursor
            // keys and the application scrolls itself — see `Grid::alt_scroll_keys`, which returns
            // None whenever that translation must not happen.
            //
            // Reached under tracking too, whenever the check above handed the wheel back (Shift):
            // on the alternate screen these keys *are* the terminal's own scrolling, so skipping
            // them there would make the escape hatch do nothing at all.
            if let Some(keys) = self.ivars().grid.borrow().alt_scroll_keys(lines) {
                if !self.ivars().ended.get() {
                    self.enqueue(&keys);
                }
                return;
            }
            if self.ivars().grid.borrow_mut().scroll_view(lines) {
                unsafe { self.setNeedsDisplay(true) };
            }
        }

        // ---- Edit menu actions (target=nil, travel the responder chain to reach the first responder) ----
        #[method(copy:)]
        fn copy_action(&self, _sender: Option<&AnyObject>) {
            let text = self.selected_text();
            if text.is_empty() {
                return;
            }
            unsafe {
                let pb = NSPasteboard::generalPasteboard();
                pb.clearContents();
                pb.setString_forType(&NSString::from_str(&text), NSPasteboardTypeString);
            }
        }

        #[method(paste:)]
        fn paste_action(&self, _sender: Option<&AnyObject>) {
            let s = unsafe { NSPasteboard::generalPasteboard().stringForType(NSPasteboardTypeString) };
            let Some(s) = s.filter(|s| !s.is_empty()) else {
                return self.enqueue(b"\x16");
            };
            if s.len() > 4 * 1024 * 1024 {
                return io::reject();
            }
            let text = s.to_string();
            let bracketed = self.ivars().grid.borrow().bracketed_paste();
            let Some(bytes) = io::paste(&text, bracketed) else {
                return io::reject();
            };
            if !bracketed && text.contains(['\r', '\n']) {
                let session = self.ivars().channel.borrow().clone();
                let Some(mtm) = MainThreadMarker::new() else {
                    return;
                };
                if !crate::app::confirm_paste(mtm) || !session.ptr_eq(&self.ivars().channel.borrow()) {
                    return;
                }
            }
            self.enqueue(&bytes);
        }

        #[method(selectAll:)]
        fn select_all_action(&self, _sender: Option<&AnyObject>) {
            let grid = self.ivars().grid.borrow();
            // The visible screen, in virtual-buffer rows (⌘A takes what is on screen, not the
            // whole scrollback).
            let (cols, rows) = (grid.cols, grid.rows);
            let base = grid.view_base();
            drop(grid);
            self.ivars().sel_anchor.set(Some((0, base)));
            self.ivars().sel_head.set(Some((cols - 1, base + rows - 1)));
            unsafe { self.setNeedsDisplay(true) };
        }
    }

    // The text input system drives IME composition through these callbacks. They are invoked
    // *synchronously and re-entrantly* from inside interpretKeyEvents: (see key_down), so every
    // method must take the shortest possible RefCell borrow — holding one across an AppKit call
    // would abort the process (panic="abort", no unwind) on the re-entrant borrow.
    unsafe impl NSTextInputClient for TermView {
        // Commit text: a finished IME composition, or a plain typed character. Write it to the PTY
        // exactly as a keystroke and clear any composition state.
        #[method(insertText:replacementRange:)]
        fn insert_text(&self, string: &AnyObject, _replacement: NSRange) {
            let text = ns_input_string(string);
            self.ivars().marked_text.borrow_mut().clear();
            if !text.is_empty() {
                self.enqueue(text.as_bytes());
            }
            unsafe { self.setNeedsDisplay(true) };
        }

        // Composition in progress: stash the marked (preedit) text so render() draws it inline and
        // hasMarkedText/markedRange report it. selected_range/replacement are unused (single-line preedit).
        #[method(setMarkedText:selectedRange:replacementRange:)]
        fn set_marked_text(&self, string: &AnyObject, _selected: NSRange, _replacement: NSRange) {
            *self.ivars().marked_text.borrow_mut() = ns_input_string(string);
            unsafe { self.setNeedsDisplay(true) };
        }

        #[method(unmarkText)]
        fn unmark_text(&self) {
            self.ivars().marked_text.borrow_mut().clear();
            unsafe { self.setNeedsDisplay(true) };
        }

        #[method(hasMarkedText)]
        fn has_marked_text(&self) -> bool {
            !self.ivars().marked_text.borrow().is_empty()
        }

        #[method(markedRange)]
        fn marked_range(&self) -> NSRange {
            let n = self.ivars().marked_text.borrow().chars().count();
            if n == 0 {
                NSRange::new(NS_NOT_FOUND, 0)
            } else {
                NSRange::new(0, n)
            }
        }

        #[method(selectedRange)]
        fn selected_range(&self) -> NSRange {
            // Caret at the end of the preedit, or at 0 when not composing. Never NSNotFound: that
            // reads as "no insertion point": WeChat's fn voice input asks this before it starts
            // and, told there is none, never sends a single setMarkedText:/insertText:.
            let n = self.ivars().marked_text.borrow().chars().count();
            NSRange::new(n, 0)
        }

        // We don't back the composition with a document, so there is no substring to hand back.
        #[method_id(attributedSubstringForProposedRange:actualRange:)]
        fn attributed_substring(
            &self,
            _range: NSRange,
            _actual: NSRangePointer,
        ) -> Option<Retained<NSAttributedString>> {
            None
        }

        #[method_id(validAttributesForMarkedText)]
        fn valid_attributes(&self) -> Retained<NSArray<NSAttributedStringKey>> {
            NSArray::new()
        }

        // Where the IME should anchor its candidate window: the cursor cell, in screen coordinates.
        #[method(firstRectForCharacterRange:actualRange:)]
        fn first_rect(&self, range: NSRange, actual: NSRangePointer) -> NSRect {
            if !actual.is_null() {
                unsafe { *actual = range };
            }
            let (cw, lh) = (settings::cell_w(), settings::line_h());
            let (cc, cr) = self.ivars().grid.borrow().cursor; // (usize, usize) is Copy: borrow drops here
            let cell = rect(pad() + cc as f64 * cw, pad() + cr as f64 * lh, cw, lh);
            match self.window() {
                Some(win) => {
                    let in_window = self.convertRect_toView(cell, None);
                    win.convertRectToScreen(in_window)
                }
                None => cell,
            }
        }

        #[method(characterIndexForPoint:)]
        fn character_index_for_point(&self, _point: NSPoint) -> NSUInteger {
            NS_NOT_FOUND
        }

        // Reached for keys the input system maps to editing commands (only while composing, since
        // key_down handles control/special keys directly otherwise). No-op — and crucially, *not*
        // forwarding to super suppresses AppKit's system beep for unhandled commands.
        #[method(doCommandBySelector:)]
        fn do_command_by_selector(&self, _selector: Sel) {}
    }
);

/// NSNotFound (== NSIntegerMax) as an unsigned index, used to report "no range/index".
const NS_NOT_FOUND: NSUInteger = NSInteger::MAX as NSUInteger;

impl TermView {
    pub fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        master_fd: RawFd,
        cols: usize,
        rows: usize,
    ) -> Retained<Self> {
        let this = mtm.alloc();
        let this = this.set_ivars(TermViewIvars {
            grid: RefCell::new(Grid::new(cols, rows)),
            focused: Cell::new(false),
            master_fd: Cell::new(master_fd),
            channel: RefCell::default(),
            tab_id: Cell::new(0),
            close_ctx: Cell::new(std::ptr::null()),
            end_fn: Cell::new(None),
            restart_fn: Cell::new(None),
            toggle_fn: Cell::new(None),
            meta_fn: Cell::new(None),
            last_title: RefCell::new(String::new()),
            last_cwd: RefCell::new(String::new()),
            output_seq: Cell::new(0),
            ended: Cell::new(false),
            scroll_accum: Cell::new(0.0),
            mouse_held: RefCell::new(Vec::new()),
            mouse_last_cell: Cell::new(None),
            tracking_added: Cell::new(false),
            search_selection: Cell::new(false),
            sel_anchor: Cell::new(None),
            sel_head: Cell::new(None),
            marked_text: RefCell::new(String::new()),
        });
        unsafe { msg_send_id![super(this), initWithFrame: frame] }
    }

    pub fn grid(&self) -> std::cell::Ref<'_, Grid> {
        self.ivars().grid.borrow()
    }

    pub fn install_grid(&self, grid: Grid, ended: bool) {
        self.ivars().ended.set(ended);
        *self.ivars().grid.borrow_mut() = grid;
    }

    /// Current working directory (reported via OSC 7, used for "Open in Finder" and session restore).
    pub fn cwd(&self) -> String {
        self.ivars().grid.borrow().cwd().to_string()
    }

    /// Apply the configured scrollback depth to this tab's grid (Settings → Terminal → Scrollback).
    ///
    /// Clears the selection for the same reason `resize_grid` does: lowering the cap evicts the
    /// oldest history while `scrolled` stays monotonic, so `buf_top()` rises and a selection
    /// anchored in the evicted rows now names rows that are gone — and `selected_text` would walk
    /// them. Under `panic = "abort"` that is the whole process, not one tab.
    pub fn set_scrollback(&self, lines: usize) {
        self.ivars().grid.borrow_mut().set_history_max(lines);
        self.clear_selection();
    }

    pub fn set_history_budget(&self, bytes: usize) {
        let old = self.grid().history_len();
        self.ivars().grid.borrow_mut().set_history_budget(bytes);
        if self.grid().history_len() != old {
            self.clear_selection();
            unsafe { self.setNeedsDisplay(true) };
        }
    }

    pub fn resize_to_frame(&self) {
        self.on_resize(self.bounds().size);
        unsafe { self.setNeedsDisplay(true) };
    }

    pub fn restore_text(&self, text: &str) {
        if text.is_empty() { return; }
        // Never replay escape sequences or send saved content to a shell.
        let mut grid = self.ivars().grid.borrow_mut();
        for line in text.lines() {
            let clean: String = line.chars().filter(|c| !c.is_control()).collect();
            grid.feed(clean.as_bytes());
            grid.feed(b"\r\n");
        }
        grid.feed("── Previous session ──\r\n".as_bytes());
    }

    pub fn highlight_line(&self, row: usize, cols: usize, alt: bool, expected: &str, range: Option<(usize,usize)>) -> bool {
        let mut g = self.ivars().grid.borrow_mut();
        if g.cols != cols || g.alt_screen() != alt || row < g.buf_top() || row >= g.buf_end() { return false; }
        let line: String = (0..cols).map(|col| g.buf_cell(col,row).ch).filter(|c| *c != '\0').collect();
        if line.trim_end() != expected { return false; }
        let delta = g.view_base() as isize - row as isize + (g.rows/2) as isize;
        g.scroll_view(delta);
        let (first,last) = match range {
            Some((start,len)) => match_columns(&g,row,start,len),
            None => (0,cols-1),
        };
        self.ivars().search_selection.set(true);
        self.ivars().sel_anchor.set(Some((first,row)));
        self.ivars().sel_head.set(Some((last,row)));
        unsafe { self.setNeedsDisplay(true) };
        true
    }

    /// Re-lay-out the grid to new cols/rows (called by the controller after a font change).
    pub fn resize_grid(&self, cols: usize, rows: usize) {
        self.ivars().grid.borrow_mut().resize(cols, rows);
        self.clear_selection();
    }

    /// Clear the mouse selection. Must be called after the grid size changes: the old selection coordinates may be out of bounds, and if they linger they cause
    /// a subsequent copy (grid.cell(c,r) inside selected_text) to panic on an out-of-bounds access.
    fn clear_selection(&self) {
        self.ivars().search_selection.set(false);
        self.ivars().sel_anchor.set(None);
        self.ivars().sel_head.set(None);
    }

    /// Bind the owning tab id, end/restart callbacks, the ⌘B collapse callback and the title/cwd
    /// change callback (called by AppController after creation).
    pub fn attach(&self, ctx: *const c_void, tab_id: u64, end: EndFn, restart: RestartFn, toggle: CmdFn, meta: MetaFn) {
        self.ivars().tab_id.set(tab_id);
        self.ivars().close_ctx.set(ctx);
        self.ivars().end_fn.set(Some(end));
        self.ivars().restart_fn.set(Some(restart));
        self.ivars().toggle_fn.set(Some(toggle));
        self.ivars().meta_fn.set(Some(meta));
    }

    /// Counter of reads that produced output; see `output_seq` in the ivars.
    pub fn output_seq(&self) -> u64 {
        self.ivars().output_seq.get()
    }

    /// Whether a BEL arrived since this was last called, clearing the flag.
    pub fn take_bell(&self) -> bool {
        self.ivars().grid.borrow_mut().take_bell()
    }

    pub fn clear_title(&self) {
        self.ivars().grid.borrow_mut().clear_title();
        self.ivars().last_title.borrow_mut().clear();
    }

    pub fn take_progress(&self) -> Option<tabt_core::Progress> {
        self.ivars().grid.borrow_mut().take_progress()
    }

    /// The shell's last reported title (OSC 0/1/2); empty when it has never set one.
    pub fn title(&self) -> String {
        crate::agent::stable_title(self.ivars().grid.borrow().title()).to_string()
    }

    /// Send bytes to the shell as if they had been typed — the toolbar's and menu's session actions
    /// (the AI launchers, clear, clear line, interrupt) all arrive here. "As if typed" is the whole
    /// contract, so this has to do the two things `keyDown:` does around its own write, and both are
    /// wrong in a way that does not look like a bug from here:
    ///
    /// - **An ended session is a no-op.** The controller closes the master fd when the shell exits,
    ///   but the number stays in this ivar, and `openpty` hands the lowest free descriptor to the
    ///   *next* tab opened — so a write guarded only on `fd >= 0` types into whatever session was
    ///   started after this one died. `\x03` on a dead tab would interrupt a live tab's job.
    /// - **The viewport snaps to the live bottom**, exactly as typing does: what these bytes make
    ///   the shell print lands at the bottom, which is off-screen while the user is scrolled back
    ///   into history. That is what made Clear look like a dead button there — the shell cleared and
    ///   repainted its prompt, and the view went on showing the same rows of scrollback.
    pub fn send(&self, bytes: &[u8]) {
        let fd = self.ivars().master_fd.get();
        if self.ivars().ended.get() || fd < 0 {
            return;
        }
        // Bound to a local so the RefMut is released before the redraw.
        let snapped = self.ivars().grid.borrow_mut().scroll_to_bottom();
        if snapped {
            unsafe { self.setNeedsDisplay(true) };
        }
        self.enqueue(bytes);
    }

    /// Everything this session has produced — scrollback and screen — as text (Shell → Export Text).
    pub fn text(&self) -> String {
        self.ivars().grid.borrow().buf_text()
    }

    /// Fire `meta_fn` if the grid's title or cwd differs from what was last reported. Compares
    /// borrowed strings, so a read that changed neither — the overwhelming majority — allocates
    /// nothing.
    fn notify_meta_if_changed(&self) {
        let (title_changed, cwd_changed) = {
            let grid = self.ivars().grid.borrow();
            let title = crate::agent::stable_title(grid.title());
            (*self.ivars().last_title.borrow() != title, *self.ivars().last_cwd.borrow() != grid.cwd())
        };
        if !title_changed && !cwd_changed {
            return;
        }
        {
            let grid = self.ivars().grid.borrow();
            if title_changed {
                *self.ivars().last_title.borrow_mut() = crate::agent::stable_title(grid.title()).to_string();
            }
            if cwd_changed {
                *self.ivars().last_cwd.borrow_mut() = grid.cwd().to_string();
            }
        }
        // The grid borrow is dropped before calling out: the controller reads this view back
        // through `title()`/`cwd()`, and a live borrow here would be a RefCell panic — which
        // `panic = "abort"` turns into a dead app rather than one bad tab.
        if let Some(f) = self.ivars().meta_fn.get() {
            f(self.ivars().close_ctx.get(), self.ivars().tab_id.get());
        }
    }

    /// The shell exited (EOF or a fatal read error): print a status line into the grid, flip into
    /// the "ended" state (ignores all input but Enter until restarted), and notify the controller
    /// so it can cancel the now-dead reader/fd. The tab and view stay mounted — `restart` revives
    /// them in place, so unlike the old close-on-exit behavior nothing here tears down `self`.
    fn mark_ended(&self) {
        if self.ivars().ended.get() {
            return;
        }
        self.end_session();
        match self.ivars().end_fn.get() {
            None => std::process::exit(0), // No controller (single-terminal case): legacy behavior
            Some(f) => f(self.ivars().close_ctx.get(), self.ivars().tab_id.get()),
        }
    }

    /// Put the view into the ended state, without telling the controller: the status line, the snap
    /// to the bottom, and the flag every input and write path checks.
    ///
    /// Split out of [`Self::mark_ended`] because the controller ends a session from its side too —
    /// the Restart button hangs up a *live* shell before respawning it (`restart_active_tab`), and
    /// `end_tab_session` is what it uses to do that. That path never reaches `mark_ended`, so
    /// without this the model said Ended while the view still believed it was live: no placeholder
    /// line, and `key_down` taking the live branch, which is exactly the branch that does *not*
    /// route Enter to the restart. If the respawn then failed there was no way back into the tab
    /// from the keyboard at all.
    ///
    /// Idempotent, so the two callers cannot double-print the line, and it invalidates the fd it
    /// holds — the controller has closed it by now, and `openpty` reissues that number to the next
    /// tab opened.
    pub fn end_session(&self) {
        if self.ivars().ended.get() {
            return;
        }
        self.ivars().ended.set(true);
        self.ivars().master_fd.set(-1);
        {
            let mut grid = self.ivars().grid.borrow_mut();
            grid.feed(b"\r\n\x1b[33m[Session ended -- press Enter to restart]\x1b[0m");
            grid.scroll_to_bottom();
        }
        unsafe { self.setNeedsDisplay(true) };
    }

    /// Respawn a fresh shell into this (already-ended) tab in place: swap in the new master fd,
    /// reset the grid to a clean slate, and clear the "ended" state. Called by AppController once
    /// it has spawned the replacement PTY (see `RestartFn`).
    pub fn restart(&self, fd: RawFd, cols: usize, rows: usize) {
        self.ivars().master_fd.set(fd);
        *self.ivars().grid.borrow_mut() = Grid::new(cols, rows);
        self.ivars().last_title.borrow_mut().clear();
        self.ivars().last_cwd.borrow_mut().clear();
        // A fresh Grid starts at the built-in history cap, so the configured depth has to be
        // re-applied — otherwise restarting an ended shell silently resets the user's scrollback.
        self.set_scrollback(settings::scrollback());
        self.clear_selection();
        self.ivars().ended.set(false);
        unsafe { self.setNeedsDisplay(true) };
    }

    // Check at key time so switching back to a shell cannot leak CSI-u into its prompt.
    fn agent_in_foreground(&self) -> bool {
        let pid = unsafe { libc::tcgetpgrp(self.ivars().master_fd.get()) };
        pid > 0 && crate::agent::Agent::detect(pid).is_some()
    }

    /// Map a key event to a terminal byte sequence. Returning None means it is not a special key,
    /// handing it to the text input system for the normal text path. Arrow keys and Home/End are
    /// affected by DECCKM: in application cursor keys mode send `ESC O x`, otherwise `ESC [ x`.
    fn key_seq(&self, event: &NSEvent) -> Option<&'static [u8]> {
        let keycode = unsafe { event.keyCode() };
        let shift = unsafe { event.modifierFlags() }
            .contains(NSEventModifierFlags::NSEventModifierFlagShift);
        let app = self.ivars().grid.borrow().app_cursor_keys(); // bool is Copy: borrow drops here
        let seq: &'static [u8] = match keycode {
            126 => if app { b"\x1bOA" } else { b"\x1b[A" }, // ↑
            125 => if app { b"\x1bOB" } else { b"\x1b[B" }, // ↓
            124 => if app { b"\x1bOC" } else { b"\x1b[C" }, // →
            123 => if app { b"\x1bOD" } else { b"\x1b[D" }, // ←
            115 => if app { b"\x1bOH" } else { b"\x1b[H" }, // Home
            119 => if app { b"\x1bOF" } else { b"\x1b[F" }, // End
            116 => b"\x1b[5~",                              // PageUp
            121 => b"\x1b[6~",                              // PageDown
            117 => b"\x1b[3~",                              // Forward Delete
            48 => if shift { b"\x1b[Z" } else { b"\t" },    // Tab / ⇧Tab (CBT back-tab)
            36 | 76 if shift && self.agent_in_foreground() => b"\x1b[13;2u",
            36 | 76 => b"\r",                               // Return / keypad Enter
            51 => b"\x7f",                                  // Delete (Backspace) → DEL
            53 => b"\x1b",                                  // Escape
            122 => b"\x1bOP",                               // F1
            120 => b"\x1bOQ",                               // F2
            99 => b"\x1bOR",                                // F3
            118 => b"\x1bOS",                               // F4
            96 => b"\x1b[15~",                              // F5
            97 => b"\x1b[17~",                              // F6
            98 => b"\x1b[18~",                              // F7
            100 => b"\x1b[19~",                             // F8
            101 => b"\x1b[20~",                             // F9
            109 => b"\x1b[21~",                             // F10
            103 => b"\x1b[23~",                             // F11
            111 => b"\x1b[24~",                             // F12
            _ => return None,
        };
        Some(seq)
    }

    /// GCD dispatch source fires: read a bounded batch from the master, feed it to the Grid, then request a redraw.
    fn on_readable(&self) {
        if self.ivars().ended.get() {
            return; // Already ended: EOF/read errors keep firing on the dead fd, ignore them
        }
        let fd = self.ivars().master_fd.get();
        let mut buf = [0u8; 8192];
        let mut dirty = false;
        let start = std::time::Instant::now();
        for _ in 0..32 {
            if start.elapsed() >= std::time::Duration::from_millis(4) {
                break;
            }
            let r = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if r > 0 {
                let replies = {
                    let mut grid = self.ivars().grid.borrow_mut();
                    grid.feed(&buf[..r as usize]);
                    grid.take_replies()
                };
                // DSR/DA replies (cursor-position/device-attribute queries) go back to the PTY
                // exactly like a keystroke would — some programs block waiting for one.
                if !replies.is_empty() {
                    self.enqueue(&replies);
                }
                dirty = true;
            } else if r == 0 {
                self.mark_ended(); // shell exit (EOF)
                break;
            } else {
                match std::io::Error::last_os_error().raw_os_error() {
                    Some(libc::EINTR) => continue,
                    Some(libc::EAGAIN) => break,  // Drained
                    _ => {
                        self.mark_ended(); // EIO etc.: the shell is gone
                        break;
                    }
                }
            }
        }
        if dirty {
            self.ivars().output_seq.set(self.ivars().output_seq.get().wrapping_add(1));
            // Output means the cursor is where the eye is: show it, whatever half of the blink
            // cycle the timer left it in.
            if unsafe { self.window().is_some() && !self.isHidden() } {
                settings::show_cursor_phase();
                unsafe { self.setNeedsDisplay(true) };
            }
            self.notify_meta_if_changed();
        }
    }

    /// The view size changed: compute new cols/rows from the cell metrics, re-lay-out the grid, and use TIOCSWINSZ
    /// to tell the PTY the new size (the shell receives SIGWINCH and redraws).
    fn on_resize(&self, size: NSSize) {
        let ivars = self.ivars();
        let cols = (((size.width - 2.0 * pad()) / settings::cell_w()).floor() as i64).max(1) as usize;
        let rows = (((size.height - 2.0 * pad()) / settings::line_h()).floor() as i64).max(1) as usize;

        {
            let mut grid = ivars.grid.borrow_mut();
            if cols == grid.cols && rows == grid.rows {
                return;
            }
            grid.resize(cols, rows);
        }
        self.clear_selection(); // Old selection coordinates may be out of bounds

        let ws = libc::winsize {
            ws_row: rows as u16,
            ws_col: cols as u16,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        unsafe {
            libc::ioctl(ivars.master_fd.get(), libc::TIOCSWINSZ, &ws);
            self.setNeedsDisplay(true);
        }
    }

    fn report_focus(&self, focused: bool) {
        if self.ivars().focused.replace(focused) != focused {
            let bytes = self.ivars().grid.borrow().focus_report(focused);
            self.write_report(bytes);
        }
    }

    pub fn window_focus_changed(&self, key: bool) {
        let responder = self.window().and_then(|w| w.firstResponder());
        self.report_focus(key && responder.is_some_and(|r| std::ptr::eq(
            &*r as *const NSResponder as *const AnyObject, self as *const Self as *const AnyObject,
        )));
    }

    /// Click-to-focus: AppKit doesn't hand first-responder status to a plain view on click, so a
    /// click here has to claim the keyboard back from the sidebar — that is what ends a sidebar
    /// search/rename (see `resignFirstResponder` there). Skipped when already focused, because
    /// `makeFirstResponder` relays out the titlebar (see the traffic-light note in `app.rs`).
    fn take_focus(&self) {
        let ctx = self.ivars().close_ctx.get();
        if !ctx.is_null() {
            unsafe { &*ctx.cast::<crate::app::AppController>() }.focus_pane(self.ivars().tab_id.get());
        }
        let window = match self.window() {
            Some(w) => w,
            None => return,
        };
        let me: *const AnyObject = self as *const Self as *const AnyObject;
        let focused = window
            .firstResponder()
            .map_or(false, |r| (&*r as *const NSResponder as *const AnyObject) == me);
        if !focused {
            window.makeFirstResponder(Some(self));
        }
    }

    /// Mouse point → selection coordinates (col, virtual-buffer row).
    fn cell_at(&self, event: &NSEvent) -> (usize, usize) {
        let p = unsafe { event.locationInWindow() };
        let lp = self.convertPoint_fromView(p, None);
        let ivars = self.ivars();
        let grid = ivars.grid.borrow();
        let (cols, rows) = (grid.cols as i64, grid.rows as i64);
        let col = (((lp.x - pad()) / settings::cell_w()).floor() as i64).clamp(0, cols - 1);
        let row = (((lp.y - pad()) / settings::line_h()).floor() as i64).clamp(0, rows - 1);
        (col as usize, grid.view_base() + row as usize)
    }

    /// The cell under the pointer in *viewport* coordinates (0..cols, 0..rows), which is what the
    /// mouse protocol speaks — unlike `cell_at`, which returns a virtual-buffer row for selection.
    fn viewport_cell_at(&self, event: &NSEvent) -> (usize, usize) {
        let p = unsafe { event.locationInWindow() };
        let lp = self.convertPoint_fromView(p, None);
        let grid = self.ivars().grid.borrow();
        let (cols, rows) = (grid.cols as i64, grid.rows as i64);
        // Clamped, not just cast: a drag can leave the view entirely, and a negative or oversized
        // index would be a panic (which aborts the process under `panic="abort"`) or a bogus report.
        let col = (((lp.x - pad()) / settings::cell_w()).floor() as i64).clamp(0, cols - 1);
        let row = (((lp.y - pad()) / settings::line_h()).floor() as i64).clamp(0, rows - 1);
        (col as usize, row as usize)
    }

    /// Whether this event belongs to the running application rather than to the terminal's own
    /// selection. `motion` asks about a motion event, which only modes 1002/1003 consume.
    ///
    /// Two deliberate escape hatches keep the terminal usable under a mouse-grabbing application:
    /// holding Shift always yields the mouse back for text selection (as in xterm and iTerm2 —
    /// without it there is no way at all to select text in tmux or vim), and a scrolled-back
    /// viewport keeps it too, since the rows on screen then are history the application never drew
    /// and any coordinate we reported for them would name the wrong line.
    fn mouse_owned_by_app(&self, event: &NSEvent, motion: bool) -> bool {
        if self.ivars().ended.get() {
            return false;
        }
        if unsafe { event.modifierFlags() }.contains(NSEventModifierFlags::NSEventModifierFlagShift)
        {
            return false;
        }
        let grid = self.ivars().grid.borrow();
        if grid.view_offset() > 0 {
            return false;
        }
        let mode = grid.mouse_mode();
        if motion {
            mode >= MouseMode::Drag
        } else {
            mode != MouseMode::Off
        }
    }

    /// Write a terminal report to the PTY. Empty input and ended sessions are no-ops.
    fn write_report(&self, bytes: &[u8]) {
        if bytes.is_empty() || self.ivars().ended.get() {
            return;
        }
        self.enqueue(bytes);
    }

    /// Report a button press, returning whether the application took the event. When it did, the
    /// button is remembered so the drag that may follow can name it — AppKit's `mouseDragged:`
    /// does not carry one — and so its release can be matched to it.
    fn report_press(&self, event: &NSEvent, button: MouseButton) -> bool {
        if !self.mouse_owned_by_app(event, false) {
            return false;
        }
        let (col, row) = self.viewport_cell_at(event);
        let bytes = self.ivars().grid.borrow().mouse_report_bytes(
            MouseEvent::Press(button),
            mouse_mods(event),
            col,
            row,
        );
        let mut held = self.ivars().mouse_held.borrow_mut();
        held.retain(|&b| b != button);
        held.push(button);
        drop(held);
        self.ivars().mouse_last_cell.set(Some((col, row)));
        if let Some(b) = bytes {
            self.write_report(&b);
        }
        true
    }

    /// Report the release of `button`, returning whether the application took the event.
    ///
    /// The press being remembered is the whole test: a gesture the application took belongs to it
    /// until the button comes back up, so the release goes out even if ownership has lapsed in the
    /// meantime — Shift pressed part-way through the drag, or a viewport scrolled back. Dropping it
    /// there would leave the application holding a button that was never released, i.e. treating
    /// every later move as a continuation of a drag the user finished long ago. Tracking turned off
    /// mid-gesture is the one case that still sends nothing, and `mouse_report_bytes` handles it.
    fn report_release(&self, event: &NSEvent, button: MouseButton) -> bool {
        let mut held = self.ivars().mouse_held.borrow_mut();
        let taken = held.iter().any(|&b| b == button);
        held.retain(|&b| b != button);
        let empty = held.is_empty();
        drop(held);
        if !taken {
            return false;
        }
        if empty {
            // Nothing is being dragged any more, so the next motion starts its own dedup run.
            self.ivars().mouse_last_cell.set(None);
        }
        let (col, row) = self.viewport_cell_at(event);
        let bytes = self.ivars().grid.borrow().mouse_report_bytes(
            MouseEvent::Release(button),
            mouse_mods(event),
            col,
            row,
        );
        if let Some(b) = bytes {
            self.write_report(&b);
        }
        true
    }

    /// Report a drag, i.e. motion with the remembered button held. Returns whether the application
    /// took the event.
    ///
    /// A remembered button means the press was already taken, so the rest of the gesture is the
    /// application's too — even in mode 1000, which asks for presses but discards motion. Letting
    /// the drag fall through there would extend a selection whose anchor was never set by this
    /// gesture (the press went to the application), i.e. drag from wherever the *previous*
    /// selection started. Under tracking, selecting text is Shift's job; this is also what xterm does.
    ///
    /// A chord reports against the button pressed last, which is the one the user is acting with.
    fn report_drag(&self, event: &NSEvent) -> bool {
        let button = match self.ivars().mouse_held.borrow().last() {
            Some(&b) => b,
            None => return false,
        };
        self.report_motion(event, Some(button));
        true
    }

    /// Report pointer motion, returning whether the application took the event. Reports are
    /// deduplicated by cell: the protocol has no sub-cell resolution, so sending one per pixel of
    /// travel would be pure noise for the application to parse.
    fn report_motion(&self, event: &NSEvent, button: Option<MouseButton>) -> bool {
        if !self.mouse_owned_by_app(event, true) {
            return false;
        }
        let (col, row) = self.viewport_cell_at(event);
        if self.ivars().mouse_last_cell.get() == Some((col, row)) {
            return true; // same cell: taken, but nothing new to say
        }
        self.ivars().mouse_last_cell.set(Some((col, row)));
        let bytes = self.ivars().grid.borrow().mouse_report_bytes(
            MouseEvent::Motion(button),
            mouse_mods(event),
            col,
            row,
        );
        if let Some(b) = bytes {
            self.write_report(&b);
        }
        true
    }

    /// The normalized selection ((start, end), inclusive of both ends); returns None for an empty selection.
    fn selection_range(&self) -> Option<((usize, usize), (usize, usize))> {
        let a = self.ivars().sel_anchor.get()?;
        let h = self.ivars().sel_head.get()?;
        if a == h && !self.ivars().search_selection.get() {
            return None;
        }
        Some(if (a.1, a.0) <= (h.1, h.0) { (a, h) } else { (h, a) })
    }

    /// Selection text (strip trailing whitespace per line, join lines with newlines).
    fn selected_text(&self) -> String {
        let ((sc, sr), (ec, er)) = match self.selection_range() {
            Some(r) => r,
            None => return String::new(),
        };
        let grid = self.ivars().grid.borrow();
        let cols = grid.cols;
        let mut out = String::new();
        for r in sr..=er {
            let c0 = (if r == sr { sc } else { 0 }).min(cols - 1);
            let c1 = (if r == er { ec } else { cols - 1 }).min(cols - 1);
            let mut line = String::new();
            for c in c0..=c1 {
                // Buffer coordinates, so this reads scrolled-away rows too (blank past the end).
                let ch = grid.buf_cell(c, r).ch;
                if ch != '\0' {
                    line.push(ch); // skip wide-char trailer placeholders
                }
            }
            out.push_str(line.trim_end());
            if r != er {
                out.push('\n');
            }
        }
        out
    }

    fn render(&self) {
        let ivars = self.ivars();
        let (cw, lh) = (settings::cell_w(), settings::line_h());
        let font = settings::font();
        let font_bold = settings::font_bold();
        // Fetch the theme once per frame instead of once (or twice) per cell inside eff() —
        // Theme is a ~90-byte Copy struct, so a per-cell fetch adds up over a full grid.
        let t = theme::current();
        let default_bg = t.bg;

        // Whole-window background (the current theme's background color, carrying the opacity
        // setting — see ns_color_bg; everything drawn over it stays opaque).
        unsafe {
            ns_color_bg(default_bg).set();
            NSRectFill(self.bounds());
        }

        let grid = ivars.grid.borrow();
        let (cols, rows) = (grid.cols, grid.rows);

        // Selection highlight: drawn as a background BEFORE the glyphs so the text stays fully
        // opaque (and readable) on top, rather than being dimmed by an overlay.
        // Selection rows are virtual-buffer rows: shift them by the viewport's top row and clip to
        // the visible band, so the highlight rides the text as the scrollback viewport moves.
        if let Some(((sc, sr), (ec, er))) = self.selection_range() {
            unsafe {
                NSColor::colorWithSRGBRed_green_blue_alpha(0.30, 0.45, 0.75, 0.45).set();
            }
            let base = grid.view_base();
            for r in sr.max(base)..=er.min(base + rows - 1) {
                let c0 = (if r == sr { sc } else { 0 }).min(cols - 1);
                let c1 = (if r == er { ec } else { cols - 1 }).min(cols - 1);
                if c0 > c1 {
                    continue;
                }
                let x = pad() + c0 as f64 * cw;
                let width = (c1 - c0 + 1) as f64 * cw;
                unsafe { NSRectFill(rect(x, pad() + (r - base) as f64 * lh, width, lh)) };
            }
        }

        for r in 0..rows {
            let y = pad() + r as f64 * lh;
            let mut c = 0;
            while c < cols {
                // Merge adjacent cells starting at c with identical attributes into a single run.
                let start = c;
                let a0 = eff(grid.view_cell(start, r), &t);
                c += 1;
                while c < cols && eff(grid.view_cell(c, r), &t) == a0 {
                    c += 1;
                }
                let (fg, bg, flags) = a0;

                // Wide-char trailer run: the lead cell's glyph and its extended background/underline
                // already cover this column. Skip it entirely — painting its background here would
                // overwrite the right half of the wide glyph drawn by the lead cell.
                if flags & WIDE_TRAILER != 0 {
                    continue;
                }

                let run_x = pad() + start as f64 * cw;
                // A wide lead char is always the last cell of its run (its trailer has distinct attrs),
                // so if the cell just past the run is a trailer, extend the fill by one column to cover it.
                let trailing = c < cols && grid.view_cell(c, r).flags & WIDE_TRAILER != 0;
                let run_w = (c - start) as f64 * cw + if trailing { cw } else { 0.0 };

                // Background: only fill non-default backgrounds (the default background is already covered by the whole-window background).
                if bg != default_bg {
                    unsafe {
                        ns_color(bg).set();
                        NSRectFill(rect(run_x, y, run_w, lh));
                    }
                }

                // Text: a run of pure whitespace need not draw glyphs. Wide-char trailer cells hold
                // '\0' (the lead cell's glyph already spans both columns) — filter them out. The run
                // always breaks at a wide char (its trailer carries WIDE_TRAILER, a distinct attr set),
                // so each wide glyph is drawn on its own, centered in its two-column slot.
                let mut text: String = (start..c)
                    .map(|i| grid.view_cell(i, r).ch)
                    .filter(|&ch| ch != '\0')
                    .collect();
                if !text.trim().is_empty() {
                    let font = if flags & BOLD != 0 { &font_bold } else { &font };
                    let color = ns_color(fg);
                    // The wide lead is the run's last cell: split it off so the narrow cells before it
                    // keep their grid positions and the wide glyph gets its own centered placement.
                    // Checked against the char itself: a narrow char printed over a wide lead leaves the
                    // old trailer behind (Grid::print doesn't clear it), and must keep its own cell.
                    let wide = if trailing && text.chars().last().is_some_and(|ch| char_width(ch) == 2) {
                        text.pop()
                    } else {
                        None
                    };
                    if !text.is_empty() {
                        let attrs = grid_attrs(font, Some(&color));
                        let ns = NSString::from_str(&text);
                        unsafe { ns.drawAtPoint_withAttributes(NSPoint::new(run_x, y + LINE_GAP / 2.0), Some(&attrs)) };
                    }
                    if let Some(ch) = wide {
                        let attrs = make_attrs(font, Some(&color));
                        draw_wide(ch, pad() + (c - 1) as f64 * cw, y, cw, &attrs);
                    }
                }

                // Underline: fill a 1pt foreground-color line at the bottom of the run (avoids the NSNumber attribute).
                if flags & UNDERLINE != 0 {
                    unsafe {
                        ns_color(fg).set();
                        NSRectFill(rect(run_x, y + lh - 1.0, run_w, 1.0));
                    }
                }
            }
        }


        // Cursor. A block is inverse video: fill the cell with the character's foreground color and
        // redraw the character in its background color. A bar or an underline is a thin slice at
        // the cell's leading/bottom edge instead, drawn over the character, which stays as it was.
        // Hidden while scrolled back into the scrollback: the cursor lives on the live screen, and
        // painting it at the same row of a history viewport would mark an unrelated line.
        if grid.cursor_visible() && grid.view_offset() == 0 && settings::cursor_phase_on() {
            let (cc, cr) = grid.cursor;
            if cc < cols && cr < rows {
                let x = pad() + cc as f64 * cw;
                let y = pad() + cr as f64 * lh;
                let cell = grid.view_cell(cc, cr);
                let (fg, bg, _) = eff(cell, &t);
                // A wide glyph occupies two columns; the cursor covers both.
                let cur_w = if char_width(cell.ch) == 2 { 2.0 * cw } else { cw };
                match settings::cursor_shape() {
                    settings::CursorShape::Block => {
                        unsafe {
                            ns_color(fg).set();
                            NSRectFill(rect(x, y, cur_w, lh));
                        }
                        if cell.ch != ' ' && cell.flags & WIDE_TRAILER == 0 {
                            let color = ns_color(bg);
                            let face = if cell.flags & BOLD != 0 { &font_bold } else { &font };
                            if cur_w > cw {
                                let attrs = make_attrs(face, Some(&color));
                                draw_wide(cell.ch, x, y, cw, &attrs);
                            } else {
                                let attrs = grid_attrs(face, Some(&color));
                                let ns = NSString::from_str(&cell.ch.to_string());
                                unsafe { ns.drawAtPoint_withAttributes(NSPoint::new(x, y + LINE_GAP / 2.0), Some(&attrs)) };
                            }
                        }
                    }
                    // The view is flipped, so the cell's bottom edge is its largest y.
                    settings::CursorShape::Bar => unsafe {
                        ns_color(fg).set();
                        NSRectFill(rect(x, y, CARET_W, lh));
                    },
                    settings::CursorShape::Underline => unsafe {
                        ns_color(fg).set();
                        NSRectFill(rect(x, y + lh - CARET_W, cur_w, CARET_W));
                    },
                }
            }
        }

        // IME preedit: draw the in-progress composition inline at the cursor, underlined, on top of
        // the grid (and the cursor block). Distinct RefCell from `grid`, so this borrow is independent.
        let marked = ivars.marked_text.borrow();
        if !marked.is_empty() && grid.view_offset() == 0 {
            let (cc, cr) = grid.cursor;
            if cc < cols && cr < rows {
                let x = pad() + cc as f64 * cw;
                let y = pad() + cr as f64 * lh;
                let color = ns_color(t.fg);
                let attrs = make_attrs(&font, Some(&color));
                let ns = NSString::from_str(&marked);
                // The preedit is drawn as one string at its natural width (not on the grid), so size
                // the background and underline by that — a char count × cw undercounts CJK, whose
                // glyphs are ~1em against a ~0.6em cell. Clamped to the row's remaining cells.
                let w = unsafe { ns.sizeWithAttributes(Some(&attrs)).width }.min((cols - cc) as f64 * cw);
                unsafe {
                    // Opaque background so the preedit stays readable over whatever was underneath.
                    ns_color(default_bg).set();
                    NSRectFill(rect(x, y, w, lh));
                    ns.drawAtPoint_withAttributes(NSPoint::new(x, y + LINE_GAP / 2.0), Some(&attrs));
                    // Underline marks the run as composing (not yet committed) text.
                    ns_color(t.fg).set();
                    NSRectFill(rect(x, y + lh - 1.0, w, 1.0));
                }
            }
        }
    }
}

/// Draw a wide (two-column) glyph centered in its slot starting at `x`. CJK comes from a fallback
/// font whose glyphs are ~1em wide, while two cells of a 0.6em monospace font are 1.2em; drawn
/// left-aligned, all of that slack lands to the right of every character and a line of CJK reads as
/// letter-spaced. A glyph wider than the slot (some emoji) stays left-aligned rather than spilling
/// into the previous cell.
fn draw_wide(ch: char, x: f64, y: f64, cw: f64, attrs: &NSMutableDictionary<NSString, AnyObject>) {
    let ns = NSString::from_str(ch.encode_utf8(&mut [0; 4]));
    unsafe {
        let gw = ns.sizeWithAttributes(Some(attrs)).width;
        let dx = ((2.0 * cw - gw) / 2.0).max(0.0);
        ns.drawAtPoint_withAttributes(NSPoint::new(x + dx, y + LINE_GAP / 2.0), Some(attrs));
    }
}

/// Compute a cell's effective colors: apply the given theme, resolve the palette, and apply
/// inverse video. `t` is fetched once per frame by the caller, not once per cell.
fn eff(cell: &tabt_core::Cell, t: &Theme) -> (Rgb, Rgb, u8) {
    let bold = cell.flags & BOLD != 0;

    let (mut fg, mut bg) = if t.mono {
        // Monochrome phosphor screen: ignore SGR colors, always use the phosphor color; bold is slightly brightened.
        let base = if bold { brighten(t.fg) } else { t.fg };
        (base, t.bg)
    } else {
        (resolve(cell.fg, t.fg, bold, t), resolve(cell.bg, t.bg, false, t))
    };

    if cell.flags & tabt_core::INVERSE != 0 {
        std::mem::swap(&mut fg, &mut bg);
    }
    (fg, bg, cell.flags)
}

/// Brighten by one step (how bold is rendered under a monochrome theme).
fn brighten((r, g, b): Rgb) -> Rgb {
    ((r * 1.3).min(1.0), (g * 1.3).min(1.0), (b * 1.3).min(1.0))
}

/// Color → normalized RGB. Bold promotes dark colors 0-7 to bright colors 8-15 (classic terminal behavior).
fn resolve(color: Color, default: Rgb, bold: bool, t: &Theme) -> Rgb {
    match color {
        Color::Default => default,
        Color::Rgb(r, g, b) => (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0),
        Color::Indexed(n) => {
            let n = if bold && n < 8 { n + 8 } else { n };
            let (r, g, b) = palette(n, t);
            (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0)
        }
    }
}

/// xterm 256-color palette: 0-15 use the theme's 16 colors, 16-231 are the 6×6×6 color cube, 232-255 are grayscale.
fn palette(n: u8, t: &Theme) -> (u8, u8, u8) {
    match n {
        0..=15 => t.palette[n as usize],
        16..=231 => {
            let i = n - 16;
            let step = |v: u8| if v == 0 { 0u8 } else { 55 + 40 * v };
            (step(i / 36), step((i / 6) % 6), step(i % 6))
        }
        _ => {
            let v = 8 + (n - 232) * 10;
            (v, v, v)
        }
    }
}

pub(crate) fn ns_color(rgb: Rgb) -> Retained<NSColor> {
    unsafe { NSColor::colorWithSRGBRed_green_blue_alpha(rgb.0, rgb.1, rgb.2, 1.0) }
}

/// The same color carrying the window-opacity setting — for **background fills only**: the
/// terminal's default background, the header/placeholder behind it, the sidebar card and the
/// window's own color. Everything drawn on top (glyphs, the card hairline, a cell's explicit SGR
/// background) keeps [`ns_color`] and stays opaque, which is what keeps a translucent window
/// readable. `AppController::sync_window_chrome` also flips `setOpaque:` to match.
pub(crate) fn ns_color_bg(rgb: Rgb) -> Retained<NSColor> {
    unsafe { NSColor::colorWithSRGBRed_green_blue_alpha(rgb.0, rgb.1, rgb.2, settings::opacity()) }
}

/// Extract the plain string from an `insertText:`/`setMarkedText:` argument, which AppKit hands over
/// as `id` — either an `NSString` or an `NSAttributedString`.
fn ns_input_string(string: &AnyObject) -> String {
    unsafe {
        let is_attributed: bool = msg_send![string, isKindOfClass: NSAttributedString::class()];
        if is_attributed {
            let attr: &NSAttributedString = &*(string as *const AnyObject as *const NSAttributedString);
            attr.string().to_string()
        } else {
            let ns: &NSString = &*(string as *const AnyObject as *const NSString);
            ns.to_string()
        }
    }
}

pub(crate) fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

/// Whether the system has that SF Symbol at all.
///
/// The symbol set grows with the OS and this app targets macOS 12, so a name from a later set
/// resolves to nil and [`draw_symbol`] then draws *nothing* — an icon that is simply absent, which
/// is the one failure mode here that does not look like a failure. Callers that want a newer glyph
/// ask this once and keep the answer (see `sidebar::tab_symbols`).
pub(crate) fn symbol_available(name: &str) -> bool {
    unsafe {
        NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), None)
            .is_some()
    }
}

/// An SF Symbol at `pt`, tinted hierarchically to `color`. `None` when the symbol is missing —
/// see [`symbol_available`] for why that is the failure mode worth having.
///
/// Stays a **vector** image: the configuration is applied to the symbol itself rather than
/// rasterized into a bitmap, so it draws crisply at whatever scale it lands on and, when it is
/// handed to AppKit (a menu item's image), is sized by the recipient rather than clipped to a box
/// chosen here.
pub(crate) fn symbol_image(name: &str, pt: f64, color: Rgb) -> Option<Retained<NSImage>> {
    unsafe {
        let img = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str(name),
            None,
        )?;
        let color_cfg =
            NSImageSymbolConfiguration::configurationWithHierarchicalColor(&ns_color(color));
        let size_cfg = NSImageSymbolConfiguration::configurationWithPointSize_weight_scale(
            pt,
            NSFontWeightRegular,
            NSImageSymbolScale::Medium,
        );
        // Merge the weight/size and coloring configurations.
        let cfg = size_cfg.configurationByApplyingConfiguration(&color_cfg);
        Some(img.imageWithSymbolConfiguration(&cfg).unwrap_or(img))
    }
}

/// Draw an SF Symbol icon inside `rect` (colored hierarchically by `color`). Silently skipped when the symbol is missing.
/// Uniformly sets point size from the rect height + Regular weight + Medium scale, making the icon as
/// crisp and consistent as a system control (rendered the same way as the title bar's sidebar.left).
pub(crate) fn draw_symbol(name: &str, rect: NSRect, color: Rgb) {
    unsafe {
        if let Some(colored) = symbol_image(name, rect.size.height * 0.92, color) {
            // Draw centered at the symbol's own size to avoid drawInRect stretching (e.g. "⋯" squashed into a vertical ellipse).
            let sz = colored.size();
            // …but snapped to whole points. A symbol's natural size is fractional, so centering it
            // inside an even-sized box lands the origin off the pixel grid, and these are hairline
            // glyphs: every 1pt stroke then straddles two pixels and the whole icon renders as a
            // soft gray smudge rather than a line. Rounding the size too keeps the far edge on the
            // grid as well — it is a sub-point adjustment, not the stretching the note above warns
            // about, which was a symbol forced into a box of the wrong aspect.
            let dst = NSRect::new(
                NSPoint::new(
                    (rect.origin.x + (rect.size.width - sz.width) / 2.0).round(),
                    (rect.origin.y + (rect.size.height - sz.height) / 2.0).round(),
                ),
                NSSize::new(sz.width.round(), sz.height.round()),
            );
            colored.drawInRect(dst);
        }
    }
}

/// Measure the width/height of a single monospace-font character, used to convert the window content size into cols/rows.
pub fn cell_metrics(font: &Retained<NSFont>) -> (f64, f64) {
    let attrs = grid_attrs(font, None);
    let sz = unsafe { NSString::from_str("M").sizeWithAttributes(Some(&attrs)) };
    (sz.width, sz.height.ceil() + LINE_GAP)
}

/// Measure and draw single-column runs with identical tracking. Keep fractional
/// advances so a long run ends at the same column even when split by ANSI colors.
/// Wide glyphs are positioned individually and retain their natural width.
pub(crate) fn grid_attrs(
    font: &Retained<NSFont>,
    fg: Option<&Retained<NSColor>>,
) -> Retained<NSMutableDictionary<NSString, AnyObject>> {
    let mut attrs = make_attrs(font, fg);
    unsafe {
        let kern = NSNumber::numberWithDouble(-0.02 * font.pointSize());
        let value = Retained::cast::<AnyObject>(kern);
        attrs.setObject_forKey(&value, ProtocolObject::from_ref(NSKernAttributeName));
    }
    attrs
}

/// Build an NSString drawing-attributes dictionary: font required, foreground color optional.
/// AnyObject does not satisfy `from_slice`'s IsRetainable constraint, so use the raw setObject:forKey:.
pub(crate) fn make_attrs(
    font: &Retained<NSFont>,
    fg: Option<&Retained<NSColor>>,
) -> Retained<NSMutableDictionary<NSString, AnyObject>> {
    let mut dict = NSMutableDictionary::<NSString, AnyObject>::new();
    let font_any = unsafe { Retained::cast::<AnyObject>(font.clone()) };
    unsafe {
        dict.setObject_forKey(&font_any, ProtocolObject::from_ref(NSFontAttributeName));
    }
    if let Some(fg) = fg {
        let fg_any = unsafe { Retained::cast::<AnyObject>(fg.clone()) };
        unsafe {
            dict.setObject_forKey(&fg_any, ProtocolObject::from_ref(NSForegroundColorAttributeName));
        }
    }
    dict
}

/// Fill a rounded rectangle.
pub(crate) fn round_fill(r: NSRect, radius: f64, color: &NSColor) {
    unsafe {
        color.set();
        let p = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, radius, radius);
        p.fill();
    }
}

/// Stroke a rounded rectangle.
pub(crate) fn round_stroke(r: NSRect, radius: f64, width: f64, color: &NSColor) {
    unsafe {
        color.set();
        let p = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, radius, radius);
        p.setLineWidth(width);
        p.stroke();
    }
}

/// Draw a single line of text truncated with a tail ellipsis (`…`) to fit `rect`'s width.
/// Used for tab/group names so long labels never overflow their row.
pub(crate) fn draw_truncated(text: &str, rect: NSRect, font: &Retained<NSFont>, fg: Rgb) {
    let mut dict = make_attrs(font, Some(&ns_color(fg)));
    unsafe {
        let style = NSMutableParagraphStyle::new();
        style.setLineBreakMode(NSLineBreakMode::NSLineBreakByTruncatingTail);
        let style_any = Retained::cast::<AnyObject>(style);
        dict.setObject_forKey(&style_any, ProtocolObject::from_ref(NSParagraphStyleAttributeName));
        NSString::from_str(text).drawInRect_withAttributes(rect, Some(&dict));
    }
}

mod io;
pub use io::{attach_reader, ReaderToken};

/// Handle on a repeating main-queue timer; cancel it to stop the callbacks (see [`attach_timer`]).
pub struct TimerToken(dispatch::Source);

/// A repeating timer on the main queue, calling `handler(ctx)` every `interval_ms`.
///
/// Deliberately a GCD source rather than an `NSTimer`: the only sensible owner here is
/// `AppController`, which is a plain Rust struct and cannot be an Objective-C target, and making a
/// `TermView` the target instead would have the timer retain a view the controller is supposed to
/// be free to drop when its tab closes. `ctx` must outlive the timer — the caller cancels it
/// through the returned token.
pub fn attach_timer(interval_ms: u64, ctx: *mut c_void, handler: extern "C" fn(*mut c_void)) -> TimerToken {
    unsafe {
        let queue: dispatch::Queue = &dispatch::_dispatch_main_q as *const _ as *mut _;
        let ty: dispatch::SourceType = &dispatch::_dispatch_source_type_timer;
        let src = dispatch::dispatch_source_create(ty, 0, 0, queue);
        let ns = interval_ms as i64 * 1_000_000;
        let start = dispatch::dispatch_time(dispatch::TIME_NOW, ns);
        // A generous leeway: blinking a cursor is the least urgent thing the app does, and it lets
        // the system coalesce the wakeup with others rather than spinning the CPU on its own.
        dispatch::dispatch_source_set_timer(src, start, ns as u64, (ns / 10) as u64);
        dispatch::dispatch_set_context(src, ctx);
        dispatch::dispatch_source_set_event_handler_f(src, handler);
        dispatch::dispatch_resume(src);
        TimerToken(src)
    }
}

thread_local! {
    static PRESSURE: Cell<usize> = const { Cell::new(1) };
}

pub fn history_pool() -> usize {
    PRESSURE.with(|level| match level.get() {
        4 => 64,
        2 => 192,
        _ => 512,
    }) * 1024
        * 1024
}

pub fn monitor_pressure() -> TimerToken {
    extern "C" fn update(ctx: *mut c_void) {
        let flags = unsafe { dispatch::dispatch_source_get_data(ctx.cast()) };
        PRESSURE.with(|level| {
            level.set(if flags & 4 != 0 {
                4
            } else if flags & 2 != 0 {
                2
            } else {
                1
            })
        });
    }
    unsafe {
        let queue = &dispatch::_dispatch_main_q as *const _ as *mut _;
        let src = dispatch::dispatch_source_create(
            &dispatch::_dispatch_source_type_memorypressure,
            0,
            1 | 2 | 4,
            queue,
        );
        dispatch::dispatch_set_context(src, src.cast());
        dispatch::dispatch_source_set_event_handler_f(src, update);
        dispatch::dispatch_resume(src);
        TimerToken(src)
    }
}

impl Drop for TimerToken {
    fn drop(&mut self) {
        unsafe {
            dispatch::dispatch_source_cancel(self.0);
            dispatch::dispatch_release(self.0);
        }
    }
}

/// Minimal libdispatch bindings: declare only the few symbols needed to attach a READ dispatch source.
/// Follows this project's "use raw FFI rather than add a dependency" style.
pub(crate) mod dispatch {
    use std::ffi::c_void;

    /// Opaque dispatch object; we only take its address, never read it by value.
    #[repr(C)]
    pub struct Object {
        _private: [u8; 0],
    }
    pub type Source = *mut Object;
    pub type Queue = *mut Object;
    pub type SourceType = *const Object;
    pub type FunctionT = extern "C" fn(*mut c_void);

    /// `DISPATCH_TIME_NOW`, the base `dispatch_time` offsets are measured from.
    pub const TIME_NOW: u64 = 0;

    extern "C" {
        pub static _dispatch_source_type_memorypressure: Object;
        pub fn dispatch_source_get_data(source: Source) -> usize;
        pub static _dispatch_source_type_write: Object;
        pub fn dispatch_source_set_cancel_handler_f(source: Source, handler: FunctionT);
        pub fn dispatch_release(source: Source);
        pub fn dispatch_suspend(source: Source);
        pub static _dispatch_source_type_read: Object;
        pub static _dispatch_source_type_timer: Object;
        pub static _dispatch_main_q: Object;
        pub fn dispatch_time(when: u64, delta: i64) -> u64;
        pub fn dispatch_source_set_timer(source: Source, start: u64, interval: u64, leeway: u64);
        pub fn dispatch_source_create(
            type_: SourceType,
            handle: usize,
            mask: usize,
            queue: Queue,
        ) -> Source;
        pub fn dispatch_set_context(object: Source, context: *mut c_void);
        pub fn dispatch_source_set_event_handler_f(source: Source, handler: FunctionT);
        pub fn dispatch_resume(object: Source);
        pub fn dispatch_source_cancel(source: Source);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_runs_stay_on_grid_with_vertical_clearance() {
        objc2::rc::autoreleasepool(|_| {
            for size in [10.0, 13.0, 18.0, 24.0] {
                let font = unsafe {
                    NSFont::fontWithName_size(&NSString::from_str("Menlo"), size).unwrap()
                };
                let (cw, lh) = cell_metrics(&font);
                let natural = make_attrs(&font, None);
                let attrs = grid_attrs(&font, None);
                let sample = "Mg_09|[]".repeat(20);
                let line = NSString::from_str(&sample);
                let original = unsafe { line.sizeWithAttributes(Some(&natural)) };
                let drawn = unsafe { line.sizeWithAttributes(Some(&attrs)) };
                assert!(drawn.width < original.width);
                assert!((drawn.width - cw * sample.len() as f64).abs() < 0.01);
                for text in ["Ågj_", "\u{4e2d}\u{6587}"] {
                    let glyph = unsafe { NSString::from_str(text).sizeWithAttributes(Some(&natural)) };
                    assert!(lh >= glyph.height + 2.0);
                }
            }
        });
    }
}

// Cocoa search ranges count UTF-16 code units. Terminal selections count physical columns.
fn match_columns(grid: &Grid, row: usize, start: usize, len: usize) -> (usize,usize) {
    let mut units = 0;
    let mut first = None;
    for col in 0..grid.cols {
        let c = grid.buf_cell(col,row).ch;
        if c == '\0' { continue; }
        if units >= start + len { return (first.unwrap_or(0), col.saturating_sub(1)); }
        if units == start { first = Some(col); }
        units += c.len_utf16();
    }
    (first.unwrap_or(0),grid.cols-1)
}

#[cfg(test)]
mod search_tests {
    use super::*;
    #[test]
    fn cocoa_ranges_locate_wide_characters_in_terminal_cells() {
        let mut grid=Grid::new(20,3);
        grid.feed("a\u{754c}\u{9762}bc".as_bytes());
        assert_eq!(match_columns(&grid,0,1,2),(1,4));
        assert_eq!(match_columns(&grid,0,3,1),(5,5));
    }
}
