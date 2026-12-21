//! macOS shell + multi-tab terminal.
//!
//! The left of the window is a custom-drawn sidebar (groups + tabs, see `sidebar.rs`), the right is the terminal container host.
//! [`AppController`](app::AppController) manages multiple sessions: one PTY + one
//! `TermView` per tab, the active tab's view is mounted into the host. Group layout is persisted in ~/.tabt (see `config.rs`
//! and `branding.rs`).
//!
//! Note: must be run as a .app bundle (see the Makefile's `make run`).

#![allow(unexpected_cfgs)] // the objc2 macros trigger this lint on some versions

mod agent;
mod app;
mod branding;
mod card;
mod config;
mod divider;
mod documents;
mod header;
mod menu;
mod placeholder;
mod pty;
mod settings;
mod settings_dialog;
mod sidebar;
mod theme;
mod theme_grid;
mod toggle;
mod toolbar;
mod launcher;
mod toolbar_editor;
mod view;

use objc2::msg_send;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSAutoresizingMaskOptions, NSBackingStoreType,
    NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize, NSString};

use card::{CARD_GAP, CARD_INSET};
use divider::DIVIDER_W;
use sidebar::{SidebarView, SIDEBAR_W};
use toggle::{StripAction, StripButton, TOGGLE_W};

const CONTENT_W: f64 = 1000.0;
const CONTENT_H: f64 = 620.0;

fn main() {
    // The child shell relies on TERM to recognize the terminal type; set it before spawning any thread, so forked children inherit it directly.
    std::env::set_var("TERM", "xterm-256color");
    // Present TabT's own terminal identity instead of inheriting whatever launched us. When TabT is
    // started from Apple Terminal (or a bare binary in one), the shell exports TERM_PROGRAM=Apple_Terminal
    // plus a TERM_SESSION_ID UUID; a child zsh would then source /etc/zshrc_Apple_Terminal and use that
    // *inherited, shared* session id to manage ~/.zsh_sessions/<uuid>.session — so every tab (and the real
    // Terminal.app) fights over one file, printing "rm: …session: No such file or directory". Overriding
    // TERM_PROGRAM (!= Apple_Terminal) disables that script; clearing the stale session id/version avoids
    // leaking another program's identity to the shell. Done in the parent (not post-fork) to stay clear of
    // async-signal-safety limits, and before AppKit starts any thread so every child inherits the clean env.
    // Deliberately the product name, not `branding::APP_NAME`: TERM_PROGRAM is an identity shell
    // integrations match on, so a development build must not look like a different terminal.
    std::env::set_var("TERM_PROGRAM", "TabT");
    std::env::remove_var("TERM_PROGRAM_VERSION");
    std::env::remove_var("TERM_SESSION_ID");

    let mtm = MainThreadMarker::new().expect("must run on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);

    // ---- Font settings (default Menlo; bootstrap overrides it from ~/.tabt) ----
    settings::set(settings::DEFAULT_FAMILY, settings::DEFAULT_SIZE);

    // ---- Window ----
    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(CONTENT_W, CONTENT_H));
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable
        | NSWindowStyleMask::FullSizeContentView;
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            mtm.alloc(),
            rect,
            style,
            NSBackingStoreType::NSBackingStoreBuffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false); }
    // Disable window state restoration, otherwise macOS overrides this contentRect with the last saved window size.
    let _: () = unsafe { msg_send![&*window, setRestorable: false] };
    window.setTitle(&NSString::from_str(branding::APP_NAME));
    // Full-height content: transparent title bar + hidden title so the content view spans the
    // whole window and the traffic lights float over the sidebar's top-left.
    window.setTitlebarAppearsTransparent(true);
    let _: () = unsafe { msg_send![&*window, setTitleVisibility: 1isize] }; // NSWindowTitleVisibilityHidden

    // ---- Layout: container = left sidebar + right terminal host ----
    let container: objc2::rc::Retained<NSView> = unsafe { NSView::initWithFrame(mtm.alloc(), rect) };

    // The sidebar is a floating rounded card inset from the window edges; the terminal host runs
    // from the card's far edge to the window edge. `AppController::relayout` owns both frames from
    // here on — these initial ones only have to be self-consistent.
    let card_frame = NSRect::new(
        NSPoint::new(CARD_INSET, CARD_INSET),
        NSSize::new(SIDEBAR_W, CONTENT_H - 2.0 * CARD_INSET),
    );
    let sidebar = SidebarView::new(mtm, NSRect::new(NSPoint::new(0.0, 0.0), card_frame.size));
    let card = card::new(mtm, card_frame, &sidebar);
    let host_x = CARD_INSET + SIDEBAR_W + CARD_GAP;
    let host_frame = NSRect::new(
        NSPoint::new(host_x, 0.0),
        NSSize::new(CONTENT_W - host_x, CONTENT_H),
    );
    let host: objc2::rc::Retained<NSView> = unsafe { NSView::initWithFrame(mtm.alloc(), host_frame) };

    // Draggable divider bar: sits astride the sidebar/terminal seam.
    let divider = divider::Divider::new(
        mtm,
        NSRect::new(
            NSPoint::new(SIDEBAR_W - DIVIDER_W / 2.0, 0.0),
            NSSize::new(DIVIDER_W, CONTENT_H),
        ),
    );

    // The card's top-strip buttons: search and collapse, floating views the controller parks at the
    // card's far end (and slides off screen with the card on a collapse).
    let btn_frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(TOGGLE_W + 12.0, TOGGLE_W));
    let search_btn = StripButton::new(mtm, btn_frame, StripAction::Search);
    let toggle_btn = StripButton::new(mtm, btn_frame, StripAction::Collapse);

    unsafe {
        // Sidebar card: fixed width, pinned left, resizes with height (the sidebar view inside it
        // fills the card, so it needs no mask of its own — `card::new` sets that).
        card.setAutoresizingMask(
            NSAutoresizingMaskOptions::NSViewHeightSizable
                | NSAutoresizingMaskOptions::NSViewMaxXMargin,
        );
        // Terminal host: fills the rest, resizes with width and height.
        host.setAutoresizingMask(
            NSAutoresizingMaskOptions::NSViewWidthSizable
                | NSAutoresizingMaskOptions::NSViewHeightSizable,
        );
        // Strip buttons: pinned to the top, left-anchored (the controller sets their exact frames
        // in relayout).
        for b in [&search_btn, &toggle_btn] {
            b.setAutoresizingMask(
                NSAutoresizingMaskOptions::NSViewMinYMargin | NSAutoresizingMaskOptions::NSViewMaxXMargin,
            );
        }
        // Divider bar: fixed on the seam (HeightSizable resizes with height, MaxXMargin lets its right side track width).
        divider.setAutoresizingMask(
            NSAutoresizingMaskOptions::NSViewHeightSizable
                | NSAutoresizingMaskOptions::NSViewMaxXMargin,
        );
        // Host first, card above it. Both the terminal and the header fill their whole rect, so with
        // the card underneath the host would clip the card's shadow where it reaches past the
        // CARD_GAP gutter — the gradient would end in a hard line — and would cover the card
        // outright for the whole collapse slide, which is why only the expand used to animate.
        container.addSubview(&host);
        container.addSubview(&card);
        container.addSubview(&divider); // above the seam, takes over dragging
        container.addSubview(&search_btn); // topmost, floats over the card's top strip
        container.addSubview(&toggle_btn);
    }
    window.setContentView(Some(&container));

    // ---- Controller: load layout, bring up sessions ----
    let controller = app::AppController::new(
        mtm,
        window.clone(),
        sidebar.clone(),
        card.clone(),
        host.clone(),
        search_btn.clone(),
        toggle_btn.clone(),
        divider.clone(),
    );
    controller.bootstrap();
    controller.connect_documents();

    // ---- Menu bar + shortcuts (target must stay alive for the app's runtime) ----
    let menu_target = menu::MenuTarget::new(mtm);
    menu_target.set_controller(std::rc::Rc::as_ptr(&controller));
    menu::build_menu(mtm, &app, &menu_target);
    controller.set_toolbar_target(&menu_target); // the toolbar's sidebar button sends toggleSidebar:
    // The same object serves as both the app delegate (save on quit) and the window delegate
    // (re-center traffic lights on resize).
    let _: () = unsafe { msg_send![&*app, setDelegate: &*menu_target] };
    let _: () = unsafe { msg_send![&*window, setDelegate: &*menu_target] };

    controller.place_window(); // the saved position, or centered when there is none
    window.makeKeyAndOrderFront(None);
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    controller.sync_top_strip(); // center the traffic lights + align the toolbar in the taller title bar

    // controller (Rc) and menu_target must live until the event loop ends; app.run() never returns.
    let _controller = controller;
    let _menu_target = menu_target;
    unsafe { app.run() };
}
