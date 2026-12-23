//! Sidebar: self-drawn group + tab list.
//!
//! A custom NSView that draws group titles and tab rows itself, and handles clicks and drags itself:
//!   - two fixed action rows for creating sessions and groups;
//!   - one ordered list of sessions and groups: a group has a title row with its tabs listed
//!     indented below, and a session that belongs to no group sits in the same list beside it.
//!     Click a tab to switch; drag a tab to reorder it or move it between groups, and drag a group
//!     title to move the whole group — including in between two loose sessions.
//! All actions are forwarded to [`AppController`](crate::app::AppController). The view only takes
//! keyboard focus while its search box or an in-place rename box is active (see `acceptsFirstResponder`);
//! the rest of the time focus stays on the terminal, and a click outside the box hands it straight back.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{declare_class, msg_send, msg_send_id, mutability, sel, ClassType, DeclaredClass};
use objc2_app_kit::{
    NSColor, NSEvent, NSEventModifierFlags, NSFont, NSFontWeightSemibold,
    NSGraphicsContext, NSMenu, NSMenuItem, NSPasteboard, NSPasteboardTypeString,
    NSRectClip, NSRectFill, NSStringDrawing, NSTrackingArea, NSTrackingAreaOptions, NSView,
};
use objc2_foundation::{MainThreadMarker, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};

use crate::app::{AppController, DropAt, ItemSnap, Snapshot, TabSnap, TopItem};
use crate::agent::Status;
use crate::card::CARD_INSET;
use crate::config;
use crate::header::HEADER_H;
use crate::theme;
use crate::view::{self, draw_symbol, draw_truncated, make_attrs, ns_color, rect, round_fill, round_stroke, TimerToken};

/// Default sidebar width; `MIN_SIDEBAR_W`..`MAX_SIDEBAR_W` bound the divider drag. These mirror the
/// system sidebar metrics a `NavigationSplitView` asks for (`columnWidth(min: 200, ideal: 240)`).
pub const SIDEBAR_W: f64 = 240.0;
pub const MIN_SIDEBAR_W: f64 = 200.0;
pub const MAX_SIDEBAR_W: f64 = 480.0;
const PAGE_SIZE: usize = 15;
const ROW_H: f64 = 32.0; // session/settings row (per design spec)
const SECTION_H: f64 = 24.0; // the "Sessions" label above the list
const SEARCH_H: f64 = 28.0;
/// Room reserved inside the search box's right edge for the "esc" hint, so a long query scrolls
/// under its own clip rather than under the badge.
const ESC_HINT_W: f64 = 24.0;
/// How long the search box takes to unroll or fold away, in seconds. A shade quicker than the
/// sidebar's own slide (`SIDEBAR_ANIM`): that one moves the whole panel, this one moves one row.
const SEARCH_ANIM: f64 = 0.16;
/// Animation tick. ~60 Hz, which is what a 160 ms motion needs to read as motion rather than steps.
const ANIM_MS: u64 = 16;
const PAD: f64 = 14.0; // content left inset
/// Top strip of the card, holding the traffic lights and the collapse toggle. The card's top
/// edge already sits CARD_INSET below the window's, so this is that much shorter than HEADER_H.
const TOP_INSET: f64 = HEADER_H - CARD_INSET;
const HPAD: f64 = 10.0; // row background (selected/hover/search box) inset from the sidebar's left and right edges
/// Selected sessions and the search box have a stronger fill than hovered list rows.
const CHIP_BG: f64 = 0.06;
const CHIP_HOVER: f64 = 0.10;
const ROW_HOVER: f64 = 0.04;
const GAP: f64 = 10.0;
const FROW_H: f64 = 32.0; // bottom settings row (same height as session rows)
const FPAD: f64 = 8.0; // settings row top/bottom margin (symmetric)
/// `group` sentinel for a session that belongs to no group (distinct from the button's usize::MAX).
const UNGROUPED: usize = usize::MAX - 1;
/// Left inset of a session row: one step in at the top level, another inside a group. The step is
/// no longer decoration — with groups and loose sessions in one list, a loose session can sit
/// directly under a group's last one, and the indent is the only thing that says which is which.
const TAB_INDENT: f64 = 16.0;
const GROUP_TAB_INDENT: f64 = 26.0;
/// Left edge of the drag insertion line at the top level; a drop *into* a group indents it by the
/// same step the rows use, so the line says which level it means rather than only where.
const DROP_LINE_X: f64 = 8.0;
/// The band at a group title's top edge that means "above this group" rather than "into it".
/// Deliberately a narrow strip rather than the row's top half: filing a session into a group by
/// dropping it on the title is the gesture that row is mostly for, and this is only the escape
/// hatch for the one position that would otherwise be unreachable — the gap between two adjacent
/// groups, which nothing else on screen leaves a gap for. It applies to a **collapsed** group too,
/// which is the case that has no other way in at all: a collapsed group's sessions are not drawn,
/// so a pair of them are two rows with no droppable row between them.
const GROUP_EDGE_BAND: f64 = 7.0;
/// How many ⌘Z steps the search/rename boxes keep (they hold one short line, so this is plenty).
const UNDO_DEPTH: usize = 64;

/// The session icon's box in a tab row. Wider than the old 14pt terminal glyph because it stands
/// where the status dot used to as well, and it is now the row's one interactive mark.
const ICON_W: f64 = 15.0;
const ICON_H: f64 = 14.0;
/// Diameter of the running pip badged onto a colored session's icon (see `draw_session_icon`).
const PIP: f64 = 6.0;

/// The symbol the session icon draws, resolved once.
///
/// `apple.terminal` is SF Symbols 4 (macOS 13) and this app targets 12, where the lookup returns
/// nil and the icon would simply not draw — so the plain `terminal` stands in there. Asked once
/// and cached: the sidebar repaints on hover and on every keystroke that edits a title.
fn tab_symbol() -> &'static str {
    thread_local! {
        static NAME: &'static str = if view::symbol_available("apple.terminal") {
            "apple.terminal"
        } else {
            "terminal"
        };
    }
    NAME.with(|n| *n)
}

/// Hue of a default-colored session icon while a job is running. Idle and ended take the row's own
/// text tiers instead, so an ordinary session is not colored at all — the green means "working",
/// not "a terminal". A tab with an explicit color of its own keeps that instead, and only the
/// *form* then tracks the state.
///
/// The theme's own green, not a fixed system one: every scheme defines one, so "working" is said in
/// the colors the rest of the window is speaking. Same slot and same lift the picker's Green uses
/// ([`dot_colors`]), so a running session and a tab painted green are the one green.
fn dot_running() -> (f64, f64, f64) {
    let t = theme::current();
    t.on_card(t.vivid(2, 10))
}

// ---- Text hierarchy: derived from the active theme so it stays legible on light and dark themes.
// The primary color is the theme foreground; weaker tiers blend it toward the background.
fn text_primary() -> (f64, f64, f64) {
    theme::current().fg
}
fn text_secondary() -> (f64, f64, f64) {
    let t = theme::current();
    theme::mix(t.fg, t.bg, 0.30)
}
fn text_placeholder() -> (f64, f64, f64) {
    let t = theme::current();
    theme::mix(t.fg, t.bg, 0.55)
}
/// The focus accent — the theme's, not the app's (see [`theme::Theme::accent`]). Used for the ring
/// around a focused input and the selection behind its text, the two marks that say "this box has
/// the keyboard".
fn accent() -> (f64, f64, f64) {
    theme::current().accent()
}
fn text_weakest() -> (f64, f64, f64) {
    let t = theme::current();
    theme::mix(t.fg, t.bg, 0.66)
}
/// Neutral overlay for box fills/hover (an alpha wash of the theme foreground): white-ish on
/// dark themes, dark on light themes — unlike a fixed white wash that vanishes on a light background.
fn overlay(alpha: f64) -> Retained<NSColor> {
    let f = theme::current().fg;
    rgba(f.0, f.1, f.2, alpha)
}

/// The colors a tab can be given. Index 0 = Default (auto: the state's own hue); 1..=8 are explicit
/// colors shown regardless of what the session is doing. Kept in sync with the tab color menu and
/// the per-tab `dot` index persisted in the layout file.
///
/// They are the **theme's** colors, not a fixed set of system ones: a tab marked red on Gruvbox is
/// that scheme's red, so a colored tab belongs to the window it sits in rather than importing
/// another palette into it. Five of the eight are the ANSI 16's own hues, each taken from whichever
/// of its two slots actually carries the color ([`theme::Theme::vivid`]); gray is the palette's
/// bright black, the one neutral that is not already the uncolored default's tone; and the two the
/// ANSI set has no color for are mixed from their neighbours in the theme's own hues — orange
/// between red and yellow, pink between magenta and red. Each is then lifted for the card it is
/// drawn on ([`theme::Theme::on_card`]), or a scheme that puts one at the panel's own luminance
/// would leave that tab looking uncolored.
///
/// The slots are **positional and permanent**: the index is what `layout.conf` stores, so renaming
/// or reordering one silently recolors tabs a user has already marked.
pub fn dot_colors() -> [(&'static str, (f64, f64, f64)); 9] {
    let t = theme::current();
    let (red, yellow, purple) = (t.vivid(1, 9), t.vivid(3, 11), t.vivid(5, 13));
    [
        ("Default", (0.0, 0.0, 0.0)), // sentinel: never drawn directly (see draw_session_icon)
        ("Red", t.on_card(red)),
        ("Orange", t.on_card(theme::mix(red, yellow, 0.5))),
        ("Yellow", t.on_card(yellow)),
        ("Green", t.on_card(t.vivid(2, 10))),
        ("Blue", t.on_card(t.vivid(4, 12))),
        ("Purple", t.on_card(purple)),
        ("Pink", t.on_card(theme::mix(purple, red, 0.5))),
        ("Gray", t.on_card(t.color(8))),
    ]
}

#[derive(Clone, Copy)]
pub enum Navigation {
    Previous,
    Next,
    Attention,
    Number(usize),
}

fn destination(snap: &Snapshot, query: &str, action: Navigation) -> Option<u64> {
    // Include collapsed groups, whose alerts would otherwise be unreachable.
    let tabs: Vec<_> = snap.items.iter().flat_map(|item| match item {
        ItemSnap::Tab(tab) => std::slice::from_ref(tab),
        ItemSnap::Group(group) => group.tabs.as_slice(),
    }).filter(|tab| SidebarView::matches(tab, query)).collect();
    let active = snap.active;
    let n = tabs.len();
    if n == 0 { return None; }
    let current = tabs.iter().position(|t| Some(t.id) == active);
    let next = current.map_or(0, |i| (i + 1) % n);
    let index = match action {
        Navigation::Number(number) => number.checked_sub(1)?,
        Navigation::Next => next,
        Navigation::Previous => (current.unwrap_or(0) + n - 1) % n,
        Navigation::Attention => {
            // Prefer requests for input and notifications to ordinary unread output.
            let mut unread = None;
            for offset in 0..n {
                let tab = tabs[(next + offset) % n];
                if Some(tab.id) == active { continue; }
                if tab.bell || tab.state.attention() { return Some(tab.id); }
                if tab.activity && unread.is_none() { unread = Some(tab.id); }
            }
            return unread;
        }
    };
    tabs.get(index).map(|tab| tab.id)
}

/// Target hit by a single press (Copy, so it fits in a Cell).
#[derive(Clone, Copy, PartialEq)]
enum Press {
    None,
    Search,
    ClearSearch,
    GroupAdd(usize),
    NewTab,
    NewGroup,
    Group(usize),
    Tab(u64, usize),  // (tab id, index of its group)
    GroupMenu(usize), // "⋯" at the right of a group row; click to pop up the group menu
    TabMenu(u64),     // "⋯" at the right of a tab row; click to pop up the tab menu
    TabDot(u64),      // the session icon at the left of a tab row; click to pick its color
    LoadMore,
    TabsLabel,        // session summary and activity center
    StyleMenu,        // bottom style row; click to pop up the color scheme menu
}

impl Press {
    fn scrolls(self) -> bool {
        matches!(self, Self::Group(_) | Self::Tab(..) | Self::TabsLabel | Self::LoadMore)
    }
}

const ACTION_ROWS: [(Press, &str); 2] = [
    (Press::NewTab, "New Session"),
    (Press::NewGroup, "New Group"),
];

/// One top-level item's vertical span in the drawn list: the item itself, its first row's top and
/// its last visible row's bottom. A group covers its title and — while it is open — the sessions
/// under it, so a drag is measured against the block a group actually occupies rather than against
/// its title alone.
struct Span {
    item: TopItem,
    top: f64,
    bottom: f64,
}

/// What a drag draws over the list: a container highlight on the collapsed group the session would
/// go into, or the insertion line, whose left edge says which level it means.
enum DropMark {
    Into { top: f64 },
    Line { y: f64, x: f64 },
}

/// A single laid-out row.
#[derive(Clone)]
struct Row {
    top: f64,
    h: f64,
    indent: f64,
    label: String,
    kind: Press,
    selected: bool,
    collapsed: bool, // only meaningful for group rows: collapsed state
    dot: u8,         // tab rows: status-dot color index (0 = default/auto)
    state: Status, // tab rows: what the session is doing (drives the dot's form)
    activity: bool,      // tab rows: unseen output (brightens the label)
    bell: bool,          // tab rows: unseen BEL (shows a bell glyph)
    /// Group rows: how many sessions the group is hiding. 0 when it is expanded — the rows are
    /// right there to be counted — so this doubles as "should a count be drawn".
    count: usize,
    locked: bool,    // tab rows: whether the tab is locked (protected from close)
}

pub struct SidebarIvars {
    controller: Cell<*const AppController>,
    font: Retained<NSFont>,
    font_small: Retained<NSFont>,   // small font used for the ⌘F / ⌘, shortcut hints
    font_section: Retained<NSFont>, // semibold label font of the "Sessions" / group section rows
    press: Cell<Press>,
    start_y: Cell<f64>,
    cur_x: Cell<f64>, // x of the most recent press (used to pop up menus at the mouse)
    cur_y: Cell<f64>,
    dragging: Cell<bool>,
    session_limit: Cell<usize>,
    scroll: Cell<f64>, // vertical scroll amount of the list area (>=0, pixels the content shifts up)
    // Mouse hover: x/y within the view + whether inside the view (used for row highlight / dual-button split / hover "⋯").
    hover_x: Cell<f64>,
    hover_y: Cell<f64>,
    hovering: Cell<bool>,
    hover_key: Cell<Press>, // last hovered row
    /// The vertical bands of the rows `render` last drew, in its own order: `(top, height, kind)`.
    /// Written once per redraw and read by the hover hit test, which runs per *motion event* — see
    /// [`SidebarView::row_at_cached`] for why the two cannot be the same code path.
    bands: RefCell<Vec<(f64, f64, Press)>>,
    tracking_added: Cell<bool>,
    // Search: query string + whether in search (focused) state.
    query: RefCell<String>,
    searching: Cell<bool>,
    preview: Cell<Option<u64>>,
    unfiltered_scroll: Cell<f64>,
    // How far the search box is unrolled, 0..1. Its own value rather than a function of
    // `searching`, because the two disagree for exactly as long as the animation runs — which is
    // the point: `searching` is where the box is going, this is where it is.
    reveal: Cell<f64>,
    // Runs only while `reveal` is still travelling toward `searching`, and cancels itself on
    // arrival. The context it carries is this view as a raw pointer, so it must not outlive it —
    // the sidebar lives as long as the app, and the timer is far shorter-lived than that.
    anim: RefCell<Option<TimerToken>>,
    // Rename: object being edited (None = not editing) + edit buffer.
    editing: Cell<Option<Editing>>,
    edit_buf: RefCell<String>,
    // Text caret position (char index) for the active input (search query or rename buffer).
    caret: Cell<usize>,
    // Selection anchor (char index) of the active input: the selection spans anchor..caret.
    // None means no selection; the anchor is dropped as soon as the selection collapses.
    sel: Cell<Option<usize>>,
    // ⌘Z/⇧⌘Z history for the active input: (text, caret) snapshots taken before each mutation.
    undo: RefCell<Vec<(String, usize)>>,
    redo: RefCell<Vec<(String, usize)>>,
    // Kind of the previous mutation, so a run of typing (or of deleting) collapses into one undo step.
    last_edit: Cell<EditKind>,
    // Tab id the color-picker menu currently applies to (set when the menu opens).
    dot_target: Cell<u64>,
}

/// What the last text mutation was, used to coalesce undo steps: consecutive mutations of the same
/// kind share one snapshot, so ⌘Z undoes a whole typed word rather than one character.
#[derive(Clone, Copy, PartialEq)]
enum EditKind {
    None,
    Insert,
    Delete,
}

/// The object being renamed in place.
#[derive(Clone, Copy, PartialEq)]
enum Editing {
    Tab(u64),
    Group(usize),
}

impl Editing {
    fn matches(self, row: Press) -> bool {
        match (self, row) {
            (Self::Group(a), Press::Group(b)) => a == b,
            (Self::Tab(a), Press::Tab(b, _)) => a == b,
            _ => false,
        }
    }
}

declare_class!(
    pub struct SidebarView;

    unsafe impl ClassType for SidebarView {
        type Super = NSView;
        type Mutability = mutability::MainThreadOnly;
        const NAME: &'static str = "SidebarView";
    }

    impl DeclaredClass for SidebarView {
        type Ivars = SidebarIvars;
    }

    unsafe impl NSObjectProtocol for SidebarView {}

    unsafe impl SidebarView {
        #[method(isFlipped)]
        fn is_flipped(&self) -> bool {
            true
        }

        #[method(drawRect:)]
        fn draw_rect(&self, _dirty: NSRect) {
            self.render();
        }

        #[method(mouseDown:)]
        fn mouse_down(&self, event: &NSEvent) {
            self.on_down(event);
        }

        #[method(otherMouseDown:)]
        fn other_mouse_down(&self, event: &NSEvent) {
            if unsafe { event.buttonNumber() } != 2 { return; }
            let Some(ctrl) = self.controller() else { return };
            let p = self.convertPoint_fromView(unsafe { event.locationInWindow() }, None);
            let hit = self.row_at(&ctrl.snapshot(), p.y, &self.ivars().query.borrow());
            if let Press::Tab(id, _) = hit {
                ctrl.close_tab_user(id);
            }
        }

        #[method(mouseDragged:)]
        fn mouse_dragged(&self, event: &NSEvent) {
            self.on_drag(event);
        }

        #[method(mouseUp:)]
        fn mouse_up(&self, event: &NSEvent) {
            self.on_up(event);
        }

        #[method(scrollWheel:)]
        fn scroll_wheel(&self, event: &NSEvent) {
            self.on_scroll(event);
        }

        // Right-click: on a group/tab row, pop up the corresponding "more" menu.
        #[method(rightMouseDown:)]
        fn right_mouse_down(&self, event: &NSEvent) {
            self.on_right_down(event);
        }

        // Attach a mouse tracking area covering the visible region (InVisibleRect auto-adapts to size, so add it only once).
        #[method(updateTrackingAreas)]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            if self.ivars().tracking_added.get() {
                return;
            }
            let mtm = MainThreadMarker::new().expect("main thread");
            let opts = NSTrackingAreaOptions::NSTrackingMouseEnteredAndExited
                | NSTrackingAreaOptions::NSTrackingMouseMoved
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
            self.set_hover(event);
        }

        #[method(mouseEntered:)]
        fn mouse_entered(&self, event: &NSEvent) {
            self.set_hover(event);
        }

        #[method(mouseExited:)]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.ivars().hovering.set(false);
            // Forget the cached row, or re-entering onto the same one would look unchanged and skip
            // the redraw that has to bring its hover wash back.
            self.ivars().hover_key.set(Press::None);
            unsafe { self.setNeedsDisplay(true) };
        }

        // Only take over the keyboard in search/rename state; otherwise leave focus to the terminal.
        #[method(acceptsFirstResponder)]
        fn accepts_first_responder(&self) -> bool {
            self.ivars().searching.get() || self.ivars().editing.get().is_some()
        }

        // Click elsewhere (e.g. the terminal) → abandon a rename, but *keep* the search box.
        //
        // The box closes only when the user says so — Esc, ⌘F on an empty box, the magnifier — so a
        // filtered list stays filtered while they work in the terminal. A rename is the opposite:
        // it is a modal edit of one row, and leaving it half-typed on screen with the keyboard
        // somewhere else would be a trap.
        #[method(resignFirstResponder)]
        fn resign_first_responder(&self) -> bool {
            self.ivars().preview.set(None);
            self.ivars().editing.set(None);
            self.ivars().edit_buf.borrow_mut().clear();
            self.reset_input();
            unsafe { self.setNeedsDisplay(true) };
            true
        }

        #[method(keyDown:)]
        fn key_down(&self, event: &NSEvent) {
            self.on_key(event);
        }

        // ---- Group/tab "⋯" menu-item handlers (tag holds the group index or tab id) ----
        #[method(groupNewTab:)]
        fn group_new_tab(&self, item: &NSMenuItem) {
            let gi = unsafe { item.tag() } as usize;
            if let Some(ctrl) = self.controller() {
                ctrl.add_tab_in_group(gi);
            }
        }

        #[method(groupProject:)]
        fn group_project(&self, item: &NSMenuItem) {
            if let Some(ctrl) = self.controller() { ctrl.group_project(unsafe { item.tag() } as usize); }
        }

        #[method(groupRename:)]
        fn group_rename(&self, item: &NSMenuItem) {
            let gi = unsafe { item.tag() } as usize;
            self.start_edit(Editing::Group(gi));
        }

        #[method(groupToggle:)]
        fn group_toggle(&self, item: &NSMenuItem) {
            let gi = unsafe { item.tag() } as usize;
            if let Some(ctrl) = self.controller() {
                ctrl.toggle_group_collapsed(gi);
            }
        }

        #[method(groupDelete:)]
        fn group_delete(&self, item: &NSMenuItem) {
            let gi = unsafe { item.tag() } as usize;
            if let Some(ctrl) = self.controller() {
                ctrl.delete_group(gi);
            }
        }

        #[method(tabRename:)]
        fn tab_rename(&self, item: &NSMenuItem) {
            let id = unsafe { item.tag() } as u64;
            self.start_edit(Editing::Tab(id));
        }

        #[method(tabRevealInFinder:)]
        fn tab_reveal_in_finder(&self, item: &NSMenuItem) {
            let id = unsafe { item.tag() } as u64;
            if let Some(ctrl) = self.controller() {
                ctrl.reveal_in_finder_id(id);
            }
        }

        #[method(tabToggleLock:)]
        fn tab_toggle_lock(&self, item: &NSMenuItem) {
            let id = unsafe { item.tag() } as u64;
            if let Some(ctrl) = self.controller() {
                ctrl.toggle_tab_lock(id);
            }
        }

        #[method(tabClose:)]
        fn tab_close(&self, item: &NSMenuItem) {
            let id = unsafe { item.tag() } as u64;
            if let Some(ctrl) = self.controller() {
                ctrl.close_tab_user(id);
            }
        }

        // Color picked from the status-dot menu: tag = DOT_COLORS index, applied to the pending tab.
        #[method(pickDotColor:)]
        fn pick_dot_color(&self, item: &NSMenuItem) {
            let idx = unsafe { item.tag() } as u8;
            let id = self.ivars().dot_target.get();
            if let Some(ctrl) = self.controller() {
                ctrl.set_tab_dot(id, idx);
            }
        }
    }
);

impl SidebarView {
    pub fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        // 13pt is the macOS sidebar item size; section labels are 11pt semibold beside it.
        let font = unsafe { NSFont::systemFontOfSize(13.0) };
        let font_small = unsafe { NSFont::systemFontOfSize(10.5) };
        let font_section = unsafe { NSFont::systemFontOfSize_weight(11.0, NSFontWeightSemibold) };
        let this = mtm.alloc();
        let this = this.set_ivars(SidebarIvars {
            controller: Cell::new(std::ptr::null()),
            font,
            font_small,
            font_section,
            press: Cell::new(Press::None),
            start_y: Cell::new(0.0),
            cur_x: Cell::new(0.0),
            cur_y: Cell::new(0.0),
            dragging: Cell::new(false),
            session_limit: Cell::new(PAGE_SIZE),
            scroll: Cell::new(0.0),
            hover_x: Cell::new(-1.0),
            hover_y: Cell::new(-1.0),
            hovering: Cell::new(false),
            hover_key: Cell::new(Press::None),
            tracking_added: Cell::new(false),
            query: RefCell::new(String::new()),
            searching: Cell::new(false),
            preview: Cell::new(None),
            unfiltered_scroll: Cell::new(0.0),
            reveal: Cell::new(0.0),
            anim: RefCell::new(None),
            editing: Cell::new(None),
            edit_buf: RefCell::new(String::new()),
            caret: Cell::new(0),
            sel: Cell::new(None),
            undo: RefCell::new(Vec::new()),
            redo: RefCell::new(Vec::new()),
            last_edit: Cell::new(EditKind::None),
            dot_target: Cell::new(0),
            bands: RefCell::new(Vec::new()),
        });
        unsafe { msg_send_id![super(this), initWithFrame: frame] }
    }

    pub fn set_controller(&self, c: *const AppController) {
        self.ivars().controller.set(c);
    }

    fn controller(&self) -> Option<&AppController> {
        let p = self.ivars().controller.get();
        if p.is_null() {
            None
        } else {
            Some(unsafe { &*p })
        }
    }

    /// Track the pointer for context menus, but repaint only when the hovered row changes.
    fn set_hover(&self, event: &NSEvent) {
        let p = self.convertPoint_fromView(unsafe { event.locationInWindow() }, None);
        self.ivars().hover_x.set(p.x);
        self.ivars().hover_y.set(p.y);
        let entered = !self.ivars().hovering.replace(true); // the overlay scrollbar appears on entry
        let key = self.row_at_cached(p.y);
        let moved = self.ivars().hover_key.replace(key) != key;
        if entered || moved {
            unsafe { self.setNeedsDisplay(true) };
        }
    }

    /// The hit test a *motion* event runs: the same rule as [`Self::row_at`], against the bands the
    /// last redraw recorded rather than a freshly laid-out list.
    ///
    /// It has to be the cheap one. AppKit delivers `mouseMoved:` per pixel of travel, and a press
    /// happens once, so what `row_at` does per call — `snapshot()`, which clones every tab's title
    /// and cwd, then `build_rows`, which clones every one of those again into a `Row` — is fine
    /// there and is a sweep's worth of allocation here. It ran *before* the row comparison
    /// that exists to skip the redraw, so the cache saved the painting and paid for the layout
    /// anyway: a fast drag across a window full of sessions cost more than the unconditional
    /// repaint the key was added to avoid.
    ///
    /// Reading a snapshot of the last frame is sound because that frame is what the pointer is over:
    /// the bands are only ever stale between a model change and the redraw it already requested, and
    /// that redraw resolves the hover from the raw pointer position, not from this key. A press
    /// keeps using `row_at` — that one must act on the list as it is now, not as it was drawn.
    fn row_at_cached(&self, y: f64) -> Press {
        let bands = self.ivars().bands.borrow();
        if bands.is_empty() {
            // Nothing drawn yet (a motion event can precede the first redraw). Lay it out the slow
            // way rather than answering None, which would mark the row under the pointer unhovered.
            drop(bands);
            let Some(ctrl) = self.controller() else { return Press::None };
            let query = self.ivars().query.borrow().clone();
            return self.row_at(&ctrl.snapshot(), y, &query);
        }
        self.hit_bands(y, bands.iter().copied())
    }

    /// Resolve a y against laid-out rows: the first band containing it wins, and a *list* row is
    /// skipped when the point is outside the band the list is clipped to — those rows are scrolled
    /// out of sight, and `render` does not draw them either.
    fn hit_bands(&self, y: f64, bands: impl Iterator<Item = (f64, f64, Press)>) -> Press {
        let footer_top = self.bounds().size.height - Self::footer_height();
        let list_top = self.list_top();
        for (top, h, kind) in bands {
            let list_row = kind.scrolls();
            if list_row && (y < list_top || y >= footer_top) {
                continue;
            }
            if y >= top && y < top + h {
                return kind;
            }
        }
        Press::None
    }

    /// The action rows stay above the scrollable session list.
    fn list_top(&self) -> f64 {
        TOP_INSET + self.search_h() + ACTION_ROWS.len() as f64 * ROW_H + GAP
    }

    /// What the search box currently costs the layout: nothing at rest, its full row plus the gap
    /// once open, and everything in between while it animates. Every measurement that used to
    /// assume a permanent row has to ask this instead — off by one row and the list draws into the
    /// clip of the row above it.
    fn search_h(&self) -> f64 {
        (SEARCH_H + GAP) * self.reveal()
    }

    /// The unroll fraction, eased. Smoothstep rather than the raw linear ramp: the box and the
    /// whole list below it move together, and a linear start/stop on that much travel reads as a
    /// jerk at both ends.
    fn reveal(&self) -> f64 {
        let p = self.ivars().reveal.get().clamp(0.0, 1.0);
        p * p * (3.0 - 2.0 * p)
    }

    /// Whether a session matches the search query: by name, or by the directory it is in.
    ///
    /// The directory is worth searching precisely because it is *not* drawn — most sessions are
    /// distinguished by where they are rather than by a name anyone bothered to give them, and
    /// "tabt" should find the one sitting in ~/Code/tabt whatever it happens to be called.
    ///
    /// `q` is already lowercased by the caller, and the empty case short-circuits before either
    /// `to_lowercase` runs, so an unfiltered list allocates nothing here.
    fn matches(t: &TabSnap, q: &str) -> bool {
        q.is_empty() || t.title.to_lowercase().contains(q) || t.cwd.to_lowercase().contains(q)
    }

    /// Build all rows. `scroll` only affects groups/tabs (the list area); search and action rows stay fixed.
    /// A list row's `top` is returned directly as a screen coordinate (scroll already subtracted), so hit testing and dragging need no further conversion.
    fn build_rows(&self, snap: &Snapshot, query: &str, scroll: f64) -> Vec<Row> {
        let limit = &self.ivars().session_limit;
        let page = if query.is_empty() {
            let (visible, more) = Self::page(snap, limit.get());
            limit.set(visible);
            more.then_some(visible)
        } else {
            None
        };
        self.layout_rows(snap, query, scroll, page)
    }

    // Count only expanded sessions. Keyboard navigation can select a later page.
    fn page(snap: &Snapshot, limit: usize) -> (usize, bool) {
        let mut visible = limit;
        let mut total = 0;
        for item in &snap.items {
            let tabs = match item {
                ItemSnap::Tab(t) => std::slice::from_ref(t),
                ItemSnap::Group(g) if !g.collapsed => g.tabs.as_slice(),
                _ => continue,
            };
            for tab in tabs {
                total += 1;
                if snap.active == Some(tab.id) && total > visible {
                    visible = total;
                }
            }
        }
        (visible, total > visible)
    }

    fn layout_rows(&self, snap: &Snapshot, query: &str, scroll: f64, page: Option<usize>) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut y = TOP_INSET;
        // Search box (label holds the current query; drawn specially in render). Only while the
        // search is on — or on its way in or out: at rest the sessions start right under the top
        // strip, and the box is reached through the strip's magnifier or ⌘F.
        //
        // Its `h` is the *visible* height, which is what the drawing clips to and what hit testing
        // uses, so a click during the animation lands on whatever is actually under the pointer.
        let slot = self.search_h();
        if slot > 0.0 {
            rows.push(Row { top: y, h: SEARCH_H * self.reveal(), indent: PAD, label: query.to_string(), kind: Press::Search, selected: false, collapsed: false, dot: 0, locked: false, state: Status::Idle, activity: false, bell: false, count: 0 });
            y += slot;
        }

        for (kind, label) in ACTION_ROWS {
            rows.push(Row {
                top: y, h: ROW_H, indent: TAB_INDENT, label: label.into(), kind,
                selected: false, collapsed: false, dot: 0, locked: false,
                state: Status::Idle, activity: false, bell: false, count: 0,
            });
            y += ROW_H;
        }
        y += GAP;

        // The list's own label. Always drawn, including a search that matches nothing: with groups
        // and loose sessions sharing one ordered list, this is the title of the whole list rather
        // than the header of one half of it — and it stays the anchor a drop can aim at when the
        // list is empty.
        rows.push(Row { top: y - scroll, h: SECTION_H, indent: PAD, label: "Sessions".to_string(), kind: Press::TabsLabel, selected: false, collapsed: false, dot: 0, locked: false, state: Status::Idle, activity: false, bell: false, count: 0 });
        y += SECTION_H;

        let start = rows.len();
        Self::append_sessions(&mut rows, snap, query, y - scroll, page);
        if query.is_empty() {
            let mut running = 0;
            let mut pending = 0;
            for t in snap.items.iter().flat_map(|item| match item {
                ItemSnap::Tab(t) => std::slice::from_ref(t),
                ItemSnap::Group(g) => g.tabs.as_slice(),
            }) {
                if t.bell || t.state.attention() || t.activity { pending += 1; }
                if t.state == Status::Running { running += 1; }
            }
            let header = &mut rows[start - 1];
            header.bell = pending > 0;
            header.label = match (running,pending) {
                (0,0) => "Sessions".into(),
                (r,0) => format!("Sessions · {r} running"),
                (0,p) => format!("Sessions · {p} unread"),
                (r,p) => format!("{r} running · {p} unread"),
            };
        } else {
            let count = rows[start..].iter().filter(|r| matches!(r.kind, Press::Tab(..))).count();
            rows[start - 1].label = if count == 0 { "No matches".into() } else { format!("Results  {count}") };
        }
        rows
    }

    fn append_sessions(rows: &mut Vec<Row>, snap: &Snapshot, query: &str, mut y: f64, page: Option<usize>) {
        let q = query.to_lowercase();
        // One walk of the top level, in its own order: a loose session and a group are peers here,
        // which is what lets a group be dragged in between two sessions.
        let mut shown = 0;
        'items: for item in &snap.items {
            if page == Some(shown) { break; }
            match item {
                ItemSnap::Tab(t) => {
                    if !Self::matches(t, &q) {
                        continue;
                    }
                    shown += 1;
                    let selected = snap.active == Some(t.id);
                    rows.push(Row { top: y, h: ROW_H, indent: TAB_INDENT, label: t.title.clone(), kind: Press::Tab(t.id, UNGROUPED), selected, collapsed: false, dot: t.dot, locked: t.locked, state: t.state, activity: t.activity, bell: t.bell, count: 0 });
                    y += ROW_H;
                }
                ItemSnap::Group(g) => {
                    // Filter: when the query is non-empty, keep only tabs whose title matches, and hide groups with no match.
                    let mut matched = g.tabs.iter().filter(|t| Self::matches(t, &q)).peekable();
                    if !q.is_empty() && matched.peek().is_none() {
                        continue;
                    }
                    // A count only while the group is actually hiding something. During a search its
                    // matches are listed underneath it regardless of collapsed state, so a count there
                    // would contradict what is on screen.
                    let hidden = if g.collapsed && q.is_empty() { g.tabs.len() } else { 0 };
                    rows.push(Row { top: y, h: ROW_H, indent: TAB_INDENT, label: g.name.clone(), kind: Press::Group(g.index), selected: false, collapsed: g.collapsed, dot: 0, locked: false, state: Status::Idle,
                        activity: hidden > 0 && g.tabs.iter().any(|t| t.activity),
                        bell: hidden > 0 && g.tabs.iter().any(|t| t.bell || t.state.attention()),
                        count: hidden });
                    y += ROW_H;
                    // Hide tabs when collapsed and not in search state; while searching, always show matches (to make collapsed tabs findable).
                    if g.collapsed && q.is_empty() {
                        continue;
                    }
                    for t in matched {
                        if page == Some(shown) { break 'items; }
                        shown += 1;
                        let selected = snap.active == Some(t.id);
                        rows.push(Row { top: y, h: ROW_H, indent: GROUP_TAB_INDENT, label: t.title.clone(), kind: Press::Tab(t.id, g.index), selected, collapsed: false, dot: t.dot, locked: t.locked, state: t.state, activity: t.activity, bell: t.bell, count: 0 });
                        y += ROW_H;
                    }
                }
            }
        }
        if page.is_some() {
            rows.push(Row {
                top: y, h: ROW_H, indent: 0.0, label: "Load more".into(),
                kind: Press::LoadMore, selected: false, collapsed: false, dot: 0,
                locked: false, state: Status::Idle, activity: false, bell: false, count: 0,
            });
        }
    }

    /// Height of the bottom settings area (settings row + symmetric top/bottom margins).
    fn footer_height() -> f64 {
        FROW_H + 2.0 * FPAD
    }

    /// Bottom settings row: click to pop up the settings menu (color scheme / font / font size). Top/bottom margins are symmetric.
    fn footer_rows(_snap: &Snapshot, height: f64) -> Vec<Row> {
        let y = (height - Self::footer_height()).max(0.0) + FPAD;
        vec![Row {
            top: y,
            h: FROW_H,
            indent: PAD,
            label: "Settings".to_string(),
            kind: Press::StyleMenu,
            selected: false,
            collapsed: false,
           
            dot: 0,
            locked: false,
            state: Status::Idle,
            activity: false,
            bell: false,
            count: 0,
        }]
    }

    /// Merged rows of the top list + bottom style area (used for drawing and hit testing).
    fn all_rows(&self, snap: &Snapshot, height: f64, query: &str, scroll: f64) -> Vec<Row> {
        let mut rows = self.build_rows(snap, query, scroll);
        rows.extend(Self::footer_rows(snap, height));
        rows
    }

    /// Current scroll amount (reads the ivar).
    fn scroll(&self) -> f64 {
        self.ivars().scroll.get()
    }

    /// Maximum scroll amount when list content exceeds the visible height (0 if content is short).
    fn max_scroll(&self, snap: &Snapshot, query: &str, height: f64) -> f64 {
        let rows = self.build_rows(snap, query, 0.0);
        self.max_scroll_of(&rows, height)
    }

    /// Same computation as `max_scroll`, but from an already-built (unscrolled) row list —
    /// lets `render()` measure and position rows from a single `build_rows` call instead of two.
    fn max_scroll_of(&self, rows: &[Row], height: f64) -> f64 {
        let content_bottom = rows
            .iter()
            .filter(|r| r.kind.scrolls())
            .map(|r| r.top + r.h)
            .fold(self.list_top(), f64::max);
        let footer_top = height - Self::footer_height();
        (content_bottom - footer_top).max(0.0)
    }

    fn render(&self) {
        let ctrl = match self.controller() {
            Some(c) => c,
            None => return,
        };
        let snap = ctrl.snapshot();
        let query = self.ivars().query.borrow().clone();
        let editing = self.ivars().editing.get();
        let (w, h) = (self.bounds().size.width, self.bounds().size.height);
        let footer_top = h - Self::footer_height();
        let list_top = self.list_top();

        // Build the scrollable rows once (unscrolled), derive max_scroll from that same build,
        // then shift positions for the actual scroll offset — avoids cloning every tab/group
        // title a second time via a second build_rows call.
        let mut rows = self.build_rows(&snap, &query, 0.0);
        let max_scroll = self.max_scroll_of(&rows, h);
        let scroll = self.scroll().clamp(0.0, max_scroll);
        self.ivars().scroll.set(scroll);
        if scroll > 0.0 {
            for r in &mut rows {
                if r.kind.scrolls() {
                    r.top -= scroll;
                }
            }
        }
        rows.extend(Self::footer_rows(&snap, h));

        // The list is laid out; hand the hover hit test its geometry. Recorded here, at the one
        // place that has it already, because the alternative is laying it out again per motion
        // event — see `row_at_cached`. Positions only: nothing that would keep a title alive.
        *self.ivars().bands.borrow_mut() = rows.iter().map(|r| (r.top, r.h, r.kind)).collect();

        // No background fill: this view is mounted inside the card (see `card.rs`), whose layer
        // paints the fill, border and shadow — and no separator above the settings row either, the
        // card's own rounded edge having replaced the line that used to mark that seam.

        // Hover hit (don't show hover highlight while dragging, to avoid overlapping the drop line).
        let hovering = self.ivars().hovering.get() && !self.ivars().dragging.get();
        let hy = self.ivars().hover_y.get();
        let hovered = |row: &Row| hovering && hy >= row.top && hy < row.top + row.h
            && (!row.kind.scrolls() || (hy >= list_top && hy < footer_top));

        // The fixed area (search box + action rows + bottom style row) doesn't scroll; draw directly.
        for row in &rows {
            if !row.kind.scrolls() {
                self.draw_row(row, w, &query, editing, hovered(row));
            }
        }

        // The list area (groups/tabs) is clipped to [list_top, footer_top) and drawn scrolled.
        let list_rect = rect(0.0, list_top, w, (footer_top - list_top).max(0.0));
        let ctx = unsafe { NSGraphicsContext::currentContext() };
        if let Some(c) = &ctx {
            unsafe { c.saveGraphicsState() };
        }
        unsafe { NSRectClip(list_rect) };
        for row in &rows {
            if row.kind.scrolls() {
                self.draw_row(row, w, &query, editing, hovered(row));
            }
        }
        // Drop feedback, clipped within the list area so it won't spill into the fixed one. Two
        // shapes, and only ever one of them: a *container* highlight when the drop would put the
        // tab inside a collapsed group, and otherwise the insertion line between two rows. They
        // answer different questions — "into what" versus "between which two" — and a collapsed
        // group has no visible gap for a line to mean anything in.
        if self.ivars().dragging.get() {
            match self.drop_mark(&snap) {
                // Fill only, no outline: the row is already bounded by the rows above and below it,
                // so a ring around it just draws a second edge inside those — and the sidebar's
                // other "this row is the one" marks (selection, hover) are all plain washes too.
                Some(DropMark::Into { top }) => {
                    let a = accent();
                    round_fill(rect(HPAD, top + 1.0, w - 2.0 * HPAD, ROW_H - 2.0), 7.0, &rgba(a.0, a.1, a.2, 0.22));
                }
                // A 2pt bar, the weight the system's own drop indicators use: any heavier and it
                // stops reading as a line and starts reading as a row of its own. Snapped to whole
                // points, since the y it is given is a row top minus the scroll offset and a
                // trackpad leaves that fractional — off the grid, a bar this thin antialiases
                // across three device pixels and looks both thicker and blurrier than it is.
                Some(DropMark::Line { y, x }) => {
                    round_fill(rect(x, y.round() - 1.0, (w - x - DROP_LINE_X).max(0.0), 2.0), 1.0, &overlay(0.7));
                }
                None => {}
            }
        }
        if let Some(c) = &ctx {
            unsafe { c.restoreGraphicsState() };
        }

        // Right-edge scrollbar indicator: hidden by default, shown only while the mouse hovers the sidebar (like the system overlay style).
        if max_scroll > 0.0 && self.ivars().hovering.get() {
            let track_h = footer_top - list_top;
            let content_h = track_h + max_scroll;
            let thumb_h = (track_h * track_h / content_h).max(28.0);
            let thumb_y = list_top + (scroll / max_scroll) * (track_h - thumb_h);
            round_fill(rect(w - 7.0, thumb_y, 3.0, thumb_h), 1.5, &rgba(0.45, 0.45, 0.52, 0.9));
        }
    }

    /// Draw a single row (search box / rename box / button / group / tab / style row).
    fn draw_row(&self, row: &Row, w: f64, query: &str, editing: Option<Editing>, hovered: bool) {
        if let Press::Search = row.kind {
            self.draw_search(row, w, query);
            return;
        }
        // Tab/group being renamed: draw the in-place edit box instead of the normal title.
        let editing_this = match row.kind {
            Press::Tab(id, _) => editing == Some(Editing::Tab(id)),
            Press::Group(gi) => editing == Some(Editing::Group(gi)),
            _ => false,
        };
        if editing_this {
            self.draw_edit(row, w);
            return;
        }

        let inset = rect(HPAD, row.top + 1.0, w - 2.0 * HPAD, row.h - 2.0);
        let vmid = |ih: f64| row.top + (row.h - ih) / 2.0; // vertically center icon/text

        if matches!(row.kind, Press::NewTab | Press::NewGroup) {
            if hovered {
                round_fill(inset, 7.0, &overlay(ROW_HOVER));
            }
            let (symbol, shortcut) = if row.kind == Press::NewTab {
                ("plus", "⌘T")
            } else {
                ("folder.badge.plus", "⇧⌘N")
            };
            let fg = if hovered { text_primary() } else { text_secondary() };
            draw_symbol(symbol, rect(row.indent, vmid(ICON_H), ICON_W, ICON_H), fg);
            let x = row.indent + ICON_W + 8.0;
            draw_truncated(&row.label, rect(x, vmid(16.0), (w - x - 56.0).max(0.0), 18.0), &self.ivars().font, fg);
            self.draw_badge(shortcut, w - HPAD - 8.0, row.top + row.h / 2.0);
            return;
        }

        if row.kind == Press::LoadMore {
            let fg = if hovered { text_secondary() } else { text_placeholder() };
            let attrs = make_attrs(&self.ivars().font_small, Some(&ns_color(fg)));
            let label = NSString::from_str(&row.label);
            unsafe {
                let size = label.sizeWithAttributes(Some(&attrs));
                let point = NSPoint::new(((w - size.width) / 2.0).round(), vmid(size.height).round());
                label.drawAtPoint_withAttributes(point, Some(&attrs));
            }
            return;
        }

        // ---- "Sessions" session-list label (mirrors the group labels, no folder icon) ----
        // Sentence case, not uppercase micro-caps: macOS 13+ sidebar sections read "Favorites",
        // not "FAVORITES".
        if let Press::TabsLabel = row.kind {
            let fg = if hovered { text_secondary() } else { text_placeholder() };
            draw_truncated(&row.label, rect(row.indent, vmid(13.0), (w - 2.0 * PAD - 24.0).max(0.0), 15.0), &self.ivars().font_section, fg);
            draw_symbol(if row.bell { "bell.fill" } else { "bell" },
                rect(w-28.0,vmid(12.0),16.0,12.0), if row.bell { accent() } else { fg });
            return;
        }

        // ---- Group title: section label + system folder icon ----
        if let Press::Group(_) = row.kind {
            if hovered {
                round_fill(inset, 7.0, &overlay(ROW_HOVER));
            }
            let folder = if row.collapsed { "folder.fill" } else { "folder" };
            let icon = rect(row.indent, vmid(12.0), ICON_W, 12.0);
            if row.bell {
                draw_symbol("bell.fill", icon, dot_colors()[3].1);
            } else {
                draw_symbol(folder, icon, if row.activity { dot_colors()[5].1 } else { text_placeholder() });
            }
            let label_x = row.indent + ICON_W + 8.0;
            let trailing = if hovered { 60.0 } else { 40.0 };
            draw_truncated(&row.label, rect(label_x, vmid(13.0), (w - trailing - label_x).max(0.0), 15.0), &self.ivars().font_section, text_placeholder());
            // The "⋯" takes the slot on hover, the same way a session row's lock glyph yields to
            // it: the count is a standing fact and can wait until the pointer leaves.
            if hovered {
                draw_symbol("plus", rect(w - 52.0, vmid(12.0), 16.0, 12.0), text_secondary());
                draw_symbol("ellipsis", rect(w - 28.0, vmid(11.0), 16.0, 11.0), text_placeholder());
            } else if row.count > 0 {
                self.draw_badge(&row.count.to_string(), w - HPAD - 8.0, row.top + row.h / 2.0);
            }
            return;
        }

        // ---- Bottom settings row: gear + Settings + ⌘, badge (8px inset inside the container) ----
        if let Press::StyleMenu = row.kind {
            if hovered {
                round_fill(inset, 7.0, &overlay(ROW_HOVER));
            }
            let ip = 8.0; // inset relative to the hover container (HPAD..w-HPAD)
            let col = text_secondary(); // theme-aligned foreground
            draw_symbol("gearshape", rect(HPAD + ip, vmid(15.0), 15.0, 15.0), col);
            let attrs = make_attrs(&self.ivars().font, Some(&ns_color(col)));
            let ns = NSString::from_str(&row.label);
            unsafe { ns.drawAtPoint_withAttributes(NSPoint::new(HPAD + ip + 22.0, vmid(16.0)), Some(&attrs)) };
            self.draw_badge("⌘,", w - HPAD - ip, row.top + row.h / 2.0);
            return;
        }

        // Keep the keyboard preview distinct from the active terminal.
        if matches!(row.kind, Press::Tab(id, _) if self.ivars().preview.get() == Some(id)) {
            let a = accent();
            round_stroke(inset, 7.0, 1.0, &rgba(a.0, a.1, a.2, 0.65));
        }
        if row.selected {
            round_fill(inset, 7.0, &overlay(if hovered { CHIP_HOVER } else { CHIP_BG }));
        } else if hovered {
            round_fill(inset, 7.0, &overlay(ROW_HOVER));
        }
        // The session icon carries the state; the *label's* tier still depends on selection and
        // nothing else: a row's brightness is a fact about the list, not about the session, and
        // having unseen output raise it left every row that had printed anything sitting at full
        // weight until it was visited — the contrast that says "this is the one you are in" gone
        // until then. The unseen mark is a dot on the right instead (below), which says the same
        // thing without touching the text.
        let fg = if row.selected { text_primary() } else { text_secondary() };
        Self::draw_session_icon(row, fg, vmid(ICON_H));
        // Name truncates with an ellipsis; leaves room for the right-side meta / "⋯".
        let name_x = row.indent + ICON_W + 8.0;
        draw_truncated(&row.label, rect(name_x, vmid(16.0), (w - 40.0 - name_x).max(0.0), 18.0), &self.ivars().font, fg);
        // Right side, in priority order: "⋯" while hovered (so the menu — including Unlock — is
        // reachable on any tab); then a bell, which is an event and outranks the standing facts;
        // then a lock glyph for locked tabs, "⋯" for the selected tab, and nothing at rest.
        if hovered {
            draw_symbol("ellipsis", rect(w - 28.0, vmid(11.0), 16.0, 11.0), text_placeholder());
        } else if row.bell {
            draw_symbol("bell.fill", rect(w - 26.0, vmid(12.0), 12.0, 12.0), fg);
        } else if row.activity {
            // Unseen output: the unread dot every mail client has, and gone the moment the tab is
            // selected. Below the bell, which is an event rather than a standing fact.
            round_fill(rect(w - 23.0, vmid(6.0), 6.0, 6.0), 3.0, &ns_color(text_placeholder()));
        } else if row.locked {
            draw_symbol("lock.fill", rect(w - 26.0, vmid(12.0), 11.0, 12.0), text_placeholder());
        } else if row.selected {
            draw_symbol("ellipsis", rect(w - 28.0, vmid(11.0), 16.0, 11.0), text_placeholder());
        }
    }

    /// The session icon: one glyph carrying what the session is doing *and* the color the user
    /// picked for the tab.
    fn draw_session_icon(row: &Row, fg: theme::Rgb, y: f64) {
        if matches!(row.kind, Press::Tab(id, _) if crate::documents::is_document(id)) {
            draw_symbol("doc.text", rect(row.indent, y, ICON_W, ICON_H), fg);
            return;
        }
        // Index defensively: the color index comes from the on-disk layout file and may be anything.
        let explicit = dot_colors().get(row.dot as usize).filter(|_| row.dot != 0).map(|(_, c)| *c);
        let (symbol, status_color) = match row.state {
            Status::Waiting => ("pause.circle.fill", Some(dot_colors()[3].1)),
            Status::Error => ("exclamationmark.triangle.fill", Some(dot_colors()[1].1)),
            Status::Running => (tab_symbol(), Some(dot_running())),
            Status::Ended => ("xmark.circle", None),
            Status::Idle => (tab_symbol(), None),
        };
        let hue = match (explicit, row.state) {
            (Some(c), Status::Ended) => theme::mix(c, text_placeholder(), 0.45),
            (None, Status::Ended) => text_placeholder(),
            _ => explicit.or(status_color).unwrap_or(fg),
        };
        let icon = rect(row.indent, y, ICON_W, ICON_H);
        draw_symbol(symbol, icon, hue);
        // A custom tab color keeps the glyph. Its corner carries the status color.
        if let (Some(_), Some(color)) = (explicit, status_color) {
            let (bx, by) = (icon.origin.x + ICON_W - PIP + 1.0, y - 1.0);
            // A halo in the card's own surface first: the disc sits on the glyph's top-right
            // stroke (this view is flipped, so `y - 1` is above), and without that gap the two
            // merge into one blob of the tab's color.
            let card = theme::current().card_bg();
            round_fill(rect(bx - 1.0, by - 1.0, PIP + 2.0, PIP + 2.0), (PIP + 2.0) / 2.0, &ns_color(card));
            round_fill(rect(bx, by, PIP, PIP), PIP / 2.0, &ns_color(color));
        }
    }

    /// Shortcut hint: small monospace text right-aligned to `right_x`, vertically centered at `cy` (no background).
    fn draw_badge(&self, text: &str, right_x: f64, cy: f64) {
        let attrs = make_attrs(&self.ivars().font_small, Some(&ns_color(text_weakest())));
        let ns = NSString::from_str(text);
        let tw = unsafe { ns.sizeWithAttributes(Some(&attrs)).width };
        unsafe {
            ns.drawAtPoint_withAttributes(NSPoint::new(right_x - tw, cy - 13.0 / 2.0), Some(&attrs));
        }
    }

    /// The top level as it is currently drawn, in order. `skip` is the item being dragged, left out
    /// so every position is measured against the list as it will be *after* the drag — which is
    /// what the controller does too, moving by detaching and re-inserting.
    fn top_spans(rows: &[Row], skip: Option<TopItem>) -> Vec<Span> {
        let mut spans: Vec<Span> = Vec::new();
        for r in rows {
            match r.kind {
                Press::Group(gi) => spans.push(Span { item: TopItem::Group(gi), top: r.top, bottom: r.top + r.h }),
                Press::Tab(id, g) if g == UNGROUPED => {
                    spans.push(Span { item: TopItem::Tab(id), top: r.top, bottom: r.top + r.h })
                }
                // A session inside a it extends its group's block.
                Press::Tab(..) => {
                    if let Some(last) = spans.last_mut() {
                        last.bottom = r.top + r.h;
                    }
                }
                _ => {}
            }
        }
        spans.retain(|sp| Some(sp.item) != skip);
        spans
    }

    /// The top-level item a drop at `y` would land *before*, or `None` for the end of the list:
    /// the first item whose block the cursor has not yet passed the middle of.
    fn top_anchor(spans: &[Span], y: f64) -> Option<TopItem> {
        spans.iter().find(|sp| sp.top == sp.bottom || y < (sp.top + sp.bottom) / 2.0).map(|sp| sp.item)
    }

    /// The tab inside group `gi` that a drop at `y` would land before (`None` = the group's end),
    /// skipping the dragged session itself so a same-group reorder measures the list without it.
    fn group_anchor(rows: &[Row], gi: usize, y: f64, dragged: u64) -> Option<u64> {
        rows.iter().find_map(|r| match r.kind {
            Press::Tab(tid, g) if g == gi && tid != dragged && (r.h == 0.0 || y < r.top + r.h / 2.0) => Some(tid),
            _ => None,
        })
    }

    /// Where a dragged session would land. Three answers, and the row under the cursor picks
    /// between them:
    ///
    /// - a group's own session rows, or a collapsed group's title, put it **into** that group;
    /// - a group title's [top edge](GROUP_EDGE_BAND) puts it at the top level *above* that group —
    ///   the one position that is otherwise unreachable, since a group's block leaves no gap
    ///   between it and the group below it;
    /// - anything else — a loose session, the list's label, the empty space under the list — puts
    ///   it at the top level, before the item whose middle the cursor has not passed.
    fn tab_drop_target(&self, snap: &Snapshot, dragged: u64) -> DropAt {
        let rows = self.drop_rows(snap);
        Self::drop_at_y(&rows, dragged, self.ivars().cur_y.get())
    }

    // Keep the first hidden items as insertion anchors at the page boundary.
    // They have no hit area and cannot become drop targets themselves.
    fn drop_rows(&self, snap: &Snapshot) -> Vec<Row> {
        let query = self.ivars().query.borrow();
        let mut rows = self.build_rows(snap, &query, self.scroll());
        if rows.last().is_some_and(|r| r.kind == Press::LoadMore) {
            let more = rows.pop().unwrap();
            let all = self.layout_rows(snap, &query, self.scroll(), None);
            let hidden = all.into_iter().skip(rows.len());
            for mut row in hidden {
                let top_level = Self::row_item(&row).is_some();
                row.top = more.top;
                row.h = 0.0;
                rows.push(row);
                if top_level { break; }
            }
        }
        rows
    }

    pub fn incoming_drop(&self, snap: &Snapshot, y: f64) -> DropAt {
        let rows = self.drop_rows(snap);
        let at = if y < 0.0 { DropAt::Top { before: None } }
            else { Self::drop_at_y(&rows, 0, y) };
        if self.ivars().searching.get() { self.exit_search(); }
        at
    }

    fn drop_at_y(rows: &[Row], dragged: u64, y: f64) -> DropAt {
        let hit = rows.iter().find(|r| y >= r.top && y < r.top + r.h);
        match hit.map(|r| (r.kind, r.top)) {
            Some((Press::Group(gi), top)) => {
                if y < top + GROUP_EDGE_BAND {
                    DropAt::Top { before: Some(TopItem::Group(gi)) }
                } else {
                    DropAt::InGroup { gi, before: Self::group_anchor(rows, gi, y, dragged) }
                }
            }
            Some((Press::Tab(_, g), _)) if g != UNGROUPED => {
                DropAt::InGroup { gi: g, before: Self::group_anchor(rows, g, y, dragged) }
            }
            _ => DropAt::Top {
                before: Self::top_anchor(&Self::top_spans(rows, Some(TopItem::Tab(dragged))), y),
            },
        }
    }

    /// Where a dragged group would land: always a top-level position, since groups do not nest.
    fn group_drop_target(&self, snap: &Snapshot, gi: usize) -> Option<TopItem> {
        let rows = self.drop_rows(snap);
        let spans = Self::top_spans(&rows, Some(TopItem::Group(gi)));
        Self::top_anchor(&spans, self.ivars().cur_y.get())
    }

    /// What the drag draws: a container highlight on a collapsed group, or an insertion line.
    ///
    /// They answer different questions — "into what" versus "between which two" — and a collapsed
    /// group has no visible gap for a line to mean anything in. The line carries its own left edge,
    /// because at the same x an insertion at the end of a group and one after that whole group are
    /// the same picture; indented, it says which.
    fn drop_mark(&self, snap: &Snapshot) -> Option<DropMark> {
        if !self.ivars().query.borrow().is_empty()
            || matches!(self.ivars().press.get(), Press::Tab(id, _) if crate::documents::is_document(id)) {
            return None;
        }
        let query = self.ivars().query.borrow().clone();
        let rows = self.drop_rows(snap);
        let list_bottom = rows
            .iter()
            .filter(|r| matches!(r.kind, Press::Group(_) | Press::Tab(..) | Press::TabsLabel))
            .map(|r| r.top + r.h)
            .fold(f64::NEG_INFINITY, f64::max);
        let top_line = |before: Option<TopItem>| {
            let y = match before {
                Some(item) => rows.iter().find(|r| Self::row_item(r) == Some(item)).map(|r| r.top)?,
                None => list_bottom,
            };
            Some(DropMark::Line { y, x: DROP_LINE_X })
        };
        match self.ivars().press.get() {
            Press::Group(gi) => top_line(self.group_drop_target(snap, gi)),
            Press::Tab(dragged, _) => match self.tab_drop_target(snap, dragged) {
                DropAt::Top { before } => top_line(before),
                DropAt::InGroup { gi, before } => {
                    // A collapsed group's sessions are not on screen — except during a search,
                    // which lists its matches underneath it regardless, and there the rows are back
                    // and a line is the honest answer again.
                    let collapsed = rows
                        .iter()
                        .any(|r| matches!(r.kind, Press::Group(g) if g == gi) && r.collapsed && query.is_empty());
                    if collapsed {
                        return rows
                            .iter()
                            .find(|r| matches!(r.kind, Press::Group(g) if g == gi))
                            .map(|r| DropMark::Into { top: r.top });
                    }
                    let x = DROP_LINE_X + (GROUP_TAB_INDENT - TAB_INDENT);
                    let y = match before {
                        Some(bid) => rows.iter().find(|r| matches!(r.kind, Press::Tab(tid, _) if tid == bid)).map(|r| r.top)?,
                        // The end of the which is its title when
                        // it holds nothing yet.
                        None => rows
                            .iter()
                            .filter(|r| Self::row_group(r) == Some(gi))
                            .map(|r| r.top + r.h)
                            .fold(f64::NEG_INFINITY, f64::max),
                    };
                    (y.is_finite()).then_some(DropMark::Line { y, x })
                }
            },
            _ => None,
        }
    }

    /// The top-level item a row *is*: a group title, or a session that belongs to no group. A
    /// group's own session rows are part of its item, not items themselves, so they answer `None`.
    fn row_item(row: &Row) -> Option<TopItem> {
        match row.kind {
            Press::Group(gi) => Some(TopItem::Group(gi)),
            Press::Tab(id, g) if g == UNGROUPED => Some(TopItem::Tab(id)),
            _ => None,
        }
    }

    /// The group a row belongs to: its title row or one of its sessions. `None` for everything else.
    fn row_group(row: &Row) -> Option<usize> {
        match row.kind {
            Press::Group(gi) => Some(gi),
            Press::Tab(_, g) if g != UNGROUPED => Some(g),
            _ => None,
        }
    }

    /// Scroll wheel/trackpad: scroll the list area up/down (clamped to 0..max_scroll).
    fn on_scroll(&self, event: &NSEvent) {
        let snap = match self.controller() {
            Some(c) => c.snapshot(),
            None => return,
        };
        let query = self.ivars().query.borrow().clone();
        let h = self.bounds().size.height;
        let max = self.max_scroll(&snap, &query, h);
        if max <= 0.0 {
            if self.scroll() != 0.0 {
                self.ivars().scroll.set(0.0);
                unsafe { self.setNeedsDisplay(true) };
            }
            return;
        }
        let dy = unsafe { event.scrollingDeltaY() };
        let next = (self.scroll() - dy).clamp(0.0, max);
        if next != self.scroll() {
            self.ivars().scroll.set(next);
            unsafe { self.setNeedsDisplay(true) };
        }
    }

    /// Hit test: which row the y within the view hits (list rows are only valid within the visible area, to avoid mis-hits on scrolled-out rows).
    fn row_at(&self, snap: &Snapshot, y: f64, query: &str) -> Press {
        let rows = self.all_rows(snap, self.bounds().size.height, query, self.scroll());
        self.hit_bands(y, rows.iter().map(|r| (r.top, r.h, r.kind)))
    }

    /// Pop up the "more" menu of the group/tab row at `(x, y)`, anchored at that point.
    /// Returns false when the point hits no group/tab row (nothing is shown).
    fn open_menu_at(&self, snap: &Snapshot, x: f64, y: f64) -> bool {
        let query = self.ivars().query.borrow().clone();
        self.ivars().cur_x.set(x); // so the popup positions at this point
        self.ivars().cur_y.set(y);
        match self.row_at(snap, y, &query) {
            Press::Group(gi) => self.open_group_menu(gi),
            Press::Tab(id, _) => self.open_tab_menu(id),
            _ => return false,
        }
        true
    }

    /// Right-click: on a group/tab row, pop up the corresponding "more" menu (positioned at the mouse).
    fn on_right_down(&self, event: &NSEvent) {
        let snap = match self.controller() {
            Some(c) => c.snapshot(),
            None => return,
        };
        let p = self.convertPoint_fromView(unsafe { event.locationInWindow() }, None);
        self.open_menu_at(&snap, p.x, p.y);
    }

    /// ⌃↩: open a row's "more" menu from the keyboard. The row under the pointer wins (so hover +
    /// shortcut reads as a right-click); with the pointer elsewhere it falls back to the active tab,
    /// expanding its group and scrolling it into view so the menu — and any rename box it opens —
    /// anchors somewhere visible rather than to a clipped coordinate.
    pub fn open_context_menu(&self) {
        let ctrl = match self.controller() {
            Some(c) => c,
            None => return,
        };
        let snap = ctrl.snapshot();
        if self.ivars().hovering.get()
            && self.open_menu_at(&snap, self.ivars().hover_x.get(), self.ivars().hover_y.get())
        {
            return;
        }
        match self.reveal_active_row() {
            Some((active, top)) => {
                self.ivars().cur_x.set(PAD + 30.0);
                self.ivars().cur_y.set(top + ROW_H);
                self.open_tab_menu(active);
            }
            None => {}
        }
    }

    /// ⌘R: rename the active session in place. Unlike ⌃↩ this ignores the pointer — a rename is a
    /// deliberate edit of one thing, and having it land on whatever the mouse happens to rest over
    /// would be a nasty surprise.
    pub fn begin_rename_active(&self) {
        if let Some((active, _)) = self.reveal_active_row() {
            self.start_edit(Editing::Tab(active));
        }
    }

    /// Bring the active tab's row on screen — expanding a collapsed group, scrolling the list, and
    /// flushing the redraw — and return its id with its top in view coordinates.
    ///
    /// Shared by ⌃↩ and ⌘R because both anchor UI to that row (a menu, an edit box) and both would
    /// otherwise anchor to a clipped coordinate. The redraw is flushed rather than merely
    /// invalidated: `popUpMenuPositioning…` runs its own modal loop, so an invalidated view would
    /// still show the pre-scroll rows underneath the menu.
    pub(crate) fn reveal_active_row(&self) -> Option<(u64, f64)> {
        let ctrl = self.controller()?;
        let snap = ctrl.snapshot();
        let active = snap.active?;
        let query = self.ivars().query.borrow().clone();
        // Outside search, a collapsed group hides its tabs entirely: expand it so the active row exists.
        if query.is_empty() {
            let holder = snap.items.iter().find_map(|i| match i {
                ItemSnap::Group(g) if g.collapsed && g.tabs.iter().any(|t| t.id == active) => Some(g.index),
                _ => None,
            });
            if let Some(gi) = holder {
                ctrl.toggle_group_collapsed(gi);
            }
        }
        let snap = ctrl.snapshot();
        let rows = self.build_rows(&snap, &query, 0.0);
        // None = filtered out by the search query.
        let top = rows.iter().find(|r| matches!(r.kind, Press::Tab(id, _) if id == active))?.top;
        let s = self.scroll_into_view(&rows, top);
        unsafe {
            self.setNeedsDisplay(true);
            self.displayIfNeeded();
        }
        Some((active, top - s))
    }

    fn scroll_into_view(&self, rows: &[Row], top: f64) -> f64 {
        let h = self.bounds().size.height;
        let (list_top, footer_top) = (self.list_top(), h - Self::footer_height());
        let mut s = self.scroll();
        if top - s < list_top {
            s = top - list_top;
        }
        if top - s + ROW_H > footer_top {
            s = top + ROW_H - footer_top;
        }
        let s = s.clamp(0.0, self.max_scroll_of(rows, h));
        self.ivars().scroll.set(s);
        s
    }

    pub fn edit_new_group(&self, gi: usize) {
        self.start_edit(Editing::Group(gi));
    }

    // Leaving a filter can hide the edited row inside a group or on a later page.
    fn reveal_edit(&self, ctrl: &AppController, what: Editing) {
        let mut snap = ctrl.snapshot();
        if let Editing::Tab(id) = what {
            let holder = snap.items.iter().find_map(|item| match item {
                ItemSnap::Group(g) if g.collapsed && g.tabs.iter().any(|t| t.id == id) => Some(g.index),
                _ => None,
            });
            if let Some(gi) = holder {
                ctrl.toggle_group_collapsed(gi);
                snap = ctrl.snapshot();
            }
        }
        let rows = self.layout_rows(&snap, "", 0.0, None);
        let Some(index) = rows.iter().position(|row| what.matches(row.kind)) else { return };
        let preceding = rows[..index].iter().filter(|r| matches!(r.kind, Press::Tab(..))).count();
        let limit = &self.ivars().session_limit;
        limit.set(limit.get().max(preceding + 1));
        self.scroll_into_view(&rows, rows[index].top);
    }

    pub fn show_new_session(&self) {
        if self.ivars().searching.get() { self.exit_search(); }
        self.reveal_active_row();
    }

    fn target(row: Press, x: f64, w: f64, filtered: bool) -> Press {
        if x < 0.0 || x >= w { return Press::None; }
        match row {
            Press::Search if filtered && x >= w - HPAD - 30.0 => Press::ClearSearch,
            Press::Group(gi) if x >= w - 32.0 => Press::GroupMenu(gi),
            Press::Group(gi) if x >= w - 56.0 => Press::GroupAdd(gi),
            Press::Tab(id, _) if x >= w - 32.0 => Press::TabMenu(id),
            Press::Tab(id, grp) => {
                let indent = if grp == UNGROUPED { TAB_INDENT } else { GROUP_TAB_INDENT };
                if !crate::documents::is_document(id) && x >= indent - 3.0 && x <= indent + ICON_W + 3.0 {
                    Press::TabDot(id)
                } else { row }
            }
            _ => row,
        }
    }

    fn on_down(&self, event: &NSEvent) {
        let snap = match self.controller() {
            Some(c) => c.snapshot(),
            None => return,
        };
        let p = self.convertPoint_fromView(unsafe { event.locationInWindow() }, None);
        let (x, y) = (p.x, p.y);
        let w = self.bounds().size.width;
        let query = self.ivars().query.borrow().clone();
        let row = self.row_at(&snap, y, &query);
        // A press outside the focused input leaves it: the rename is abandoned, the search box drops
        // back to its resting look. A press inside the box is swallowed so the input keeps focus.
        // Both tests use the raw row hit, before the "⋯"/dot sub-areas below are split out of it.
        if let Some(what) = self.ivars().editing.get() {
            // The rename box covers its whole row, so any press on that row lands inside the box.
            if what.matches(row) {
                self.place_caret(event, x, false);
                self.ivars().press.set(Press::None);
                self.ivars().dragging.set(false);
                return;
            }
            self.cancel_rename();
        }
        let press = Self::target(row, x, w, !query.is_empty());
        self.ivars().press.set(press);
        self.ivars().start_y.set(y);
        self.ivars().cur_x.set(x);
        self.ivars().cur_y.set(y);
        self.ivars().dragging.set(false);
    }

    fn on_drag(&self, event: &NSEvent) {
        let p = self.convertPoint_fromView(unsafe { event.locationInWindow() }, None);
        let vertical = (p.y - self.ivars().start_y.get()).abs() > 4.0;
        let horizontal = (p.x - self.ivars().cur_x.get()).abs() > 5.0;
        let dragging = self.ivars().dragging.get();
        match self.ivars().press.get() {
            Press::Tab(id, _) | Press::TabDot(id) if dragging || horizontal || vertical => {
                // An icon click still opens the color picker. Dragging the icon
                // moves the same session as dragging its title.
                if !dragging && matches!(self.ivars().press.get(), Press::TabDot(_)) {
                    self.ivars().press.set(Press::Tab(id, UNGROUPED));
                }
                if let Some(ctrl) = self.controller() { ctrl.drag_feedback(id); }
            }
            Press::Group(_) if (dragging || vertical) && self.ivars().query.borrow().is_empty() => {}
            _ => return,
        }
        self.ivars().dragging.set(true);
        self.ivars().hover_key.set(Press::None);
        self.ivars().cur_y.set(p.y);
        unsafe { self.setNeedsDisplay(true) };
    }

    fn on_up(&self, event: &NSEvent) {
        let ctrl = match self.controller() {
            Some(c) => c,
            None => return,
        };
        let mut press = self.ivars().press.get();
        let p = self.convertPoint_fromView(unsafe { event.locationInWindow() }, None);
        if !self.ivars().dragging.get() && press != Press::None {
            let query = self.ivars().query.borrow();
            let row = self.row_at(&ctrl.snapshot(), p.y, &query);
            if press != Self::target(row, p.x, self.bounds().size.width, !query.is_empty()) {
                press = Press::None;
            }
        }
        if self.ivars().dragging.get() {
            match press {
                Press::Tab(id, _) => {
                    if !ctrl.finish_drag(id) && !crate::documents::is_document(id)
                        && self.ivars().query.borrow().is_empty() {
                        let at = self.tab_drop_target(&ctrl.snapshot(), id);
                        ctrl.move_tab(id, at);
                    }
                }
                Press::Group(gi) => {
                    // A group lands in the same list its sessions do, so it is placed the same way:
                    // before the top-level item the cursor has not passed the middle of.
                    let snap = ctrl.snapshot();
                    let before = self.group_drop_target(&snap, gi);
                    ctrl.move_group(gi, before);
                }
                _ => {}
            }
        } else {
            match press {
                Press::Search => {
                    self.enter_search();
                    self.place_caret(event, p.x, true);
                }
                Press::ClearSearch => {
                    self.enter_search();
                    let len = self.ivars().query.borrow().chars().count();
                    self.splice(&self.ivars().query, 0, len, "", EditKind::None);
                    self.query_changed(false);
                }
                Press::GroupAdd(gi) => ctrl.add_tab_in_group(gi),
                Press::LoadMore => {
                    let limit = &self.ivars().session_limit;
                    limit.set(limit.get().saturating_add(PAGE_SIZE));
                }
                Press::TabsLabel => ctrl.activity_center(),
                Press::NewTab => ctrl.add_tab_default(),
                Press::NewGroup => ctrl.add_group_default(),
                Press::Tab(id, _) => {
                    // Double-click → rename in place; single click → select, or deselect when it is
                    // already the active tab (the terminal area falls back to the placeholder).
                    if crate::documents::is_document(id) {
                        ctrl.select(id);
                    } else if unsafe { event.clickCount() } >= 2 {
                        self.start_edit(Editing::Tab(id));
                    } else {
                        ctrl.toggle_select(id);
                    }
                }
                Press::Group(gi) => {
                    // Single-click a group title → collapse/expand; double-click → rename in place.
                    // AppKit still delivers the double-click's first press as clickCount 1, so that
                    // press already toggled the group; undo it here so a double-click only renames.
                    let clicks = unsafe { event.clickCount() };
                    if clicks >= 2 {
                        if clicks == 2 {
                            ctrl.toggle_group_collapsed(gi);
                        }
                        self.start_edit(Editing::Group(gi));
                    } else {
                        ctrl.toggle_group_collapsed(gi);
                    }
                }
                Press::GroupMenu(gi) => self.open_group_menu(gi),
                Press::TabMenu(id) => self.open_tab_menu(id),
                Press::TabDot(id) => self.open_dot_menu(id),
                Press::StyleMenu => {
                    if let Some(c) = self.controller() {
                        c.open_settings();
                    }
                }
                _ => {}
            }
        }
        self.ivars().press.set(Press::None);
        self.ivars().dragging.set(false);
        unsafe { self.setNeedsDisplay(true) };
    }

    /// Draw the search box: chip fill + magnifier + placeholder/query + focus ring and caret.
    ///
    /// The filter remains visible when the terminal takes keyboard focus.
    fn draw_search(&self, row: &Row, w: f64, query: &str) {
        // The box is always drawn at its full size and clipped to however much of it is unrolled —
        // it opens like a drawer rather than squashing, which would put the text through a 28-to-0
        // vertical scale on the way past.
        let outer = unsafe { NSGraphicsContext::currentContext() };
        if let Some(c) = &outer {
            unsafe { c.saveGraphicsState() };
        }
        unsafe { NSRectClip(rect(0.0, row.top, w, row.h)) };
        let row = &Row { h: SEARCH_H, ..row.clone() };
        let box_rect = rect(HPAD, row.top, w - 2.0 * HPAD, row.h);
        round_fill(box_rect, 7.0, &overlay(CHIP_BG));
        // The accent ring is what marks the focus: the caret alone is easy to miss on an empty box,
        // and the chip fill is the same one the action buttons below carry.
        //
        // Stroked half a point *inside* the box, because a stroke is centered on its path: on the
        // box's own rect its outer half falls outside, which the reveal clip above then cuts off —
        // the ring loses its top and bottom edges and keeps only the sides.
        //
        // Only while the box actually holds the keyboard: it now stays open after losing focus, and
        // a ring on a box that keystrokes no longer reach would be pointing at the wrong place.
        let focused = self.has_keyboard();
        if focused {
            let a = accent();
            round_stroke(
                rect(box_rect.origin.x + 0.5, box_rect.origin.y + 0.5, box_rect.size.width - 1.0, box_rect.size.height - 1.0),
                6.5,
                1.0,
                &rgba(a.0, a.1, a.2, 0.7),
            );
        }
        // Magnifier SF icon on the left.
        draw_symbol("magnifyingglass", rect(HPAD + 9.0, row.top + (row.h - 13.0) / 2.0, 13.0, 13.0), text_placeholder());
        let text_x = HPAD + 27.0;
        let (text, color) = if query.is_empty() {
            ("Name or directory".to_string(), text_placeholder())
        } else {
            (query.to_string(), text_primary())
        };
        let attrs = make_attrs(&self.ivars().font, Some(&ns_color(color)));
        let ns = NSString::from_str(&text);
        // Scroll + clip so a long query never spills past the box (matches the rename box) — and
        // stops short of the Esc hint, which sits inside the box's right edge.
        let right_pad = 9.0 + ESC_HINT_W;
        let avail = (w - HPAD - right_pad - text_x).max(0.0);
        let caret_w = self.caret_width(query);
        let offset = (caret_w - avail).max(0.0);
        let clip = rect(text_x, row.top, avail + 3.0, row.h);
        let ctx = unsafe { NSGraphicsContext::currentContext() };
        if let Some(c) = &ctx {
            unsafe { c.saveGraphicsState() };
        }
        unsafe { NSRectClip(clip) };
        self.draw_selection(query, text_x, offset, row.top + 4.0, row.h - 9.0);
        unsafe { ns.drawAtPoint_withAttributes(NSPoint::new(text_x - offset, row.top + (row.h - 16.0) / 2.0), Some(&attrs)) };
        // Cursor: at the caret position within the query (hugs the left for an empty query).
        if focused {
            unsafe {
                ns_color(text_primary()).set();
                NSRectFill(rect(text_x + caret_w - offset + 1.0, row.top + 4.0, 1.0, row.h - 9.0));
            }
        }
        if let Some(c) = &ctx {
            unsafe { c.restoreGraphicsState() };
        }
        // "esc" at the right, the way the box used to advertise ⌘F. Only while the box holds the
        // keyboard, because that is the only time Esc reaches it — otherwise the key belongs to the
        // terminal and the hint would be advertising someone else's shortcut.
        if !query.is_empty() {
            draw_symbol("xmark.circle.fill", rect(w - HPAD - 23.0, row.top + 7.0, 14.0, 14.0), text_placeholder());
        } else if focused {
            self.draw_badge("esc", w - HPAD - 9.0, row.top + row.h / 2.0);
        }
        if let Some(c) = &outer {
            unsafe { c.restoreGraphicsState() };
        }
    }

    /// In-place rename edit box: a rounded box the same width as a normal row + vertically centered text + cursor.
    fn draw_edit(&self, row: &Row, w: f64) {
        let box_rect = rect(HPAD, row.top + 1.0, w - 2.0 * HPAD, row.h - 2.0);
        let text = self.ivars().edit_buf.borrow().clone();
        round_fill(box_rect, 7.0, &overlay(0.08));
        let a = accent();
        round_stroke(box_rect, 7.0, 1.0, &rgba(a.0, a.1, a.2, 0.7));
        let text_x = HPAD + 9.0;
        let right_pad = 9.0;
        let avail = (w - HPAD - right_pad - text_x).max(0.0); // visible text width inside the box
        let attrs = make_attrs(&self.ivars().font, Some(&ns_color(text_primary())));
        let ns = NSString::from_str(&text);
        // Scroll horizontally so the caret stays inside the box when the text is longer than the box.
        let caret_w = self.caret_width(&text);
        let offset = (caret_w - avail).max(0.0);
        // Clip the text to the box interior so long content never spills past the rounded border.
        let clip = rect(text_x, row.top, avail + right_pad, row.h);
        let ctx = unsafe { NSGraphicsContext::currentContext() };
        if let Some(c) = &ctx {
            unsafe { c.saveGraphicsState() };
        }
        unsafe { NSRectClip(clip) };
        self.draw_selection(&text, text_x, offset, row.top + (row.h - 15.0) / 2.0, 15.0);
        unsafe { ns.drawAtPoint_withAttributes(NSPoint::new(text_x - offset, row.top + (row.h - 16.0) / 2.0), Some(&attrs)) };
        // Cursor at the caret (shifted by the same scroll offset).
        unsafe {
            ns_color(text_primary()).set();
            NSRectFill(rect(text_x + caret_w - offset + 1.0, row.top + (row.h - 15.0) / 2.0, 1.0, 15.0));
        }
        if let Some(c) = &ctx {
            unsafe { c.restoreGraphicsState() };
        }
    }

    fn place_caret(&self, event: &NSEvent, x: f64, search: bool) {
        let Some(buf) = self.active_buf() else { return };
        let text = buf.borrow();
        if unsafe { event.clickCount() } >= 2 {
            self.select_all(&text);
        } else {
            let left = HPAD + if search { 27.0 } else { 9.0 };
            let right = HPAD + 9.0 + if search { ESC_HINT_W } else { 0.0 };
            let offset = (self.caret_width(&text) - (self.bounds().size.width - left - right)).max(0.0);
            let target = x - left + offset;
            let mut lo = 0;
            let mut hi = text.chars().count();
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let center = (self.text_width(&text, mid) + self.text_width(&text, mid + 1)) / 2.0;
                if target < center { hi = mid; } else { lo = mid + 1; }
            }
            let shift = unsafe { event.modifierFlags() }.contains(NSEventModifierFlags::NSEventModifierFlagShift);
            self.move_caret(lo, shift);
        }
        unsafe { self.setNeedsDisplay(true) };
    }

    /// Glyph width of the substring before the caret, for cursor positioning (uses the sidebar font).
    fn caret_width(&self, text: &str) -> f64 {
        self.text_width(text, self.ivars().caret.get())
    }

    /// Glyph width of the first `chars` characters (sidebar font).
    fn text_width(&self, text: &str, chars: usize) -> f64 {
        let upto = &text[..Self::char_byte(text, chars)];
        if upto.is_empty() {
            return 0.0;
        }
        let attrs = make_attrs(&self.ivars().font, None);
        let ns = NSString::from_str(upto);
        unsafe { ns.sizeWithAttributes(Some(&attrs)).width }
    }

    /// Selection highlight behind the text of an input box, drawn inside its clipped region.
    /// `text_x`/`offset` are the box's text origin and horizontal scroll, as used for the caret.
    fn draw_selection(&self, text: &str, text_x: f64, offset: f64, top: f64, h: f64) {
        let (a, b) = match self.selection() {
            Some(r) => r,
            None => return,
        };
        let xa = text_x + self.text_width(text, a) - offset + 1.0;
        let xb = text_x + self.text_width(text, b) - offset + 1.0;
        let a = accent();
        unsafe {
            rgba(a.0, a.1, a.2, 0.30).set();
            NSRectFill(rect(xa, top, xb - xa, h));
        }
    }

    /// Build a menu item: title + action targeting this view + tag (holds the group index or tab id).
    fn menu_item(&self, title: &str, action: Sel, tag: isize) -> Retained<NSMenuItem> {
        let mtm = MainThreadMarker::new().expect("main thread");
        let empty = NSString::from_str("");
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(mtm.alloc(), &NSString::from_str(title), Some(action), &empty)
        };
        unsafe {
            item.setTag(tag);
            let _: () = msg_send![&item, setTarget: self];
        }
        item
    }

    /// Pop up a menu at the mouse position (the click point of "⋯" or a right-click).
    fn popup(&self, menu: &Retained<NSMenu>) {
        let loc = NSPoint::new(self.ivars().cur_x.get(), self.ivars().cur_y.get());
        unsafe { menu.popUpMenuPositioningItem_atLocation_inView(None, loc, Some(&**self)) };
    }

    /// Group "more" menu: rename / collapse-expand / delete.
    fn open_group_menu(&self, gi: usize) {
        let mtm = MainThreadMarker::new().expect("main thread");
        let collapsed = self.controller().map(|c| c.group_collapsed(gi)).unwrap_or(false);
        let menu = NSMenu::new(mtm);
        menu.addItem(&self.menu_item("New Session", sel!(groupNewTab:), gi as isize));
        menu.addItem(&self.menu_item("Project Workspaces…", sel!(groupProject:), gi as isize));
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.addItem(&self.menu_item("Rename", sel!(groupRename:), gi as isize));
        let toggle = if collapsed { "Expand" } else { "Collapse" };
        menu.addItem(&self.menu_item(toggle, sel!(groupToggle:), gi as isize));
        let sep = NSMenuItem::separatorItem(mtm);
        menu.addItem(&sep);
        menu.addItem(&self.menu_item("Delete Group", sel!(groupDelete:), gi as isize));
        self.popup(&menu);
    }

    /// Whether tab `id` is currently locked.
    fn tab_locked(&self, id: u64) -> bool {
        self.controller().map(|c| c.is_tab_locked(id)).unwrap_or(false)
    }

    /// Tab "more" menu: rename / reveal / lock-unlock / close (Close is disabled while locked).
    fn open_tab_menu(&self, id: u64) {
        let mtm = MainThreadMarker::new().expect("main thread");
        if crate::documents::is_document(id) {
            let menu = NSMenu::new(mtm);
            menu.addItem(&self.menu_item("Close", sel!(tabClose:), id as isize));
            self.popup(&menu);
            return;
        }
        let locked = self.tab_locked(id);
        let menu = NSMenu::new(mtm);
        // Manage item enablement ourselves so a locked tab's Close renders greyed-out (AppKit's
        // auto-enable would re-enable it since the item has a valid target/action).
        unsafe { menu.setAutoenablesItems(false) };
        menu.addItem(&self.menu_item("Rename", sel!(tabRename:), id as isize));
        menu.addItem(&self.menu_item("Show in Finder", sel!(tabRevealInFinder:), id as isize));
        let sep = NSMenuItem::separatorItem(mtm);
        menu.addItem(&sep);
        menu.addItem(&self.menu_item(if locked { "Unlock" } else { "Lock" }, sel!(tabToggleLock:), id as isize));
        let close = self.menu_item("Close", sel!(tabClose:), id as isize);
        if locked {
            unsafe { close.setEnabled(false) };
        }
        menu.addItem(&close);
        self.popup(&menu);
    }

    /// Tab color picker: the classic colors + "Default", each with a swatch and a checkmark on the
    /// tab's current color.
    ///
    /// The swatch is the **session icon itself**, in the color being offered, not the round dot it
    /// used to be. Now that hue is the icon's only variable ([`Self::draw_session_icon`]), a disc
    /// here would be a preview of something the sidebar never draws; the glyph shows the row exactly
    /// as picking that entry would leave it.
    ///
    /// It goes to the item as a **vector** symbol image ([`view::symbol_image`]), at the point size
    /// the row's own icon resolves to. Rasterizing it here — lockFocus over an `ICON_W`×`ICON_H`
    /// image, then [`draw_symbol`] — would clip it: `draw_symbol` centers a symbol at its *natural*
    /// size, which for a wide glyph overruns that box, harmlessly in an unclipped row view and
    /// invisibly-but-really inside an image whose bounds are the clip.
    fn open_dot_menu(&self, id: u64) {
        let mtm = MainThreadMarker::new().expect("main thread");
        self.ivars().dot_target.set(id);
        // Look up this tab's current color index to check the matching item.
        let cur = self.controller().map(|c| c.tab_dot(id)).unwrap_or(0);
        let menu = NSMenu::new(mtm);
        for (i, (name, rgb)) in dot_colors().iter().enumerate() {
            let item = self.menu_item(name, sel!(pickDotColor:), i as isize);
            // Slot 0's color is a sentinel and must never be drawn; "Default" previews as the tone
            // an uncolored row actually gets, so every entry in the list carries a glyph.
            let tone = if i == 0 { text_secondary() } else { *rgb };
            if let Some(img) = view::symbol_image(tab_symbol(), ICON_H * 0.92, tone) {
                unsafe { item.setImage(Some(&img)) };
            }
            if i as u8 == cur {
                unsafe {
                    let _: () = msg_send![&item, setState: 1isize];
                }
            }
            menu.addItem(&item);
        }
        self.popup(&menu);
    }

    /// Flip the search state and start the box moving toward it. Every path that opens or closes
    /// the search goes through here, so none of them can leave `reveal` stranded.
    fn set_searching(&self, on: bool) {
        self.ivars().searching.set(on);
        if self.ivars().anim.borrow().is_some() {
            return; // already travelling; the tick reads the target each time, so it just turns around
        }
        let ctx = self as *const Self as *mut c_void;
        let token = view::attach_timer(ANIM_MS, ctx, search_anim_tick);
        *self.ivars().anim.borrow_mut() = Some(token);
    }

    /// Advance `reveal` one tick toward `searching`, and stop the timer on arrival.
    fn step_search_anim(&self) {
        let target = if self.ivars().searching.get() { 1.0 } else { 0.0 };
        let step = ANIM_MS as f64 / 1000.0 / SEARCH_ANIM;
        let cur = self.ivars().reveal.get();
        let next = if target > cur { (cur + step).min(1.0) } else { (cur - step).max(0.0) };
        self.ivars().reveal.set(next);
        unsafe { self.setNeedsDisplay(true) };
        if next == target {
            self.ivars().anim.borrow_mut().take();
        }
    }

    fn enter_search(&self) {
        // Opening an already-open box must not reset its caret and undo history — but it must still
        // take the keyboard back, because the box now stays on screen after losing it.
        if !self.ivars().searching.get() {
            self.set_searching(true);
            self.ivars().caret.set(self.ivars().query.borrow().chars().count());
            self.reset_input();
        }
        if let Some(ctrl) = self.controller() {
            ctrl.focus_sidebar();
        }
    }

    /// Enter search state and redraw (⌘F triggered from the menu).
    pub fn begin_search(&self) {
        if self.ivars().editing.get().is_some() { self.commit_rename(); }
        // ⌘F on a box that is already open, still empty and still holding the keyboard closes it
        // again: the same key that opened it, and with nothing typed there is nothing to lose by
        // doing so. With a query in it the box stays — that text is the user's work, and ⌘F is not
        // where they would expect to throw it away (Esc is).
        //
        // The keyboard is the load-bearing half of that test, because losing it no longer closes
        // the box: an empty box the user has clicked away from — or left behind by ⌘B, which hands
        // the keyboard back deliberately — is on screen and *not* listening, and there ⌘F means
        // "put me back in it". Without this the shortcut answered by folding the box away, and the
        // user had to press it twice to type anything.
        if self.has_keyboard() && self.ivars().searching.get() && self.ivars().query.borrow().is_empty() {
            self.exit_search();
        } else {
            self.enter_search();
        }
        unsafe { self.setNeedsDisplay(true) };
    }

    fn query_changed(&self, was_empty: bool) {
        self.ivars().preview.set(None);
        if was_empty { self.ivars().unfiltered_scroll.set(self.scroll()); }
        self.ivars().scroll.set(if self.ivars().query.borrow().is_empty() {
            self.ivars().unfiltered_scroll.get()
        } else { 0.0 });
    }

    fn preview_result(&self, previous: bool) {
        let Some(ctrl) = self.controller() else { return };
        let snap = ctrl.snapshot();
        let rows = self.build_rows(&snap, &self.ivars().query.borrow(), 0.0);
        let results: Vec<_> = rows.iter().filter_map(|r| match r.kind {
            Press::Tab(id, _) => Some((id, r.top)),
            _ => None,
        }).collect();
        let n = results.len();
        if n == 0 { return; }
        let current = results.iter().position(|(id, _)| Some(*id) == self.ivars().preview.get());
        let index = if previous { (current.unwrap_or(0) + n - 1) % n } else { current.map_or(0, |i| (i + 1) % n) };
        let (id, top) = results[index];
        self.ivars().preview.set(Some(id));
        self.scroll_into_view(&rows, top);
    }

    fn exit_search(&self) {
        if !self.ivars().query.borrow().is_empty() {
            self.ivars().scroll.set(self.ivars().unfiltered_scroll.get());
        }
        self.ivars().preview.set(None);
        self.set_searching(false);
        self.ivars().query.borrow_mut().clear();
        self.reset_input();
        if let Some(ctrl) = self.controller() {
            ctrl.focus_terminal();
        }
    }

    /// The buffer the keyboard is editing: the rename box takes priority over the search box.
    fn active_buf(&self) -> Option<&RefCell<String>> {
        if self.ivars().editing.get().is_some() {
            Some(&self.ivars().edit_buf)
        } else if self.ivars().searching.get() {
            Some(&self.ivars().query)
        } else {
            None
        }
    }

    /// Keyboard input: only Esc/Return differ between the rename and search boxes; everything else
    /// is the shared single-line text editing below. Both only trigger when the sidebar is focused.
    fn on_key(&self, event: &NSEvent) {
        let code = unsafe { event.keyCode() };
        let editing = self.ivars().editing.get().is_some();
        let buf = match self.active_buf() {
            Some(b) => b,
            None => return,
        };
        match code {
            53 if editing => self.cancel_rename(),        // Esc
            53 => self.exit_search(),
            36 | 76 if editing => self.commit_rename(),   // Return / Enter
            125 | 126 if !editing => self.preview_result(code == 126),
            36 | 76 => {
                if let Some(id) = self.ivars().preview.take() {
                    if let Some(ctrl) = self.controller() {
                        ctrl.select(id);
                        self.reveal_active_row();
                    }
                } else { self.navigate(Navigation::Number(1)); }
            }
            _ if editing => self.text_key(buf, event, code),
            _ => {
                let before = buf.borrow().clone();
                self.text_key(buf, event, code);
                if *buf.borrow() != before { self.query_changed(before.is_empty()); }
            }
        }
        unsafe { self.setNeedsDisplay(true) };
    }

    /// The standard single-line text-field keys, shared by the search and rename boxes:
    /// ⌘A/⌘C/⌘X/⌘V/⌘Z/⇧⌘Z, caret movement by character (arrows), word (⌥) and line (⌘ / Home / End /
    /// ⌃A / ⌃E), all extending the selection when ⇧ is held, plus the matching deletions.
    /// Any other ⌘-combo is swallowed rather than typed, so e.g. ⌘T doesn't insert a bare "t".
    fn text_key(&self, buf: &RefCell<String>, event: &NSEvent, code: u16) {
        let flags = unsafe { event.modifierFlags() };
        let cmd = flags.contains(NSEventModifierFlags::NSEventModifierFlagCommand);
        let shift = flags.contains(NSEventModifierFlags::NSEventModifierFlagShift);
        let alt = flags.contains(NSEventModifierFlags::NSEventModifierFlagOption);
        let ctrl = flags.contains(NSEventModifierFlags::NSEventModifierFlagControl);
        let text = buf.borrow().clone();
        let caret = self.ivars().caret.get();
        let end = text.chars().count();
        match code {
            // ---- Clipboard / undo ----
            0 if cmd => self.select_all(&text),                     // ⌘A
            8 if cmd => self.copy_selection(&text),                 // ⌘C
            7 if cmd => {                                           // ⌘X
                self.copy_selection(&text);
                self.delete_selection(buf, EditKind::None);
            }
            9 if cmd => self.paste_clipboard(buf),                  // ⌘V
            6 if cmd && shift => self.undo_redo(buf, false),        // ⇧⌘Z
            6 if cmd => self.undo_redo(buf, true),                  // ⌘Z
            // ---- Caret movement (⇧ extends the selection) ----
            123 if cmd || ctrl => self.move_caret(0, shift),        // ⌘← / ⌃←
            124 if cmd || ctrl => self.move_caret(end, shift),      // ⌘→ / ⌃→
            123 if alt => self.move_caret(word_left(&text, caret), shift),   // ⌥←
            124 if alt => self.move_caret(word_right(&text, caret), shift),  // ⌥→
            123 => match self.selection() {                         // ←
                Some((a, _)) if !shift => self.move_caret(a, false),
                _ => self.move_caret(caret.saturating_sub(1), shift),
            },
            124 => match self.selection() {                         // →
                Some((_, b)) if !shift => self.move_caret(b, false),
                _ => self.move_caret((caret + 1).min(end), shift),
            },
            115 => self.move_caret(0, shift),                       // Home
            119 => self.move_caret(end, shift),                     // End
            0 if ctrl => self.move_caret(0, shift),                 // ⌃A
            14 if ctrl => self.move_caret(end, shift),              // ⌃E
            // ---- Deletion ----
            51 if cmd => self.splice(buf, 0, caret, "", EditKind::None), // ⌘⌫: to the line start
            51 if alt => {                                          // ⌥⌫: the word before the caret
                if !self.delete_selection(buf, EditKind::Delete) {
                    self.splice(buf, word_left(&text, caret), caret, "", EditKind::None);
                }
            }
            40 if ctrl => self.splice(buf, caret, end, "", EditKind::None), // ⌃K: to the line end
            51 => {                                                 // ⌫
                if !self.delete_selection(buf, EditKind::Delete) {
                    self.splice(buf, caret.saturating_sub(1), caret, "", EditKind::Delete);
                }
            }
            117 => {                                                // ⌦ (forward delete)
                if !self.delete_selection(buf, EditKind::Delete) {
                    self.splice(buf, caret, (caret + 1).min(end), "", EditKind::Delete);
                }
            }
            _ if cmd => {}
            _ => self.caret_insert(buf, event),
        }
    }

    /// Byte offset of char index `i` into `s` (clamped to the string end).
    fn char_byte(s: &str, i: usize) -> usize {
        s.char_indices().nth(i).map(|(b, _)| b).unwrap_or(s.len())
    }

    /// The current selection as a char range, or None when it is empty.
    fn selection(&self) -> Option<(usize, usize)> {
        let c = self.ivars().caret.get();
        self.ivars().sel.get().filter(|a| *a != c).map(|a| (a.min(c), a.max(c)))
    }

    /// Move the caret, either extending the selection (⇧ held) or dropping it.
    fn move_caret(&self, to: usize, extend: bool) {
        if extend {
            if self.ivars().sel.get().is_none() {
                self.ivars().sel.set(Some(self.ivars().caret.get()));
            }
        } else {
            self.ivars().sel.set(None);
        }
        self.ivars().caret.set(to);
        // A selection that has collapsed back onto the caret is no selection at all.
        if self.ivars().sel.get() == Some(to) {
            self.ivars().sel.set(None);
        }
        self.ivars().last_edit.set(EditKind::None);
    }

    fn select_all(&self, text: &str) {
        self.ivars().sel.set(Some(0));
        self.ivars().caret.set(text.chars().count());
        self.ivars().last_edit.set(EditKind::None);
    }

    /// Replace the char range [a,b) with `text` and put the caret after the inserted text.
    /// `kind` drives undo coalescing: a run of same-kind edits shares one undo step,
    /// `EditKind::None` always starts a new one.
    fn splice(&self, buf: &RefCell<String>, a: usize, b: usize, text: &str, kind: EditKind) {
        if a >= b && text.is_empty() {
            return;
        }
        self.push_undo(buf, kind);
        let mut s = buf.borrow_mut();
        let (from, to) = (Self::char_byte(&s, a), Self::char_byte(&s, b));
        s.replace_range(from..to, text);
        drop(s);
        self.ivars().caret.set(a + text.chars().count());
        self.ivars().sel.set(None);
    }

    /// Delete the selection if there is one, reporting whether anything was deleted.
    fn delete_selection(&self, buf: &RefCell<String>, kind: EditKind) -> bool {
        match self.selection() {
            Some((a, b)) => {
                self.splice(buf, a, b, "", kind);
                true
            }
            None => false,
        }
    }

    /// Record the pre-edit state for ⌘Z. Consecutive edits of the same kind (a typed run, a run of
    /// backspaces) reuse the step already on the stack so one ⌘Z undoes the whole run.
    fn push_undo(&self, buf: &RefCell<String>, kind: EditKind) {
        self.ivars().redo.borrow_mut().clear();
        if kind == EditKind::None || self.ivars().last_edit.get() != kind {
            let mut undo = self.ivars().undo.borrow_mut();
            undo.push((buf.borrow().clone(), self.ivars().caret.get()));
            if undo.len() > UNDO_DEPTH {
                undo.remove(0);
            }
        }
        self.ivars().last_edit.set(kind);
    }

    /// ⌘Z / ⇧⌘Z: swap the buffer with the top of the undo (or redo) stack.
    fn undo_redo(&self, buf: &RefCell<String>, undo: bool) {
        let (from, to) = if undo {
            (&self.ivars().undo, &self.ivars().redo)
        } else {
            (&self.ivars().redo, &self.ivars().undo)
        };
        let (text, caret) = match from.borrow_mut().pop() {
            Some(s) => s,
            None => return,
        };
        to.borrow_mut().push((buf.borrow().clone(), self.ivars().caret.get()));
        let n = text.chars().count();
        *buf.borrow_mut() = text;
        self.ivars().caret.set(caret.min(n));
        self.ivars().sel.set(None);
        self.ivars().last_edit.set(EditKind::None);
    }

    /// ⌘C / ⌘X: put the selected text on the general pasteboard (a no-op without a selection).
    fn copy_selection(&self, text: &str) {
        let (a, b) = match self.selection() {
            Some(r) => r,
            None => return,
        };
        let part = &text[Self::char_byte(text, a)..Self::char_byte(text, b)];
        let pb = unsafe { NSPasteboard::generalPasteboard() };
        unsafe {
            pb.clearContents();
            pb.setString_forType(&NSString::from_str(part), NSPasteboardTypeString);
        }
    }

    /// ⌘V: insert the pasteboard text over the selection. These are single-line fields (and tab
    /// names are stored in a line-based config), so control characters are dropped.
    fn paste_clipboard(&self, buf: &RefCell<String>) {
        let s = match unsafe { NSPasteboard::generalPasteboard().stringForType(NSPasteboardTypeString) } {
            Some(s) => s.to_string(),
            None => return,
        };
        let text: String = s.chars().filter(|c| config::is_typable(*c)).collect();
        if text.is_empty() {
            return;
        }
        let (a, b) = self.selection().unwrap_or_else(|| {
            let c = self.ivars().caret.get();
            (c, c)
        });
        self.splice(buf, a, b, &text, EditKind::None);
    }

    /// Insert the event's typable characters, replacing the selection.
    fn caret_insert(&self, buf: &RefCell<String>, event: &NSEvent) {
        let s = match unsafe { event.characters() } {
            Some(s) => s.to_string(),
            None => return,
        };
        let text: String = s.chars().filter(|c| config::is_typable(*c)).collect();
        if text.is_empty() {
            return;
        }
        let (a, b) = self.selection().unwrap_or_else(|| {
            let c = self.ivars().caret.get();
            (c, c)
        });
        self.splice(buf, a, b, &text, EditKind::Insert);
    }

    /// Whether this view currently holds the window's keyboard focus. The search box stays on
    /// screen after losing it, so "the search is on" and "the search has the keyboard" are two
    /// different questions now, and the focus marks answer this one.
    fn has_keyboard(&self) -> bool {
        let Some(window) = self.window() else { return false };
        let Some(fr) = window.firstResponder() else { return false };
        std::ptr::eq(&*fr as *const _ as *const u8, self as *const Self as *const u8)
    }

    /// Reset the shared input state (selection + undo history) when a box takes or loses focus.
    fn reset_input(&self) {
        self.ivars().sel.set(None);
        self.ivars().undo.borrow_mut().clear();
        self.ivars().redo.borrow_mut().clear();
        self.ivars().last_edit.set(EditKind::None);
    }

    pub fn navigate(&self, action: Navigation) {
        let Some(ctrl) = self.controller() else { return };
        let snap = ctrl.snapshot();
        let query = self.ivars().query.borrow().to_lowercase();
        if let Some(id) = destination(&snap, &query, action) {
            ctrl.select(id);
            self.reveal_active_row();
        }
    }

    /// Start an in-place rename (tab or group): the buffer is initialized to the current name, and the sidebar takes keyboard focus.
    fn start_edit(&self, what: Editing) {
        let ctrl = match self.controller() {
            Some(c) => c,
            None => return,
        };
        let init = match what {
            Editing::Tab(id) => ctrl.tab_title(id),
            Editing::Group(gi) => ctrl.group_name(gi),
        };
        self.set_searching(false);
        self.ivars().query.borrow_mut().clear();
        self.ivars().editing.set(Some(what));
        self.ivars().preview.set(None);
        self.reset_input();
        self.select_all(&init);
        *self.ivars().edit_buf.borrow_mut() = init;
        self.reveal_edit(ctrl, what);
        ctrl.focus_sidebar();
        unsafe { self.setNeedsDisplay(true) };
    }

    fn commit_rename(&self) {
        if let (Some(what), Some(ctrl)) = (self.ivars().editing.get(), self.controller()) {
            let name = self.ivars().edit_buf.borrow().trim().to_string();
            if !name.is_empty() {
                match what {
                    Editing::Tab(id) => ctrl.rename_tab(id, name),
                    Editing::Group(gi) => ctrl.rename_group(gi, name),
                }
            }
        }
        self.cancel_rename();
    }

    /// Leave whichever input box is focused, on an event from outside the sidebar (e.g. it is being
    /// collapsed — an input the user can't see must not keep the keyboard). A no-op when neither box
    /// is active, so it never steals focus from the terminal.
    pub fn end_input(&self) {
        if self.ivars().editing.get().is_some() {
            self.cancel_rename();
        } else if self.ivars().searching.get() {
            // The search box survives a collapse — it closes only when the user closes it — but the
            // keyboard must not go with it: a card parked off the window edge holding first
            // responder would swallow everything typed at the terminal.
            if let Some(ctrl) = self.controller() {
                ctrl.focus_terminal();
            }
            unsafe { self.setNeedsDisplay(true) };
        }
    }

    fn cancel_rename(&self) {
        self.ivars().editing.set(None);
        self.ivars().edit_buf.borrow_mut().clear();
        self.reset_input();
        if let Some(ctrl) = self.controller() {
            ctrl.focus_terminal();
        }
        unsafe { self.setNeedsDisplay(true) };
    }
}

/// Char index of the word boundary before `at`: skip the separators immediately left of the caret,
/// then the word itself (⌥← and ⌥⌫).
fn word_left(text: &str, at: usize) -> usize {
    let chars: Vec<char> = text.chars().collect();
    let mut i = at.min(chars.len());
    while i > 0 && !chars[i - 1].is_alphanumeric() {
        i -= 1;
    }
    while i > 0 && chars[i - 1].is_alphanumeric() {
        i -= 1;
    }
    i
}

/// Char index of the word boundary after `at` (⌥→), mirroring `word_left`.
fn word_right(text: &str, at: usize) -> usize {
    let chars: Vec<char> = text.chars().collect();
    let mut i = at.min(chars.len());
    while i < chars.len() && !chars[i].is_alphanumeric() {
        i += 1;
    }
    while i < chars.len() && chars[i].is_alphanumeric() {
        i += 1;
    }
    i
}

/// Whether a character is typable text: excludes control characters and AppKit
/// function-key private-use code points (U+E000..U+F8FF; arrow keys / Home / End /
/// PageUp / forward-delete land here and must not leak into search/rename text).
/// sRGB color (with alpha).
fn rgba(r: f64, g: f64, b: f64, a: f64) -> Retained<NSColor> {
    unsafe { NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, a) }
}

/// GCD trampoline for the search box's unroll (see `SidebarView::set_searching`). The context is
/// the view; the timer that carries it is cancelled from `step_search_anim` the moment the box
/// arrives, so it cannot outlive one animation.
extern "C" fn search_anim_tick(ctx: *mut c_void) {
    let view = unsafe { &*(ctx as *const SidebarView) };
    view.step_search_anim();
}

/// The drag arithmetic, which is the one part of this file that is plain data: rows in, an
/// insertion point out. Everything around it needs a window, so this is where a regression in
/// where a drop *lands* can actually be caught.
#[cfg(test)]
mod tests {
    use super::*;

    fn navigation_fixture() -> Snapshot {
        let tab = |id, name: &str| TabSnap {
            id, title: name.into(), cwd: String::new(), dot: 0, locked: false,
            state: Status::Idle, bell: false, activity: false,
        };
        let mut waiting = tab(2, "Claude");
        waiting.state = Status::Waiting;
        let mut unread = tab(1, "Codex");
        unread.activity = true;
        Snapshot {
            active: Some(3),
            items: vec![
                ItemSnap::Tab(unread),
                ItemSnap::Group(crate::app::GroupSnap {
                    index: 0, name: "Tools".into(), collapsed: true, tabs: vec![waiting],
                }),
                ItemSnap::Tab(tab(3, "Notes.md")),
            ],
            style: 0,
        }
    }

    #[test]
    fn group_controls_and_filter_clear_have_distinct_hit_areas() {
        let group = Press::Group(2);
        let w = 240.0;
        assert!(SidebarView::target(group, w - 70.0, w, false) == group);
        assert!(SidebarView::target(group, w - 44.0, w, false) == Press::GroupAdd(2));
        assert!(SidebarView::target(group, w - 20.0, w, false) == Press::GroupMenu(2));
        assert!(SidebarView::target(group, w, w, false) == Press::None);
        assert!(SidebarView::target(Press::Search, w - 21.0, w, false) == Press::Search);
        assert!(SidebarView::target(Press::Search, w - 21.0, w, true) == Press::ClearSearch);
    }

    #[test]
    fn paging_counts_only_visible_tabs_and_reveals_keyboard_selection() {
        let mut snap = navigation_fixture();
        snap.active = None;
        assert_eq!(SidebarView::page(&snap, 2), (2, false));
        if let ItemSnap::Group(g) = &mut snap.items[1] { g.collapsed = false; }
        assert_eq!(SidebarView::page(&snap, 2), (2, true));
        let mut rows = Vec::new();
        SidebarView::append_sessions(&mut rows, &snap, "", 0.0, Some(2));
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].indent, rows[1].indent);
        assert!(rows[2].indent > rows[1].indent);
        assert!(rows[3].kind == Press::LoadMore && rows[3].kind.scrolls());
        snap.active = Some(3);
        assert_eq!(SidebarView::page(&snap, 2), (3, false));
        rows.clear();
        SidebarView::append_sessions(&mut rows, &snap, "", 0.0, None);
        assert!(rows.last().unwrap().selected);
    }

    #[test]
    fn search_includes_collapsed_sessions_and_omits_load_more() {
        let mut rows = Vec::new();
        SidebarView::append_sessions(&mut rows, &navigation_fixture(), "claude", 0.0, None);
        assert_eq!(rows.len(), 2);
        assert!(rows[1].kind == Press::Tab(2, 0));
    }

    #[test]
    fn drops_at_a_page_boundary_stay_before_hidden_sessions() {
        let mut rows = rows();
        for r in &mut rows[4..] {
            r.top = ROW_H * 4.0;
            r.h = 0.0;
        }
        let spans = SidebarView::top_spans(&rows, None);
        assert!(matches!(SidebarView::top_anchor(&spans, 999.0), Some(TopItem::Tab(4))));
        assert_eq!(SidebarView::group_anchor(&rows, 0, 999.0, 1), Some(3));
    }

    #[test]
    fn shortcuts_wrap_in_sidebar_order_and_respect_filters() {
        use Navigation::*;
        let mut snap = navigation_fixture();
        assert_eq!(destination(&snap, "", Next), Some(1));
        assert_eq!(destination(&snap, "", Previous), Some(2));
        assert_eq!(destination(&snap, "", Number(2)), Some(2));
        assert_eq!(destination(&snap, "", Number(9)), None);
        assert_eq!(destination(&snap, "claude", Number(1)), Some(2));
        assert_eq!(destination(&snap, "absent", Next), None);
        snap.active = None;
        assert_eq!(destination(&snap, "", Previous), Some(3));
        assert_eq!(destination(&snap, "", Next), Some(1));
    }

    #[test]
    fn alerts_precede_unread_tabs_and_skip_the_active_tab() {
        let mut snap = navigation_fixture();
        assert_eq!(destination(&snap, "", Navigation::Attention), Some(2));
        snap.active = Some(2);
        assert_eq!(destination(&snap, "", Navigation::Attention), Some(1));
        assert_eq!(destination(&snap, "claude", Navigation::Attention), None);
    }

    fn row(kind: Press, top: f64) -> Row {
        Row {
            top,
            h: ROW_H,
            indent: 0.0,
            label: String::new(),
            kind,
            selected: false,
            collapsed: false,
            dot: 0,
            state: Status::Idle,
            activity: false,
            bell: false,
            count: 0,
            locked: false,
        }
    }

    /// A loose session, then a group of two, then another loose session — the arrangement the whole
    /// change exists for, and the one the old two-list model could not express.
    fn rows() -> Vec<Row> {
        let mut y = 0.0;
        let mut out = Vec::new();
        for kind in [
            Press::TabsLabel,
            Press::Tab(1, UNGROUPED),
            Press::Group(0),
            Press::Tab(2, 0),
            Press::Tab(3, 0),
            Press::Tab(4, UNGROUPED),
        ] {
            out.push(row(kind, y));
            y += ROW_H;
        }
        out
    }

    /// A group's block is its title *and* the sessions under it: a drag is measured against what
    /// the group occupies on screen, or its midpoint would sit inside its own first session.
    #[test]
    fn a_group_spans_its_open_sessions() {
        let rows = rows();
        let spans = SidebarView::top_spans(&rows, None);
        assert_eq!(spans.len(), 3, "three top-level items: a session, a group, a session");
        assert!(matches!(spans[1].item, TopItem::Group(0)));
        assert_eq!(spans[1].top, ROW_H * 2.0);
        assert_eq!(spans[1].bottom, ROW_H * 5.0, "the group ends below its last session");
    }

    /// The anchor is the item the drop lands *before*; past the last one it is `None`, meaning the
    /// end of the list.
    #[test]
    fn a_drop_lands_before_the_item_it_has_not_passed() {
        let rows = rows();
        let spans = SidebarView::top_spans(&rows, None);
        // In the label, above everything.
        assert!(matches!(SidebarView::top_anchor(&spans, 0.0), Some(TopItem::Tab(1))));
        // Below the first session's middle, above the group's: between the two.
        assert!(matches!(SidebarView::top_anchor(&spans, ROW_H * 1.9), Some(TopItem::Group(0))));
        // Below the group's middle but above the last session's: between the group and it.
        assert!(matches!(SidebarView::top_anchor(&spans, ROW_H * 4.0), Some(TopItem::Tab(4))));
        assert!(SidebarView::top_anchor(&spans, ROW_H * 6.0).is_none(), "past the end of the list");
    }

    /// A group is dragged against the list as it will be once it is out of it — otherwise its own
    /// block is in the way and a short drag resolves to where it already is.
    #[test]
    fn the_dragged_item_is_left_out_of_its_own_measurement() {
        let rows = rows();
        let spans = SidebarView::top_spans(&rows, Some(TopItem::Group(0)));
        assert_eq!(spans.len(), 2);
        // With the group gone the two loose sessions are adjacent, so a drop just under the first
        // one lands before the second rather than back inside the group's old block.
        assert!(matches!(SidebarView::top_anchor(&spans, ROW_H * 1.9), Some(TopItem::Tab(4))));
    }

    /// Inside a group the anchor is a session of that group, and the dragged one is skipped so a
    /// reorder measures the list without it.
    #[test]
    fn a_session_dropped_in_a_group_lands_between_its_sessions() {
        let rows = rows();
        assert_eq!(SidebarView::group_anchor(&rows, 0, ROW_H * 3.1, 9), Some(2), "the top half of a session row is above it");
        assert_eq!(SidebarView::group_anchor(&rows, 0, ROW_H * 3.6, 9), Some(3), "its bottom half is below it");
        assert_eq!(SidebarView::group_anchor(&rows, 0, ROW_H * 4.9, 9), None, "past its last session");
        assert_eq!(SidebarView::group_anchor(&rows, 0, ROW_H * 3.1, 2), Some(3), "the dragged one does not anchor itself");
    }
}
