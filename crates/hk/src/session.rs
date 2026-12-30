//! What a session has done so far, kept outside the conversation so it
//! survives a compaction: the files it edited and how its last test run
//! ended. After a compaction the summary Claude is left with may have lost
//! both, and they are facts hk already saw go by.
//!
//! Small files per session under `<data>/session/`: edited files, last test
//! run and the user's last requests (`.prompts`). `prune` deletes whatever
//! was not written to for a week, whatever its extension.

use std::path::{Path, PathBuf};

const KEEP_SECS: u64 = 7 * 86_400;
/// Edited files named in the note before `+N more`.
const MAX_FILES: usize = 12;
/// Requests kept per session, and the characters kept of each.
const MAX_PROMPTS: usize = 8;
const PROMPT_CHARS: usize = 600;
/// Shorter prompts ("ok", "go") carry no intent.
const MIN_PROMPT_CHARS: usize = 4;

pub(crate) fn dir() -> PathBuf {
    crate::paths::data_dir().join("session")
}

pub(crate) fn file(session: &str, kind: &str) -> PathBuf {
    dir().join(format!("{session}.{kind}"))
}

pub(crate) fn write(path: &Path, text: &str) {
    if let Some(d) = path.parent() {
        let _ = crate::paths::create_private_dir(d);
    }
    let _ = crate::paths::write_private(path, text);
}

/// True the first time it is asked about `what` in `session`.
pub(crate) fn once(session: &str, what: &str) -> bool {
    let f = file(session, what);
    let first = !f.exists();
    if first {
        write(&f, "");
    }
    first
}

/// Record that `path` was edited in `session`.
pub fn note_edit(session: &str, path: &Path) {
    let f = file(session, "edits");
    let list = std::fs::read_to_string(&f).unwrap_or_default();
    let p = path.display().to_string();
    if list.lines().any(|l| l == p) {
        return;
    }
    if let Some(d) = f.parent() {
        let _ = crate::paths::create_private_dir(d);
    }
    // Appended, not rewritten: parallel edits (several agents, or one message
    // with many) each run this, and the last to write would drop the others.
    if let Ok(mut f) = crate::paths::private().create(true).append(true).open(f) {
        let _ = std::io::Write::write_all(&mut f, format!("{p}\n").as_bytes());
    }
}

/// One prompt as a single masked line cut to [`PROMPT_CHARS`], or `None` for
/// one that carries no intent: very short, or a slash command. Secrets are
/// masked per line before the cut, so a cut cannot leave half of one.
fn prompt_record(prompt: &str) -> Option<String> {
    let t = prompt.trim();
    if t.chars().count() < MIN_PROMPT_CHARS || t.starts_with('/') || not_the_user(t) {
        return None;
    }
    let mut mask = crate::redact::Masker::default();
    let mut masked: Vec<String> = t
        .lines()
        .map(|l| mask.line(l.trim()))
        .filter(|l| !l.is_empty())
        .collect();
    masked.dedup(); // the lines of one masked key
    let one = masked.join(" ");
    Some(if one.chars().count() > PROMPT_CHARS {
        let mut cut: String = one.chars().take(PROMPT_CHARS - 1).collect();
        cut.push('…');
        cut
    } else {
        one
    })
}

/// Tags that open a message a machine submitted: the harness, another
/// session, an integration. Compared up to the tag's end or first attribute.
const MACHINE_TAGS: &[&str] = &[
    "task-notification",
    "system-reminder",
    "command-name",
    "command-message",
    "command-args",
    "user-prompt-submit-hook",
    "cross-session-message",
    "teammate-message",
    "agent-message",
    "webhook-payload",
    "slack-thread-message",
    "slack-ping",
    "bash-input",
    "bash-stdout",
    "bash-stderr",
    "wake",
];

/// Text submitted in the user's place: a background task's notification, a
/// system reminder, a local command's echo, a message from another session
/// or an integration, hk's own note to itself, or Relay's about a long leg.
pub(crate) fn not_the_user(t: &str) -> bool {
    let tag = t.strip_prefix('<').map(|r| {
        r.split(|c: char| c == '>' || c.is_whitespace())
            .next()
            .unwrap_or("")
    });
    if let Some(tag) = tag {
        return MACHINE_TAGS.contains(&tag) || tag.starts_with("local-command-");
    }
    [
        "[hk] ",
        "[Relay] ",
        "Caveat: The messages below",
        "[Request interrupted",
        "Stop hook feedback:",
    ]
    .iter()
    .any(|p| t.starts_with(p))
}

/// `records` (one per line) with `new` appended, keeping the last
/// [`MAX_PROMPTS`].
fn push_record(records: &str, new: &str) -> String {
    let mut all: Vec<&str> = records.lines().filter(|l| !l.is_empty()).collect();
    // A prompt sent twice, or extended and resent, keeps only its last form.
    if all.last().is_some_and(|l| new.starts_with(l)) {
        all.pop();
    }
    all.push(new);
    let from = all.len().saturating_sub(MAX_PROMPTS);
    let mut out = all[from..].join("\n");
    out.push('\n');
    out
}

/// Record what the user asked in `session`, so it can be handed back after
/// a compaction.
pub fn note_prompt(session: &str, prompt: &str) {
    let Some(rec) = prompt_record(prompt) else {
        return;
    };
    let f = file(session, "prompts");
    let old = std::fs::read_to_string(&f).unwrap_or_default();
    write(&f, &push_record(&old, &rec));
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

/// Compacted git runs kept per session for [`crate::learn::rerun_filter`].
const MAX_RUNS: usize = 20;

/// Record a run whose output the agent saw summarised: when, its filter and
/// its command. Secrets are masked.
pub fn note_run(session: &str, filter: &str, argv: &[String], now: u64) {
    let argv: Vec<String> = argv.iter().map(|a| crate::redact::line(a)).collect();
    let rec = serde_json::json!({"ts": now, "filter": filter, "argv": argv}).to_string();
    let f = file(session, "runs");
    let old = std::fs::read_to_string(&f).unwrap_or_default();
    let mut lines: Vec<&str> = old.lines().collect();
    lines.push(&rec);
    let from = lines.len().saturating_sub(MAX_RUNS);
    write(&f, &(lines[from..].join("\n") + "\n"));
}

/// `path` inside the project, else from the home folder, else whole.
fn short_path(path: &Path, root: &Path) -> String {
    if let Ok(p) = path.strip_prefix(root) {
        return p.display().to_string();
    }
    match crate::prune_sources::home_dir()
        .and_then(|h| path.strip_prefix(h).ok().map(Path::to_path_buf))
    {
        Some(p) => Path::new("~").join(p).display().to_string(),
        None => path.display().to_string(),
    }
}

/// The lines to add after a compaction, or `None` when nothing was recorded.
/// `listed`: the open requests are shown next to this note, so those are not
/// repeated here.
pub fn resume_note(session: &str, root: &Path, listed: bool) -> Option<String> {
    let mut out = String::new();
    let edits = std::fs::read_to_string(file(session, "edits")).unwrap_or_default();
    // Two edits of one file at once may both have noted it.
    let mut once = std::collections::HashSet::new();
    let files: Vec<String> = edits
        .lines()
        .filter(|l| once.insert(*l))
        .map(Path::new)
        .filter(|p| p.is_file())
        .map(|p| short_path(p, root))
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
    if let Ok(t) = std::fs::read_to_string(file(session, "prompts")) {
        // One that another program kept from Claude is not its to do yet.
        let mut skip = crate::requests::held(session, root);
        if listed {
            skip.extend(crate::requests::shown_whole(session, root));
        }
        let held: Vec<String> = skip.iter().filter_map(|p| prompt_record(p)).collect();
        let asked: Vec<&str> = t
            .lines()
            .filter(|l| !l.is_empty() && !held.iter().any(|h| h == l))
            .collect();
        if !asked.is_empty() {
            out.push_str("[hk] what the user asked in this session (verbatim, cut):\n");
            for a in asked {
                out.push_str(&format!("  - {a}\n"));
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_noted_at_the_same_time_are_all_kept() {
        let dir = std::env::temp_dir().join(format!("hk-edits-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        crate::paths::test_dir::set(&dir);
        for round in 0..20 {
            let session = format!("s{round}");
            std::thread::scope(|s| {
                for i in 0..8 {
                    let (dir, session) = (&dir, &session);
                    s.spawn(move || {
                        crate::paths::test_dir::set(dir);
                        note_edit(session, &dir.join(format!("{i}.rs")));
                    });
                }
            });
            let noted = std::fs::read_to_string(file(&session, "edits")).unwrap();
            assert_eq!(noted.lines().count(), 8, "round {round}: {noted}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn skips_short_prompts_and_slash_commands() {
        assert_eq!(prompt_record("ok"), None);
        assert_eq!(prompt_record("  go "), None);
        assert_eq!(prompt_record("/compact now please"), None);
        assert_eq!(prompt_record("fix the login"), Some("fix the login".into()));
    }

    #[test]
    fn skips_what_the_user_did_not_write() {
        assert_eq!(
            prompt_record("<task-notification> <task-id>b1</task-id>"),
            None
        );
        assert_eq!(
            prompt_record("[hk] your own prompt to yourself: wait"),
            None
        );
        for m in [
            "<system-reminder>x</system-reminder>",
            "<cross-session-message from=\"a\">do it</cross-session-message>",
            "<wake reason=\"external-event\"><event>ci</event></wake>",
            "<webhook-payload>{}</webhook-payload>",
            "<local-command-stdout>ok</local-command-stdout>",
        ] {
            assert_eq!(prompt_record(m), None, "{m}");
        }
        // Markup the person typed is still theirs.
        assert!(prompt_record("<wakeup> is not centred, fix it").is_some());
    }

    #[test]
    fn a_resent_prompt_keeps_only_its_last_form() {
        let r = push_record("fix the login\n", "fix the login and the logout");
        assert_eq!(r, "fix the login and the logout\n");
        let r = push_record("fix the login\n", "fix the login");
        assert_eq!(r, "fix the login\n");
    }

    #[test]
    fn collapses_lines_and_masks_secrets_before_cutting() {
        let r = prompt_record("deploy it\n\nwith password=hunter2hunter2\nthen test").unwrap();
        assert!(!r.contains('\n') && !r.contains("hunter2"), "{r}");
        assert!(
            r.starts_with("deploy it with ") && r.ends_with("then test"),
            "{r}"
        );
    }

    #[test]
    fn cuts_long_prompts() {
        let r = prompt_record(&"x".repeat(2000)).unwrap();
        assert_eq!(r.chars().count(), PROMPT_CHARS);
        assert!(r.ends_with('…'));
        let multi = prompt_record(&"é".repeat(700)).unwrap();
        assert_eq!(multi.chars().count(), PROMPT_CHARS);
    }

    #[test]
    fn keeps_the_last_eight_oldest_first() {
        let mut recs = String::new();
        for i in 0..11 {
            recs = push_record(&recs, &format!("request {i}"));
        }
        let lines: Vec<&str> = recs.lines().collect();
        assert_eq!(lines.len(), MAX_PROMPTS);
        assert_eq!(lines[0], "request 3");
        assert_eq!(lines[7], "request 10");
    }
}
