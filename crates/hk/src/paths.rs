//! Local data directory for logs and stats.
//!
//! `hk run` is executed by the Bash tool, not by the hook process, so it does
//! not see `CLAUDE_PLUGIN_DATA`; `hk stats` runs from the user's terminal.
//! Every subcommand therefore computes the same fixed per-OS directory:
//!
//! - `$HK_DATA_DIR` if set (tests, custom setups)
//! - Windows: `%LOCALAPPDATA%\hk`
//! - macOS: `~/Library/Application Support/hk`
//! - other: `$XDG_DATA_HOME/hk` or `~/.local/share/hk`

use std::path::PathBuf;

pub fn data_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(d) = test_dir::get() {
        return d;
    }
    if let Some(d) = env_path("HK_DATA_DIR") {
        return d;
    }
    if cfg!(windows) {
        if let Some(d) = env_path("LOCALAPPDATA") {
            return d.join("hk");
        }
    }
    let home = env_path("HOME")
        .or_else(|| env_path("USERPROFILE"))
        .unwrap_or_else(std::env::temp_dir);
    if cfg!(target_os = "macos") {
        return home.join("Library").join("Application Support").join("hk");
    }
    env_path("XDG_DATA_HOME")
        .unwrap_or_else(|| home.join(".local").join("share"))
        .join("hk")
}

pub fn logs_dir() -> PathBuf {
    data_dir().join("logs")
}

pub fn stats_file() -> PathBuf {
    data_dir().join("stats.jsonl")
}

fn env_path(k: &str) -> Option<PathBuf> {
    std::env::var_os(k)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Create `dir` (and parents) readable only by the current user on Unix.
pub fn create_private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Options to open a file only the current user can read (Unix).
pub fn private() -> std::fs::OpenOptions {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut o = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o
}

/// Replace `path` with `text`, readable only by the current user on Unix;
/// a file an earlier version left open to others is closed.
pub fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = private()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?;
    close_to_others(&f);
    f.write_all(text.as_bytes())
}

/// Take away what the group and others may do with an open file.
pub fn close_to_others(f: &std::fs::File) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let open = f
            .metadata()
            .is_ok_and(|m| m.permissions().mode() & 0o077 != 0);
        if open {
            let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
    }
    #[cfg(not(unix))]
    let _ = f;
}

/// The closest ancestor of `dir` that holds a `.git` entry, else `dir`.
pub fn project_root(dir: &std::path::Path) -> PathBuf {
    dir.ancestors()
        .find(|d| d.join(".git").exists())
        .unwrap_or(dir)
        .to_path_buf()
}

/// The name records and rules keep for the project `dir` is in. A hook gets the
/// folder as it was opened and a command sees the real one, so a project opened
/// through a link would have two names.
pub fn project_name(dir: &std::path::Path) -> String {
    real(project_root(dir)).display().to_string()
}

/// `dir` without links. On Windows as it is: there the real path has a prefix
/// that the names already kept do not.
pub fn real(dir: PathBuf) -> PathBuf {
    if cfg!(windows) {
        return dir;
    }
    std::fs::canonicalize(&dir).unwrap_or(dir)
}

/// Global user config: `$HK_CONFIG`, else `$XDG_CONFIG_HOME/hk/hk.toml`,
/// else `~/.config/hk/hk.toml` (every OS, so one path is documented).
pub fn user_config() -> Option<PathBuf> {
    if let Some(p) = env_path("HK_CONFIG") {
        return Some(p);
    }
    let base = env_path("XDG_CONFIG_HOME").or_else(|| {
        env_path("HOME")
            .or_else(|| env_path("USERPROFILE"))
            .map(|h| h.join(".config"))
    })?;
    Some(base.join("hk").join("hk.toml"))
}

/// Errors hk swallowed while failing open (see `hk doctor`).
pub fn errors_file() -> PathBuf {
    data_dir().join("errors.jsonl")
}

/// Where a program that is not Claude Code (Relay) finds the binary these
/// hooks run: the plugin's own copy is on nobody's PATH.
pub fn note_binary() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let (file, exe) = (data_dir().join("bin-path"), exe.display().to_string());
    if std::fs::read_to_string(&file).is_ok_and(|old| old.trim() == exe) {
        return;
    }
    let _ = create_private_dir(&data_dir());
    let _ = write_private(&file, &format!("{exe}\n"));
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A data directory for one test's thread: the environment is shared by every
/// test in the process, so setting `HK_DATA_DIR` there moves the others' too.
#[cfg(test)]
pub(crate) mod test_dir {
    use std::{cell::RefCell, path::PathBuf};
    thread_local!(static DIR: RefCell<Option<PathBuf>> = const { RefCell::new(None) });

    pub(crate) fn set(dir: &std::path::Path) {
        DIR.with(|d| *d.borrow_mut() = Some(dir.to_path_buf()));
    }

    pub(super) fn get() -> Option<PathBuf> {
        DIR.with(|d| d.borrow().clone())
    }
}
