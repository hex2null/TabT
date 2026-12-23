//! Settings → Toolbar. The preview follows the terminal theme, while the fixed
//! catalog follows the settings window's appearance. Each edit commits once on
//! release. Preview drags never change the live toolbar until then.

use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{declare_class, msg_send, msg_send_id, mutability, ClassType, DeclaredClass};
use objc2_app_kit::{
    NSBezierPath, NSButton, NSColor, NSColorSpace, NSEvent, NSFont, NSFontWeightMedium, NSFontWeightRegular,
    NSGraphicsContext, NSStringDrawing, NSTrackingArea, NSTrackingAreaOptions, NSView,
};
use objc2_foundation::{MainThreadMarker, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};

use crate::app::AppController;
use crate::header::HEADER_H;
use crate::theme;
use crate::toolbar::{self, ITEM_W};
use crate::view::{make_attrs, ns_color, rect, round_fill, round_stroke};

/// Shared horizontal inset for the editor and its footer controls.
pub const PAD_X: f64 = 14.0;
/// Top of the first group's heading, under the caption line.
const ROWS_Y: f64 = 30.0;
/// Corner radius of a row strip.
const ROW_RADIUS: f64 = 8.0;
/// Inset from a row's leading edge to its first item. The real toolbar's run is *trailing*-aligned
/// (the flexible space eats the rest), but a row here is an editing surface with nothing else on it,
/// and a run that grows leftwards off a fixed right edge moves every button whenever one is added.
const ROW_PAD: f64 = 6.0;
/// Gap between one group's row and the next group's heading.
const ROW_GAP: f64 = 12.0;

/// The capsule recent macOS draws behind a run of adjacent items: how far it is inset into the band,
/// and so how tall it is. Measured off the same window.
const PLATTER_INSET: f64 = 8.0;
/// The plate under the item riding the pointer during a drag — the capsule's own height.
const PLATE_H: f64 = 36.0;
/// The glyph box inside an item — the same 17pt box the card's strip buttons draw into, which is
/// what keeps the two sets of icons the same size where they share a row.
const ICON_BOX: f64 = 17.0;

/// A palette tile: the icon over its name.
const TILE_W: f64 = 76.0;
const TILE_H: f64 = 52.0;
const TILE_GAP: f64 = 8.0;
/// Gap between the last row and the palette's heading, and the height a heading occupies.
const PALETTE_TOP: f64 = 16.0;
const HEADING_H: f64 = 20.0;
const SUBHEAD_H: f64 = 17.0;
const SECTION_GAP: f64 = 8.0;

const DRAG_SLOP: f64 = 3.0;

/// Where a press landed. `Copy`, so the whole thing stays in a `Cell`.
#[derive(Clone, Copy, PartialEq)]
enum Press {
    None,
    /// A button in a row: which row, and where in it.
    Row(usize, usize),
    /// A tile in a palette: which group's, and where in it.
    Palette(usize, usize),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum DropAt {
    Insert(usize, usize),
    Remove,
    Cancel,
}

#[derive(Clone, PartialEq)]
struct Layout {
    order: Vec<String>,
    hidden: Vec<String>,
}

impl Layout {
    fn current() -> Self {
        Self {
            order: crate::settings::toolbar_order(),
            hidden: crate::settings::toolbar_hidden(),
        }
    }
}

#[derive(Default)]
struct History {
    undo: Vec<Layout>,
    redo: Vec<Layout>,
}

impl History {
    fn record(&mut self, current: Layout) {
        if self.undo.len() == 50 {
            self.undo.remove(0);
        }
        self.undo.push(current);
        self.redo.clear();
    }

    fn step(&mut self, current: Layout, redo: bool) -> Option<Layout> {
        let (from, to) = if redo {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        let next = from.pop()?;
        to.push(current);
        Some(next)
    }
}

/// Insertion indices already exclude the dragged tool.
fn edit_row(row: &mut Vec<String>, group: usize, key: &str, target: DropAt) -> bool {
    let old = row.iter().position(|k| *k == key);
    match target {
        DropAt::Insert(g, at) if g == group => {
            let at = at.min(row.len() - usize::from(old.is_some()));
            if old == Some(at) {
                return false;
            }
            if let Some(i) = old {
                row.remove(i);
            }
            row.insert(at, key.into());
        }
        DropAt::Remove => {
            let Some(i) = old else { return false };
            row.remove(i);
        }
        _ => return false,
    }
    true
}

pub struct EditorIvars {
    controller: Cell<*const AppController>,
    /// The arrangement being edited, one list per group, in [`toolbar::Group::ALL`] order. Seeded
    /// from [`toolbar::rows`] and pushed back to the controller on mouse-up, so a drag in flight
    /// never touches the real toolbar.
    rows: RefCell<Vec<Vec<String>>>,
    palette: RefCell<Vec<Vec<String>>>,
    history: RefCell<History>,
    buttons: RefCell<Option<[Retained<NSButton>; 2]>>,
    hover: Cell<Press>,
    tracking_added: Cell<bool>,
    press: Cell<Press>,
    start: Cell<NSPoint>,
    cur: Cell<NSPoint>,
    dragging: Cell<bool>,
    drop_at: Cell<DropAt>,
}

declare_class!(
    pub struct ToolbarEditor;

    // SAFETY: plain NSView subclass, main-thread only like every view here, no Drop.
    unsafe impl ClassType for ToolbarEditor {
        type Super = NSView;
        type Mutability = mutability::MainThreadOnly;
        const NAME: &'static str = "ToolbarEditor";
    }

    impl DeclaredClass for ToolbarEditor {
        type Ivars = EditorIvars;
    }

    unsafe impl NSObjectProtocol for ToolbarEditor {}

    unsafe impl ToolbarEditor {
        // Top-down, like the rest of the app's self-drawn views: the first row is the first thing
        // you see and sits at the top.
        #[method(isFlipped)]
        fn is_flipped(&self) -> bool {
            true
        }

        #[method(drawRect:)]
        fn draw_rect(&self, _dirty: NSRect) {
            self.render();
        }

        #[method(updateTrackingAreas)]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            if self.ivars().tracking_added.get() {
                return;
            }
            let mtm = MainThreadMarker::new().expect("main thread");
            let opts = NSTrackingAreaOptions::NSTrackingMouseMoved
                | NSTrackingAreaOptions::NSTrackingMouseEnteredAndExited
                | NSTrackingAreaOptions::NSTrackingActiveInKeyWindow
                | NSTrackingAreaOptions::NSTrackingInVisibleRect;
            let owner: &AnyObject = unsafe { &*(self as *const Self as *const AnyObject) };
            let zero = rect(0.0, 0.0, 0.0, 0.0);
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(mtm.alloc(), zero, opts, Some(owner), None)
            };
            unsafe { self.addTrackingArea(&area) };
            self.ivars().tracking_added.set(true);
        }

        #[method(mouseMoved:)]
        fn mouse_moved(&self, event: &NSEvent) {
            self.set_hover(self.hit(self.local_point(event)));
        }

        #[method(mouseEntered:)]
        fn mouse_entered(&self, event: &NSEvent) {
            self.set_hover(self.hit(self.local_point(event)));
        }

        #[method(mouseExited:)]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.set_hover(Press::None);
        }

        #[method(rightMouseDown:)]
        fn right_mouse_down(&self, event: &NSEvent) {
            if let Some((0, key)) = self.tool(self.hit(self.local_point(event))) {
                self.edit_launcher(&key);
            }
        }

        #[method(mouseDown:)]
        fn mouse_down(&self, event: &NSEvent) {
            let p = self.local_point(event);
            self.ivars().start.set(p);
            self.ivars().cur.set(p);
            self.ivars().dragging.set(false);
            self.ivars().drop_at.set(DropAt::Cancel);
            self.ivars().press.set(self.hit(p));
        }

        #[method(mouseDragged:)]
        fn mouse_dragged(&self, event: &NSEvent) {
            if self.ivars().press.get() == Press::None {
                return;
            }
            let p = self.local_point(event);
            self.ivars().cur.set(p);
            if !self.ivars().dragging.get() {
                let s = self.ivars().start.get();
                if (p.x - s.x).abs() < DRAG_SLOP && (p.y - s.y).abs() < DRAG_SLOP {
                    return;
                }
                self.ivars().dragging.set(true);
            }
            self.ivars().drop_at.set(self.drop_target(p));
            unsafe { self.setNeedsDisplay(true) };
        }

        #[method(mouseUp:)]
        fn mouse_up(&self, event: &NSEvent) {
            self.finish_drag(self.local_point(event));
        }
    }
);

impl ToolbarEditor {
    pub fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = mtm.alloc();
        let this = this.set_ivars(EditorIvars {
            controller: Cell::new(std::ptr::null()),
            rows: RefCell::new(vec![Vec::new(); toolbar::Group::ALL.len()]),
            palette: RefCell::new(Vec::new()),
            history: RefCell::new(History::default()),
            buttons: RefCell::new(None),
            hover: Cell::new(Press::None),
            tracking_added: Cell::new(false),
            press: Cell::new(Press::None),
            start: Cell::new(NSPoint::new(0.0, 0.0)),
            cur: Cell::new(NSPoint::new(0.0, 0.0)),
            dragging: Cell::new(false),
            drop_at: Cell::new(DropAt::Cancel),
        });
        let this: Retained<Self> = unsafe { msg_send_id![super(this), initWithFrame: frame] };
        this.reload();
        this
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

    /// Re-read the arrangement from the settings — what the dialog calls when it re-seeds, and what
    /// "Restore Defaults" ends on.
    pub fn reload(&self) {
        let mut palette: Vec<Vec<String>> = toolbar::Group::ALL.iter().map(|group| {
            toolbar::CUSTOMIZABLE.iter().filter(|e| e.group == *group).map(|e| e.key.to_owned()).collect()
        }).collect();
        palette[0].extend(crate::launcher::all().into_iter().map(|t| t.key));
        *self.ivars().palette.borrow_mut() = palette;
        let w = self.frame().size.width;
        let h = self.height(w);
        unsafe { self.setFrameSize(NSSize::new(w, h)) };
        let (ai, common) = toolbar::rows();
        *self.ivars().rows.borrow_mut() = vec![ai, common];
        self.cancel_drag();
        self.set_hover(Press::None);
        self.update_buttons();
        unsafe { self.setNeedsDisplay(true) };
    }

    pub fn bind_buttons(&self, buttons: [Retained<NSButton>; 2]) {
        *self.ivars().buttons.borrow_mut() = Some(buttons);
        self.update_buttons();
    }

    fn update_buttons(&self) {
        if let Some([undo, redo]) = self.ivars().buttons.borrow().as_ref() {
            let h = self.ivars().history.borrow();
            undo.setEnabled(!h.undo.is_empty());
            redo.setEnabled(!h.redo.is_empty());
        }
    }

    fn apply(&self, layout: Layout, record: bool) {
        let Some(c) = self.controller() else { return };
        let current = Layout::current();
        if current == layout {
            return;
        }
        if record {
            self.ivars().history.borrow_mut().record(current);
        }
        c.set_toolbar_layout(layout.order, layout.hidden);
        self.reload();
    }

    pub fn step_history(&self, redo: bool) {
        let next = self.ivars().history.borrow_mut().step(Layout::current(), redo);
        if let Some(layout) = next {
            self.apply(layout, false);
        }
    }

    pub fn edit_launcher(&self, key: &str) {
        let Some(ctrl) = self.controller() else { return };
        let Some((id, added)) = crate::launcher::edit(key) else { return };
        let (mut ai, common) = toolbar::rows();
        if added { ai.push(id.clone()); }
        let mut hidden = crate::settings::toolbar_hidden();
        if added || crate::launcher::get(&id).is_none() { hidden.retain(|k| k != &id); }
        ctrl.set_toolbar_layout(toolbar::flatten(&ai, &common), hidden);
        *self.ivars().history.borrow_mut() = History::default();
        self.reload();
    }

    pub fn restore_defaults(&self) {
        let order = toolbar::defaults();
        self.apply(
            Layout {
                order,
                hidden: Vec::new(),
            },
            true,
        );
    }

    /// The two groups wrap independently, so measure each section separately.
    pub fn height(&self, width: f64) -> f64 {
        let cols = self.cols(width);
        let mut h = self.palette_top() + HEADING_H;
        for (i, group) in self.ivars().palette.borrow().iter().enumerate() {
            let n = group.len();
            h += SUBHEAD_H + n.div_ceil(cols).max(1) as f64 * (TILE_H + TILE_GAP);
            if i + 1 < toolbar::Group::ALL.len() {
                h += SECTION_GAP;
            }
        }
        h
    }

    // ---- geometry ----

    /// A row's height: the window's own title-bar band, read back off it, so an item in the pane is
    /// the size it will be in the window.
    fn row_h(&self) -> f64 {
        self.controller()
            .map(|c| c.band_h())
            .unwrap_or(HEADER_H)
            .clamp(44.0, 56.0)
    }

    /// Heading and strip for group `g`, by index into [`toolbar::Group::ALL`].
    fn row_rect(&self, g: usize) -> NSRect {
        let w = self.frame().size.width;
        let pitch = HEADING_H + self.row_h() + ROW_GAP;
        rect(
            PAD_X,
            ROWS_Y + g as f64 * pitch + HEADING_H,
            (w - 2.0 * PAD_X).max(1.0),
            self.row_h(),
        )
    }

    fn heading_y(&self, g: usize) -> f64 {
        ROWS_Y + g as f64 * (HEADING_H + self.row_h() + ROW_GAP)
    }

    /// Where the palette's heading sits: under the last row.
    fn palette_top(&self) -> f64 {
        self.heading_y(toolbar::Group::ALL.len() - 1) + HEADING_H + self.row_h() + PALETTE_TOP
    }

    /// How many palette tiles fit on a row.
    fn cols(&self, width: f64) -> usize {
        (((width - 2.0 * PAD_X + TILE_GAP) / (TILE_W + TILE_GAP)).floor() as usize).max(1)
    }

    fn palette_rows(&self, count: usize) -> usize {
        count.div_ceil(self.cols(self.frame().size.width)).max(1)
    }

    /// Top of group `g`'s half of the palette — its sub-heading; the tiles start [`SUBHEAD_H`] below.
    fn section_top(&self, g: usize) -> f64 {
        let mut y = self.palette_top() + HEADING_H;
        for prev in 0..g {
            let n = self.ivars().palette.borrow()[prev].len();
            y += SUBHEAD_H + self.palette_rows(n) as f64 * (TILE_H + TILE_GAP) + SECTION_GAP;
        }
        y
    }

    fn tile_rect(&self, g: usize, i: usize) -> NSRect {
        let cols = self.cols(self.frame().size.width);
        let (col, row) = (i % cols, i / cols);
        rect(
            PAD_X + col as f64 * (TILE_W + TILE_GAP),
            self.section_top(g) + SUBHEAD_H + row as f64 * (TILE_H + TILE_GAP),
            TILE_W,
            TILE_H,
        )
    }

    /// Where each of `keys` sits inside `row`: one left-aligned run of abutting items.
    fn item_rects(&self, keys: &[String], row: NSRect) -> Vec<NSRect> {
        let mut x = row.origin.x + ROW_PAD;
        keys.iter()
            .map(|_| {
                // An item viewer is the full height of the band, which is what the capsule and the
                // hit testing are both measured against.
                let r = rect(x, row.origin.y, ITEM_W, row.size.height);
                x += ITEM_W;
                r
            })
            .collect()
    }

    fn set_hover(&self, target: Press) {
        if self.ivars().hover.replace(target) != target {
            unsafe { self.setNeedsDisplay(true) };
        }
    }

    fn tool(&self, press: Press) -> Option<(usize, String)> {
        match press {
            Press::Row(g, i) => Some((g, self.ivars().rows.borrow()[g].get(i)?.clone())),
            Press::Palette(g, i) => Some((g, self.ivars().palette.borrow()[g].get(i)?.clone())),
            Press::None => None,
        }
    }

    fn preview_keys(&self, g: usize) -> Vec<String> {
        let mut keys = self.ivars().rows.borrow()[g].clone();
        if self.ivars().dragging.get() {
            if let Some((_, key)) = self.tool(self.ivars().press.get()) {
                keys.retain(|k| *k != key);
            }
        }
        keys
    }

    fn hit(&self, p: NSPoint) -> Press {
        for g in 0..toolbar::Group::ALL.len() {
            let row = self.row_rect(g);
            if !contains(row, p) {
                continue;
            }
            let keys = self.ivars().rows.borrow()[g].clone();
            for (i, r) in self.item_rects(&keys, row).into_iter().enumerate() {
                if p.x >= r.origin.x && p.x <= r.origin.x + r.size.width {
                    return Press::Row(g, i);
                }
            }
            return Press::None;
        }
        for g in 0..toolbar::Group::ALL.len() {
            for i in 0..self.ivars().palette.borrow()[g].len() {
                if contains(self.tile_rect(g, i), p) {
                    return Press::Palette(g, i);
                }
            }
        }
        Press::None
    }

    fn drop_target(&self, p: NSPoint) -> DropAt {
        let press = self.ivars().press.get();
        let Some((mine, _)) = self.tool(press) else {
            return DropAt::Cancel;
        };
        for g in 0..toolbar::Group::ALL.len() {
            let row = self.row_rect(g);
            if !contains(row, p) {
                continue;
            }
            if mine != g {
                return DropAt::Cancel;
            }
            let rects = self.item_rects(&self.preview_keys(g), row);
            let at = rects.iter().filter(|r| p.x > r.origin.x + r.size.width / 2.0).count();
            return DropAt::Insert(g, at);
        }
        if matches!(press, Press::Row(..)) {
            DropAt::Remove
        } else {
            DropAt::Cancel
        }
    }

    pub fn cancel_drag(&self) -> bool {
        let dragging = self.ivars().dragging.replace(false);
        self.ivars().press.set(Press::None);
        self.ivars().drop_at.set(DropAt::Cancel);
        if dragging {
            unsafe { self.setNeedsDisplay(true) };
        }
        dragging
    }

    fn finish_drag(&self, p: NSPoint) {
        let press = self.ivars().press.get();
        let Some((g, key)) = self.tool(press) else { return };
        let target = if self.ivars().dragging.get() {
            self.drop_target(p)
        } else if matches!(press, Press::Palette(..)) && self.hit(p) == press {
            if self.ivars().rows.borrow()[g].contains(&key) {
                DropAt::Remove
            } else {
                DropAt::Insert(g, usize::MAX)
            }
        } else {
            DropAt::Cancel
        };
        self.cancel_drag();
        let mut rows = self.ivars().rows.borrow().clone();
        if edit_row(&mut rows[g], g, &key, target) {
            let order = toolbar::flatten(&rows[0], &rows[1]);
            // Preserve hidden keys this build doesn't know and leave untouched
            // optional tools eligible for future changes to their defaults.
            let mut hidden = crate::settings::toolbar_hidden();
            hidden.retain(|k| k != &key && k != toolbar::SPACE_KEY);
            if target == DropAt::Remove {
                hidden.push(key);
            }
            self.apply(Layout { order, hidden }, true);
        }
        self.set_hover(self.hit(p));
    }

    fn local_point(&self, event: &NSEvent) -> NSPoint {
        let win = unsafe { event.locationInWindow() };
        self.convertPoint_fromView(win, None)
    }

    // ---- drawing ----

    fn render(&self) {
        let t = theme::current();
        let tone = toolbar::icon_tone();
        let dragging = self.ivars().dragging.get();

        let caption = unsafe { NSFont::systemFontOfSize_weight(12.0, NSFontWeightRegular) };
        let heading = unsafe { NSFont::systemFontOfSize_weight(12.0, NSFontWeightMedium) };
        let tile_font = unsafe { NSFont::systemFontOfSize_weight(11.0, NSFontWeightRegular) };
        let secondary = unsafe { NSColor::secondaryLabelColor() };
        let primary = unsafe { NSColor::labelColor() };
        let accent = unsafe { NSColor::controlAccentColor() };
        let hover = self.ivars().hover.get();
        let palette = self.ivars().palette.borrow();
        let rows = self.ivars().rows.borrow();
        let target = self.ivars().drop_at.get();
        let tool = self.tool(if dragging { self.ivars().press.get() } else { hover });
        let hint = tool.as_ref().and_then(|(g, key)| {
            let tip = toolbar::entry(key).map(|e| e.tip.to_owned()).or_else(|| crate::launcher::get(key).map(|t| t.name))?;
            let action = if dragging {
                match target {
                    DropAt::Insert(..) => "Drop here",
                    DropAt::Remove => "Drop to remove",
                    DropAt::Cancel => "Release to cancel",
                }
            } else if matches!(hover, Press::Row(..)) {
                "Drag to reorder or drag out to remove"
            } else if rows[*g].contains(key) {
                "Click to hide"
            } else {
                "Click to add"
            };
            let edit = if *g == 0 && !dragging { "   ·   Right-click to edit or copy" } else { "" };
            Some(format!("{tip}   ·   {action}{edit}"))
        });
        draw_text(
            hint.as_deref()
                .unwrap_or("Click to toggle. Drag to reorder. Right-click a launcher to edit or copy."),
            NSPoint::new(PAD_X, 6.0),
            &caption,
            &secondary,
        );

        // ---- One row per group, each drawn as the window would draw it ----
        for (g, group) in toolbar::Group::ALL.iter().enumerate() {
            let title = format!("{}   ·   {} / {}", group.label(), rows[g].len(), palette[g].len());
            draw_text(&title, NSPoint::new(PAD_X, self.heading_y(g)), &heading, &primary);

            let row = self.row_rect(g);
            // `ns_color`, not `ns_color_bg`: the opacity setting belongs to a window over a desktop,
            // and inside this panel it would show the panel's own background through the preview.
            round_fill(row, ROW_RADIUS, &ns_color(t.bg));
            if dragging && tool.as_ref().is_some_and(|(mine, _)| *mine == g) {
                round_stroke(inset(row, 1.0), ROW_RADIUS, 2.0, &accent);
            } else {
                round_stroke(inset(row, 0.5), ROW_RADIUS, 1.0, &ns_color(t.card_border()));
            }

            let keys = self.preview_keys(g);
            let rects = self.item_rects(&keys, row);

            // Clipped to the row, because the pane is far narrower than a window: a long enough run
            // outgrows it, and the alternative to cutting it is drawing over the pane. Everything is
            // still laid out at full size — only the pixels are cut.
            save_state();
            clip(row);
            if let (Some(a), Some(b)) = (rects.first(), rects.last()) {
                // The capsule recent macOS draws behind a run of adjacent items. One row is one run,
                // which is exactly what makes the row break a capsule break in the window.
                let plate = rect(
                    a.origin.x,
                    row.origin.y + PLATTER_INSET,
                    b.origin.x + b.size.width - a.origin.x,
                    row.size.height - 2.0 * PLATTER_INSET,
                );
                let h = plate.size.height;
                round_fill(plate, h / 2.0, &ns_color(theme::mix(t.fg, t.bg, 0.88)));
            }
            for (i, (k, r)) in keys.iter().zip(rects.iter()).enumerate() {
                if !dragging && hover == Press::Row(g, i) {
                    let bg = rect(
                        r.origin.x + 3.0,
                        r.origin.y + PLATTER_INSET,
                        ITEM_W - 6.0,
                        r.size.height - 2.0 * PLATTER_INSET,
                    );
                    round_fill(bg, bg.size.height / 2.0, &ns_color(theme::mix(t.fg, t.bg, 0.74)));
                }
                self.draw_entry(k, *r, tone);
            }

            // The insertion caret, in the system accent color — the one mark here that must read the
            // same on every theme, so it is deliberately not theme-derived.
            let insertion = match target {
                DropAt::Insert(group, at) if group == g => Some(at),
                _ => None,
            };
            if let Some(drop_at) = insertion {
                let i = drop_at.min(rects.len());
                let x = match (i, rects.get(i.wrapping_sub(1))) {
                    (0, _) => row.origin.x + ROW_PAD,
                    (_, Some(r)) => r.origin.x + r.size.width,
                    (_, None) => row.origin.x + ROW_PAD,
                };
                let caret = rect(
                    x.round() - 1.0,
                    row.origin.y + PLATTER_INSET - 2.0,
                    2.0,
                    row.size.height - 2.0 * (PLATTER_INSET - 2.0),
                );
                round_fill(caret, 1.0, unsafe { &NSColor::controlAccentColor() });
            }
            restore_state();

            // An empty row is a drop target with nothing in it to say so.
            if keys.is_empty() && insertion.is_none() {
                let attrs = make_attrs(&caption, Some(&ns_color(theme::mix(t.fg, t.bg, 0.6))));
                let s = NSString::from_str("Drag a button here");
                let sz = unsafe { s.sizeWithAttributes(Some(&attrs)) };
                unsafe {
                    s.drawAtPoint_withAttributes(
                        NSPoint::new(
                            row.origin.x + ROW_PAD + 6.0,
                            row.origin.y + (row.size.height - sz.height) / 2.0,
                        ),
                        Some(&attrs),
                    )
                };
            }
            // …and a run wider than the pane says so at the cut, rather than looking sliced.
            if rects
                .last()
                .map(|r| r.origin.x + r.size.width > row.origin.x + row.size.width)
                .unwrap_or(false)
            {
                let attrs = make_attrs(&caption, Some(&ns_color(theme::mix(t.fg, t.bg, 0.55))));
                let s = NSString::from_str("…");
                let sz = unsafe { s.sizeWithAttributes(Some(&attrs)) };
                unsafe {
                    s.drawAtPoint_withAttributes(
                        NSPoint::new(
                            row.origin.x + row.size.width - sz.width - 4.0,
                            row.origin.y + (row.size.height - sz.height) / 2.0,
                        ),
                        Some(&attrs),
                    )
                };
            }
        }

        // The catalog follows the system panel, even with a dark terminal and light macOS.
        let panel_tone = unsafe {
            primary
                .colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())
                .map(|c| (c.redComponent(), c.greenComponent(), c.blueComponent()))
                .unwrap_or(tone)
        };
        draw_text("All Tools", NSPoint::new(PAD_X, self.palette_top()), &heading, &primary);
        for (g, group) in toolbar::Group::ALL.iter().enumerate() {
            draw_text(
                group.label(),
                NSPoint::new(PAD_X, self.section_top(g)),
                &tile_font,
                &secondary,
            );
            for (i, k) in palette[g].iter().enumerate() {
                let r = self.tile_rect(g, i);
                let on = rows[g].contains(k);
                let hot = !dragging && hover == Press::Palette(g, i);
                let tint = if on { &accent } else { &primary };
                let alpha = match (on, hot) {
                    (true, true) => 0.21,
                    (true, false) => 0.12,
                    (false, true) => 0.09,
                    (false, false) => 0.035,
                };
                round_fill(r, 8.0, unsafe { &tint.colorWithAlphaComponent(alpha) });
                let edge = unsafe {
                    tint.colorWithAlphaComponent(if hot {
                        0.70
                    } else if on {
                        0.42
                    } else {
                        0.10
                    })
                };
                round_stroke(inset(r, 0.5), 8.0, 1.0, &edge);
                if on {
                    draw_text(
                        "✓",
                        NSPoint::new(r.origin.x + TILE_W - 15.0, r.origin.y + 2.0),
                        &heading,
                        &accent,
                    );
                }
                let icon = rect(
                    r.origin.x + (TILE_W - ICON_BOX) / 2.0,
                    r.origin.y + 8.0,
                    ICON_BOX,
                    ICON_BOX,
                );
                self.draw_entry(k, icon, panel_tone);
                if let Some(label) = toolbar::entry(k).map(|e| e.label.to_owned()).or_else(|| crate::launcher::get(k).map(|t| t.name)) {
                    let attrs = make_attrs(&tile_font, None);
                    let mut caption = label.clone();
                    while unsafe { NSString::from_str(&caption).sizeWithAttributes(Some(&attrs)).width } > TILE_W - 6.0 {
                        if caption.ends_with('…') { caption.pop(); }
                        if caption.pop().is_none() { break; }
                        caption.push('…');
                    }
                    draw_centered(
                        &caption,
                        rect(r.origin.x, r.origin.y + 30.0, TILE_W, 14.0),
                        &tile_font,
                        &primary,
                    );
                }
            }
        }

        if let (true, Some((_, key))) = (dragging, tool) {
            let p = self.ivars().cur.get();
            let r = rect(p.x - ITEM_W / 2.0, p.y - PLATE_H / 2.0, ITEM_W, PLATE_H);
            round_fill(r, PLATE_H / 2.0, &ns_color(t.bg));
            round_stroke(inset(r, 0.5), PLATE_H / 2.0, 1.0, &accent);
            self.draw_entry(&key, r, tone);
        }
    }

    /// One button's icon, centered in `r`.
    fn draw_entry(&self, key: &str, r: NSRect, tone: theme::Rgb) {
        let Some(symbol) = toolbar::entry(key).map(|e| e.symbol.to_owned()).or_else(|| crate::launcher::get(key).map(|t| t.icon)) else { return };
        let box_r = rect(
            r.origin.x + (r.size.width - ICON_BOX) / 2.0,
            r.origin.y + (r.size.height - ICON_BOX) / 2.0,
            ICON_BOX,
            ICON_BOX,
        );
        toolbar::draw_icon(&symbol, box_r, tone);
    }
}

/// Push/pop the drawing state around a clip, on the context `drawRect:` is running in — there is no
/// `NSView` API for a scoped clip, and the state has to be restored or the clip leaks into whatever
/// is drawn next in the same pass.
fn save_state() {
    if let Some(ctx) = unsafe { NSGraphicsContext::currentContext() } {
        unsafe { ctx.saveGraphicsState() };
    }
}

fn restore_state() {
    if let Some(ctx) = unsafe { NSGraphicsContext::currentContext() } {
        unsafe { ctx.restoreGraphicsState() };
    }
}

/// Clip everything drawn after this (until [`restore_state`]) to `r`.
fn clip(r: NSRect) {
    unsafe { NSBezierPath::bezierPathWithRect(r).addClip() };
}

fn contains(r: NSRect, p: NSPoint) -> bool {
    p.x >= r.origin.x && p.x <= r.origin.x + r.size.width && p.y >= r.origin.y && p.y <= r.origin.y + r.size.height
}

/// `r` shrunk by `d` on every side — a stroke is centered on its path, so a border drawn on the
/// rect's own bounds would be half outside it.
fn inset(r: NSRect, d: f64) -> NSRect {
    rect(
        r.origin.x + d,
        r.origin.y + d,
        r.size.width - 2.0 * d,
        r.size.height - 2.0 * d,
    )
}

/// A line of the panel's own text — system label colors, unlike a row's contents, which are the
/// theme's. Same split the theme cards keep: the preview is themed, the chrome around it is not.
fn draw_text(text: &str, at: NSPoint, font: &Retained<NSFont>, color: &Retained<NSColor>) {
    let attrs = make_attrs(font, Some(color));
    unsafe { NSString::from_str(text).drawAtPoint_withAttributes(at, Some(&attrs)) };
}

/// The same, centered in `r` — a tile's label under its icon.
fn draw_centered(text: &str, r: NSRect, font: &Retained<NSFont>, color: &Retained<NSColor>) {
    let attrs = make_attrs(font, Some(color));
    let s = NSString::from_str(text);
    let sz = unsafe { s.sizeWithAttributes(Some(&attrs)) };
    let x = r.origin.x + (r.size.width - sz.width) / 2.0;
    unsafe { s.drawAtPoint_withAttributes(NSPoint::new(x.round(), r.origin.y), Some(&attrs)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolbar_moves_use_indices_after_removing_the_source() {
        let mut row = vec!["claude".into(), "codex".into()];
        assert!(edit_row(&mut row, 0, "gemini", DropAt::Insert(0, usize::MAX)));
        assert!(edit_row(&mut row, 0, "claude", DropAt::Insert(0, 2)));
        assert_eq!(row, ["codex", "gemini", "claude"]);
        assert!(!edit_row(&mut row, 0, "claude", DropAt::Insert(0, 2)));
        assert!(edit_row(&mut row, 0, "gemini", DropAt::Remove));
        assert_eq!(row, ["codex", "claude"]);
    }

    #[test]
    fn invalid_drops_preserve_the_toolbar() {
        let mut row = vec!["copy".into()];
        for target in [DropAt::Insert(0, 0), DropAt::Cancel] {
            assert!(!edit_row(&mut row, 1, "copy", target));
        }
        assert!(!edit_row(&mut row, 1, "paste", DropAt::Remove));
        assert_eq!(row, ["copy"]);
        assert!(edit_row(&mut row, 1, "copy", DropAt::Remove));
        assert!(row.is_empty());
        assert!(edit_row(&mut row, 1, "paste", DropAt::Insert(1, 0)));
        assert_eq!(row, ["paste"]);
    }

    #[test]
    fn undo_restores_hidden_keys_and_a_new_edit_invalidates_redo() {
        let mut h = History::default();
        let before = Layout {
            order: vec!["copy".into()],
            hidden: vec!["future".into()],
        };
        let after = Layout {
            order: vec![],
            hidden: vec![],
        };
        h.record(before.clone());
        assert!(h.step(after.clone(), false) == Some(before.clone()));
        assert!(h.step(before.clone(), true) == Some(after.clone()));
        assert!(h.step(after.clone(), false) == Some(before.clone()));
        h.record(before);
        assert!(h.step(after, true).is_none());
    }
}
