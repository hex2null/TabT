//! User-defined toolbar launchers. Only an explicit toolbar click executes a tool.
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    ffi::{c_char, CStr, CString},
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
};

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tool {
    pub key: String,
    pub name: String,
    pub icon: String,
    pub(crate) program: String,
    pub(crate) args: String,
    pub(crate) env: String,
    pub(crate) cwd: String,
    pub new_session: bool,
    pub insert_only: bool,
}

fn path() -> std::path::PathBuf {
    crate::config::dir().join("tools.json")
}

pub fn on_disk() -> Result<Vec<Tool>, String> {
    let data = match fs::read(path()) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.to_string()),
    };
    let tools: Vec<Tool> = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
    validate(&tools)?;
    Ok(tools)
}

pub fn validate(tools: &[Tool]) -> Result<(), String> {
    let mut keys = std::collections::HashSet::new();
    for t in tools {
        if !t.key.starts_with("tool-")
            || t.key[5..].parse::<u128>().is_err()
            || !keys.insert(&t.key)
        {
            return Err("Invalid or duplicate tool ID.".into());
        }
        t.command()?;
    }
    Ok(())
}

pub fn replace(tools: Vec<Tool>) -> Result<(), String> {
    validate(&tools)?;
    save(&tools).map_err(|e| e.to_string())?;
    TOOLS.with(|v| *v.borrow_mut() = Ok(tools));
    Ok(())
}

thread_local! {
    static TOOLS: RefCell<Result<Vec<Tool>, String>> = RefCell::new(on_disk());
}

pub fn all() -> Vec<Tool> {
    TOOLS.with(|v| v.borrow().as_ref().cloned().unwrap_or_default())
}

pub fn get(key: &str) -> Option<Tool> {
    TOOLS.with(|v| {
        v.borrow()
            .as_ref()
            .ok()?
            .iter()
            .find(|t| t.key == key)
            .cloned()
    })
}

fn save(tools: &[Tool]) -> std::io::Result<()> {
    let file = path();
    fs::create_dir_all(crate::config::dir())?;
    let tmp = file.with_extension(format!("{}.tmp", std::process::id()));
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = (|| {
        out.write_all(&serde_json::to_vec_pretty(tools)?)?;
        out.sync_all()?;
        fs::rename(&tmp, file)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

impl Tool {
    pub fn command(&self) -> Result<String, String> {
        self.command_in("${cwd}", "${project}")
    }

    pub fn command_in(&self, cwd: &str, project: &str) -> Result<String, String> {
        if self.new_session && self.insert_only {
            return Err("Conflicting launch modes.".into());
        }
        if self.name.trim().is_empty() || self.name.chars().count() > 36 {
            return Err("Enter a name with 1–36 characters.".into());
        }
        if self.program.trim().is_empty()
            || self.program.starts_with('-')
            || self.program.contains('=')
        {
            return Err(
                "Enter a program name or executable path. Put arguments in the Arguments field."
                    .into(),
            );
        }
        if [
            &self.name,
            &self.program,
            &self.args,
            &self.env,
            &self.cwd,
            &self.icon,
        ]
        .iter()
        .any(|s| s.chars().any(char::is_control))
        {
            return Err("Use one line without control characters.".into());
        }
        if self.icon.is_empty()
            || !self
                .icon
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.')
        {
            return Err("Choose an icon.".into());
        }
        if !self.program.starts_with('/') && self.program.contains(' ') {
            return Err(
                "Enter arguments separately. Use an absolute path if it contains spaces.".into(),
            );
        }
        let vars = shlex::split(&self.env).ok_or("Unclosed quote in environment variables.")?;
        let mut names = std::collections::HashSet::new();
        for var in &vars {
            let (name, _) = var
                .split_once('=')
                .ok_or("Enter environment variables as KEY=value.")?;
            if name.is_empty()
                || name.starts_with(|c: char| c.is_ascii_digit())
                || !name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
                || !names.insert(name)
            {
                return Err(format!("Invalid or duplicate variable name “{name}”."));
            }
        }
        let args = shlex::split(&self.args).ok_or("Unclosed quote in arguments.")?;
        // Expand after tokenizing so a directory with spaces is still one argument.
        let expand = |word: String| word.replace("${cwd}", cwd).replace("${project}", project);
        let mut words: Vec<_> = vars.into_iter().map(expand).collect();
        words.push(self.program.clone());
        words.extend(args.into_iter().map(expand));
        if words.iter().any(|s| s.chars().any(char::is_control)) {
            return Err("The directory contains control characters.".into());
        }
        let quoted = shlex::try_join(words.iter().map(String::as_str))
            .map_err(|_| "Invalid argument format.")?;
        let cmd = format!("/usr/bin/env {quoted}");
        let cmd = if self.cwd.is_empty() {
            cmd
        } else {
            if !self.cwd.starts_with('/') {
                return Err("Enter an absolute working directory.".into());
            }
            let dir = shlex::try_quote(&self.cwd).map_err(|_| "Invalid directory format.")?;
            format!("(cd {dir} && {cmd})")
        };
        if cmd.len() > 960 {
            return Err("The command is too long. Shorten the arguments or use a script.".into());
        }
        Ok(cmd)
    }
}

extern "C" {
    fn tabt_edit_launcher(initial: *const c_char, error: *const c_char) -> *mut c_char;
    fn tabt_launcher_error(message: *const c_char);
}

pub fn error(message: &str) {
    if let Ok(c) = CString::new(message) {
        unsafe { tabt_launcher_error(c.as_ptr()) };
    }
}

/// A fresh key is assigned only on save. Duplicating a tool never changes its original.
pub fn edit(key: &str) -> Option<(String, bool)> {
    let mut tools = TOOLS
        .with(|v| v.borrow().clone())
        .map_err(|e| error(&format!("Could not read tools.json. {e}")))
        .ok()?;
    let mut tool = get(key).unwrap_or_else(|| {
        let template = crate::toolbar::entry(key);
        Tool {
            name: template
                .map(|e| format!("{} Copy", e.label))
                .unwrap_or_default(),
            icon: template.map(|e| e.symbol).unwrap_or("terminal").into(),
            program: if key == "cursor" { "cursor-agent" } else { key }.into(),
            new_session: true,
            ..Tool::default()
        }
    });
    let mut feedback = String::new();
    loop {
        let input = CString::new(serde_json::to_vec(&tool).ok()?).ok()?;
        let message = CString::new(feedback).ok()?;
        let raw = unsafe { tabt_edit_launcher(input.as_ptr(), message.as_ptr()) };
        if raw.is_null() {
            return None;
        }
        let result = unsafe { serde_json::from_slice::<Tool>(CStr::from_ptr(raw).to_bytes()) };
        unsafe { libc::free(raw.cast()) };
        tool = result
            .map_err(|e| error(&format!("Could not read launcher settings. {e}")))
            .ok()?;
        let delete = tool.key == "delete";
        let added = tool.key.is_empty();
        if delete {
            tools.retain(|t| t.key != key);
            tool.key = key.into();
        } else {
            if let Err(e) = tool.command() {
                feedback = e;
                continue;
            }
            if added {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()?;
                tool.key = format!("tool-{}", now.as_nanos());
                tools.push(tool.clone());
            } else {
                *tools.iter_mut().find(|t| t.key == key)? = tool.clone();
            }
        }
        // Another window may have changed the shared catalog while this form was open.
        if !TOOLS.with(|v| *v.borrow() == on_disk()) {
            error("Another window changed the launchers. Reopen the app before editing.");
            return None;
        }
        save(&tools)
            .map_err(|e| error(&format!("Could not save the launcher. {e}")))
            .ok()?;
        TOOLS.with(|v| *v.borrow_mut() = Ok(tools));
        return Some((tool.key, added));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Tool {
        Tool {
            name: "Review".into(),
            icon: "terminal".into(),
            program: "codex".into(),
            ..Tool::default()
        }
    }

    #[test]
    fn args_and_env_keep_spaces_and_literal_metacharacters() {
        let mut tool = example();
        tool.args = r#"--profile "work team" '$(echo unexpected)' "" "a'b" ";" "#.into();
        tool.env = r#"MODE=dev NOTE="it's ready" EMPTY="#.into();
        let command = tool.command().unwrap();
        assert_eq!(
            shlex::split(&command).unwrap(),
            [
                "/usr/bin/env",
                "MODE=dev",
                "NOTE=it's ready",
                "EMPTY=",
                "codex",
                "--profile",
                "work team",
                "$(echo unexpected)",
                "",
                "a'b",
                ";",
            ]
        );
    }

    #[test]
    fn invalid_variables_and_terminal_controls_are_rejected() {
        let mut tool = example();
        for env in [
            "A=1 A=2", "A-B=x", "1A=x", "=x", "A", "A='", "A=x\r", "A=x\n", "A=\x1b",
        ] {
            tool.env = env.into();
            assert!(tool.command().is_err());
        }
        tool.env.clear();
        tool.args = "'unfinished".into();
        assert!(tool.command().is_err());
        tool.args.clear();
        tool.cwd = "relative".into();
        assert!(tool.command().is_err());
    }

    #[test]
    fn shell_receives_literal_arguments_and_scoped_environment() {
        let mut tool = example();
        tool.program = "/usr/bin/printf".into();
        tool.args = r#"'%s' '$(echo unexpected); $HOME' "#.into();
        tool.cwd = "/tmp".into();
        tool.env = "TEST_TABT_SCOPE_ONLY=1".into();
        let script = format!(
            "{}; printf ':%s' \"$TEST_TABT_SCOPE_ONLY\"",
            tool.command().unwrap()
        );
        let result = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .env_remove("TEST_TABT_SCOPE_ONLY")
            .output()
            .unwrap();
        assert!(result.status.success());
        assert_eq!(result.stdout, b"$(echo unexpected); $HOME:");
    }
}
