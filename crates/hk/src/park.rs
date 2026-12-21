//! Parked context (`hk park`): text set aside on purpose, per project, so a
//! compaction can drop it from the conversation without losing it. The
//! agent parks it with the `compact` tool's `park` argument, a person with
//! `hk park add`; SessionStart lists what is parked, one line each, and
//! `hk park show <id>` brings one back.
//!
//! One append-only JSON-lines file per project under `<data>/park/`, laid
//! out like the request ledger (see [`crate::requests`]): `add` lines hold
//! the text, `drop` lines remove one. An id is the position among the `add`
//! lines, so ids never change. Secrets are masked before anything is
//! written, as in the compaction's `keep`.

use crate::requests::{append, cut, date, one_line};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Characters of parked text kept; the rest is cut (and the cut said).
pub const MAX_CHARS: usize = 8_000;
const TITLE_CHARS: usize = 80;
/// Parked items listed at SessionStart.
const SHOWN: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: usize,
    pub ts: u64,
    pub session: String,
    pub title: String,
    pub text: String,
    pub dropped: bool,
}

impl Item {
    fn json(&self) -> Value {
        json!({"id": self.id, "ts": self.ts, "date": date(self.ts), "session": self.session,
            "title": self.title, "text": self.text})
    }
}

/// The park file of the project that holds `cwd`.
pub fn file(cwd: &Path) -> PathBuf {
    crate::requests::project_file(cwd, "park")
}

/// Every item ever parked in `file`, oldest first.
pub fn load(file: &Path) -> Vec<Item> {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let mut all: Vec<Item> = Vec::new();
    for v in text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
    {
        let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
        match v["op"].as_str() {
            Some("add") => all.push(Item {
                id: all.len() + 1,
                ts: v["ts"].as_u64().unwrap_or(0),
                session: s("session"),
                title: s("title"),
                text: s("text"),
                dropped: false,
            }),
            Some("drop") => {
                let id = v["id"].as_u64().unwrap_or(0) as usize;
                if let Some(i) = id.checked_sub(1).and_then(|i| all.get_mut(i)) {
                    i.dropped = true;
                }
            }
            _ => {}
        }
    }
    all
}

/// Park `text` under `title`. Returns the new id and whether the text was
/// cut to [`MAX_CHARS`].
pub fn add(
    file: &Path,
    session: &str,
    title: &str,
    text: &str,
    now: u64,
) -> Result<(usize, bool), String> {
    let masked = crate::compact::mask(text, usize::MAX);
    if masked.is_empty() {
        return Err("nothing to park: the text is empty".into());
    }
    let was_cut = masked.chars().count() > MAX_CHARS;
    let text = crate::compact::mask(&masked, MAX_CHARS);
    let mut title = cut(&one_line(&crate::compact::mask(title, 400)), TITLE_CHARS);
    if title.is_empty() {
        title = cut(&one_line(&text), TITLE_CHARS);
    }
    let id = load(file).len() + 1;
    let ev = json!({"op": "add", "ts": now, "session": session, "title": title, "text": text});
    append(file, &ev).map_err(|e| format!("could not write {}: {e}", file.display()))?;
    Ok((id, was_cut))
}

/// Remove item `id` from the list. Its text stays in the file's history.
pub fn drop(file: &Path, id: usize, now: u64) -> Result<(), String> {
    let all = load(file);
    let item = id
        .checked_sub(1)
        .and_then(|i| all.get(i))
        .ok_or_else(|| format!("nothing parked as #{id} in this project"))?;
    if item.dropped {
        return Err(format!("#{id} was already dropped"));
    }
    append(file, &json!({"op": "drop", "id": id, "ts": now}))
        .map_err(|e| format!("could not write {}: {e}", file.display()))
}

fn age(secs: u64) -> String {
    match secs {
        s if s < 3_600 => format!("{} min", s / 60),
        s if s < 86_400 => format!("{} h", s / 3_600),
        s => format!("{} d", s / 86_400),
    }
}

/// The SessionStart index: what is parked here, newest first, one line each.
pub fn session_note(file: &Path, now: u64) -> Option<String> {
    let mut live: Vec<Item> = load(file).into_iter().filter(|i| !i.dropped).collect();
    if live.is_empty() {
        return None;
    }
    live.reverse();
    let mut out = format!(
        "[hk] parked context in this project ({}); bring one back with `hk park show <id>`:\n",
        live.len()
    );
    for i in live.iter().take(SHOWN) {
        out.push_str(&format!(
            "  #{} {} ({} ago)\n",
            i.id,
            i.title,
            age(now.saturating_sub(i.ts))
        ));
    }
    if live.len() > SHOWN {
        out.push_str(&format!("  +{} more: hk park list\n", live.len() - SHOWN));
    }
    Some(out)
}

pub const USAGE: &str = "\
Usage: hk park [list|show <id>|drop <id>|add --title TITLE [--file FILE]] [--json]
  add reads the text from FILE, or from stdin without --file.";

/// `hk park ...` for the project that holds `cwd`. Returns the exit code.
pub fn cli(args: &[String], cwd: &Path, stdin: &mut dyn std::io::Read, out: &mut dyn Write) -> i32 {
    cli_with(args, &file(cwd), stdin, out)
}

fn cli_with(
    args: &[String],
    file: &Path,
    stdin: &mut dyn std::io::Read,
    out: &mut dyn Write,
) -> i32 {
    let json_out = args.iter().any(|a| a == "--json");
    let flag = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let id = args
        .get(1)
        .and_then(|s| s.trim_start_matches('#').parse::<usize>().ok());
    let now = crate::paths::now();
    let fail = |out: &mut dyn Write, msg: &str| {
        let _ = writeln!(out, "hk park: {msg}");
        1
    };
    match args.first().map(String::as_str) {
        None | Some("list" | "--json") => {
            let live: Vec<Item> = load(file).into_iter().filter(|i| !i.dropped).collect();
            if json_out {
                let v: Vec<Value> = live.iter().map(Item::json).collect();
                let _ = writeln!(out, "{}", Value::Array(v));
            } else if live.is_empty() {
                let _ = writeln!(out, "Nothing parked in this project.");
            } else {
                for i in &live {
                    let _ = writeln!(
                        out,
                        "#{} {}  {} ({} chars)",
                        i.id,
                        date(i.ts),
                        i.title,
                        i.text.chars().count()
                    );
                }
            }
            0
        }
        Some("show") => {
            let all = load(file);
            let Some(i) = id.and_then(|i| i.checked_sub(1)).and_then(|i| all.get(i)) else {
                return fail(out, "nothing parked with that id (see hk park list)");
            };
            if json_out {
                let _ = writeln!(out, "{}", i.json());
            } else {
                let _ = writeln!(
                    out,
                    "#{} {} parked {}{}\n{}",
                    i.id,
                    i.title,
                    date(i.ts),
                    if i.dropped { " (dropped)" } else { "" },
                    i.text
                );
            }
            0
        }
        Some("drop") => {
            let Some(id) = id else {
                return fail(out, USAGE);
            };
            match drop(file, id, now) {
                Ok(()) => {
                    let _ = writeln!(out, "#{id} dropped");
                    0
                }
                Err(e) => fail(out, &e),
            }
        }
        Some("add") => {
            let Some(title) = flag("--title") else {
                return fail(out, "add needs --title");
            };
            let text = match flag("--file") {
                Some(f) => match std::fs::read_to_string(&f) {
                    Ok(t) => t,
                    Err(e) => return fail(out, &format!("{f}: {e}")),
                },
                None => {
                    let mut t = String::new();
                    if let Err(e) = stdin.read_to_string(&mut t) {
                        return fail(out, &format!("could not read stdin: {e}"));
                    }
                    t
                }
            };
            let session = crate::tmpguard::current_session()
                .map(|s| crate::hook::sanitize_session(&s))
                .unwrap_or_else(|| "manual".into());
            match add(file, &session, &title, &text, now) {
                Ok((id, was_cut)) => {
                    if json_out {
                        let _ = writeln!(out, "{}", json!({"id": id, "cut": was_cut}));
                    } else {
                        let _ = writeln!(
                            out,
                            "parked as #{id}{} (hk park show {id})",
                            if was_cut {
                                format!(", cut to {MAX_CHARS} characters")
                            } else {
                                String::new()
                            }
                        );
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
        let d = std::env::temp_dir().join(format!("hk-park-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join("park.jsonl")
    }

    #[test]
    fn parks_masked_and_cut_with_stable_ids() {
        let f = tmp("add");
        assert!(add(&f, "s", "t", "  \n ", 1).is_err());
        let (id, was_cut) = add(
            &f,
            "s",
            "  the other\n topic ",
            "notes\nkey sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            10,
        )
        .unwrap();
        assert_eq!((id, was_cut), (1, false));
        let long = "x".repeat(MAX_CHARS + 50);
        assert_eq!(add(&f, "s", "", &long, 20).unwrap(), (2, true));
        let all = load(&f);
        assert_eq!(all[0].title, "the other topic");
        assert!(!all[0].text.contains("AAAAAAAAAAAAAAAA"), "{}", all[0].text);
        assert_eq!(all[1].text.chars().count(), MAX_CHARS);
        assert_eq!(
            all[1].title.chars().count(),
            TITLE_CHARS,
            "untitled: the text's start"
        );
        drop(&f, 1, 30).unwrap();
        assert!(drop(&f, 1, 31).unwrap_err().contains("already"));
        assert!(drop(&f, 9, 31).unwrap_err().contains("#9"));
        assert_eq!(add(&f, "s", "third", "c", 40).unwrap().0, 3);
    }

    #[test]
    fn session_note_lists_newest_first_and_caps() {
        let f = tmp("note");
        assert!(session_note(&f, 0).is_none());
        for i in 0..12u64 {
            add(&f, "s", &format!("item {i}"), "body", i * 60).unwrap();
        }
        drop(&f, 12, 999).unwrap();
        let n = session_note(&f, 7_200).unwrap();
        assert!(
            n.starts_with("[hk] parked context in this project (11)"),
            "{n}"
        );
        assert!(n.contains("hk park show <id>"), "{n}");
        let first = n.lines().nth(1).unwrap();
        assert_eq!(first, "  #11 item 10 (1 h ago)");
        assert_eq!(n.lines().filter(|l| l.starts_with("  #")).count(), SHOWN);
        assert!(n.ends_with("  +1 more: hk park list\n"), "{n}");
    }

    #[test]
    fn cli_adds_lists_shows_and_drops() {
        let f = tmp("cli");
        let run = |args: &[&str], input: &str| {
            let a: Vec<String> = args.iter().map(|s| s.to_string()).collect();
            let mut buf = Vec::new();
            let code = cli_with(&a, &f, &mut input.as_bytes(), &mut buf);
            (code, String::from_utf8(buf).unwrap())
        };
        assert!(run(&["list"], "").1.contains("Nothing parked"));
        assert_eq!(run(&["add"], "x").0, 1, "--title is required");
        assert_eq!(
            run(&["add", "--title", "trip ideas"], "line one\nline two\n"),
            (0, "parked as #1 (hk park show 1)\n".into())
        );
        let body = f.with_file_name("body.txt");
        std::fs::write(&body, "from a file").unwrap();
        let p = body.to_string_lossy().to_string();
        assert_eq!(run(&["add", "--title", "f", "--file", &p], "").0, 0);
        assert_eq!(
            run(&["add", "--title", "f", "--file", "/nonexistent/x"], "").0,
            1
        );
        let list = run(&["list"], "").1;
        assert!(
            list.contains("trip ideas (17 chars)") && list.contains("#2 "),
            "{list}"
        );
        assert!(run(&["show", "1"], "").1.ends_with("line one\nline two\n"));
        assert!(run(&["show", "#2", "--json"], "")
            .1
            .contains("\"text\":\"from a file\""));
        assert_eq!(run(&["drop", "1"], ""), (0, "#1 dropped\n".into()));
        assert!(!run(&["list"], "").1.contains("trip ideas"));
        assert!(
            run(&["show", "1"], "").1.contains("(dropped)"),
            "still readable"
        );
        assert_eq!(run(&["show", "5"], "").0, 1);
        assert_eq!(run(&["frob"], "").0, 1);
    }
}
