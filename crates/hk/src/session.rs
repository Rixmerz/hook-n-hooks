//! What a session has done so far, kept outside the conversation so it
//! survives a compaction: the files it edited and how its last test run
//! ended. After a compaction the summary Claude is left with may have lost
//! both, and they are facts hk already saw go by.
//!
//! Two small files per session under `<data>/session/`, deleted after a
//! week.

use std::path::{Path, PathBuf};

const KEEP_SECS: u64 = 7 * 86_400;
/// Edited files named in the note before `+N more`.
const MAX_FILES: usize = 12;

fn dir() -> PathBuf {
    crate::paths::data_dir().join("session")
}

fn file(session: &str, kind: &str) -> PathBuf {
    dir().join(format!("{session}.{kind}"))
}

fn write(path: &Path, text: &str) {
    if let Some(d) = path.parent() {
        let _ = crate::paths::create_private_dir(d);
    }
    let _ = std::fs::write(path, text);
}

/// Record that `path` was edited in `session`.
pub fn note_edit(session: &str, path: &Path) {
    let f = file(session, "edits");
    let mut list = std::fs::read_to_string(&f).unwrap_or_default();
    let p = path.display().to_string();
    if !list.lines().any(|l| l == p) {
        list.push_str(&p);
        list.push('\n');
        write(&f, &list);
    }
}

/// Record a test run: its command, the first line of its summary and, when
/// one was kept, its log.
pub fn note_test(session: &str, argv: &[String], summary: &str, log: Option<&Path>) {
    let first = summary.lines().next().unwrap_or("");
    if !(first.starts_with('✓') || first.starts_with('✗')) {
        return;
    }
    let log = log.map(|p| p.display().to_string()).unwrap_or_default();
    write(
        &file(session, "test"),
        &format!("{}\n{first}\n{log}", argv.join(" ")),
    );
}

/// The lines to add after a compaction, or `None` when nothing was recorded.
pub fn resume_note(session: &str, root: &Path) -> Option<String> {
    let mut out = String::new();
    let edits = std::fs::read_to_string(file(session, "edits")).unwrap_or_default();
    let files: Vec<String> = edits
        .lines()
        .map(Path::new)
        .filter(|p| p.is_file())
        .map(|p| p.strip_prefix(root).unwrap_or(p).display().to_string())
        .collect();
    if !files.is_empty() {
        let shown: Vec<&str> = files.iter().take(MAX_FILES).map(String::as_str).collect();
        out.push_str(&format!(
            "[hk] edited in this session: {}",
            shown.join(", ")
        ));
        if files.len() > MAX_FILES {
            out.push_str(&format!(" (+{} more)", files.len() - MAX_FILES));
        }
        out.push('\n');
    }
    if let Ok(t) = std::fs::read_to_string(file(session, "test")) {
        let mut l = t.lines();
        if let (Some(cmd), Some(first)) = (l.next(), l.next()) {
            out.push_str(&format!("[hk] last test run: `{cmd}`: {first}"));
            if let Some(log) = l.next().filter(|p| Path::new(p).is_file()) {
                out.push_str(&format!(" (log: {log})"));
            }
            out.push('\n');
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Delete the records of sessions not written to for a week.
pub fn prune() {
    let Ok(rd) = std::fs::read_dir(dir()) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for e in rd.flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|d| d.as_secs() > KEEP_SECS);
        if old {
            let _ = std::fs::remove_file(e.path());
        }
    }
}
