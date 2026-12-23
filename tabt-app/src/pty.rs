//! PTY spawning used in step 2.
//!
//! Brings over the openpty / fork / exec details verified one by one in step 1's `pty-echo`,
//! but no longer takes over stdin — the GUI process has no controlling terminal of its own. This only
//! spawns a PTY running a login shell and returns the master-side fd for the GUI to read/write. SIGWINCH/window-size following
//! is left to a later milestone (the window size is fixed for now, cols/rows computed once).

use std::ffi::CString;
use std::os::unix::io::RawFd;

use std::ptr;
use std::sync::Once;

/// Spawns a PTY running a login shell and returns the master fd (already set to non-blocking) plus
/// the shell's pid, or `None` if the PTY/process itself could not be created (`openpty`/`fork`
/// failed — e.g. the process is out of file descriptors — or the configured shell is not an
/// executable). A `None` here means only this one new tab fails to open; it must never bring down
/// the rest of the app (existing tabs keep running).
/// The pid is the shell's own pid *and* its process group id (it calls `setsid()`), letting the
/// caller compare against `tcgetpgrp` to detect a foreground job (see `has_foreground_job`).
/// The third element is the shell that was actually exec'd. The caller cannot re-derive it later:
/// `resolve_shell` reads the *current* Settings value, which is what the next tab will use, not
/// what this one is running — changing the setting deliberately leaves existing shells alone.
pub fn spawn(cols: u16, rows: u16, cwd: &str) -> Option<(RawFd, libc::pid_t, String)> {
    install_reaper();
    let shell = resolve_shell()?;
    let (fd, pid) = unsafe { spawn_inner(cols, rows, cwd, &shell)? };
    Some((fd, pid, shell))
}

/// Fallback shell, used when nothing is configured and `$SHELL` is unset. Every macOS install has
/// it, and it is what the app shipped with before the setting existed.
const DEFAULT_SHELL: &str = "/bin/zsh";

/// The shell to exec: the Settings → Shell value, else `$SHELL`, else [`DEFAULT_SHELL`].
///
/// A *configured* shell that is not executable is an error the user can see and fix, so it fails
/// the tab (and raises the caller's alert) instead of quietly falling back to zsh — a silent
/// fallback would look like the setting was ignored. An unusable `$SHELL`, which the user did not
/// choose here, does fall back.
fn resolve_shell() -> Option<String> {
    let configured = crate::settings::shell();
    if !configured.is_empty() {
        return executable(&configured).then_some(configured);
    }
    match std::env::var("SHELL") {
        Ok(s) if !s.is_empty() && executable(&s) => Some(s),
        _ => Some(DEFAULT_SHELL.to_string()),
    }
}

/// Whether `path` exists and is executable by this process.
fn executable(path: &str) -> bool {
    match CString::new(path) {
        Ok(c) => unsafe { libc::access(c.as_ptr(), libc::X_OK) == 0 },
        Err(_) => false, // an interior NUL: not a path we can exec
    }
}

/// argv[0] for a login shell: the shell's own basename with a `-` prefix, which is how a shell is
/// told it is a login shell (`-zsh` loads ~/.zprofile, `-bash` loads ~/.bash_profile).
fn login_argv0(shell: &str) -> String {
    let base = shell.rsplit('/').next().unwrap_or(shell);
    format!("-{base}")
}

/// Install a SIGCHLD handler (once) that reaps any exited child shell. Without this, closing a
/// tab or a shell exiting on its own (`exit`) leaves a zombie process behind — closing the
/// master fd alone does not reap the child. Reaping via the signal handler (rather than an
/// explicit `waitpid` in teardown code) means it works regardless of exactly when/how the child
/// exits, and never risks blocking the main thread waiting on a child that's slow to die.
fn install_reaper() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        libc::signal(libc::SIGCHLD, reap_children as *const () as libc::sighandler_t);
    });
}

/// Signal handler: reap every exited child without blocking. Async-signal-safe (only calls the
/// `waitpid` syscall in a loop; no allocation, no I/O).
extern "C" fn reap_children(_sig: i32) {
    loop {
        let pid = unsafe { libc::waitpid(-1, ptr::null_mut(), libc::WNOHANG) };
        if pid <= 0 {
            break;
        }
    }
}

unsafe fn spawn_inner(cols: u16, rows: u16, cwd: &str, shell: &str) -> Option<(RawFd, libc::pid_t)> {
    let ws = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };

    let (mut master, mut slave): (RawFd, RawFd) = (0, 0);
    if libc::openpty(
        &mut master,
        &mut slave,
        ptr::null_mut(),
        ptr::null_mut(), // default termios is fine
        &ws as *const _ as *mut _,
    ) != 0
    {
        // Parent-side failure: fail just this one tab, not the whole app (unlike the child-side
        // die()s below, which only ever terminate the freshly-forked child process).
        warn("openpty");
        return None;
    }

    if !configure_pty(master, slave) {
        warn("fcntl");
        libc::close(master);
        libc::close(slave);
        return None;
    }

    // Prepare paths before fork (the child only does chdir, no memory allocation after fork):
    // prefer the restored cwd, fall back to HOME.
    let home = std::env::var("HOME").ok().and_then(|h| CString::new(h).ok());
    let start = if cwd.is_empty() { None } else { CString::new(cwd).ok() };
    // The shell path and argv[0] too: `resolve_shell` already proved the path execs, and building
    // the CStrings here keeps the child free of allocation after the fork.
    let (path, argv0) = match (CString::new(shell), CString::new(login_argv0(shell))) {
        (Ok(p), Ok(a)) => (p, a),
        _ => {
            libc::close(master);
            libc::close(slave);
            warn("shell path");
            return None;
        }
    };

    match libc::fork() {
        -1 => {
            warn("fork");
            libc::close(master);
            libc::close(slave);
            None
        }
        0 => {
            // ---- Child process: make slave the controlling terminal, exec the login shell ----
            libc::close(master);
            // New session + controlling terminal (skip either step and ^C/^Z job control and /dev/tty both break)
            if libc::setsid() == -1 {
                die("setsid");
            }
            if libc::ioctl(slave, libc::TIOCSCTTY as _, 0) == -1 {
                die("ioctl(TIOCSCTTY)");
            }
            for target in 0..=2 {
                if libc::dup2(slave, target) < 0 || libc::fcntl(target, libc::F_SETFD, 0) < 0 {
                    libc::_exit(126);
                }
            }
            if slave > 2 {
                libc::close(slave);
            }
            // Prefer entering the restored cwd; on failure (directory deleted) or when not provided, fall back to HOME.
            let entered = start
                .as_ref()
                .map(|d| libc::chdir(d.as_ptr()) == 0)
                .unwrap_or(false);
            if !entered {
                if let Some(ref home) = home {
                    libc::chdir(home.as_ptr());
                }
            }
            // TERM is set by the parent before starting AppKit (see main); the child inherits it directly.
            // argv[0] carries the "-" prefix, so the shell starts as a login shell (see login_argv0).
            let argv = [argv0.as_ptr(), ptr::null()];
            libc::execv(path.as_ptr(), argv.as_ptr());
            die("execv(shell)");
        }
        child_pid => {
            // ---- Parent process (GUI): keep master, hand slave to the child ----
            libc::close(slave);
            Some((master, child_pid))
        }
    }
}

/// Whether the shell currently has a foreground job other than itself (e.g. vim, a build, ssh)
/// running — used to warn before closing a tab or quitting rather than silently killing it.
/// `shell_pid` is the pid `spawn` returned (also the shell's own process group id, since it
/// calls `setsid()`); if the terminal's foreground process group differs, something else has
/// taken over the foreground. Returns `false` (nothing to protect) if the fd is no longer a
/// valid controlling terminal, e.g. the tab is already being torn down.
pub fn has_foreground_job(master_fd: RawFd, shell_pid: libc::pid_t) -> bool {
    foreground_job(master_fd, shell_pid).is_some()
}

pub fn foreground_job(master_fd: RawFd, shell_pid: libc::pid_t) -> Option<libc::pid_t> {
    let pgrp = unsafe { libc::tcgetpgrp(master_fd) };
    (pgrp > 0 && pgrp != shell_pid).then_some(pgrp)
}

unsafe fn configure_pty(master: RawFd, slave: RawFd) -> bool {
    let flags = libc::fcntl(master, libc::F_GETFL);
    flags >= 0
        && libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC) == 0
        && libc::fcntl(slave, libc::F_SETFD, libc::FD_CLOEXEC) == 0
        && libc::fcntl(master, libc::F_SETFL, flags | libc::O_NONBLOCK) == 0
}

// Never allocate, run destructors or lock stderr after fork.
fn die(_ctx: &str) -> ! {
    unsafe { libc::_exit(127) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pty_descriptors_are_private_and_master_is_nonblocking() {
        unsafe {
            let (mut master, mut slave) = (-1, -1);
            assert_eq!(
                libc::openpty(
                    &mut master,
                    &mut slave,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut()
                ),
                0
            );
            assert!(configure_pty(master, slave));
            for fd in [master, slave] {
                assert_eq!(
                    libc::fcntl(fd, libc::F_GETFD) & libc::FD_CLOEXEC,
                    libc::FD_CLOEXEC
                );
            }
            assert_ne!(libc::fcntl(master, libc::F_GETFL) & libc::O_NONBLOCK, 0);
            libc::close(master);
            libc::close(slave);
        }
    }
}

/// A parent-side failure: log it but let the caller handle returning `None` — must never exit
/// the whole process, since other tabs may already be running.
fn warn(ctx: &str) {
    eprintln!("tabt: {} failed: {}", ctx, std::io::Error::last_os_error());
}
