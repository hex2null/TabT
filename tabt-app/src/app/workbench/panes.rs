use super::*;
extern "C" {
    fn tabt_mount_split(
        host: &NSView,
        first: &TermView,
        second: &TermView,
        top: f64,
        vertical: bool,
    );
    fn tabt_unmount_split(host: &NSView);
}
impl AppController {
    pub(super) fn split_terminal(&self, vertical: bool) {
        let Some(a) = self.model.borrow().active else {
            return err("Select a session first.");
        };
        let mut choices = vec![json!([
            "New Session",
            "Open in the current directory",
            "plus"
        ])];
        let mut ids = Vec::new();
        for t in &self.model.borrow().tabs {
            if t.id != a {
                choices.push(json!([t.live_title(), t.cwd(), "terminal"]));
                ids.push(t.id);
            }
        }
        let Some(i) = pick("Choose a Second Terminal", choices, "Split", None) else {
            return;
        };
        if self.model.borrow().active != Some(a) {
            return;
        }
        let b = if i == 0 {
            let (group, cwd) = {
                let m = self.model.borrow();
                (
                    m.group_of(a),
                    m.tabs
                        .iter()
                        .find(|t| t.id == a)
                        .map(Tab::cwd)
                        .unwrap_or_default(),
                )
            };
            let Some(id) = self.spawn_tab(group, String::new(), false, &cwd, 0, false) else {
                return self.alert_spawn_failed();
            };
            self.place_tab_after(group, id, a);
            id
        } else {
            ids[i as usize - 1]
        };
        self.clear_split();
        self.bench.split.set(Some((a, b, vertical)));
        self.jump(b);
        self.save();
    }
    pub(in crate::app) fn mount_split(&self, model: &Model) -> bool {
        let Some((a, b, vertical)) = self.bench.split.get() else {
            return false;
        };
        let lookup = |id| model.tabs.iter().find(|t| t.id == id);
        let (Some(first), Some(second)) = (lookup(a), lookup(b)) else {
            return false;
        };
        unsafe {
            self.placeholder.removeFromSuperview();
            if first.view.superview().is_none() || second.view.superview().is_none() {
                for t in &model.tabs {
                    t.view.removeFromSuperview();
                }
                tabt_mount_split(
                    &self.host,
                    &first.view,
                    &second.view,
                    self.content_offset(),
                    vertical,
                );
            }
            let focus = if model.active == Some(a) {
                first
            } else {
                second
            };
            self.window.makeFirstResponder(Some(&focus.view));
        }
        true
    }
    pub(in crate::app) fn clear_split(&self) {
        if self.bench.split.take().is_some() {
            unsafe { tabt_unmount_split(&self.host) }
        }
    }
    pub(in crate::app) fn unsplit(&self) {
        if self.bench.split.get().is_some() {
            self.clear_split();
            self.layout_active();
        }
    }
    pub fn focus_pane(&self, id: u64) {
        if let Some((a, b, _)) = self.bench.split.get() {
            if (id == a || id == b) && self.model.borrow().active != Some(id) {
                self.jump(id);
            }
        }
    }
    pub(super) fn other_pane(&self) {
        if let Some((a, b, _)) = self.bench.split.get() {
            let current = self.model.borrow().active;
            self.jump(if current == Some(a) { b } else { a });
        }
    }
}
