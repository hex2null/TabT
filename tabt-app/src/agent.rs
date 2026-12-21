//! Local agent recognition and sidebar hints. Never infer success from silence.
use tabt_core::{Grid, Progress};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Agent {
    Claude,
    Codex,
}

impl Agent {
    pub fn detect(pid: libc::pid_t) -> Option<Self> {
        let mut buf = [0u8; 4096];
        let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
        if n <= 0 {
            return None;
        }
        Self::from_path(std::str::from_utf8(&buf[..n as usize]).ok()?)
    }

    fn from_path(path: &str) -> Option<Self> {
        let (dir, name) = path.rsplit_once('/')?;
        match name {
            "codex" => Some(Self::Codex),
            "claude" => Some(Self::Claude),
            _ if dir.ends_with("/claude/versions") => Some(Self::Claude),
            _ => None,
        }
    }

    pub fn label(self, title: &str, pinned: bool, directory: impl FnOnce() -> String) -> String {
        let name = self.name();
        let generic = title
            .trim_start_matches(['✳', '✻', '✽', '✶', '✢', '·'])
            .trim();
        if !pinned
            && (generic.eq_ignore_ascii_case(name)
                || (self == Self::Claude && generic.eq_ignore_ascii_case("Claude Code")))
        {
            format!("{name} · {}", directory())
        } else if title
            .to_ascii_lowercase()
            .contains(&name.to_ascii_lowercase())
        {
            title.to_owned()
        } else if pinned {
            format!("{title} · {name}")
        } else {
            format!("{name} · {title}")
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
        }
    }
}

// Codex updates OSC 0 several times a second. Keep one stable title per task.
pub fn stable_title(title: &str) -> &str {
    match title.split_once(' ') {
        Some((frame, rest))
            if !frame.is_empty() && "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏".contains(frame) && frame.chars().count() == 1 =>
        {
            rest
        }
        _ => title,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Idle,
    Running,
    Waiting,
    Error,
    Ended,
}

impl Status {
    pub fn attention(self) -> bool {
        matches!(self, Self::Waiting | Self::Error)
    }

    pub fn sample(progress: Option<Progress>, screen: Option<&Grid>) -> Self {
        match progress {
            Some(Progress::Error) => return Self::Error,
            Some(Progress::Paused) => return Self::Waiting,
            _ => {}
        }
        let Some(grid) = screen else {
            return Self::Running;
        };
        // Inspect only the live footer, independent of scrollback and selection.
        let mut line = String::with_capacity(grid.cols);
        let mut busy = stable_title(grid.title()) != grid.title();
        for row in (grid.rows.saturating_sub(10)..grid.rows).rev() {
            line.clear();
            line.extend(
                (0..grid.cols)
                    .map(|col| grid.cell(col, row).ch)
                    .filter(|&ch| ch != '\0'),
            );
            line.make_ascii_lowercase();
            let text = line.trim();
            if text.starts_with("would you like to run the following command?")
                || text.starts_with("do you want to proceed?")
                || (text.contains("enter to confirm") && text.contains("esc to cancel"))
            {
                return Self::Waiting;
            }
            busy |= text.contains("esc to interrupt");
        }
        if busy || matches!(progress, Some(Progress::Working | Progress::Percent(_))) {
            Self::Running
        } else {
            Self::Idle
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_binaries_only() {
        assert_eq!(Agent::from_path("/opt/bin/codex"), Some(Agent::Codex));
        assert_eq!(
            Agent::from_path("/home/u/.local/share/claude/versions/2.1.0"),
            Some(Agent::Claude)
        );
        assert_eq!(Agent::from_path("/bin/claude-helper"), None);
    }

    #[test]
    fn generic_titles_show_directory_and_pinned_names_stay_first() {
        assert_eq!(
            Agent::Claude.label("✳ Claude Code", false, || "tabt".into()),
            "Claude · tabt"
        );
        assert_eq!(
            Agent::Codex.label("Review", true, || unreachable!()),
            "Review · Codex"
        );
        assert_eq!(
            Agent::Codex.label("Codex review", false, || unreachable!()),
            "Codex review"
        );
    }

    #[test]
    fn progress_and_live_footer() {
        let mut g = Grid::new(80, 20);
        g.feed(b"Do you want to proceed?\x1b[20;1H");
        assert_eq!(Status::sample(None, Some(&g)), Status::Idle);
        g.feed("⠋ Working (esc to interrupt)".as_bytes());
        assert_eq!(Status::sample(None, Some(&g)), Status::Running);
        g.feed(b"\r\x1b[KEnter to confirm  Esc to cancel");
        assert_eq!(
            Status::sample(Some(Progress::Working), Some(&g)),
            Status::Waiting
        );
        assert_eq!(
            Status::sample(Some(Progress::Error), Some(&g)),
            Status::Error
        );
        assert_eq!(Status::sample(None, None), Status::Running);
        assert_eq!(
            Status::sample(Some(Progress::Paused), None),
            Status::Waiting
        );
    }

    #[test]
    fn spinner_is_transient() {
        let mut g = Grid::new(20, 4);
        for frame in ["⠋", "⠹"] {
            g.feed(format!("\x1b]0;{frame} project\x07").as_bytes());
            assert_eq!(stable_title(g.title()), "project");
            assert_eq!(Status::sample(None, Some(&g)), Status::Running);
        }
        g.feed(b"\x1b]0;project\x07");
        assert_eq!(Status::sample(None, Some(&g)), Status::Idle);
    }
}
