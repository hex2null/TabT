use super::*;
// A portable profile deliberately excludes live layouts, transcripts, shell executables
// and private key contents. Only explicit local actions can start imported commands.
#[derive(Serialize, Deserialize)]
struct Portable {
    version: u8,
    theme: String,
    font: String,
    size: f64,
    opacity: f64,
    padding: f64,
    scrollback: usize,
    cursor: String,
    blink: bool,
    new_dir: String,
    right: bool,
    width: f64,
    order: Vec<String>,
    hidden: Vec<String>,
    tools: Vec<Tool>,
    profiles: Profiles,
}
impl Portable {
    fn validate(&self) -> Result<(), String> {
        if self.version != 1 {
            return Err("Unsupported settings version.".into());
        }
        if !(8.0..=40.0).contains(&self.size)
            || !(0.5..=1.).contains(&self.opacity)
            || !(0.0..=settings::MAX_PAD).contains(&self.padding)
            || !(100..=200_000).contains(&self.scrollback)
            || !(MIN_SIDEBAR_W..=MAX_SIDEBAR_W).contains(&self.width)
        {
            return Err("Appearance or scrollback value out of range.".into());
        }
        for s in [&self.font, &self.theme]
            .into_iter()
            .chain(&self.hidden)
            .chain(&self.order)
        {
            if s.chars().any(char::is_control) || s.len() > 256 {
                return Err("Invalid text in settings.".into());
            }
        }
        for key in self.order.iter().chain(&self.hidden) {
            if !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-".contains(c))
            {
                return Err("Invalid tool ID.".into());
            }
        }
        launcher::validate(&self.tools)?;
        let mut seen = std::collections::HashSet::new();
        for (list, ssh) in [(&self.profiles.projects, false), (&self.profiles.ssh, true)] {
            for p in list {
                if p.id == 0 || !seen.insert(p.id) {
                    return Err("Missing or duplicate project or host ID.".into());
                }
                p.validate(ssh)?;
            }
        }
        Ok(())
    }
    fn read(path: &Path) -> Result<Self, String> {
        if fs::metadata(path).map_err(|e| e.to_string())?.len() > 4 * 1024 * 1024 {
            return Err("The settings file exceeds 4 MB.".into());
        }
        let data = fs::read(path).map_err(|e| e.to_string())?;
        let bundle: Self = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
        bundle.validate()?;
        Ok(bundle)
    }
    fn write(&self, path: &Path) -> Result<(), String> {
        self.validate()?;
        let data = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        if data.len() > 4 * 1024 * 1024 {
            return Err("The settings file exceeds 4 MB.".into());
        }
        write_private(path, &data).map_err(|e| e.to_string())
    }
}
impl AppController {
    fn portable(&self) -> Result<Portable, String> {
        Ok(Portable {
            version: 1,
            theme: theme::name_of(self.style.get()),
            font: settings::family(),
            size: settings::size(),
            opacity: settings::opacity(),
            padding: settings::pad(),
            scrollback: settings::scrollback(),
            cursor: settings::cursor_shape().name().into(),
            blink: settings::cursor_blink(),
            new_dir: settings::new_tab_dir().name().into(),
            right: self.sidebar_right.get(),
            width: self.sidebar_w.get(),
            order: settings::toolbar_order(),
            hidden: settings::toolbar_hidden(),
            tools: launcher::on_disk()?,
            profiles: read_profiles()?,
        })
    }
    fn import_bundle(&self, path: &Path) -> Result<(), String> {
        let next = Portable::read(path)?;
        let info=format!("This replaces appearance and toolbar settings, tools ({}), projects ({}) and SSH profiles ({}). Only import trusted files. TabT will back up your settings and keep open sessions.",next.tools.len(),next.profiles.projects.len(),next.profiles.ssh.len());
        if !confirm(self.mtm, "Import Settings?", &info, "Import") {
            return Ok(());
        }
        let old = self.portable()?;
        let backup = config::dir().join(format!("backup-{}.json", stamp()));
        old.write(&backup)?;
        save_profiles(&next.profiles)?;
        if let Err(e) = launcher::replace(next.tools) {
            save_profiles(&old.profiles)?;
            return Err(e);
        }
        settings::set(&next.font, next.size);
        settings::set_cursor_shape(settings::CursorShape::from_name(&next.cursor));
        settings::set_cursor_blink(next.blink);
        settings::set_pad(next.padding);
        settings::set_opacity(next.opacity);
        settings::set_new_tab_dir(settings::NewTabDir::from_name(&next.new_dir));
        settings::set_toolbar_hidden(next.hidden);
        settings::set_toolbar_order(next.order);
        self.sidebar_w.set(next.width);
        self.sidebar_right.set(next.right);
        let idx = theme::index_of(&next.theme);
        self.style.set(idx);
        theme::set(theme::by_index(idx));
        self.toolbar.rebuild();
        self.sync_blink_timer();
        self.sync_window_chrome();
        self.relayout();
        self.reflow_all();
        self.set_scrollback(next.scrollback);
        self.refresh_sidebar();
        if let Some(d) = self.settings_dialog.borrow().as_ref() {
            d.seed_values();
        }
        err(format!(
            "Settings imported. Backup saved to {}",
            backup.display()
        ));
        Ok(())
    }
    pub(super) fn exchange(&self, action: Exchange) {
        let (path, pull) = if action == Exchange::Sync {
            let pref = config::dir().join("sync-folder");
            let mut folder = fs::read_to_string(&pref).unwrap_or_default();
            if !Path::new(&folder).is_dir() {
                let Some(dir) = file("Choose a Synced Folder", false, true) else {
                    return;
                };
                folder = dir;
            }
            let path = Path::new(&folder).join("TabT.json");
            let choices = vec![
                json!([
                    "Push Local Settings",
                    path.display().to_string(),
                    "arrow.up.circle"
                ]),
                json!([
                    "Pull Shared Settings",
                    "Back up local settings before importing",
                    "arrow.down.circle"
                ]),
                json!(["Change Sync Folder", folder, "folder"]),
            ];
            let Some(i) = pick(
                "Manual Sync via iCloud Drive or a Shared Folder",
                choices,
                "Continue",
                None,
            ) else {
                return;
            };
            if i == 2 {
                let Some(new) = file("Choose a New Sync Folder", false, true) else {
                    return;
                };
                if let Err(e) = write_private(&pref, new.as_bytes()) {
                    err(e);
                }
                return;
            }
            if let Err(e) = write_private(&pref, folder.as_bytes()) {
                return err(e);
            }
            (path, i == 1)
        } else {
            let Some(path) = file(
                if action == Exchange::Export {
                    "Export TabT Settings"
                } else {
                    "Import TabT Settings"
                },
                action == Exchange::Export,
                false,
            ) else {
                return;
            };
            (PathBuf::from(path), action == Exchange::Import)
        };
        if pull {
            if let Err(e) = self.import_bundle(&path) {
                err(e);
            }
        } else {
            if path.starts_with(config::dir()) && path.file_name().is_some_and(|n| n != "TabT.json")
            {
                return err("Choose a location outside the settings folder.");
            }
            if !confirm(self.mtm,"Export Settings?",&format!("This will overwrite any existing file at {}. Environment variables, commands and host details are saved as plain text. Terminal output and private key contents are excluded.",path.display()),"Export"){return;}
            if let Err(e) = self.portable().and_then(|p| p.write(&path)) {
                err(e);
            } else {
                err("Settings exported.");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn portable_preferences_round_trip_and_reject_malformed_data() {
        let mut p = Portable {
            version: 1,
            theme: "Default".into(),
            font: "Menlo".into(),
            size: 13.0,
            opacity: 0.9,
            padding: 10.0,
            scrollback: 5000,
            cursor: "block".into(),
            blink: false,
            new_dir: "active".into(),
            right: true,
            width: 240.0,
            order: vec!["codex".into()],
            hidden: vec![],
            tools: vec![],
            profiles: Profiles::default(),
        };
        let path = std::env::temp_dir().join(format!("tabt-prefs-{}.json", stamp()));
        p.write(&path).unwrap();
        assert_eq!(Portable::read(&path).unwrap().order, ["codex"]);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
        fs::remove_file(path).unwrap();
        p.version = 2;
        assert!(p.validate().is_err());
        p.version = 1;
        p.order.push("copy\nfont_size=3".into());
        assert!(p.validate().is_err());
        p.order.clear();
        p.width = 0.0;
        assert!(p.validate().is_err());
    }
}
