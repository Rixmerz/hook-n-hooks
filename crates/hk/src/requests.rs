//! A ledger of what the user asked, per project, so stacked requests are not
//! forgotten: every prompt that carries intent is recorded as open, shown at
//! SessionStart (oldest first) and at Stop (this session's), until it is
//! closed with evidence or dropped with a reason (`hk requests`).
//!
//! One append-only JSON-lines file per project under `<data>/requests/`,
//! named after the project root. Each line is an event: `add` (a request),
//! `done` or `drop` (closing one). A request's id is its position among the
//! `add` lines, so ids never change and two sessions appending at once
//! cannot hand out the same id.

use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Open requests listed at SessionStart before `+N more`.
pub const MAX_SHOWN: usize = 15;
/// Characters of a request shown in a note (the ledger keeps it whole).
const SHOWN_CHARS: usize = 160;
/// Characters of a request stored. Pasted logs beyond this are cut.
const STORED_CHARS: usize = 4_000;

/// Words that, alone or together, only acknowledge or say "go on".
const ACKS: &[&str] = &[
    "ok",
    "okay",
    "okey",
    "oki",
    "k",
    "si",
    "sí",
    "yes",
    "yep",
    "yeah",
    "y",
    "no",
    "nop",
    "dale",
    "hazlo",
    "hagalo",
    "hágalo",
    "go",
    "do",
    "it",
    "continue",
    "on",
    "continua",
    "continúa",
    "sigue",
    "seguir",
    "adelante",
    "listo",
    "perfecto",
    "perfect",
    "vale",
    "bien",
    "genial",
    "great",
    "gracias",
    "thanks",
    "thank",
    "you",
    "please",
    "por",
    "favor",
    "de",
    "acuerdo",
    "claro",
    "exacto",
    "correcto",
    "eso",
    "va",
    "ya",
    "ahora",
    "now",
    "sure",
    "fine",
    "good",
    "nice",
    "cool",
    "procede",
    "proceed",
    "ándale",
    "andale",
    "ese",
    "esa",
    "that",
    "one",
    "the",
    "first",
    "second",
    "primero",
    "segundo",
    "la",
    "el",
    "opción",
    "opcion",
    "option",
    "1",
    "2",
    "3",
    "4",
    "a",
    "b",
    "c",
];

/// Whether `prompt` is worth keeping as a request: not a slash command,
/// not text the harness, an agent or hk submitted, and not a bare
/// acknowledgement ("ok", "si hazlo", "dale gracias", "2").
pub fn is_request(prompt: &str) -> bool {
    let t = prompt.trim();
    if t.starts_with('/') || crate::session::not_the_user(t) {
        return false;
    }
    let words: Vec<String> = t
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    if words.is_empty() || t.chars().filter(|c| c.is_alphanumeric()).count() < 4 {
        return false;
    }
    !(words.len() <= 5 && words.iter().all(|w| ACKS.contains(&w.as_str())))
}

/// Words of a reply to a question ("AGPL", "the second") and of a question
/// asked back ("payment problem?"). Longer ones are kept: losing a request is
/// worse than keeping an answer.
const ANSWER_WORDS: usize = 2;
const ASKED_BACK_WORDS: usize = 4;
/// Lines at the end of a message where a question still waits for an answer:
/// its options are often listed after it.
const QUESTION_LINES: usize = 8;

/// Whether `prompt` only answers the question that ends Claude's last message
/// in `tail` (the end of the transcript).
pub fn is_answer(prompt: &str, tail: &[u8]) -> bool {
    let words = prompt.split_whitespace().count();
    let max = if prompt.trim_end().ends_with('?') {
        ASKED_BACK_WORDS
    } else {
        ANSWER_WORDS
    };
    words <= max && last_message(tail).is_some_and(|m| asks(&m))
}

fn asks(message: &str) -> bool {
    message
        .lines()
        .rev()
        .map(|l| l.trim().trim_end_matches(['*', '_', '`', ')', '"']))
        .filter(|l| !l.is_empty())
        .take(QUESTION_LINES)
        .any(|l| l.ends_with(['?', '？']))
}

/// The text of the main conversation's last assistant message with any.
fn last_message(tail: &[u8]) -> Option<String> {
    String::from_utf8_lossy(tail).lines().rev().find_map(|l| {
        if !l.contains("\"assistant\"") {
            return None; // most lines; not worth parsing
        }
        let v: Value = serde_json::from_str(l).ok()?;
        if v["type"] != "assistant" || v["isSidechain"].as_bool() == Some(true) {
            return None;
        }
        let text: Vec<&str> = v["message"]["content"]
            .as_array()?
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect();
        (!text.is_empty()).then(|| text.join("\n"))
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Open,
    /// Kept from Claude by the program named: it will ask for it, and close
    /// it, in its own time. Claude is not told, so it does not go ahead.
    Held(String),
    Done(String),
    Dropped(String),
}

#[derive(Debug, Clone)]
pub struct Request {
    pub id: usize,
    pub ts: u64,
    pub session: String,
    pub text: String,
    pub status: Status,
    pub closed_ts: Option<u64>,
}

impl Request {
    fn json(&self) -> Value {
        let (status, note) = match &self.status {
            Status::Open => ("open", None),
            Status::Held(by) => ("held", Some(by)),
            Status::Done(e) => ("done", Some(e)),
            Status::Dropped(r) => ("dropped", Some(r)),
        };
        json!({
            "id": self.id, "ts": self.ts, "date": date(self.ts), "session": self.session,
            "text": self.text, "status": status, "note": note, "closed_ts": self.closed_ts,
        })
    }
}

/// The ledger file of the project that holds `cwd`.
pub fn ledger(cwd: &Path) -> PathBuf {
    project_file(cwd, "requests")
}

/// The ledger of `session`: the one of the project it started in, wherever its
/// shell has moved since. Outside a session [`pin`] knows, that of `cwd`.
pub fn session_ledger(session: &str, cwd: &Path) -> PathBuf {
    match pinned(&crate::session::file(session, "project")) {
        Some(root) => ledger(&root),
        None => ledger(cwd),
    }
}

/// Remember the project `session` started in: that of `cwd` the first time.
/// Later calls only refresh the file, so [`crate::session::prune`] keeps it
/// while the session is in use.
pub fn pin(session: &str, cwd: &Path) {
    if session.is_empty() {
        return;
    }
    let file = crate::session::file(session, "project");
    let root = pinned(&file).unwrap_or_else(|| crate::paths::project_root(cwd));
    crate::session::write(&file, &root.display().to_string());
}

/// The project a session was pinned to, unless it is gone.
fn pinned(pin: &Path) -> Option<PathBuf> {
    let root = PathBuf::from(std::fs::read_to_string(pin).ok()?);
    root.is_dir().then_some(root)
}

/// `<data>/<folder>/<project>.jsonl` for the project that holds `cwd`.
pub fn project_file(cwd: &Path, folder: &str) -> PathBuf {
    let root = crate::paths::project_root(cwd);
    // Hooks get `cwd` from Claude Code and the CLI from the shell; one may be a
    // symlink of the other (macOS /var -> /private/var), so key on the real path.
    let root = std::fs::canonicalize(&root).unwrap_or(root);
    let name = crate::prune_sources::encode_project(&root.to_string_lossy());
    crate::paths::data_dir()
        .join(folder)
        .join(format!("{name}.jsonl"))
}

pub(crate) fn append(file: &Path, event: &Value) -> std::io::Result<()> {
    if let Some(d) = file.parent() {
        crate::paths::create_private_dir(d)?;
    }
    let mut f = crate::paths::private()
        .create(true)
        .append(true)
        .open(file)?;
    crate::paths::close_to_others(&f);
    // One write per line: appends this short do not interleave.
    f.write_all(format!("{event}\n").as_bytes())
}

/// Every request in `file`, oldest first, with its current status.
pub fn load(file: &Path) -> Vec<Request> {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let mut all: Vec<Request> = Vec::new();
    let mut holds = Vec::new();
    for v in text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
    {
        let ts = v["ts"].as_u64().unwrap_or(0);
        match v["op"].as_str() {
            Some("add") => all.push(Request {
                id: all.len() + 1,
                ts,
                session: v["session"].as_str().unwrap_or("").to_string(),
                text: v["text"].as_str().unwrap_or("").to_string(),
                status: Status::Open,
                closed_ts: None,
            }),
            Some(op @ ("done" | "drop")) => {
                let id = v["id"].as_u64().unwrap_or(0) as usize;
                let note = v["note"].as_str().unwrap_or("").to_string();
                if let Some(r) = id.checked_sub(1).and_then(|i| all.get_mut(i)) {
                    r.status = if op == "done" {
                        Status::Done(note)
                    } else {
                        Status::Dropped(note)
                    };
                    r.closed_ts = Some(ts);
                }
            }
            Some("hold") => holds.push((ts, v)),
            _ => {}
        }
    }
    // Both hooks run on the same submit, so a hold can be written before the
    // request it is about: matched last, by what was asked and when.
    for (ts, v) in holds {
        let held = all
            .iter_mut()
            .filter(|r| {
                r.status == Status::Open
                    && v["session"] == r.session.as_str()
                    && v["text"] == r.text.as_str()
                    && r.ts.abs_diff(ts) <= HOLD_WINDOW
            })
            .min_by_key(|r| r.ts.abs_diff(ts));
        if let Some(r) = held {
            r.status = Status::Held(v["by"].as_str().unwrap_or("another program").to_string());
        }
    }
    all
}

/// Seconds between a request and the hold about it: one submit wrote both.
const HOLD_WINDOW: u64 = 30;

/// Another program's hook kept `prompt` from Claude (a queue such as Relay's).
pub fn hold(file: &Path, session: &str, prompt: &str, by: &str, now: u64) -> std::io::Result<()> {
    let ev = json!({"op": "hold", "ts": now, "session": session, "text": stored(prompt), "by": by});
    append(file, &ev)
}

/// What the ledger keeps of a prompt: secrets masked, and cut.
fn stored(prompt: &str) -> String {
    let mut mask = crate::redact::Masker::default();
    let mut masked: Vec<String> = prompt
        .trim()
        .lines()
        .map(|l| mask.line(l.trim_end()))
        .collect();
    masked.dedup(); // the lines of one masked key
    cut(&masked.join("\n"), STORED_CHARS)
}

/// The prompts of `session` that never reached Claude.
pub fn held(session: &str, cwd: &Path) -> Vec<String> {
    load(&session_ledger(session, cwd))
        .into_iter()
        .filter(|r| r.session == session && matches!(r.status, Status::Held(_)))
        .map(|r| r.text)
        .collect()
}

/// UserPromptSubmit: record `prompt` as an open request, unless it carries
/// no intent or is the same text as an open request of this session.
pub fn record(file: &Path, session: &str, prompt: &str, now: u64) {
    if !is_request(prompt) {
        return;
    }
    let text = stored(prompt);
    let dup = load(file)
        .iter()
        .any(|r| r.status == Status::Open && r.session == session && r.text == text);
    if dup {
        return;
    }
    let ev = json!({"op": "add", "ts": now, "session": session, "text": text});
    if let Err(e) = append(file, &ev) {
        crate::doctor::record_error("requests", &format!("could not write the ledger: {e}"));
    }
}

/// Close request `id` as done (with evidence) or dropped (with a reason).
pub fn close(file: &Path, id: usize, done: bool, note: &str, now: u64) -> Result<(), String> {
    let note = note.trim();
    if note.is_empty() {
        return Err(if done {
            "closing a request needs --evidence (a commit, a URL or what shows it is done)".into()
        } else {
            "dropping a request needs --reason".into()
        });
    }
    let all = load(file);
    let r = id
        .checked_sub(1)
        .and_then(|i| all.get(i))
        .ok_or_else(|| format!("no request #{id} in this project"))?;
    if !matches!(r.status, Status::Open | Status::Held(_)) {
        return Err(format!("request #{id} is already closed"));
    }
    let op = if done { "done" } else { "drop" };
    append(file, &json!({"op": op, "id": id, "ts": now, "note": note}))
        .map_err(|e| format!("could not write the ledger: {e}"))
}

/// Drop every open request older than `before` (when given) and from
/// `session` (when given), with one `reason`. Appends one `drop` per request,
/// so ids stay what they were. Returns the ids dropped, oldest first.
pub fn drop_many(
    file: &Path,
    before: Option<u64>,
    session: Option<&str>,
    reason: &str,
    now: u64,
) -> Result<Vec<usize>, String> {
    let reason = reason.trim();
    if reason.is_empty() {
        return Err("dropping requests needs --reason".into());
    }
    if before.is_none() && session.is_none() {
        return Err("say which: --older <duration> and/or --session <id>".into());
    }
    let ids: Vec<usize> = load(file)
        .iter()
        .filter(|r| r.status == Status::Open)
        .filter(|r| before.is_none_or(|t| r.ts < t))
        .filter(|r| session.is_none_or(|s| r.session == s))
        .map(|r| r.id)
        .collect();
    for id in &ids {
        append(
            file,
            &json!({"op": "drop", "id": id, "ts": now, "note": reason}),
        )
        .map_err(|e| format!("could not write the ledger: {e}"))?;
    }
    Ok(ids)
}

/// The SessionStart note: the project's open requests younger than
/// `stale_days` (all of them with `0`) and this session's, oldest first,
/// then one line counting the older ones; `None` when there are none.
pub fn session_note(file: &Path, session: &str, now: u64, stale_days: u64) -> Option<String> {
    let cutoff = now.saturating_sub(stale_days.saturating_mul(86_400));
    let (open, old): (Vec<Request>, Vec<Request>) = load(file)
        .into_iter()
        .filter(|r| r.status == Status::Open)
        .partition(|r| stale_days == 0 || r.ts >= cutoff || r.session == session);
    if open.is_empty() && old.is_empty() {
        return None;
    }
    let hidden = (!old.is_empty()).then(|| {
        format!(
            "[hk] {} open request(s) older than {stale_days} days not shown: `hk requests list` \
             shows them; `hk requests drop --older {stale_days}d --reason \"...\"` closes them.\n",
            old.len()
        )
    });
    if open.is_empty() {
        return hidden;
    }
    let mut out = format!(
        "[hk] open requests in this project ({}, oldest first). When one is done, run \
         `hk requests done <id> --evidence \"<commit, URL or proof>\"`; if it no longer \
         applies, `hk requests drop <id> --reason \"...\"`:\n",
        open.len()
    );
    for r in open.iter().take(MAX_SHOWN) {
        let mine = if r.session == session {
            ", this session"
        } else {
            ""
        };
        out.push_str(&format!(
            "  #{} ({}{mine}) {}\n",
            r.id,
            date(r.ts),
            cut(&one_line(&r.text), SHOWN_CHARS)
        ));
    }
    if open.len() > MAX_SHOWN {
        out.push_str(&format!(
            "  +{} more: hk requests list\n",
            open.len() - MAX_SHOWN
        ));
    }
    out.push_str(&hidden.unwrap_or_default());
    Some(out)
}

/// The Stop reminder: this session's open requests, or `None` when there
/// are none or the list is the same as at the last reminder (`seen` holds
/// it), so an unchanged list is not repeated after every turn.
pub fn stop_note(file: &Path, session: &str, seen: &Path) -> Option<String> {
    let ids: Vec<String> = load(file)
        .iter()
        .filter(|r| r.status == Status::Open && r.session == session)
        .map(|r| format!("#{}", r.id))
        .collect();
    let key = ids.join(" ");
    if std::fs::read_to_string(seen).unwrap_or_default() == key {
        return None;
    }
    crate::session::write(seen, &key);
    (!ids.is_empty()).then(|| {
        format!(
            "[hk] {} request(s) from this session still open: {} (hk requests list)",
            ids.len(),
            key
        )
    })
}

pub(crate) fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut c: String = s.chars().take(max - 1).collect();
    c.push('…');
    c
}

/// `YYYY-MM-DD HH:MM` in UTC (Howard Hinnant's civil-from-days).
pub(crate) fn date(ts: u64) -> String {
    let days = (ts / 86_400) as i64;
    let secs = ts % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}",
        secs / 3_600,
        (secs % 3_600) / 60
    )
}

pub const USAGE: &str = "\
Usage: hk requests [list [--all]|show <id>|done <id> --evidence TEXT|drop <id> --reason TEXT|\
drop [--older DURATION] [--session ID] --reason TEXT|\
hold --session ID --by NAME] [--here] [--json]";

/// `hk requests ...` for the ledger of the running session, or, outside one
/// or with `--here`, of the project that holds `cwd`. Returns the exit code.
pub fn cli(args: &[String], cwd: &Path, out: &mut dyn Write) -> i32 {
    let here = args.iter().any(|a| a == "--here");
    let args: Vec<String> = args.iter().filter(|a| *a != "--here").cloned().collect();
    if args.first().is_some_and(|a| a == "hold") {
        return hold_cli(&args, cwd, out);
    }
    let ledger = match crate::tmpguard::current_session().filter(|_| !here) {
        Some(s) => session_ledger(&crate::hook::sanitize_session(&s), cwd),
        None => ledger(cwd),
    };
    cli_with(&args, &ledger, out)
}

/// `hk requests hold --session ID --by NAME`, with the prompt on stdin.
fn hold_cli(args: &[String], cwd: &Path, out: &mut dyn Write) -> i32 {
    let (Some(session), Some(by)) = (value(args, "--session"), value(args, "--by")) else {
        let _ = writeln!(out, "hk requests: {USAGE}");
        return 1;
    };
    let session = crate::hook::sanitize_session(&session);
    let mut prompt = String::new();
    let read = std::io::Read::read_to_string(&mut std::io::stdin(), &mut prompt);
    let kept = read.and_then(|_| {
        let ledger = session_ledger(&session, cwd);
        hold(&ledger, &session, &prompt, &by, crate::paths::now())
    });
    match kept {
        Ok(()) => 0,
        Err(e) => {
            let _ = writeln!(out, "hk requests: could not write the ledger: {e}");
            1
        }
    }
}

fn value(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn cli_with(args: &[String], file: &Path, out: &mut dyn Write) -> i32 {
    let json_out = args.iter().any(|a| a == "--json");
    let flag = |name: &str| value(args, name);
    let id = args
        .get(1)
        .and_then(|s| s.trim_start_matches('#').parse::<usize>().ok());
    let now = crate::paths::now();
    let all = load(file);
    let fail = |out: &mut dyn Write, msg: &str| {
        let _ = writeln!(out, "hk requests: {msg}");
        1
    };
    match args.first().map(String::as_str) {
        None | Some("list" | "--json" | "--all") => {
            let every = args.iter().any(|a| a == "--all");
            let shown: Vec<&Request> = all
                .iter()
                .filter(|r| every || matches!(r.status, Status::Open | Status::Held(_)))
                .collect();
            if json_out {
                let v: Vec<Value> = shown.iter().map(|r| r.json()).collect();
                let _ = writeln!(out, "{}", Value::Array(v));
            } else if shown.is_empty() {
                let _ = writeln!(out, "No open requests in this project.");
            } else {
                for r in shown {
                    let st = match &r.status {
                        Status::Open => String::new(),
                        Status::Held(by) => format!(" [held by {by}]"),
                        Status::Done(e) => format!(" [done: {e}]"),
                        Status::Dropped(x) => format!(" [dropped: {x}]"),
                    };
                    let _ = writeln!(
                        out,
                        "#{} {}{st}  {}",
                        r.id,
                        date(r.ts),
                        cut(&one_line(&r.text), SHOWN_CHARS)
                    );
                }
            }
            0
        }
        Some("show") => {
            let Some(r) = id.and_then(|i| i.checked_sub(1)).and_then(|i| all.get(i)) else {
                return fail(out, "no such request (see hk requests list)");
            };
            if json_out {
                let _ = writeln!(out, "{}", r.json());
            } else {
                let st = match &r.status {
                    Status::Open => "open".to_string(),
                    Status::Held(by) => format!("held by {by}"),
                    Status::Done(e) => format!("done: {e}"),
                    Status::Dropped(x) => format!("dropped: {x}"),
                };
                let _ = writeln!(
                    out,
                    "#{} {} session {} ({st})\n{}",
                    r.id,
                    date(r.ts),
                    r.session,
                    r.text
                );
            }
            0
        }
        Some("drop")
            if id.is_none() && (flag("--older").is_some() || flag("--session").is_some()) =>
        {
            let before = match flag("--older") {
                None => None,
                Some(d) => match crate::stats::parse_since(&d, now) {
                    Some(t) => Some(t),
                    None => {
                        return fail(
                            out,
                            "--older takes a duration like 12h, 7d, 2w (or a YYYY-MM-DD date)",
                        )
                    }
                },
            };
            let session = flag("--session").map(|s| crate::hook::sanitize_session(&s));
            let reason = flag("--reason").unwrap_or_default();
            match drop_many(file, before, session.as_deref(), &reason, now) {
                Ok(ids) if json_out => {
                    let _ = writeln!(out, "{}", json!({"dropped": ids}));
                    0
                }
                Ok(ids) if ids.is_empty() => {
                    let _ = writeln!(out, "No open request matches.");
                    0
                }
                Ok(ids) => {
                    let list: Vec<String> = ids.iter().map(|i| format!("#{i}")).collect();
                    let _ = writeln!(out, "dropped {}: {}", ids.len(), list.join(" "));
                    0
                }
                Err(e) => fail(out, &e),
            }
        }
        Some(cmd @ ("done" | "drop")) => {
            let Some(id) = id else {
                return fail(out, USAGE);
            };
            let done = cmd == "done";
            let note = flag(if done { "--evidence" } else { "--reason" }).unwrap_or_default();
            match close(file, id, done, &note, now) {
                Ok(()) => {
                    if json_out {
                        let _ = writeln!(
                            out,
                            "{}",
                            json!({"id": id, "status": if done { "done" } else { "dropped" }})
                        );
                    } else {
                        let _ = writeln!(out, "#{id} {}", if done { "done" } else { "dropped" });
                    }
                    0
                }
                Err(e) => fail(out, &e),
            }
        }
        Some(_) => fail(out, USAGE),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hk-req-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join("ledger.jsonl")
    }

    #[test]
    fn skips_acknowledgements_commands_and_injected_text() {
        for p in [
            "ok",
            "si",
            "Sí, hazlo",
            "dale gracias!",
            "2",
            "  ",
            "/compact",
            "/hk:find x",
            "<task-notification>done</task-notification>",
            "<system-reminder>x",
            "<command-name>/clear</command-name>",
            "[hk] note",
            "go on? continue",
            "a",
        ] {
            assert!(!is_request(p), "{p:?} should be skipped");
        }
        for p in [
            "add a dark mode toggle",
            "si, y además arregla el footer",
            "Nelda quiere conectarse",
            "fix #12",
        ] {
            assert!(is_request(p), "{p:?} should be kept");
        }
    }

    #[test]
    fn a_short_reply_to_a_question_is_an_answer() {
        let said = |text: &str| {
            let a = json!({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}});
            let tool = json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "name": "Read"}]}});
            let user = json!({"type": "user", "message": {"content": "AGPL"}});
            format!("{a}\n{tool}\n{user}\n").into_bytes()
        };
        let options = said("Ready.\n\nWhich license?\n\n- **MIT**: simple\n- **AGPL**: strict");
        assert!(is_answer("AGPL", &options));
        assert!(is_answer("payment problem?", &options));
        assert!(is_answer("main", &said("**Which branch?**")));
        assert!(!is_answer("fix the footer", &options));
        assert!(!is_answer("can you also fix the footer?", &options));
        assert!(!is_answer("fix footer", &said("Done, all merged.")));
        let far = format!("Why?\n{}", "- a line\n".repeat(QUESTION_LINES));
        assert!(!is_answer("fix footer", &said(&far)));
        assert!(!is_answer("fix footer", b""));
    }

    #[test]
    fn records_verbatim_and_masks_secrets() {
        let f = tmp("verbatim");
        record(&f, "s1", "  line one\n  line two  ", 100);
        record(
            &f,
            "s1",
            "use key sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            101,
        );
        let all = load(&f);
        assert_eq!(all[0].text, "line one\n  line two");
        assert!(!all[1].text.contains("AAAAAAAAAAAAAAAA"), "{}", all[1].text);
        assert_eq!((all[0].id, all[1].id), (1, 2));
    }

    #[test]
    fn same_open_text_in_a_session_is_kept_once() {
        let f = tmp("dup");
        record(&f, "s1", "deploy the site", 1);
        record(&f, "s1", "deploy the site", 2);
        record(&f, "s2", "deploy the site", 3);
        assert_eq!(load(&f).len(), 2);
    }

    #[test]
    fn closing_needs_evidence_or_a_reason() {
        let f = tmp("close");
        record(&f, "s1", "write the docs", 1);
        record(&f, "s1", "rename the module", 2);
        assert!(close(&f, 1, true, " ", 3)
            .unwrap_err()
            .contains("--evidence"));
        assert!(close(&f, 2, false, "", 3).unwrap_err().contains("--reason"));
        assert!(close(&f, 9, true, "abc123", 3)
            .unwrap_err()
            .contains("no request #9"));
        close(&f, 1, true, "commit abc123", 4).unwrap();
        close(&f, 2, false, "not needed", 4).unwrap();
        assert!(close(&f, 1, true, "again", 5)
            .unwrap_err()
            .contains("already closed"));
        let all = load(&f);
        assert_eq!(all[0].status, Status::Done("commit abc123".into()));
        assert_eq!(all[1].status, Status::Dropped("not needed".into()));
        assert_eq!(all[0].closed_ts, Some(4));
    }

    #[test]
    fn session_note_lists_open_oldest_first_and_caps() {
        let f = tmp("note");
        assert!(session_note(&f, "s1", 86_400, 0).is_none());
        for i in 0..18 {
            record(
                &f,
                if i == 0 { "s1" } else { "s2" },
                &format!("request number {i}"),
                86_400 + i,
            );
        }
        close(&f, 2, true, "done", 999).unwrap();
        let n = session_note(&f, "s1", 86_400 + 100, 7).unwrap();
        assert!(n.contains("(17, oldest first)"), "{n}");
        assert!(
            n.contains("#1 (1970-01-02 00:00, this session) request number 0"),
            "{n}"
        );
        assert!(!n.contains("#2 "), "{n}");
        assert_eq!(
            n.lines().filter(|l| l.starts_with("  #")).count(),
            MAX_SHOWN
        );
        assert!(n.contains("+2 more: hk requests list"), "{n}");
    }

    #[test]
    fn session_note_hides_old_requests_behind_one_line() {
        const DAY: u64 = 86_400;
        let f = tmp("stale");
        let now = 30 * DAY;
        record(
            &f,
            "old",
            "an old request from another topic",
            now - 9 * DAY,
        );
        record(&f, "s1", "mine, from long ago", now - 20 * DAY);
        record(&f, "s2", "a recent request", now - 2 * DAY);
        record(&f, "s2", "exactly at the limit", now - 7 * DAY);
        let n = session_note(&f, "s1", now, 7).unwrap();
        assert!(n.contains("(3, oldest first)"), "{n}");
        assert!(n.contains("mine, from long ago") && n.contains("exactly at the limit"));
        assert!(!n.contains("an old request"), "{n}");
        assert!(
            n.ends_with(
                "[hk] 1 open request(s) older than 7 days not shown: `hk requests list` shows them; \
                 `hk requests drop --older 7d --reason \"...\"` closes them.\n"
            ),
            "{n}"
        );
        // 0 shows everything; only old ones left: the one line alone.
        assert!(session_note(&f, "s1", now, 0)
            .unwrap()
            .contains("(4, oldest first)"));
        let only_old = session_note(&f, "nobody", 100 * DAY, 7).unwrap();
        assert!(
            only_old.starts_with("[hk] 4 open request(s) older than 7 days"),
            "{only_old}"
        );
        assert_eq!(only_old.lines().count(), 1);
    }

    #[test]
    fn drop_many_closes_by_age_and_session_and_keeps_ids() {
        let f = tmp("bulk");
        record(&f, "a", "first old one", 100);
        record(&f, "b", "second old one", 200);
        record(&f, "a", "a newer one", 1_000);
        close(&f, 2, true, "shipped", 300).unwrap();
        assert!(drop_many(&f, Some(500), None, " ", 2_000)
            .unwrap_err()
            .contains("--reason"));
        assert!(drop_many(&f, None, None, "x", 2_000)
            .unwrap_err()
            .contains("--older"));
        // Closed ones are not dropped again.
        assert_eq!(drop_many(&f, Some(500), None, "stale", 2_000), Ok(vec![1]));
        assert_eq!(
            drop_many(&f, None, Some("a"), "other topic", 2_000),
            Ok(vec![3])
        );
        assert_eq!(drop_many(&f, None, Some("a"), "again", 2_000), Ok(vec![]));
        let all = load(&f);
        assert_eq!(
            all.iter()
                .map(|r| (r.id, r.status.clone()))
                .collect::<Vec<_>>(),
            vec![
                (1, Status::Dropped("stale".into())),
                (2, Status::Done("shipped".into())),
                (3, Status::Dropped("other topic".into())),
            ]
        );
        record(&f, "c", "after the bulk drop", 3_000);
        assert_eq!(load(&f)[3].id, 4);
    }

    #[test]
    fn stop_note_names_this_session_only_and_does_not_repeat() {
        let f = tmp("stop");
        let seen = f.with_file_name("seen");
        record(&f, "s1", "mine to do", 1);
        record(&f, "s2", "someone else's", 2);
        let n = stop_note(&f, "s1", &seen).unwrap();
        assert!(
            n.contains("1 request(s)") && n.contains("#1") && !n.contains("#2"),
            "{n}"
        );
        assert!(
            stop_note(&f, "s1", &seen).is_none(),
            "unchanged list repeats"
        );
        close(&f, 1, true, "abc", 3).unwrap();
        assert!(stop_note(&f, "s1", &seen).is_none());
        record(&f, "s1", "one more thing", 4);
        assert!(stop_note(&f, "s1", &seen).unwrap().contains("#3"));
    }

    #[test]
    fn cli_lists_shows_and_closes() {
        let file = tmp("cli");
        record(&file, "s1", "first request here", 60);
        let run = |args: &[&str]| {
            let a: Vec<String> = args.iter().map(|s| s.to_string()).collect();
            let mut buf = Vec::new();
            let code = cli_with(&a, &file, &mut buf);
            (code, String::from_utf8(buf).unwrap())
        };
        assert!(run(&["list"])
            .1
            .contains("#1 1970-01-01 00:01  first request here"));
        assert!(run(&["--json"]).1.contains("\"status\":\"open\""));
        assert_eq!(run(&["done", "1"]).0, 1);
        assert_eq!(
            run(&["done", "1", "--evidence", "https://x/pr/1"]),
            (0, "#1 done\n".into())
        );
        assert!(run(&["list"]).1.contains("No open requests"));
        assert!(run(&["list", "--all"]).1.contains("[done: https://x/pr/1]"));
        assert!(run(&["show", "#1", "--json"])
            .1
            .contains("\"note\":\"https://x/pr/1\""));
        assert_eq!(run(&["show", "7"]).0, 1);
        assert_eq!(run(&["frob"]).0, 1);
        record(&file, "s2", "second request here", 120);
        record(&file, "s3", "third request here", crate::paths::now());
        assert_eq!(
            run(&["drop", "--older", "soon", "--reason", "x"]).0,
            1,
            "a bad duration"
        );
        assert!(run(&["drop", "--older", "1d"]).1.contains("needs --reason"));
        assert_eq!(
            run(&["drop", "--older", "1d", "--reason", "stale"]),
            (0, "dropped 1: #2\n".into())
        );
        assert_eq!(
            run(&["drop", "--session", "s3", "--reason", "x", "--json"]),
            (0, "{\"dropped\":[3]}\n".into())
        );
        assert_eq!(
            run(&["drop", "--session", "s3", "--reason", "x"]),
            (0, "No open request matches.\n".into())
        );
    }

    #[test]
    fn dates_are_utc() {
        assert_eq!(date(0), "1970-01-01 00:00");
        assert_eq!(date(1_765_800_000), "2025-12-15 12:00");
    }
}
