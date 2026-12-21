use crate::{app::AppController, settings, theme, view::ns_color};
use objc2::rc::Retained;
use objc2_app_kit::{NSColor, NSFont};
use objc2_foundation::NSString;
use pulldown_cmark::{html, Event, Options, Parser};

pub fn sync_theme() {
    let t = theme::current();
    unsafe {
        tabt_document_theme(
            &ns_color(t.bg),
            &ns_color(t.fg),
            &ns_color(t.card_bg()),
            &ns_color(t.accent()),
            &settings::font(),
        );
    }
}

extern "C" {
    fn tabt_document_theme(
        bg: &NSColor,
        fg: &NSColor,
        card: &NSColor,
        accent: &NSColor,
        font: &NSFont,
    );
    pub fn tabt_start_workspaces(window: &objc2_app_kit::NSWindow, owner: *const std::ffi::c_void);
    pub fn tabt_set_terminal_window(
        window: &objc2_app_kit::NSWindow,
        controller: *const std::ffi::c_void,
    );
    pub fn tabt_show_document(id: u64, host: &objc2_app_kit::NSView, band: f64);
    pub fn tabt_hide_document();
    pub fn tabt_close_markdown(id: u64);
    pub fn tabt_save_markdown();
    pub fn tabt_toggle_preview();
    pub fn tabt_focus_document();
    pub fn tabt_set_markdown_handler(button: &objc2_app_kit::NSButton);
    pub fn tabt_refresh_markdown_handler(button: &objc2_app_kit::NSButton);
    pub fn tabt_new_instance();
    pub fn tabt_new_markdown();
    pub fn tabt_open_document();
    pub fn tabt_close_document_window() -> bool;
    pub fn tabt_review_documents() -> bool;
}

// Document IDs occupy a separate range from the terminal session counter.
pub fn is_document(id: u64) -> bool {
    id >= 1 << 62
}

// Installed after bootstrap. The controller lives for the entire AppKit run loop.
#[no_mangle]
unsafe extern "C" fn tabt_document_changed(
    controller: *const AppController,
    id: u64,
    title: &NSString,
    path: &NSString,
    activate: bool,
) {
    (*controller).document_changed(id, title.to_string(), path.to_string(), activate);
}

#[no_mangle]
unsafe extern "C" fn tabt_document_closed(controller: *const AppController, id: u64) {
    (*controller).document_closed(id);
}

fn render(source: &str) -> String {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES;
    let events = Parser::new_ext(source, options).map(|event| match event {
        Event::Html(text) | Event::InlineHtml(text) => Event::Text(text),
        other => other,
    });
    let mut body = String::new();
    html::push_html(&mut body, events);
    body
}

// The AppKit caller consumes this +1 reference under ARC.
#[no_mangle]
extern "C" fn tabt_markdown_html(source: &NSString) -> *mut NSString {
    Retained::into_raw(NSString::from_str(&render(&source.to_string())))
}

#[cfg(test)]
mod tests {
    #[test]
    fn renders_blocks_and_escapes_embedded_html() {
        let html = super::render("# Heading\n\n- [x] done\n\n<script>alert(1)</script>");
        assert!(html.contains("<h1>Heading</h1>"));
        assert!(html.contains("checkbox"));
        assert!(html.contains("&lt;script&gt;"));
    }
}
