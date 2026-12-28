//! Independent look-ups sent one per turn.
//!
//! Every turn reads the whole context again, so three searches that do not
//! need each other cost three times what they cost in one message. When the
//! agent sends such look-ups one by one, a PostToolUse hook says so, once per
//! session and again after a compaction.
//!
//! Two look-ups count as independent when the second uses no word or number
//! that the first one's result showed and its input did not have. That misses
//! some and never proves independence, so the note leaves it to the agent.

use crate::shell;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

/// The end of the transcript read: a few turns, not the session.
const TAIL: u64 = 256 * 1024;
/// Transcript lines parsed: a turn takes a few. Most of a hook's time is here.
const LINES: usize = 40;
/// Look-ups in a row, each independent of the one before, that make a pattern.
const RUN: usize = 3;
const MARK: &str = "batch";

const LOOKUPS: &[&str] = &[
    "ls", "cat", "head", "tail", "sed", "grep", "rg", "find", "fd", "wc", "stat", "file", "which",
    "jq", "tree", "git", "cd", "echo", "sort", "uniq", "cut",
];
const GIT_LOOKUPS: &[&str] = &["log", "status", "diff", "show", "blame", "grep", "ls-files"];

const NOTE: &str = "[hk] The last look-ups went one per turn and none used what the one before \
found. Each turn reads the whole context again: send look-ups that do not depend on each other as \
several tool calls in one message.";

/// PostToolUse: the note, when the latest turns show the pattern.
pub fn advice(input: &Value, session: &str) -> Option<String> {
    // A subagent's hook gets the main conversation's transcript.
    if input.get("agent_id").is_some_and(|a| !a.is_null()) {
        return None;
    }
    let tool = input.get("tool_name")?.as_str()?;
    if !is_lookup(tool, input.get("tool_input")?) || crate::session::file(session, MARK).exists() {
        return None;
    }
    let path = Path::new(input.get("transcript_path")?.as_str()?);
    let tail = crate::compact::tail_of(path, TAIL)?;
    (run_length(&String::from_utf8_lossy(&tail)) >= RUN && crate::session::once(session, MARK))
        .then(|| NOTE.to_string())
}

/// After a compaction the note is gone from the context.
pub fn forget(session: &str) {
    let _ = std::fs::remove_file(crate::session::file(session, MARK));
}

fn is_lookup(tool: &str, input: &Value) -> bool {
    match tool {
        "Read" | "Grep" | "Glob" => true,
        "Bash" => input["command"].as_str().is_some_and(only_looks),
        _ => false,
    }
}

fn only_looks(command: &str) -> bool {
    let mut c = command.replace("2>&1", " ");
    for quiet in ["2>/dev/null", "2> /dev/null"] {
        c = c.replace(quiet, " ");
    }
    if c.contains('>') || ["sed -i", "-delete", "-exec"].iter().any(|w| c.contains(w)) {
        return false;
    }
    let Some(parts) = shell::split_chain(&c) else {
        return false;
    };
    parts
        .iter()
        .flat_map(|p| p.text.split(" | "))
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .all(|t| {
            let mut words = t.split_whitespace();
            match words.next() {
                Some("git") => words.next().is_some_and(|w| GIT_LOOKUPS.contains(&w)),
                Some(p) => LOOKUPS.contains(&p),
                None => false,
            }
        })
}

struct Call {
    id: String,
    words: BTreeSet<String>,
    lookup: bool,
}

/// Look-ups at the end of the transcript that were sent alone and did not use
/// what the one before them found.
fn run_length(tail: &str) -> usize {
    let mut turns: Vec<(String, Vec<Call>)> = Vec::new();
    let mut results: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut lines: Vec<&str> = tail.lines().rev().take(LINES).collect();
    lines.reverse();
    for v in lines
        .into_iter()
        .filter(|l| l.contains("\"assistant\"") || l.contains("\"user\""))
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
    {
        if v["isSidechain"].as_bool() == Some(true) {
            continue;
        }
        let content = &v["message"]["content"];
        match v["type"].as_str() {
            Some("assistant") => {
                let id = v["message"]["id"].as_str().unwrap_or("").to_string();
                if turns.last().is_none_or(|(last, _)| *last != id) {
                    turns.push((id, Vec::new()));
                }
                let Some((_, calls)) = turns.last_mut() else {
                    continue;
                };
                for b in content.as_array().into_iter().flatten() {
                    if b["type"] == "tool_use" {
                        calls.push(Call {
                            id: b["id"].as_str().unwrap_or("").to_string(),
                            words: words(&b["input"].to_string()),
                            lookup: is_lookup(b["name"].as_str().unwrap_or(""), &b["input"]),
                        });
                    }
                }
            }
            Some("user") => {
                let mut of_tools = false;
                for b in content.as_array().into_iter().flatten() {
                    if let Some(id) = b["tool_use_id"].as_str() {
                        of_tools = true;
                        results.insert(id.to_string(), words(&b["content"].to_string()));
                    }
                }
                if !of_tools {
                    turns.clear(); // the user spoke: a new piece of work
                }
            }
            _ => {}
        }
    }
    let mut run = 0;
    let mut later: Option<&Call> = None;
    for (_, calls) in turns.iter().rev() {
        let [call] = calls.as_slice() else { break };
        if !call.lookup {
            break;
        }
        if let Some(next) = later {
            let Some(found) = results.get(&call.id) else {
                break;
            };
            if next
                .words
                .difference(&call.words)
                .any(|w| found.contains(w))
            {
                break;
            }
        }
        run += 1;
        later = Some(call);
    }
    run
}

/// Names of 4 letters or more and numbers of 2 digits or more.
fn words(s: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let kind = |b: u8| match b {
            b'0'..=b'9' => 1,
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => 2,
            _ => 0,
        };
        let k = kind(bytes[i]);
        let start = i;
        while i < bytes.len() && kind(bytes[i]) == k {
            i += 1;
        }
        if (k == 1 && i - start >= 2) || (k == 2 && i - start >= 4) {
            out.insert(s[start..i].to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(turn: usize, command: &str, result: &str) -> String {
        let id = format!("t{turn}");
        let a = json!({"type": "assistant", "message": {"id": format!("m{turn}"), "content": [
            {"type": "tool_use", "id": id, "name": "Bash", "input": {"command": command}}]}});
        let r = json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": id, "content": result}]}});
        format!("{a}\n{r}\n")
    }

    #[test]
    fn counts_lookups_that_need_nothing_from_the_one_before() {
        let t = call(1, "cat alpha.txt", "one")
            + &call(2, "grep -n width beta.css", "4: width")
            + &call(3, "ls gamma", "");
        assert_eq!(run_length(&t), 3);
    }

    #[test]
    fn a_lookup_that_uses_the_last_result_ends_the_run() {
        // A line number and a file name, both from the result before.
        let t = call(1, "grep -n handler app.rs", "462: fn handler")
            + &call(2, "sed -n 462,474p app.rs", "use router")
            + &call(3, "cat router.rs", "");
        assert_eq!(run_length(&t), 1);
    }

    #[test]
    fn changes_parallel_calls_and_the_user_end_the_run() {
        let a = call(1, "cat alpha.txt", "one");
        let c = call(3, "ls gamma", "");
        assert_eq!(
            run_length(&(a.clone() + &call(2, "cargo build", "ok") + &c)),
            1
        );
        assert_eq!(run_length(&(a.clone() + &call(2, "cat a > b", "") + &c)), 1);
        let user = json!({"type": "user", "message": {"content": "now the footer"}});
        assert_eq!(run_length(&format!("{a}{user}\n{c}")), 1);
        // One message with two calls is what the note asks for.
        let two = json!({"type": "assistant", "message": {"id": "m9", "content": [
            {"type": "tool_use", "id": "x", "name": "Read", "input": {"file_path": "a"}},
            {"type": "tool_use", "id": "y", "name": "Read", "input": {"file_path": "b"}}]}});
        assert_eq!(run_length(&format!("{a}{two}\n")), 0);
    }

    #[test]
    fn only_reading_commands_are_lookups() {
        for c in [
            "cd src && grep -n x a.rs | head -3",
            "git log -3; ls",
            "cat a 2>/dev/null",
        ] {
            assert!(only_looks(c), "{c}");
        }
        for c in [
            "git commit -m x",
            "sed -i s/a/b/ f",
            "find . -delete",
            "cat a > b",
            "make",
        ] {
            assert!(!only_looks(c), "{c}");
        }
    }

    #[test]
    fn words_survive_accents() {
        let w = words("año línea configuración 1234 fn");
        assert!(w.contains("1234") && w.contains("configuraci"));
    }
}
