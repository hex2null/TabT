//! Move a tab between two running instances. The local ID is never reused:
//! callbacks, reader and view must all belong to the destination controller.
use super::{AppController, SessionState};
use crate::{documents, sidebar::SidebarView};
use objc2_foundation::NSString;
use serde::{Deserialize, Serialize};
use std::ffi::c_void;
use tabt_core::Grid;

const MAX_TRANSFER: usize = 128 * 1024 * 1024;

#[derive(Default)]
struct Packet(Vec<u8>);

impl std::io::Write for Packet {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > MAX_TRANSFER - self.0.len() {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn encode<T: Serialize>(value: &T) -> postcard::Result<Vec<u8>> {
    postcard::to_io(value, Packet::default()).map(|p| p.0)
}

fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> postcard::Result<T> {
    let (value, trailing) = postcard::take_from_bytes(bytes)?;
    if !trailing.is_empty() {
        return Err(postcard::Error::DeserializeBadEncoding);
    }
    Ok(value)
}

extern "C" {
    pub(super) fn tabt_start_transfers(view: &SidebarView, owner: *const c_void);
    fn tabt_send_tab(pid: i32, bytes: *const u8, len: usize, master: i32, markdown: bool) -> bool;
    fn tabt_move_markdown(id: u64, pid: i32) -> bool;
    fn tabt_drag_feedback(title: &NSString);
    fn tabt_drag_end() -> i32;
    fn tabt_drop_failed();
}

// Borrow the grid while sending. Only the receiving side allocates a new grid.
#[derive(Serialize, Deserialize)]
struct Session<G> {
    #[serde(deserialize_with = "metadata")]
    title: String,
    pinned: bool,
    dot: u8,
    locked: bool,
    #[serde(deserialize_with = "metadata")]
    cwd: String,
    #[serde(deserialize_with = "metadata")]
    shell: String,
    shell_pid: i32,
    state: SessionState,
    title_job: Option<i32>,
    progress: Option<(i32, tabt_core::Progress)>,
    grid: G,
}

fn metadata<'de, D: serde::Deserializer<'de>>(de: D) -> Result<String, D::Error> {
    let value = <&str>::deserialize(de)?;
    if value.len() > 4096 {
        return Err(serde::de::Error::custom("oversized metadata"));
    }
    Ok(value.to_owned())
}

impl AppController {
    pub fn drag_feedback(&self, id: u64) {
        let title = if documents::is_document(id) {
            self.documents
                .borrow()
                .iter()
                .find(|d| d.id == id)
                .map(|d| d.title.clone())
                .unwrap_or_default()
        } else {
            self.tab_title(id)
        };
        unsafe { tabt_drag_feedback(&NSString::from_str(&title)) };
    }

    // Returning true consumes a drop outside the source sidebar, including
    // cancelled drops. Never fall back to a local reorder at the same y.
    pub fn finish_drag(&self, id: u64) -> bool {
        let pid = unsafe { tabt_drag_end() };
        if pid == 0 {
            return false;
        }
        if pid < 0 {
            return true;
        }
        let ok = if documents::is_document(id) {
            unsafe { tabt_move_markdown(id, pid) }
        } else {
            self.move_session(id, pid)
        };
        if !ok {
            unsafe { tabt_drop_failed() };
        }
        true
    }

    fn move_session(&self, id: u64, pid: i32) -> bool {
        let (bytes, fd) = {
            let m = self.model.borrow();
            let Some(t) = m.tabs.iter().find(|t| t.id == id) else {
                return false;
            };
            if t.view.has_pending_input() {
                return false;
            }
            let grid = t.view.grid();
            let session = Session {
                title: t.title.clone(),
                pinned: t.pinned,
                dot: t.dot,
                locked: t.locked,
                cwd: t.cwd(),
                shell: t.shell.clone(),
                shell_pid: t.shell_pid,
                state: t.state,
                title_job: t.title_job,
                progress: t.progress,
                grid: &*grid,
            };
            let Ok(bytes) = encode(&session) else {
                return false;
            };
            (bytes, t.master_fd)
        };
        if !unsafe { tabt_send_tab(pid, bytes.as_ptr(), bytes.len(), fd, false) } {
            return false;
        }
        // This only closes our descriptor. The receiver already owns its copy.
        self.close_tab_impl(id);
        true
    }

    fn install_session(&self, mut data: Session<Grid>, fd: i32, y: f64) -> u64 {
        let live = matches!(data.state, SessionState::Idle | SessionState::Running);
        if live != (fd >= 0) || (live && data.shell_pid <= 0) {
            return 0;
        }
        if data.title.len() > 4096
            || data.cwd.len() > 4096
            || data.shell.len() > 4096
            || !data.grid.prepare_transfer(
                crate::settings::scrollback(),
                super::history_budget(self.model.borrow().tabs.len() + 1),
            )
        {
            return 0;
        }
        let at = self.sidebar.incoming_drop(&self.snapshot(), y);
        let session = live.then_some((fd, data.shell_pid, data.shell));
        let id = self.new_tab(
            None,
            data.title,
            data.pinned,
            &data.cwd,
            data.dot,
            data.locked,
            session,
        );
        {
            let mut m = self.model.borrow_mut();
            m.place_tab(id, at);
            let t = m.tabs.last_mut().expect("new_tab appends the session");
            t.state = data.state;
            t.status = match data.state {
                SessionState::Ended => super::Status::Ended,
                SessionState::Running => super::Status::Running,
                _ => super::Status::Idle,
            };
            t.progress = data.progress;
            t.title_job = data.title_job;
            t.osc_title =
                crate::config::sanitize_label(crate::agent::stable_title(data.grid.title()));
            t.view
                .install_grid(data.grid, t.state == SessionState::Ended);
        }
        if self.collapsed.get() {
            self.toggle_sidebar();
        }
        self.select(id);
        self.sidebar.reveal_active_row();
        self.save();
        id
    }
}

#[no_mangle]
unsafe extern "C" fn tabt_accept_terminal(
    owner: *const AppController,
    bytes: *const u8,
    size: usize,
    fd: i32,
    y: f64,
) -> u64 {
    if owner.is_null() || bytes.is_null() || size == 0 || size > MAX_TRANSFER {
        return 0;
    }
    let data = std::slice::from_raw_parts(bytes, size);
    let Ok(session) = decode(data) else {
        return 0;
    };
    (*owner).install_session(session, fd, y)
}

#[no_mangle]
unsafe extern "C" fn tabt_rollback_terminal(owner: *const AppController, id: u64) {
    (*owner).close_tab_impl(id);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_rejects_inconsistent_dimensions_and_extra_bytes() {
        let mut grid = Grid::new(10, 3);
        grid.cols = usize::MAX;
        let mut packet = encode(&grid).unwrap();
        let mut moved: Grid = decode(&packet).unwrap();
        assert!(!moved.prepare_transfer(5000, tabt_core::HISTORY_BYTES));
        packet.push(0);
        assert!(decode::<Grid>(&packet).is_err());
    }

    #[test]
    fn grid_survives_move_in_the_middle_of_an_escape_sequence() {
        let mut grid = Grid::new(20, 3);
        grid.feed(b"first\r\nsecond\r\nthird\r\nfourth\x1b[?1049h\x1b[?2004h\x1b[31");
        let bytes = encode(&grid).unwrap();
        let mut moved: Grid = decode(&bytes).unwrap();
        assert!(moved.prepare_transfer(5000, tabt_core::HISTORY_BYTES));
        assert!(moved.alt_screen() && moved.bracketed_paste());
        moved.feed(b"mX");
        grid.feed(b"mX");
        assert_eq!(moved.cell(0, 0), grid.cell(0, 0));
        moved.feed(b"\x1b[?1049l");
        assert!(moved.buf_text().contains("first"));
        assert!(moved.buf_text().contains("fourth"));
    }
}
