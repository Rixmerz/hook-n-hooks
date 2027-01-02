//! A ledger of what the user asked, per project, so stacked requests are not
//! forgotten: every prompt that carries intent is recorded as open, shown at
//! SessionStart (oldest first) and at Stop (this session's), until it is
//! closed with evidence or dropped with a reason (`hk requests`).
//!
//! One append-only JSON-lines file per project under `<data>/requests/`,
//! named after the project root. Each line is an event: `add` (a request),
//! `done` or `drop` (closing one), `reopen` (by hand, or a go-ahead to what
//! the reply that closed it offered). A request's id is its position among the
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
    "hola",
    "hello",
    "hi",
    "hey",
    "nomas",
    "nomás",
    "sipo",
    "po",
    "obvio",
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

/// Words that tell Claude to go on with what it proposed.
const GO: &[&str] = &[
    "si", "sí", "sipo", "yes", "yep", "yeah", "ok", "okay", "okey", "oki", "dale", "hazlo",
    "hagalo", "hágalo", "go", "continue", "sigue", "adelante", "procede", "proceed", "sure",
];

/// Whether `prompt` is a bare go-ahead to what Claude's last message offered.
pub fn goes_ahead(prompt: &str, tail: &[u8]) -> bool {
    let first = prompt
        .split(|c: char| !c.is_alphanumeric())
        .find(|w| !w.is_empty())
        .map(str::to_lowercase);
    first.is_some_and(|w| GO.contains(&w.as_str()))
        && !is_request(prompt)
        && last_message(tail).is_some_and(|m| asks(&m))
}

/// Words that ask for work in the form of a question ("can you send it
/// again?"). A question with one stays open until it is closed.
const WORK: &[&str] = &[
    "puede",
    "puedes",
    "podes",
    "podés",
    "podrias",
    "podrías",
    "podria",
    "podría",
    "podemos",
    "podriamos",
    "podríamos",
    "haz",
    "hace",
    "hacer",
    "hacerlo",
    "dame",
    "dime",
    "quiero",
    "necesito",
    "favor",
    "porfa",
    "arregla",
    "revisa",
    "can",
    "could",
    "would",
    "will",
    "please",
    "want",
    "need",
    "make",
    "fix",
    "add",
];
/// A longer question usually carries work or context worth keeping.
const QUESTION_WORDS: usize = 25;
/// A reply under this many characters that ends by asking is asking back.
const ASKING_BACK: usize = 300;

/// The evidence of a question hk closed by itself.
const ANSWERED: &str = "answered in the reply (closed by hk)";
/// How the evidence of every request hk closed by itself ends.
const BY_HK: &str = "(closed by hk)";

/// Whether `text` only asks something: one short question, with no other
/// sentence around it and no word that asks for work.
fn only_a_question(text: &str) -> bool {
    let t = text.trim().trim_start_matches('¿');
    let Some(body) = t.strip_suffix(['?', '？']) else {
        return false;
    };
    let body = body.trim_end_matches(['?', '？']);
    let words: Vec<String> = body
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    !body.contains(['\n', '?', '!', ';'])
        && !body.contains(". ")
        && !body.contains("://")
        && words.len() <= QUESTION_WORDS
        && !words.iter().any(|w| WORK.contains(&w.as_str()))
}

/// Said of work that is not over, in the languages hk's users write.
const PENDING: &[&str] = &[
    "falta",
    "faltan",
    "pendiente",
    "pendientes",
    "todavía no",
    "todavia no",
    "aún no",
    "no pude",
    "no alcancé",
    "sigue corriendo",
    "sigue trabajando",
    "sigue en marcha",
    "siguen en marcha",
    "sin resultado",
    "segundo plano",
    "te aviso",
    "a medias",
    "still running",
    "still working",
    "in the background",
    "could not",
    "couldn't",
    "not done",
    "not yet",
    "remaining",
    "pending",
    "blocked",
    "bloqueado",
];

/// Whether the end of `reply` asks anything, wherever on its line. Broader
/// than [`asks`]: here a doubt keeps the request open.
fn mentions_a_question(reply: &str) -> bool {
    let lines = reply.lines().rev().filter(|l| !l.trim().is_empty());
    lines.take(QUESTION_LINES).any(|l| l.contains(['?', '？']))
}

fn leaves_something(reply: &str) -> bool {
    let text = one_line(&reply.to_lowercase());
    PENDING.iter().any(|p| {
        text.match_indices(p).any(|(i, _)| {
            let letter = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
            !letter(text[..i].chars().next_back()) && !letter(text[i + p.len()..].chars().next())
        })
    })
}

/// The first request of the turn under way: written when it is recorded,
/// taken when the turn ends. Messages sent meanwhile belong to the same turn.
fn turn_file(session: &str) -> PathBuf {
    crate::session::file(session, "turn")
}

/// The commit of the turn under way.
fn landed_file(session: &str) -> PathBuf {
    crate::session::file(session, "landed")
}

/// UserPromptSubmit, once a request is open: the turn starts with it unless
/// one is under way.
pub fn mark_turn(file: &Path, session: &str) {
    let mark = turn_file(session);
    if mark.exists() {
        return;
    }
    let last = load(file).into_iter().rev().find(|r| r.session == session);
    if let Some(r) = last.filter(|r| r.status == Status::Open) {
        crate::session::write(&mark, &r.id.to_string());
    }
}

/// PostToolUse: what the turn committed, as evidence for its request. Git
/// says `[main 1a2b3c4] title`, unless it was told to be quiet.
pub fn mark_landed(session: &str, stdout: &str) {
    let hash = stdout.lines().find_map(|l| {
        let (head, _) = l.trim().strip_prefix('[')?.split_once(']')?;
        let hash = head.split_whitespace().next_back()?;
        (hash.len() >= 7 && hash.chars().all(|c| c.is_ascii_hexdigit())).then_some(hash)
    });
    let what = hash.map_or("the turn committed".into(), |h| format!("commit {h}"));
    crate::session::write(&landed_file(session), &what);
}

pub fn end_turn(session: &str) {
    let _ = std::fs::remove_file(turn_file(session));
    let _ = std::fs::remove_file(landed_file(session));
}

/// Whether the last turn was interrupted: it never reached its Stop, so what
/// it left marked is not of the next one.
pub fn interrupted(tail: &[u8]) -> bool {
    let text = String::from_utf8_lossy(tail);
    let last = text
        .lines()
        .rev()
        .find(|l| l.contains("\"type\":\"user\"") || l.contains("\"type\":\"assistant\""));
    last.is_some_and(|l| l.contains("[Request interrupted"))
}

/// Stop: close the requests this turn finished, and return them with their
/// evidence. The agent forgets to, and the list stops meaning anything.
///
/// - A question, when it was answered.
/// - The request the turn began with, when the turn committed and the reply
///   leaves nothing pending: a commit can be one step of it.
/// - Any request of the turn, when the reply neither asks nor leaves
///   something pending.
///
/// With failing tests only questions are closed. A complaint about the result
/// is a new request, so a wrong close loses nothing.
pub fn settle(
    file: &Path,
    session: &str,
    reply: &str,
    red: bool,
    now: u64,
) -> Vec<(usize, String)> {
    let first = std::fs::read_to_string(turn_file(session))
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok());
    let landed = std::fs::read_to_string(landed_file(session)).ok();
    end_turn(session);
    let Some(first) = first.filter(|_| !reply.trim().is_empty()) else {
        return Vec::new();
    };
    let asking = mentions_a_question(reply);
    let leaves = leaves_something(reply);
    let over = !asking && !leaves;
    let asked_back = asking && reply.chars().count() < ASKING_BACK;
    load(file)
        .iter()
        .filter(|r| r.id >= first && r.session == session && r.status == Status::Open)
        .filter_map(|r| {
            let note = if only_a_question(&r.text) && !asked_back {
                ANSWERED.to_string()
            } else if red {
                return None;
            } else if let Some(c) = landed.as_ref().filter(|_| r.id == first && !leaves) {
                format!("{c} {BY_HK}")
            } else if over {
                format!("the turn ended with nothing pending {BY_HK}")
            } else {
                return None;
            };
            close(file, r.id, true, &note, now).ok()?;
            Some((r.id, note))
        })
        .collect()
}

fn reopening(id: usize, then: &str, now: u64) -> Value {
    json!({"op": "reopen", "id": id, "ts": now, "text": then})
}

/// `hk requests reopen <id>`: a closed request is open again.
fn reopen_closed(file: &Path, id: usize, now: u64) -> Result<(), String> {
    let all = load(file);
    let r = id
        .checked_sub(1)
        .and_then(|i| all.get(i))
        .ok_or_else(|| format!("no request #{id} in this project"))?;
    if matches!(r.status, Status::Open | Status::Held(_)) {
        return Err(format!("request #{id} is already open"));
    }
    append(file, &reopening(id, "", now)).map_err(|e| format!("could not write the ledger: {e}"))
}

/// A go-ahead belongs to what came before it: when that is a request hk
/// closed, what Claude offered next is now asked for.
pub fn reopen(file: &Path, session: &str, prompt: &str, now: u64) -> bool {
    let all = load(file);
    let last = all.iter().rev().find(|r| r.session == session);
    let by_hk = |r: &&Request| matches!(&r.status, Status::Done(n) if n.ends_with(BY_HK));
    let Some(r) = last.filter(by_hk) else {
        return false;
    };
    if let Err(e) = append(file, &reopening(r.id, &stored(prompt), now)) {
        crate::doctor::record_error("requests", &format!("could not write the ledger: {e}"));
        return false;
    }
    true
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
pub(crate) fn last_message(tail: &[u8]) -> Option<String> {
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
    /// The project's folder; empty in entries written before 1.23.
    pub project: String,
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

/// The project whose ledger `session` writes to.
pub fn session_root(session: &str, cwd: &Path) -> PathBuf {
    pinned(&crate::session::file(session, "project"))
        .unwrap_or_else(|| crate::paths::project_root(cwd))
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
                project: v["project"].as_str().unwrap_or("").to_string(),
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
            Some("reopen") => {
                let id = v["id"].as_u64().unwrap_or(0) as usize;
                if let Some(r) = id.checked_sub(1).and_then(|i| all.get_mut(i)) {
                    r.status = Status::Open;
                    r.closed_ts = None;
                    if let Some(then) = v["text"].as_str().filter(|t| !t.is_empty()) {
                        r.text = format!("{} → {then}", r.text);
                    }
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
    record_in(file, session, prompt, now, None);
}

/// [`record`], naming the project the ledger is about for `--global`.
/// Returns whether the ledger now holds it as open.
pub fn record_in(file: &Path, session: &str, prompt: &str, now: u64, root: Option<&Path>) -> bool {
    if !is_request(prompt) {
        return false;
    }
    let text = stored(prompt);
    let dup = load(file)
        .iter()
        .any(|r| r.status == Status::Open && r.session == session && r.text == text);
    if dup {
        return true;
    }
    let mut ev = json!({"op": "add", "ts": now, "session": session, "text": text});
    if let Some(root) = root {
        ev["project"] = json!(root.display().to_string());
    }
    if let Err(e) = append(file, &ev) {
        crate::doctor::record_error("requests", &format!("could not write the ledger: {e}"));
        return false;
    }
    true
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

/// The SessionStart note. This session's open requests are listed, oldest
/// first. Those of the project's other sessions are only counted, so that one
/// session does not take up another's work; with `others = "list"` the ones
/// younger than `stale_days` (all of them with `0`) are listed too, each named
/// as another session's. `None` when nothing is open.
pub fn session_note(
    file: &Path,
    session: &str,
    now: u64,
    cfg: &crate::config::Requests,
) -> Option<String> {
    let stale_days = cfg.stale_days;
    let cutoff = now.saturating_sub(stale_days.saturating_mul(86_400));
    let list_others = cfg.others == "list";
    let (listed, counted): (Vec<Request>, Vec<Request>) = load(file)
        .into_iter()
        .filter(|r| r.status == Status::Open)
        .partition(|r| {
            r.session == session || (list_others && (stale_days == 0 || r.ts >= cutoff))
        });
    let mut out = String::new();
    if !listed.is_empty() {
        let whose = if list_others { "project" } else { "session" };
        out.push_str(&format!(
            "[hk] open requests in this {whose} ({}, oldest first). When one is done, run \
             `hk requests done <id> --evidence \"<commit, URL or proof>\"`; if it no longer \
             applies, `hk requests drop <id> --reason \"...\"`:\n",
            listed.len()
        ));
        for r in listed.iter().take(MAX_SHOWN) {
            let theirs = if r.session == session {
                ""
            } else {
                ", another session"
            };
            out.push_str(&format!(
                "  #{} ({}{theirs}) {}\n",
                r.id,
                date(r.ts),
                cut(&one_line(&r.text), SHOWN_CHARS)
            ));
        }
        if listed.len() > MAX_SHOWN {
            out.push_str(&format!(
                "  +{} more: hk requests list\n",
                listed.len() - MAX_SHOWN
            ));
        }
    }
    if !counted.is_empty() {
        let old = counted.iter().filter(|r| r.ts < cutoff).count();
        let stale = if stale_days > 0 && old > 0 {
            format!(
                "; {old} older than {stale_days} days: `hk requests drop --older {stale_days}d \
                 --reason \"...\"` closes them"
            )
        } else {
            String::new()
        };
        out.push_str(&format!(
            "[hk] {} open request(s) from other sessions of this project: `hk requests list` \
             shows them. Leave them to their sessions unless the user asks{stale}.\n",
            counted.len()
        ));
    }
    (!out.is_empty()).then_some(out)
}

/// The open requests of `session` that [`session_note`] shows without cutting.
pub fn shown_whole(session: &str, cwd: &Path) -> Vec<String> {
    load(&session_ledger(session, cwd))
        .into_iter()
        .filter(|r| r.session == session && r.status == Status::Open)
        .take(MAX_SHOWN)
        .map(|r| r.text)
        .filter(|t| one_line(t).chars().count() <= SHOWN_CHARS)
        .collect()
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

/// Whether `command` commits, or merges a pull request.
pub fn lands_work(command: &str) -> bool {
    let words: Vec<&str> = command
        .split(|c: char| c.is_whitespace() || ";&|()".contains(c))
        .filter(|w| !w.is_empty())
        .collect();
    words.iter().enumerate().any(|(i, w)| match *w {
        "git" => {
            let mut rest = words[i + 1..].iter();
            while let Some(w) = rest.next() {
                match *w {
                    "-C" | "-c" => {
                        rest.next();
                    }
                    w if w.starts_with('-') => {}
                    w => return w == "commit",
                }
            }
            false
        }
        "gh" => words[i + 1..].starts_with(&["pr", "merge"]),
        _ => false,
    })
}

/// Requests named after a commit, and the characters shown of each.
const COMMIT_SHOWN: usize = 5;
const COMMIT_CHARS: usize = 70;

/// The note for the agent after a commit, or `None` when nothing is open.
pub fn commit_note(file: &Path, session: &str, auto_close: bool) -> Option<String> {
    // hk closes the one the turn began with: naming it costs a call for nothing.
    let first = std::fs::read_to_string(turn_file(session)).unwrap_or_default();
    let settled = |r: &Request| auto_close && first.trim() == r.id.to_string();
    let open: Vec<Request> = load(file)
        .into_iter()
        .filter(|r| r.status == Status::Open && r.session == session && !settled(r))
        .collect();
    if open.is_empty() {
        return None;
    }
    let mut list: Vec<String> = open
        .iter()
        .rev()
        .take(COMMIT_SHOWN)
        .map(|r| format!("#{} \"{}\"", r.id, cut(&one_line(&r.text), COMMIT_CHARS)))
        .collect();
    if open.len() > COMMIT_SHOWN {
        list.push(format!("+{} more", open.len() - COMMIT_SHOWN));
    }
    Some(format!(
        "[hk] Other open requests of this session: {}. Close now each one this finishes: `hk requests \
         done <id> --evidence <commit>`. A later step that waits for the user, such as publishing, \
         does not keep finished work open: report it as its own pending step.",
        list.join(", ")
    ))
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
Usage: hk requests [list [--all] [--mine|--session ID|--global]|show <id>|done <id> --evidence TEXT|reopen <id>|drop <id> --reason TEXT|\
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
    let current = crate::tmpguard::current_session().map(|s| crate::hook::sanitize_session(&s));
    if args.iter().any(|a| a == "--global") {
        if args
            .first()
            .is_some_and(|a| a != "list" && !a.starts_with("--"))
        {
            let _ = writeln!(out, "hk requests: --global only lists");
            return 1;
        }
        return list_everywhere(&args, current.as_deref(), out);
    }
    let ledger = match current.as_deref().filter(|_| !here) {
        Some(s) => session_ledger(s, cwd),
        None => ledger(cwd),
    };
    cli_with(&args, &ledger, current.as_deref(), out)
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

/// Characters of a session id shown: enough to tell sessions apart, and
/// `--session` takes them.
const SESSION_CHARS: usize = 8;

/// One line per request, under a heading per session: the current one first,
/// then the one asked for something last.
fn write_by_session(shown: &[&Request], current: Option<&str>, out: &mut dyn Write) {
    let mut sessions: Vec<(&str, u64)> = Vec::new();
    for r in shown {
        match sessions.iter_mut().find(|(s, _)| *s == r.session) {
            Some((_, last)) => *last = r.ts.max(*last),
            None => sessions.push((&r.session, r.ts)),
        }
    }
    sessions.sort_by_key(|(s, last)| (Some(*s) != current, std::cmp::Reverse(*last)));
    let headings = sessions.len() > 1 || sessions.iter().any(|(s, _)| Some(*s) != current);
    for (session, _) in sessions {
        if headings {
            let id: String = session.chars().take(SESSION_CHARS).collect();
            let mine = if Some(session) == current {
                " (this session)"
            } else {
                ""
            };
            let _ = writeln!(out, "session {id}{mine}:");
        }
        for r in shown.iter().filter(|r| r.session == session) {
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
}

/// `hk requests list --global`: every project's requests, by project.
fn list_everywhere(args: &[String], current: Option<&str>, out: &mut dyn Write) -> i32 {
    let every = args.iter().any(|a| a == "--all");
    let json_out = args.iter().any(|a| a == "--json");
    let wanted = match wanted_session(args, current) {
        Ok(w) => w,
        Err(e) => {
            let _ = writeln!(out, "hk requests: {e}");
            return 1;
        }
    };
    let mut files: Vec<PathBuf> = std::fs::read_dir(crate::paths::data_dir().join("requests"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .collect();
    files.sort();
    let mut rows = Vec::new();
    let mut first = true;
    for f in files {
        let all = load(&f);
        // Older entries do not name the folder: the file does, less exactly.
        let project = all
            .iter()
            .rev()
            .map(|r| r.project.clone())
            .find(|p| !p.is_empty())
            .unwrap_or_else(|| f.file_stem().unwrap_or_default().to_string_lossy().into());
        let shown: Vec<&Request> = all
            .iter()
            .filter(|r| listed(r, every, wanted.as_deref()))
            .collect();
        if shown.is_empty() {
            continue;
        }
        if json_out {
            rows.extend(shown.iter().map(|r| {
                let mut v = r.json();
                v["project"] = json!(project);
                v
            }));
            continue;
        }
        if !first {
            let _ = writeln!(out);
        }
        first = false;
        let _ = writeln!(out, "{project} ({})", shown.len());
        write_by_session(&shown, current, out);
    }
    if json_out {
        let _ = writeln!(out, "{}", Value::Array(rows));
    } else if first {
        let _ = writeln!(out, "No open requests in any project.");
    }
    0
}

/// The session `--session ID` or `--mine` narrows a list to.
fn wanted_session(args: &[String], current: Option<&str>) -> Result<Option<String>, String> {
    if args.iter().any(|a| a == "--mine") {
        return match current {
            Some(s) => Ok(Some(s.to_string())),
            None => Err("--mine only works inside a Claude Code session".into()),
        };
    }
    if args.iter().any(|a| a == "--session") {
        return match value(args, "--session").map(|s| crate::hook::sanitize_session(&s)) {
            Some(s) if !s.starts_with("--") => Ok(Some(s)),
            _ => Err("--session takes a session id, or its first characters".into()),
        };
    }
    Ok(None)
}

fn listed(r: &Request, every: bool, session: Option<&str>) -> bool {
    (every || matches!(r.status, Status::Open | Status::Held(_)))
        && session.is_none_or(|s| r.session.starts_with(s))
}

fn value(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn cli_with(args: &[String], file: &Path, current: Option<&str>, out: &mut dyn Write) -> i32 {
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
        None | Some("list" | "--json" | "--all" | "--mine" | "--session") => {
            let every = args.iter().any(|a| a == "--all");
            let wanted = match wanted_session(args, current) {
                Ok(w) => w,
                Err(e) => return fail(out, &e),
            };
            let shown: Vec<&Request> = all
                .iter()
                .filter(|r| listed(r, every, wanted.as_deref()))
                .collect();
            if json_out {
                let v: Vec<Value> = shown.iter().map(|r| r.json()).collect();
                let _ = writeln!(out, "{}", Value::Array(v));
            } else if shown.is_empty() {
                let place = if wanted.is_some() {
                    "session"
                } else {
                    "project"
                };
                let _ = writeln!(out, "No open requests in this {place}.");
            } else {
                write_by_session(&shown, current, out);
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
        Some("reopen") => match id.map(|id| (id, reopen_closed(file, id, now))) {
            None => fail(out, USAGE),
            Some((_, Err(e))) => fail(out, &e),
            Some((id, Ok(()))) if json_out => {
                let _ = writeln!(out, "{}", json!({"id": id, "status": "open"}));
                0
            }
            Some((id, Ok(()))) => {
                let _ = writeln!(out, "#{id} open again");
                0
            }
        },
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
    fn a_question_that_asks_for_work_is_not_only_a_question() {
        for q in [
            "que falta?",
            "¿Quién aprueba la reversa?",
            "what version is this?",
        ] {
            assert!(only_a_question(q), "{q}");
        }
        for q in [
            "puedes hacerlo de nuevo?",
            "can you send it again?",
            "fix the footer. is it ready?",
            "cambia el logo\nquedo bien?",
            "que falta",
        ] {
            assert!(!only_a_question(q), "{q}");
        }
    }

    #[test]
    fn a_question_counts_wherever_it_is_on_its_line() {
        assert!(mentions_a_question(
            "Listo.\n¿Qué nombre quieres? Dime solo el nombre."
        ));
        assert!(!mentions_a_question(
            "Is it done? Yes.\n1\n2\n3\n4\n5\n6\n7\n8"
        ));
    }

    #[test]
    fn a_reply_that_leaves_something_says_so() {
        for r in [
            "Listo.\nFalta publicarlo.",
            "The build is still running.",
            "I could not test it",
            "El subagente sigue trabajando.",
            "The agent is still working.",
        ] {
            assert!(leaves_something(r), "{r}");
        }
        for r in [
            "Listo, quedó azul.",
            "Done: all tests pass.",
            "Hacía faltante el índice",
        ] {
            assert!(!leaves_something(r), "{r}");
        }
    }

    #[test]
    fn sees_a_commit_or_a_merge() {
        for c in [
            "git add -A; git commit -qF - <<'E'",
            "git -C /w -c a=b commit -m x",
            "cd x && gh pr merge 3 --squash",
        ] {
            assert!(lands_work(c), "{c}");
        }
        for c in [
            "git log --grep commit",
            "git status",
            "gh pr view 3",
            "ls commit",
        ] {
            assert!(!lands_work(c), "{c}");
        }
    }

    #[test]
    fn greetings_and_go_aheads_are_not_requests() {
        for p in ["hola", "si dale nomas", "sipo", "dale po"] {
            assert!(!is_request(p), "{p}");
        }
        assert!(is_request("si pero cambia el color"));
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
            "[Relay] This leg has taken 2 hours of work and its goal is not met.",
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

    fn cfg(others: &str, stale_days: u64) -> crate::config::Requests {
        crate::config::Requests {
            others: others.into(),
            stale_days,
            ..Default::default()
        }
    }

    #[test]
    fn session_note_lists_its_own_and_counts_the_others() {
        let f = tmp("note");
        let count = cfg("count", 7);
        assert!(session_note(&f, "s1", 86_400, &count).is_none());
        for i in 0..18 {
            record(&f, "s1", &format!("request number {i}"), 86_400 + i);
        }
        close(&f, 2, true, "done", 999).unwrap();
        let n = session_note(&f, "s1", 86_400 + 100, &count).unwrap();
        assert!(n.contains("in this session (17, oldest first)"), "{n}");
        assert!(n.contains("#1 (1970-01-02 00:00) request number 0"), "{n}");
        assert!(!n.contains("#2 ") && !n.contains("other sessions"), "{n}");
        assert_eq!(
            n.lines().filter(|l| l.starts_with("  #")).count(),
            MAX_SHOWN
        );
        assert!(n.contains("+2 more: hk requests list"), "{n}");
        let n = session_note(&f, "s2", 86_400 + 100, &count).unwrap();
        assert!(
            n.starts_with("[hk] 17 open request(s) from other sessions"),
            "{n}"
        );
        assert!(
            !n.contains("request number") && n.lines().count() == 1,
            "{n}"
        );
        assert!(!n.contains("older than"), "{n}");
        // The old ones of the others are named as such.
        let n = session_note(&f, "s2", 100 * 86_400, &count).unwrap();
        assert!(
            n.contains("17 older than 7 days: `hk requests drop --older 7d"),
            "{n}"
        );
    }

    #[test]
    fn session_note_can_list_the_other_sessions_too() {
        const DAY: u64 = 86_400;
        let f = tmp("stale");
        let now = 30 * DAY;
        record(&f, "old", "an old request", now - 9 * DAY);
        record(&f, "s1", "mine, from long ago", now - 20 * DAY);
        record(&f, "s2", "exactly at the limit", now - 7 * DAY);
        let n = session_note(&f, "s1", now, &cfg("list", 7)).unwrap();
        assert!(n.contains("in this project (2, oldest first)"), "{n}");
        assert!(n.contains(") mine, from long ago"), "{n}");
        assert!(n.contains(", another session) exactly at the limit"), "{n}");
        assert!(!n.contains("an old request"), "{n}");
        assert!(
            n.contains("[hk] 1 open request(s) from other sessions"),
            "{n}"
        );
        // 0 shows everything.
        let n = session_note(&f, "s1", now, &cfg("list", 0)).unwrap();
        assert!(n.contains("(3, oldest first)"), "{n}");
    }

    #[test]
    fn a_list_is_grouped_by_session_and_can_be_narrowed() {
        let f = tmp("grouped");
        record(&f, "s2-other", "someone else's", 60);
        record(&f, "s1", "mine to do", 120);
        let run = |args: &[&str], current: Option<&str>| {
            let a: Vec<String> = args.iter().map(|s| s.to_string()).collect();
            let mut buf = Vec::new();
            let code = cli_with(&a, &f, current, &mut buf);
            (code, String::from_utf8(buf).unwrap())
        };
        assert_eq!(
            run(&["list"], Some("s1")).1,
            "session s1 (this session):\n#2 1970-01-01 00:02  mine to do\n\
             session s2-other:\n#1 1970-01-01 00:01  someone else's\n"
        );
        let mine = "#2 1970-01-01 00:02  mine to do\n";
        assert_eq!(run(&["--mine"], Some("s1")), (0, mine.into()));
        assert!(run(&["list", "--session", "s2"], Some("s1"))
            .1
            .contains("#1 "));
        assert!(run(&["list", "--session", "zz"], None)
            .1
            .contains("in this session"));
        assert_eq!(run(&["--mine"], None).0, 1, "no session to narrow to");
        assert_eq!(run(&["list", "--session"], None).0, 1);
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
            let code = cli_with(&a, &file, Some("s1"), &mut buf);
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
