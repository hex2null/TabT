//! Workbench actions share the controller's existing sessions, focus and layout.
mod history;
use history::archived;
mod panes;
mod portable;
mod profiles;
use super::*;
use crate::config::write_private;
use crate::launcher::{self, Tool};
use profiles::{read_profiles, save_profiles, Profiles};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    ffi::{c_char, CStr, CString},
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

extern "C" {
    fn tabt_panel(spec: *const c_char) -> *mut c_char;
    fn tabt_activity(count: i32, message: *const c_char);
}
fn panel(spec: Value) -> Option<Value> {
    let data = CString::new(spec.to_string()).ok()?;
    // The native panel returns a strdup-owned string, or null on cancellation.
    let raw = unsafe { tabt_panel(data.as_ptr()) };
    if raw.is_null() {
        return None;
    }
    let value = unsafe { serde_json::from_slice(CStr::from_ptr(raw).to_bytes()) };
    unsafe { libc::free(raw.cast()) };
    value.ok()
}
fn pick(title: &str, rows: Vec<Value>, ok: &str, extra: Option<&str>) -> Option<i64> {
    let icon = match title {
        "Command Palette" => "command",
        "SSH Connections" => "network",
        "Project Workspaces" => "folder",
        "History and Notifications" => "clock",
        "Choose a Second Terminal" => "rectangle.split.2x1",
        s if s.starts_with("Session Activity") => "bell",
        _ => "list.bullet",
    };
    let n = rows.len() as i64;
    let v = panel(
        json!({"kind":"list","symbol":icon,"title":title,"rows":rows,"ok":ok,"extra":extra}),
    )?;
    v[0].as_i64()
        .filter(|i| (*i >= 0 && *i < n) || (*i == -1 && extra.is_some()))
}
fn form(
    title: &str,
    info: &str,
    fields: Value,
    ok: &str,
    extra: Option<&str>,
) -> Option<Vec<String>> {
    let count = fields.as_array()?.len();
    let values: Vec<String> = serde_json::from_value(panel(
        json!({"kind":"form","title":title,"info":info,"fields":fields,"ok":ok,"extra":extra}),
    )?)
    .ok()?;
    (values.len() == count).then_some(values)
}
fn file(title: &str, save: bool, folder: bool) -> Option<String> {
    Some(
        panel(json!({"kind":"file","title":title,"save":save,"folder":folder}))?[0]
            .as_str()?
            .into(),
    )
}
pub(super) fn stamp() -> u128 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}
fn err(s: impl ToString) {
    launcher::error(&s.to_string())
}

#[derive(Clone, Copy, PartialEq)]
enum Exchange {
    Export,
    Import,
    Sync,
}

/// Menu items and palette results share their label, shortcut, icon and action.
type Action = (
    &'static str,
    &'static str,
    bool,
    &'static str,
    fn(&AppController),
);
pub const ACTIONS: &[Action] = &[
    (
        "Command Palette…",
        "k",
        true,
        "command",
        AppController::palette,
    ),
    (
        "Session Activity…",
        "j",
        true,
        "bell",
        AppController::activity_center,
    ),
    ("Project Workspaces…", "p", true, "folder", |c| {
        c.profiles(false)
    }),
    (
        "Find in Terminal…",
        "f",
        true,
        "magnifyingglass",
        AppController::find_output,
    ),
    (
        "Reopen Closed Session",
        "t",
        true,
        "arrow.uturn.backward",
        AppController::reopen,
    ),
    (
        "Split Left and Right…",
        "d",
        false,
        "rectangle.split.2x1",
        |c| c.split_terminal(true),
    ),
    (
        "Split Top and Bottom…",
        "d",
        true,
        "rectangle.split.1x2",
        |c| c.split_terminal(false),
    ),
    (
        "Focus Other Pane",
        "]",
        true,
        "arrow.left.arrow.right",
        AppController::other_pane,
    ),
    (
        "Exit Split View",
        "",
        false,
        "rectangle",
        AppController::unsplit,
    ),
    ("SSH Connections…", "", false, "network", |c| {
        c.profiles(true)
    }),
    (
        "Persistent Session (tmux)…",
        "",
        false,
        "terminal",
        AppController::persistent_session,
    ),
    (
        "History and Notifications…",
        "",
        false,
        "gearshape",
        AppController::privacy,
    ),
    (
        "Export Settings…",
        "",
        false,
        "square.and.arrow.up",
        |c| c.exchange(Exchange::Export),
    ),
    (
        "Import Settings…",
        "",
        false,
        "square.and.arrow.down",
        |c| c.exchange(Exchange::Import),
    ),
    (
        "Sync Settings…",
        "",
        false,
        "arrow.triangle.2.circlepath",
        |c| c.exchange(Exchange::Sync),
    ),
    (
        "New Session",
        "",
        false,
        "plus",
        AppController::add_tab_default,
    ),
    (
        "New Group",
        "",
        false,
        "folder.badge.plus",
        AppController::add_group_default,
    ),
    (
        "Customize Toolbar…",
        "",
        false,
        "wrench",
        AppController::customize_toolbar,
    ),
    (
        "Settings…",
        "",
        false,
        "gearshape",
        AppController::open_settings,
    ),
];
#[derive(Default)]
pub(super) struct State {
    closed: RefCell<Vec<Closed>>,
    last_save: Cell<u128>,
    next_save: Cell<usize>,
    last_alerts: RefCell<Vec<(u64, Status, bool, bool)>>,
    pub(super) split: Cell<Option<(u64, u64, bool)>>,
    history: Cell<bool>,
    notifications: Cell<bool>,
}
struct Closed {
    title: String,
    cwd: String,
    group: Option<String>,
    dot: u8,
    pinned: bool,
    text: String,
}
fn sidecar(ext: &str) -> Option<PathBuf> {
    config::file().map(|f| f.with_extension(ext))
}
fn history_path(key: u128) -> Option<PathBuf> {
    let dir = sidecar("history")?;
    fs::symlink_metadata(&dir)
        .ok()?
        .is_dir()
        .then(|| dir.join(format!("{key}.txt")))
}
fn tail(s: &str) -> String {
    let start = s
        .match_indices('\n')
        .rev()
        .nth(2000)
        .map_or(0, |(i, _)| i + 1);
    let mut start = start.max(s.len().saturating_sub(512 * 1024));
    while !s.is_char_boundary(start) {
        start += 1;
    }
    s[start..].to_owned()
}
fn state_name(tab: &Tab) -> &'static str {
    if tab.bell {
        return "Bell";
    }
    if tab.activity && !tab.status.attention() && !tab.finished {
        return "New output";
    }
    if tab.state == SessionState::Dormant {
        return "Not started";
    }
    match tab.status {
        Status::Error => "Error",
        Status::Waiting => "Waiting for input",
        Status::Ended => "Exited",
        Status::Running => "Running",
        Status::Idle if tab.finished => "Task finished",
        Status::Idle => "Idle",
    }
}
impl AppController {
    pub fn workbench(&self, action: usize) {
        if let Some((_, _, _, _, run)) = ACTIONS.get(action) {
            run(self);
        }
    }
    fn jump(&self, id: u64) {
        self.select(id);
        self.sidebar.show_new_session();
    }
    fn palette(&self) {
        let mut rows = Vec::new();
        let mut ids = Vec::new();
        {
            let m = self.model.borrow();
            for id in m.order() {
                if let Some(t) = m.tabs.iter().find(|t| t.id == id) {
                    rows.push(json!([
                        t.live_title(),
                        format!("{}   ·   {}", state_name(t), t.cwd()),
                        "terminal"
                    ]));
                    ids.push(id);
                }
            }
        }
        for doc in self.documents.borrow().iter() {
            ids.push(doc.id);
            rows.push(json!([doc.title, doc.cwd, "doc.text"]));
        }
        let tools = launcher::all();
        for t in &tools {
            rows.push(json!([t.name, "Launcher", "play"]));
        }
        let Profiles { projects, ssh } = read_profiles().unwrap_or_default();
        for p in &ssh {
            rows.push(json!([p.name, format!("SSH · {}", p.host), "network"]));
        }
        for p in &projects {
            rows.push(json!([p.name, p.directory, "folder"]));
        }
        for (title, key, shift, symbol, _) in &ACTIONS[1..] {
            let hint = if key.is_empty() {
                "Workbench".to_owned()
            } else {
                format!("{}⌘{}", if *shift { "⇧" } else { "" }, key.to_uppercase())
            };
            rows.push(json!([title, hint, symbol]));
        }
        let Some(i) = pick("Command Palette", rows, "Run", None) else {
            return;
        };
        let i = i as usize;
        if let Some(id) = ids.get(i) {
            return self.jump(*id);
        }
        let i = i - ids.len();
        if let Some(t) = tools.get(i) {
            return self.run_launcher(t.clone());
        }
        let i = i - tools.len();
        if let Some(p) = ssh.get(i) {
            return self.launch_profile(p, true);
        }
        let i = i - ssh.len();
        if let Some(p) = projects.get(i) {
            return self.launch_profile(p, false);
        }
        self.workbench(i - projects.len() + 1);
    }
    fn alerts(&self) -> Vec<(u64, Status, bool, bool)> {
        self.model
            .borrow()
            .tabs
            .iter()
            .filter(|t| t.bell || t.activity || t.finished || t.status.attention())
            .map(|t| (t.id, t.status, t.bell, t.finished))
            .collect()
    }
    pub(super) fn refresh_activity(&self) {
        let now = self.alerts();
        if *self.bench.last_alerts.borrow() == now {
            return;
        }
        let prev = self.bench.last_alerts.replace(now.clone());
        let fresh = now.iter().find(|e| {
            !prev.contains(e)
                && (e.1.attention() || e.2 || e.3)
                && (!self.window.isKeyWindow() || self.model.borrow().active != Some(e.0))
        });
        let note = fresh
            .filter(|_| self.bench.notifications.get())
            .and_then(|e| {
                self.model
                    .borrow()
                    .tabs
                    .iter()
                    .find(|t| t.id == e.0)
                    .and_then(|t| {
                        CString::new(format!("{} · {}", t.live_title(), state_name(t))).ok()
                    })
            });
        unsafe {
            tabt_activity(
                now.len() as i32,
                note.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
            )
        }
        self.refresh_sidebar();
    }
    pub fn activity_center(&self) {
        let mut entries: Vec<_> = self
            .model
            .borrow()
            .tabs
            .iter()
            .map(|t| {
                let urgent = t.bell || t.status.attention();
                let rank = if urgent {
                    0
                } else if t.finished || t.activity {
                    1
                } else if t.status == Status::Running {
                    2
                } else {
                    3
                };
                (
                    rank,
                    t.id,
                    json!([
                        format!("{}   ·   {}", state_name(t), t.live_title()),
                        t.cwd(),
                        (["bell.fill", "circle.fill", "play.circle", "terminal"][rank])
                    ]),
                )
            })
            .collect();
        entries.sort_by_key(|v| v.0);
        let count = |rank| entries.iter().filter(|v| v.0 == rank).count();
        let title = format!(
            "Session Activity · Pending {} · Unread {} · Running {}",
            count(0),
            count(1),
            count(2)
        );
        match pick(
            &title,
            entries.iter().map(|e| e.2.clone()).collect(),
            "Switch",
            Some("Mark All as Read"),
        ) {
            Some(-1) => {
                for t in &mut self.model.borrow_mut().tabs {
                    t.mark_seen();
                }
                self.refresh_activity();
                self.refresh_sidebar();
            }
            Some(i) => self.jump(entries[i as usize].1),
            None => {}
        }
    }
    fn find_output(&self) {
        let Some((id, view)) = ({
            let m = self.model.borrow();
            m.tabs
                .iter()
                .find(|t| Some(t.id) == m.active)
                .map(|t| (t.id, t.view.clone()))
        }) else {
            return err("Select a session first.");
        };
        let (base, cols, alt) = {
            let g = view.grid();
            (
                if g.alt_screen() {
                    g.view_base()
                } else {
                    g.buf_top()
                },
                g.cols,
                g.alt_screen(),
            )
        };
        let text = view.text();
        let mut lines: Vec<_> = text
            .lines()
            .enumerate()
            .filter(|(_, line)| !line.trim().is_empty())
            .collect();
        lines.reverse();
        if lines.is_empty() {
            return err("This session has no output yet.");
        }
        let rows: Vec<_> = lines
            .iter()
            .map(|(i, line)| json!([line, format!("Line {}", base + i + 1), "text.alignleft"]))
            .collect();
        let Some(result) = panel(
            json!({"kind":"list","title":"Find in Terminal","rows":rows,"ok":"Jump to Match","output":true,"hint":"Search output, select with ↑ or ↓, then press Return","symbol":"magnifyingglass"}),
        ) else {
            return;
        };
        let Some(i) = result[0].as_u64() else { return };
        let range = result[1]
            .as_u64()
            .zip(result[2].as_u64())
            .map(|(a, b)| (a as usize, b as usize));
        let Some(&(offset, line)) = lines.get(i as usize) else {
            return;
        };
        if self.model.borrow().active != Some(id)
            || !view.highlight_line(base + offset, cols, alt, line, range)
        {
            err("The output changed. Search again.");
        }
    }
    pub(super) fn init_bench(&self) {
        self.bench
            .history
            .set(sidecar("record").is_some_and(|p| p.exists()));
        self.bench
            .notifications
            .set(sidecar("notify").is_some_and(|p| p.exists()));
    }
    pub(super) fn maintain_history(&self) {
        let enabled = self.bench.history.get();
        if !enabled {
            return;
        }
        if !history::open() {
            self.bench.history.set(false);
            err("History is unavailable. Check Keychain access. Saved files were left in place.");
            return;
        }
        let live = self
            .model
            .borrow()
            .tabs
            .iter()
            .map(|t| t.archive)
            .collect::<Vec<_>>();
        if let Err(e) = history::maintain(enabled, &live) {
            err(format!(
                "Some history files could not be migrated or removed. {e}"
            ));
        }
    }

    fn privacy(&self) {
        let h = self.bench.history.get();
        let n = self.bench.notifications.get();
        let rows = vec![
            json!([
                "Save Terminal History",
                if h {
                    "On · Turn off and clear saved history"
                } else {
                    "Off · Save up to 2,000 lines per session"
                },
                "clock"
            ]),
            json!([
                "Background Notifications",
                if n {
                    "On · Turn off notifications"
                } else {
                    "Off · Notify on prompts, errors, bells and completed tasks"
                },
                "bell"
            ]),
            json!([
                "Clear Recently Closed",
                "Remove closed sessions from memory",
                "trash"
            ]),
        ];
        let Some(i) = pick("History and Notifications", rows, "Change", None) else {
            return;
        };
        if i == 2 {
            self.bench.closed.borrow_mut().clear();
            return;
        }
        let (flag, key) = if i == 0 {
            (&self.bench.history, "record")
        } else {
            (&self.bench.notifications, "notify")
        };
        if i == 0
            && !confirm(
                self.mtm,
                if h {
                    "Turn off history and delete saved output?"
                } else {
                    "Save terminal history on this Mac?"
                },
                "Terminal output may contain secrets. History is encrypted locally using a Keychain key and excluded from settings exports. Saved output expires after 30 days without updates.",
                "Confirm",
            )
        {
            return;
        }
        if i == 0 && !h && !history::open() {
            return err("Cannot access the Keychain. History remains off.");
        }
        let Some(path) = sidecar(key) else { return };
        let result = if flag.get() {
            fs::remove_file(path)
        } else {
            write_private(&path, b"1")
        };
        if let Err(e) = result {
            return err(e);
        }
        flag.set(!flag.get());
        if i == 0 {
            if h {
                self.bench.closed.borrow_mut().clear();
                if let Err(e) = history::maintain(false, &[]) {
                    err(format!("Some saved history could not be deleted. {e}"));
                }
            } else {
                self.checkpoint(true);
            }
        }
    }
    pub(super) fn checkpoint(&self, force: bool) {
        if !self.bench.history.get() {
            return;
        }
        let now = stamp();
        let start = if force { 0 } else { self.bench.next_save.get() };
        if start == 0 {
            if !force && now.saturating_sub(self.bench.last_save.get()) < 15_000_000_000 {
                return;
            }
            self.bench.last_save.set(now);
        }
        self.bench.next_save.set(0);
        let Some(dir) = sidecar("history") else {
            return;
        };
        if fs::create_dir_all(&dir).is_err() || !fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
            return;
        }
        let m = self.model.borrow();
        for (index, t) in m.tabs.iter().enumerate().skip(start) {
            if t.state == SessionState::Dormant || t.view.grid().alt_screen() {
                continue;
            }
            let seq = t.view.output_seq();
            if !force && t.saved_seq.get() == Some(seq) {
                continue;
            }
            if let Some(path) = history_path(t.archive) {
                let text = tail(&t.view.grid().buf_tail(2000));
                if history::save(&path, &text).is_ok() {
                    t.saved_seq.set(Some(seq));
                }
                // Spread periodic encryption and disk I/O across sampler ticks.
                if !force && index + 1 < m.tabs.len() {
                    self.bench.next_save.set(index + 1);
                    break;
                }
            }
        }
    }
    pub(super) fn restore_output(&self, t: &Tab) {
        if self.bench.history.get() {
            let text = archived(t.archive);
            t.view.restore_text(&text);
        }
    }
    pub(super) fn remember(&self, id: u64) {
        let m = self.model.borrow();
        let Some(t) = m.tabs.iter().find(|t| t.id == id) else {
            return;
        };
        let mut closed = self.bench.closed.borrow_mut();
        closed.push(Closed {
            title: t.display_title(),
            cwd: t.cwd(),
            group: m
                .group_of(id)
                .and_then(|gi| m.group(gi))
                .map(|g| g.name.clone()),
            dot: t.dot,
            pinned: t.pinned,
            text: if !self.bench.history.get() {
                String::new()
            } else if t.state == SessionState::Dormant {
                archived(t.archive)
            } else if t.view.grid().alt_screen() {
                String::new()
            } else {
                tail(&t.view.grid().buf_tail(2000))
            },
        });
        if closed.len() > 10 {
            closed.remove(0);
        }
    }
    fn reopen(&self) {
        let Some(c) = self.bench.closed.borrow_mut().pop() else {
            return err("There are no recently closed sessions.");
        };
        let group = self
            .model
            .borrow()
            .groups()
            .position(|g| Some(&g.name) == c.group.as_ref());
        let Some(id) = self.spawn_tab(group, c.title.clone(), c.pinned, &c.cwd, c.dot, false)
        else {
            self.bench.closed.borrow_mut().push(c);
            return self.alert_spawn_failed();
        };
        if let Some(t) = self.model.borrow().tabs.iter().find(|t| t.id == id) {
            t.view.restore_text(&c.text);
        }
        self.jump(id);
        self.save();
    }
}
pub(super) fn remove_archive(key: u128) {
    if let Some(path) = history_path(key) {
        let _ = fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn checkpoint_is_bounded_without_splitting_utf8() {
        let lines = "abc\n".repeat(3000);
        assert_eq!(tail(&lines).lines().count(), 2000);
        let big = "\u{6d4b}\u{8bd5}".repeat(100_000);
        let saved = tail(&big);
        assert!(saved.len() <= 512 * 1024);
        assert!(big.ends_with(&saved));
    }

    #[test]
    fn shortcuts_do_not_conflict_with_each_other() {
        let mut used = std::collections::HashSet::new();
        for &(_, key, shift, _, _) in ACTIONS {
            if !key.is_empty() {
                assert!(used.insert((key, shift)));
            }
        }
    }
}
