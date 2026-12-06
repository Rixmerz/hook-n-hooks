//! Temp-space guard for Claude Code's temp directory.
//!
//! Claude Code writes every Bash command's output under `/tmp/claude-<uid>`
//! (or `$CLAUDE_CODE_TMPDIR`). When that space hits a quota (`EDQUOT`) or the
//! file system fills up, every command's output is lost. The SessionStart
//! check warns early, and `hk tmp clean` frees space without ever touching
//! anything outside that directory or the current session's files.

use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Usage share at or above which SessionStart warns.
pub const WARN_PERCENT: u64 = 80;
/// Default age for `hk tmp clean`.
pub const DEFAULT_HOURS: u64 = 3;
/// Age used by the automatic clean on SessionStart (only when a write fails).
pub const AUTO_HOURS: u64 = 24;
/// A group of files (a session's folder) with any file this recent is live
/// and never cleaned, whatever the age of its other files.
pub const LIVE_MINUTES: u64 = 60;
/// Bytes written by the test write.
const PROBE_BYTES: usize = 64 * 1024;

/// The current Claude Code session id, from the environment Claude Code
/// gives every Bash command.
pub fn current_session() -> Option<String> {
    ["CLAUDE_CODE_SESSION_ID", "CLAUDE_SESSION_ID"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
}

/// Claude Code's temp directory for this user.
pub fn claude_tmp_dir() -> PathBuf {
    let name = format!("claude-{}", uid().unwrap_or_default());
    if let Some(base) = std::env::var_os("CLAUDE_CODE_TMPDIR").filter(|v| !v.is_empty()) {
        let base = PathBuf::from(base);
        let nested = base.join(&name);
        return if nested.is_dir() { nested } else { base };
    }
    let base = if cfg!(unix) {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    };
    base.join(name)
}

fn uid() -> Option<String> {
    let status = fs::read_to_string("/proc/self/status").ok();
    if let Some(uid) = status.as_deref().and_then(|s| {
        s.lines()
            .find_map(|l| l.strip_prefix("Uid:"))
            .and_then(|v| v.split_whitespace().next())
            .map(str::to_string)
    }) {
        return Some(uid);
    }
    let out = std::process::Command::new("id").arg("-u").output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Size and fill level of the file system holding a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    pub total: u64,
    pub used: u64,
    pub avail: u64,
}

impl Usage {
    /// Used share as seen by an unprivileged user (like `df`'s Use%).
    pub fn percent(&self) -> u64 {
        let denom = self.used + self.avail;
        if denom == 0 {
            return 0;
        }
        (self.used * 100).div_ceil(denom)
    }
}

/// `df -Pk DIR` (statvfs of the directory's file system), or `None`.
pub fn usage(dir: &Path) -> Option<Usage> {
    if !cfg!(unix) {
        return None;
    }
    let out = std::process::Command::new("df")
        .arg("-Pk")
        .arg(dir)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_df(&String::from_utf8_lossy(&out.stdout))
}

/// Parse POSIX `df -Pk` output (1024-byte blocks).
pub fn parse_df(text: &str) -> Option<Usage> {
    let line = text.lines().nth(1)?;
    let cols: Vec<&str> = line.split_whitespace().collect();
    // Filesystem 1024-blocks Used Available Capacity Mounted-on; the device
    // name may contain spaces, so count from the end.
    if cols.len() < 6 {
        return None;
    }
    let n = cols.len();
    let num = |s: &str| s.parse::<u64>().ok().map(|k| k * 1024);
    Some(Usage {
        total: num(cols[n - 5])?,
        used: num(cols[n - 4])?,
        avail: num(cols[n - 3])?,
    })
}

/// Write and remove a small file in `dir`. `Err` carries the OS error
/// (`Disk quota exceeded`, `No space left on device`, ...).
pub fn write_test(dir: &Path) -> std::io::Result<()> {
    let path = dir.join(format!(".hk-write-test-{}", std::process::id()));
    let result = (|| {
        let mut f = fs::File::create(&path)?;
        f.write_all(&[0u8; PROBE_BYTES])?;
        f.sync_all()
    })();
    let _ = fs::remove_file(&path);
    result
}

/// One regular file under the temp directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Path relative to the temp directory.
    pub rel: PathBuf,
    pub modified: SystemTime,
    pub size: u64,
}

/// Every regular file under `root`, without following symlinks.
pub fn scan(root: &Path) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let path = e.path();
            let Ok(md) = fs::symlink_metadata(&path) else {
                continue;
            };
            if md.is_dir() {
                stack.push(path);
            } else if md.is_file() {
                let Ok(rel) = path.strip_prefix(root) else {
                    continue;
                };
                out.push(Entry {
                    rel: rel.to_path_buf(),
                    modified: md.modified().unwrap_or(SystemTime::now()),
                    size: md.len(),
                });
            }
        }
    }
    out
}

/// The folder a file belongs to for the live check: its first two path
/// components (`<project>/<session>` or `s/<id>`), or the file itself at the top.
fn group(rel: &Path) -> PathBuf {
    rel.components().take(2).collect()
}

/// The files `hk tmp clean` deletes: older than `max_age`, not under a path
/// component equal to the current session id (when one is known), and not in
/// a live group: one where any file changed in the last [`LIVE_MINUTES`].
/// The live check protects running sessions whose id is unknown, such as
/// another terminal's session or a scratchpad folder.
pub fn select<'a>(
    entries: &'a [Entry],
    now: SystemTime,
    max_age: Duration,
    session: Option<&str>,
) -> Vec<&'a Entry> {
    let session = session.filter(|s| !s.is_empty());
    let live_window = Duration::from_secs(LIVE_MINUTES * 60);
    let live: std::collections::HashSet<PathBuf> = entries
        .iter()
        .filter(|e| {
            now.duration_since(e.modified)
                .map_or(true, |age| age < live_window)
        })
        .map(|e| group(&e.rel))
        .collect();
    entries
        .iter()
        .filter(|e| {
            now.duration_since(e.modified)
                .is_ok_and(|age| age >= max_age)
        })
        .filter(|e| {
            // Only plain relative paths: never anything that could leave root.
            e.rel
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        })
        .filter(|e| session.is_none_or(|s| !e.rel.components().any(|c| c.as_os_str() == s)))
        .filter(|e| !live.contains(&group(&e.rel)))
        .collect()
}

/// Result of a clean.
#[derive(Debug, Default)]
pub struct Cleaned {
    pub files: usize,
    pub bytes: u64,
    pub failed: usize,
}

/// Delete the selected files under `root` (or only count them with
/// `dry_run`), then remove directories they left empty.
pub fn clean(root: &Path, max_age: Duration, session: Option<&str>, dry_run: bool) -> Cleaned {
    let mut res = Cleaned::default();
    let Ok(root) = fs::canonicalize(root) else {
        return res;
    };
    let entries = scan(&root);
    let mut dirs = Vec::new();
    for e in select(&entries, SystemTime::now(), max_age, session) {
        let path = root.join(&e.rel);
        if dry_run {
            res.files += 1;
            res.bytes += e.size;
            continue;
        }
        match fs::remove_file(&path) {
            Ok(()) => {
                res.files += 1;
                res.bytes += e.size;
                let mut p = path.parent();
                while let Some(d) = p.filter(|d| *d != root && d.starts_with(&root)) {
                    dirs.push(d.to_path_buf());
                    p = d.parent();
                }
            }
            Err(_) => res.failed += 1,
        }
    }
    // Deepest first; `remove_dir` only removes empty directories.
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    dirs.dedup();
    for d in dirs {
        let _ = fs::remove_dir(d);
    }
    res
}

/// Human-readable byte count.
pub fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

/// Total size of the files under `root`.
pub fn dir_size(root: &Path) -> u64 {
    scan(root).iter().map(|e| e.size).sum()
}

/// SessionStart check: a short note when the temp space is nearly full or
/// a test write fails, `None` when all is well. In both cases it first
/// deletes files older than [`AUTO_HOURS`] from other, idle sessions.
pub fn session_note(session: Option<&str>) -> Option<String> {
    let dir = claude_tmp_dir();
    if !dir.is_dir() {
        return None;
    }
    let usage = usage(&dir);
    let write_err = write_test(&dir).err();
    let full = usage.is_some_and(|u| u.percent() >= WARN_PERCENT);
    if write_err.is_none() && !full {
        return None;
    }
    let shown = dir.display();
    let size = human(dir_size(&dir));
    let fs_note = usage
        .map(|u| {
            format!(
                ", file system {}% full ({} free)",
                u.percent(),
                human(u.avail)
            )
        })
        .unwrap_or_default();
    let mut note = match &write_err {
        Some(e) => format!(
            "hk tmp guard: a test write to Claude's temp dir {shown} failed ({e}); it holds {size}{fs_note}. Bash output may be lost."
        ),
        None => format!(
            "hk tmp guard: Claude's temp dir {shown} holds {size}{fs_note}."
        ),
    };
    {
        let c = clean(&dir, Duration::from_secs(AUTO_HOURS * 3600), session, false);
        note.push_str(&format!(
            " Deleted {} files older than {AUTO_HOURS} h from other, idle sessions ({}).",
            c.files,
            human(c.bytes)
        ));
        if write_err.is_some() && write_test(&dir).is_err() {
            note.push_str(" Writes still fail.");
        }
    }
    note.push_str(
        " Clean with `hk tmp clean` (files older than 3 h from other sessions; `--dry-run` to preview). Tell the user in one line.",
    );
    Some(note)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(rel: &str, age_h: u64, now: SystemTime) -> Entry {
        Entry {
            rel: PathBuf::from(rel),
            modified: now - Duration::from_secs(age_h * 3600),
            size: 10,
        }
    }

    fn names(v: Vec<&Entry>) -> Vec<String> {
        v.iter().map(|e| e.rel.display().to_string()).collect()
    }

    #[test]
    fn selects_only_old_files() {
        let now = SystemTime::now();
        let es = vec![entry("p/a/old", 5, now), entry("p/b/new", 2, now)];
        let got = select(&es, now, Duration::from_secs(3 * 3600), None);
        assert_eq!(names(got), ["p/a/old"]);
    }

    #[test]
    fn skips_current_session() {
        let now = SystemTime::now();
        let es = vec![
            entry("proj/sess-1/tasks/out", 10, now),
            entry("proj/sess-2/tasks/out", 10, now),
            entry("proj/sess-10/x", 10, now),
        ];
        let got = select(&es, now, Duration::from_secs(3600), Some("sess-1"));
        assert_eq!(names(got), ["proj/sess-2/tasks/out", "proj/sess-10/x"]);
    }

    #[test]
    fn skips_live_groups() {
        let now = SystemTime::now();
        let es = vec![
            entry("proj/running/old", 30, now),
            entry("proj/running/fresh", 0, now),
            entry("s/idle/old", 30, now),
        ];
        let got = select(&es, now, Duration::from_secs(3600), None);
        assert_eq!(names(got), ["s/idle/old"]);
    }

    #[test]
    fn empty_session_is_age_only() {
        let now = SystemTime::now();
        let es = vec![entry("s/x", 4, now)];
        assert_eq!(
            select(&es, now, Duration::from_secs(3600), Some("")).len(),
            1
        );
    }

    #[test]
    fn future_mtime_is_kept() {
        let now = SystemTime::now();
        let es = vec![Entry {
            rel: PathBuf::from("f"),
            modified: now + Duration::from_secs(60),
            size: 1,
        }];
        assert!(select(&es, now, Duration::ZERO, None).is_empty());
    }

    #[test]
    fn rejects_paths_leaving_root() {
        let now = SystemTime::now();
        let es = vec![entry("../etc/x", 10, now), entry("/abs", 10, now)];
        assert!(select(&es, now, Duration::ZERO, None).is_empty());
    }

    #[test]
    fn parses_df() {
        let text = "Filesystem 1024-blocks Used Available Capacity Mounted on\n\
                    tmpfs 1000 550 450 55% /tmp\n";
        let u = parse_df(text).unwrap();
        assert_eq!(u.used, 550 * 1024);
        assert_eq!(u.percent(), 55);
    }

    #[test]
    fn clean_keeps_session_and_new_files() {
        let root = std::env::temp_dir().join(format!("hk-tmpguard-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("p/mine")).unwrap();
        fs::create_dir_all(root.join("p/other")).unwrap();
        fs::write(root.join("p/mine/a"), "x").unwrap();
        fs::write(root.join("p/other/b"), "xy").unwrap();
        // Age both files past the live window, so only the session rule applies.
        let old = SystemTime::now() - Duration::from_secs(2 * 3600);
        for f in ["p/mine/a", "p/other/b"] {
            fs::File::options()
                .write(true)
                .open(root.join(f))
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        let dry = clean(&root, Duration::ZERO, Some("mine"), true);
        assert_eq!((dry.files, dry.bytes), (1, 2));
        assert!(root.join("p/other/b").exists());
        let c = clean(&root, Duration::ZERO, Some("mine"), false);
        assert_eq!(c.files, 1);
        assert!(root.join("p/mine/a").exists());
        assert!(!root.join("p/other").exists());
        let c = clean(&root, Duration::from_secs(3 * 3600), None, false);
        assert_eq!(c.files, 0);
        let _ = fs::remove_dir_all(&root);
    }
}
