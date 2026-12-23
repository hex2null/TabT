use super::*;
#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub(in crate::app) struct Profile {
    pub(super) id: u64,
    pub(super) name: String,
    pub(in crate::app) directory: String,
    env: String,
    start: String,
    pub(super) host: String,
    user: String,
    port: String,
    identity: String,
}
#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
pub(super) struct Profiles {
    pub(super) projects: Vec<Profile>,
    pub(super) ssh: Vec<Profile>,
}
pub(super) fn read_profiles() -> Result<Profiles, String> {
    match fs::read(config::dir().join("projects.json")) {
        Ok(data) => serde_json::from_slice(&data).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Profiles::default()),
        Err(e) => Err(e.to_string()),
    }
}
pub(super) fn save_profiles(p: &Profiles) -> Result<(), String> {
    write_private(
        &config::dir().join("projects.json"),
        &serde_json::to_vec_pretty(p).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())
}
fn quote(words: &[&str]) -> Result<String, String> {
    if words.iter().any(|s| s.chars().any(char::is_control)) {
        return Err("Control characters are not allowed.".into());
    }
    shlex::try_join(words.iter().copied()).map_err(|e| format!("{e:?}"))
}
fn short_name(line: &str) -> &str {
    line.strip_prefix('@').unwrap_or_else(|| {
        line.split_whitespace()
            .next()
            .unwrap_or("")
            .rsplit('/')
            .next()
            .unwrap_or("")
    })
}
impl Profile {
    fn ssh_command(&self) -> Result<String, String> {
        let valid = |value: &str| {
            !value.starts_with('-')
                && value
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        };
        if self.host.is_empty()
            || self.host.starts_with('-')
            || !self
                .host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || ".:_-%".contains(c))
            || !valid(&self.user)
        {
            return Err("Check the hostname and username.".into());
        }
        let mut words = vec!["/usr/bin/ssh"];
        if !self.port.is_empty() {
            if self.port.parse::<u16>().unwrap_or(0) == 0 {
                return Err("Enter a port from 1 to 65535.".into());
            }
            words.extend(["-p", &self.port]);
        }
        if !self.user.is_empty() {
            words.extend(["-l", &self.user]);
        }
        if !self.identity.is_empty() {
            if !self.identity.starts_with('/') {
                return Err("Enter an absolute path to the identity file.".into());
            }
            words.extend(["-i", &self.identity]);
        }
        words.push(&self.host);
        quote(&words)
    }
    fn commands(&self) -> impl Iterator<Item = &str> {
        let mut quote = None;
        let mut escaped = false;
        self.start
            .split(move |ch| {
                if escaped {
                    escaped = false;
                } else if ch == '\\' && quote != Some('\'') {
                    escaped = true;
                } else if quote == Some(ch) {
                    quote = None;
                } else if quote.is_none() {
                    match ch {
                        '\'' | '"' => quote = Some(ch),
                        ';' => return true,
                        _ => {}
                    }
                }
                false
            })
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
    fn command(&self, line: &str) -> Result<String, String> {
        if line.is_empty() && self.env.is_empty() {
            return Ok(String::new());
        }
        let mut tool = if let Some(name) = line.strip_prefix('@') {
            launcher::all()
                .into_iter()
                .find(|t| t.name == name)
                .ok_or_else(|| format!("Launcher “{name}” was not found."))?
        } else {
            let tokens = shlex::split(line).ok_or("Unclosed quote in startup command.")?;
            let shell = settings::shell();
            let fallback = if shell.is_empty() {
                std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into())
            } else {
                shell
            };
            Tool {
                name: "Project".into(),
                icon: "terminal".into(),
                program: tokens.first().cloned().unwrap_or(fallback),
                args: shlex::try_join(tokens.iter().skip(1).map(String::as_str))
                    .map_err(|_| "Invalid arguments.")?,
                ..Tool::default()
            }
        };
        if tool.insert_only {
            return Err("Insert Only tools cannot run as startup commands.".into());
        }
        tool.cwd.clear();
        tool.env = format!("{} {}", self.env, tool.env);
        let cmd = tool.command_in(&self.directory, &self.directory)?;
        Ok(if line.is_empty() {
            format!("exec {cmd}")
        } else {
            cmd
        })
    }
    pub(super) fn validate(&self, ssh: bool) -> Result<(), String> {
        if [&self.env, &self.start, &self.identity]
            .iter()
            .any(|s| s.chars().any(char::is_control))
        {
            return Err("Settings cannot contain control characters.".into());
        }
        if self.name.is_empty() || self.name.len() > 128 || self.name.chars().any(char::is_control)
        {
            return Err("Enter a valid name.".into());
        }
        if ssh {
            self.ssh_command()?;
        } else {
            if !self.directory.starts_with('/') || self.directory.chars().any(char::is_control) {
                return Err("Choose a project folder.".into());
            }
            if self.commands().count() > 12 {
                return Err("A project can start up to 12 commands at once.".into());
            }
            self.command("")?;
            for cmd in self.commands() {
                if !cmd.starts_with('@') {
                    self.command(cmd)?;
                }
            }
        }
        Ok(())
    }
}
impl AppController {
    pub(super) fn profiles(&self, ssh: bool) {
        let data = match read_profiles() {
            Ok(p) => p,
            Err(e) => return err(e),
        };
        let list = if ssh { &data.ssh } else { &data.projects };
        if list.is_empty() {
            self.edit_profile(ssh, None, None);
            return;
        }
        let rows = list
            .iter()
            .map(|p| {
                if ssh {
                    json!([p.name, p.host, "network"])
                } else {
                    json!([p.name, p.directory, "folder"])
                }
            })
            .collect();
        let Some(i) = pick(
            if ssh {
                "SSH Connections"
            } else {
                "Project Workspaces"
            },
            rows,
            "Choose",
            Some("New…"),
        ) else {
            return;
        };
        if i < 0 {
            return self.edit_profile(ssh, None, None);
        }
        self.profile_actions(&list[i as usize], ssh);
    }
    fn profile_actions(&self, p: &Profile, ssh: bool) {
        let mut rows = vec![
            json!([
                if ssh { "Connect" } else { "Open Project" },
                if ssh { &p.host } else { &p.directory },
                "play"
            ]),
            json!([
                "Edit Profile",
                "Change the name and launch options",
                "pencil"
            ]),
            json!(["Delete Profile", "Keep open sessions", "trash"]),
        ];
        if !ssh {
            rows.push(json!([
                "Run All Commands",
                "Open a new project session for each command",
                "play.circle"
            ]));
            rows.push(json!(["New Project Terminal", p.directory, "terminal"]));
            for cmd in p.commands() {
                rows.push(json!([cmd, "Run separately", "bolt"]));
            }
        }
        let Some(i) = pick(&p.name, rows, "Run", None) else {
            return;
        };
        match i {
            0 => self.launch_profile(p, ssh),
            1 => self.edit_profile(ssh, Some(p.clone()), None),
            2 => {
                if !confirm(self.mtm, "Delete Profile?", &p.name, "Delete") {
                    return;
                }
                let mut data = match read_profiles() {
                    Ok(d) => d,
                    Err(e) => return err(e),
                };
                let list = if ssh {
                    &mut data.ssh
                } else {
                    &mut data.projects
                };
                list.retain(|v| v.id != p.id);
                if let Err(e) = save_profiles(&data) {
                    return err(e);
                }
                if !ssh {
                    for g in self.model.borrow_mut().groups_mut() {
                        if g.project == p.id {
                            g.project = 0;
                        }
                    }
                    self.save();
                }
            }
            _ => {
                let gi = self.ensure_group(p);
                if i == 3 {
                    self.run_project(gi, p);
                } else {
                    let line = if i == 4 {
                        ""
                    } else {
                        p.commands().nth(i as usize - 5).unwrap_or("")
                    };
                    self.project_tab(gi, p, line);
                }
            }
        }
    }
    pub fn group_project(&self, gi: usize) {
        if let Some(p) = self.project_for(gi) {
            self.profile_actions(&p, false);
        } else {
            self.edit_profile(false, None, Some(gi));
        }
    }
    pub(in crate::app) fn project_for(&self, gi: usize) -> Option<Profile> {
        let id = self.model.borrow().group(gi)?.project;
        if id == 0 {
            return None;
        }
        read_profiles()
            .ok()?
            .projects
            .into_iter()
            .find(|p| p.id == id)
    }
    fn edit_profile(&self, ssh: bool, old: Option<Profile>, group: Option<usize>) {
        let new = old.is_none();
        let mut p = old.unwrap_or_else(|| Profile {
            id: stamp() as u64,
            ..Profile::default()
        });
        if !ssh && new {
            let Some(dir) = file("Choose Project Folder", false, true) else {
                return;
            };
            p.name = group.map(|gi| self.group_name(gi)).unwrap_or_else(|| {
                Path::new(&dir)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            });
            p.directory = dir;
        }
        let mut info=if ssh{"Enter a hostname or alias from ~/.ssh/config. The system SSH client handles password prompts."}else{"Separate commands with semicolons. Use @Name for a custom launcher. All commands run when the project first opens. Variables are stored as plain text. Omit secrets."}.to_string();
        loop {
            let fields = if ssh {
                json!([
                    ["Name", p.name, "Development Server"],
                    ["Host or Alias", p.host, "example.org"],
                    ["Username", p.user, "Optional"],
                    ["Port", p.port, "Use SSH defaults"],
                    ["Identity File", p.identity, "Optional absolute path"]
                ])
            } else {
                json!([
                    ["Name", p.name, "Project name"],
                    ["Directory", p.directory, "Absolute path"],
                    ["Environment", p.env, "MODE=dev"],
                    ["Commands", p.start, "codex; npm run dev; @Review"]
                ])
            };
            let Some(values) = form(
                if ssh {
                    "SSH Connections"
                } else {
                    "Project Workspaces"
                },
                &info,
                fields,
                "Save",
                None,
            ) else {
                return;
            };
            let v: Vec<_> = values.iter().map(|s| s.trim().to_string()).collect();
            p.name = v[0].clone();
            if ssh {
                p.host = v[1].clone();
                p.user = v[2].clone();
                p.port = v[3].clone();
                p.identity = v[4].clone();
            } else {
                p.directory = v[1].clone();
                p.env = v[2].clone();
                p.start = v[3].clone();
            }
            if let Err(e) = p.validate(ssh) {
                info = e;
                continue;
            }
            if !ssh && !Path::new(&p.directory).is_dir() {
                info = "Enter an existing folder.".into();
                continue;
            }
            let mut data = match read_profiles() {
                Ok(d) => d,
                Err(e) => return err(e),
            };
            let list = if ssh {
                &mut data.ssh
            } else {
                &mut data.projects
            };
            if list.iter().any(|v| v.id != p.id && v.name == p.name) {
                info = "This name is already in use.".into();
                continue;
            }
            if let Some(t) = list.iter_mut().find(|v| v.id == p.id) {
                *t = p.clone();
            } else {
                list.push(p.clone());
            }
            if let Err(e) = save_profiles(&data) {
                return err(e);
            }
            if !ssh {
                if let Some(gi) = group {
                    if let Some(g) = self.model.borrow_mut().group_mut(gi) {
                        g.project = p.id;
                    }
                }
                for g in self.model.borrow_mut().groups_mut() {
                    if g.project == p.id {
                        g.name = p.name.clone();
                    }
                }
                self.save();
                self.refresh_sidebar();
            }
            if new {
                self.profile_actions(&p, ssh);
            }
            break;
        }
    }
    fn ensure_group(&self, p: &Profile) -> usize {
        let mut m = self.model.borrow_mut();
        let existing = m.groups().position(|g| g.project == p.id);
        if let Some(gi) = existing {
            return gi;
        }
        let gi = m.group_count();
        m.items.push(Node::Group(Group {
            project: p.id,
            name: p.name.clone(),
            collapsed: false,
            tabs: vec![],
        }));
        gi
    }
    pub(super) fn launch_profile(&self, p: &Profile, ssh: bool) {
        if let Err(e) = p.validate(ssh) {
            return err(e);
        }
        if ssh {
            match p.ssh_command() {
                Ok(cmd) => self.launch_named(None, &p.name, "", &cmd),
                Err(e) => err(e),
            }
        } else {
            let gi = self.ensure_group(p);
            let first = self
                .model
                .borrow()
                .group(gi)
                .and_then(|g| g.tabs.first().copied());
            if let Some(id) = first {
                self.jump(id);
            } else {
                self.run_project(gi, p);
            }
        }
    }
    fn run_project(&self, gi: usize, p: &Profile) {
        if !Path::new(&p.directory).is_dir() {
            return err(format!("Folder not found — {}", p.directory));
        }
        if p.commands().next().is_none() {
            return self.project_tab(gi, p, "");
        }
        let commands: Result<Vec<_>, _> = p
            .commands()
            .map(|line| p.command(line).map(|cmd| (line, cmd)))
            .collect();
        match commands {
            Err(e) => err(e),
            Ok(items) => {
                for (line, cmd) in items {
                    self.launch_named(Some(gi), short_name(line), &p.directory, &cmd);
                }
            }
        }
    }
    pub(in crate::app) fn project_tab(&self, gi: usize, p: &Profile, line: &str) {
        match p.command(line) {
            Ok(cmd) => self.launch_named(Some(gi), short_name(line), &p.directory, &cmd),
            Err(e) => err(e),
        }
    }
    fn launch_named(&self, group: Option<usize>, name: &str, dir: &str, cmd: &str) {
        if !dir.is_empty() && !Path::new(dir).is_dir() {
            return err(format!("Folder not found — {dir}"));
        }
        let Some(id) = self.spawn_tab(
            group,
            config::sanitize_label(name),
            !name.is_empty(),
            dir,
            0,
            false,
        ) else {
            return self.alert_spawn_failed();
        };
        self.jump(id);
        if !cmd.is_empty() {
            self.run_in_active(cmd);
        }
        self.save();
    }
    pub(super) fn persistent_session(&self) {
        let Some(v)=form("Persistent Session (tmux)","Requires tmux on this Mac. Enter the same name to reconnect. Press Ctrl+B then D to detach and keep the session running after you quit TabT.",json!([["Session Name","main","Letters, digits, underscores or hyphens"]]),"Start or Attach",None)else{return};
        let name = v[0].trim();
        if name.is_empty()
            || name.starts_with('-')
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-".contains(c))
        {
            return err("Invalid session name.");
        }
        let bin = ["/opt/homebrew/bin/tmux", "/usr/local/bin/tmux"]
            .into_iter()
            .find(|s| Path::new(s).is_file())
            .unwrap_or("tmux");
        self.launch_named(
            None,
            &format!("tmux · {name}"),
            "",
            &format!("{bin} -L tabt new-session -A -s {name}"),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ssh_preserves_identity_and_uses_openssh_defaults() {
        let mut p = Profile {
            host: "dev-machine".into(),
            ..Default::default()
        };
        assert_eq!(p.ssh_command().unwrap(), "/usr/bin/ssh dev-machine");
        p.user = "demo".into();
        p.port = "2222".into();
        p.identity = "/tmp/My Key".into();
        assert_eq!(
            shlex::split(&p.ssh_command().unwrap()).unwrap(),
            [
                "/usr/bin/ssh",
                "-p",
                "2222",
                "-l",
                "demo",
                "-i",
                "/tmp/My Key",
                "dev-machine"
            ]
        );
    }
    #[test]
    fn ssh_rejects_option_injection_and_invalid_ports() {
        for host in [
            "",
            "-oSomething",
            "user@host",
            "server; whoami",
            "bad\nname",
        ] {
            assert!(Profile {
                host: host.into(),
                ..Default::default()
            }
            .ssh_command()
            .is_err());
        }
        for port in ["65536", "0", "ssh"] {
            assert!(Profile {
                host: "example.org".into(),
                port: port.into(),
                ..Default::default()
            }
            .ssh_command()
            .is_err());
        }
    }
    #[test]
    fn project_separators_respect_quotes_and_escapes() {
        let p = Profile {
            start: r#"echo 'a;b'; echo "c;d"; echo e\;f"#.into(),
            ..Default::default()
        };
        assert_eq!(
            p.commands().collect::<Vec<_>>(),
            ["echo 'a;b'", r#"echo "c;d""#, r"echo e\;f"]
        );
    }
    #[test]
    fn projects_apply_environment_and_quoted_arguments() {
        let p = Profile {
            name: "app".into(),
            directory: "/tmp/My Project".into(),
            start: "codex --profile 'my profile'; npm run dev".into(),
            env: "MODE=test".into(),
            ..Default::default()
        };
        p.validate(false).unwrap();
        assert_eq!(p.commands().count(), 2);
        let cmd = p.command(p.commands().next().unwrap()).unwrap();
        assert_eq!(
            shlex::split(&cmd).unwrap(),
            [
                "/usr/bin/env",
                "MODE=test",
                "codex",
                "--profile",
                "my profile"
            ]
        );
        assert_eq!(
            shlex::split(&p.command("echo '${project}'").unwrap()).unwrap(),
            ["/usr/bin/env", "MODE=test", "echo", "/tmp/My Project"]
        );
    }
}
