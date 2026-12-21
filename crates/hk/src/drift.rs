//! Off-topic work at Stop (`[drift]`): when the session's latest tool calls
//! all point outside the project, the conversation has likely moved to
//! another topic, and its context weighs on every later turn of this
//! project's session. hk then offers, once per session, to compact keeping
//! only what concerns the project (and to park the rest, see
//! [`crate::park`]), through the same `compact` tool and the same guards as
//! the compaction advice (see [`crate::compact`]).
//!
//! The test is deliberately narrow, so a miss is likelier than a false alarm:
//!
//! - Only the end of the transcript is read ([`crate::compact::TAIL_BYTES`]),
//!   and only the main conversation's tool calls.
//! - A call counts only when it names a path: `file_path`, `notebook_path`
//!   or `path` (relative ones are inside, they resolve against the session's
//!   folder), or an absolute path (`/…`, `~/…`) in a Bash command. A command
//!   that names no absolute path, a web search or an MCP call does not count
//!   either way. `Grep` and `Glob` without a path search the project: inside.
//! - Paths under temp folders, hk's data folder, `~/.claude`, and the
//!   folders above the project are neutral.
//! - Any edit inside the project in the tail means the session works on it.
//! - It fires only when the last `drift.turns` counted calls are all outside.

use crate::compact::{Advice, Mode, Tree};
use crate::config::Config;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Where one tool call points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    Inside,
    /// Outside the project, with the first such path.
    Outside(String),
    Neutral,
}

const EDITS: &[&str] = &["Edit", "Write", "MultiEdit", "NotebookEdit"];

/// Absolute paths named in a shell command (`/x`, `~/x`, `--out=/x`).
fn command_paths(cmd: &str) -> Vec<String> {
    let words = crate::shell::split_words(cmd)
        .unwrap_or_else(|| cmd.split_whitespace().map(String::from).collect());
    words
        .iter()
        .map(|w| w.rsplit_once('=').map_or(w.as_str(), |(_, v)| v))
        .map(|w| w.trim_matches(|c: char| "\"'(),;:".contains(c)))
        .filter(|w| (w.starts_with('/') && w.len() > 1) || w.starts_with("~/"))
        .map(String::from)
        .collect()
}

/// Folders whose paths say nothing about the topic.
pub fn neutral_dirs() -> Vec<PathBuf> {
    let mut v = vec![
        crate::paths::data_dir(),
        crate::tmpguard::claude_tmp_dir(),
        std::env::temp_dir(),
        PathBuf::from("/tmp"),
        PathBuf::from("/private/tmp"),
        PathBuf::from("/dev"),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        v.push(PathBuf::from(home).join(".claude"));
    }
    v
}

fn expand(p: &str, cwd: &Path) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    cwd.join(p)
}

/// Where `p` lies: in `roots` (the project, as given and as resolved), in
/// a neutral folder or above the project, or elsewhere.
fn place_path(p: &Path, roots: &[PathBuf], neutral: &[PathBuf]) -> Place {
    if roots.iter().any(|r| p.starts_with(r)) {
        Place::Inside
    } else if neutral.iter().any(|n| p.starts_with(n)) || roots.iter().any(|r| r.starts_with(p)) {
        Place::Neutral
    } else {
        Place::Outside(p.display().to_string())
    }
}

/// Where one `tool_use` block points.
pub fn place(block: &Value, cwd: &Path, roots: &[PathBuf], neutral: &[PathBuf]) -> Place {
    let name = block["name"].as_str().unwrap_or("");
    let input = &block["input"];
    let mut paths: Vec<PathBuf> = ["file_path", "notebook_path", "path"]
        .iter()
        .filter_map(|k| input[*k].as_str())
        .filter(|p| !p.trim().is_empty())
        .map(|p| expand(p.trim(), cwd))
        .collect();
    if paths.is_empty() && matches!(name, "Grep" | "Glob") {
        return Place::Inside;
    }
    if let Some(cmd) = input["command"].as_str() {
        paths.extend(command_paths(cmd).iter().map(|p| expand(p, cwd)));
    }
    let places: Vec<Place> = paths
        .iter()
        .map(|p| place_path(p, roots, neutral))
        .filter(|p| *p != Place::Neutral)
        .collect();
    if places.contains(&Place::Inside) {
        return Place::Inside;
    }
    places.into_iter().next().unwrap_or(Place::Neutral)
}

/// The outside paths of the last `turns` counted calls of `tail`, when they
/// are all outside the project and nothing in it was edited; else `None`.
pub fn drifted(
    tail: &[u8],
    cwd: &Path,
    roots: &[PathBuf],
    neutral: &[PathBuf],
    turns: usize,
) -> Option<Vec<String>> {
    let mut counted: Vec<Place> = Vec::new();
    for line in String::from_utf8_lossy(tail).lines() {
        if !line.contains("\"tool_use\"") {
            continue; // most lines; not worth parsing
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if v["type"] != "assistant" || v["isSidechain"].as_bool() == Some(true) {
            continue;
        }
        for block in v["message"]["content"].as_array().into_iter().flatten() {
            if block["type"] != "tool_use" {
                continue;
            }
            let at = place(block, cwd, roots, neutral);
            let edit = EDITS.contains(&block["name"].as_str().unwrap_or(""));
            if edit && at == Place::Inside {
                return None;
            }
            if at != Place::Neutral {
                counted.push(at);
            }
        }
    }
    if turns == 0 || counted.len() < turns {
        return None;
    }
    let mut out: Vec<String> = Vec::new();
    for p in &counted[counted.len() - turns..] {
        match p {
            Place::Outside(path) => {
                if !out.contains(path) {
                    out.push(path.clone());
                }
            }
            _ => return None,
        }
    }
    Some(out)
}

fn short(p: &str) -> String {
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && p.starts_with(&h) => format!("~{}", &p[h.len()..]),
        _ => p.to_string(),
    }
}

fn marker(session: &str) -> PathBuf {
    crate::session::file(session, "drift")
}

/// The Stop-time step: once per session, when [`drifted`] says so, offer
/// the compaction (with the module loaded and `compact.mode = "agent"`) or
/// tell the person. Never in a stop that follows a block, after verify sent
/// the stop back, or while a compaction the agent asked for is pending.
pub fn ask(input: &Value, session: &str, cfg: &Config, tree: Tree, cwd: &Path) -> Option<Advice> {
    let mode = crate::compact::mode(cfg);
    let stop_active = input
        .get("stop_hook_active")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !cfg.drift.enabled || mode == Mode::Off || stop_active || tree == Tree::Blocked {
        return None;
    }
    if marker(session).exists() || crate::compact::pending(session) {
        return None;
    }
    let transcript = Path::new(input.get("transcript_path")?.as_str()?);
    let tail = crate::compact::tail(transcript)?;
    let root = crate::paths::project_root(cwd);
    let mut roots = vec![root.clone()];
    if let Ok(real) = std::fs::canonicalize(&root) {
        if real != root {
            roots.push(real);
        }
    }
    let outside = drifted(&tail, cwd, &roots, &neutral_dirs(), cfg.drift.turns)?;
    crate::session::write(&marker(session), &crate::paths::now().to_string());
    let examples: Vec<String> = outside.iter().take(2).map(|p| short(p)).collect();
    let root = short(&root.display().to_string());
    let n = cfg.drift.turns;
    if mode == Mode::Agent && crate::compact::module_loaded(session) {
        return Some(Advice::Block(format!(
            "hk drift: the last {n} tool calls that name a path all point outside this project ({root}), \
             e.g. {}, and nothing in it was edited. If the conversation moved to an unrelated topic, its \
             context now weighs on every turn of this project's session: compact keeping only what concerns \
             this project. Call the `compact` tool of this plugin (mcp__hook-n-hooks__compact) with `keep` \
             limited to this project's work and, if the other topic must not be lost, put it in `park` (hk \
             lists it at the next session start; `hk park show <id>` brings it back). If the work belongs \
             here, just stop again: the call is yours, and hk does not ask again in this session.",
            examples.join(", ")
        )));
    }
    Some(Advice::Say(format!(
        "hk: the last {n} tool calls worked outside this project ({root}), e.g. {}. If this is another \
         topic, give it its own session, or /compact keeping only this project's work.",
        examples.join(", ")
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(name: &str, input: Value) -> String {
        json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "name": name, "input": input}
        ]}})
        .to_string()
    }

    fn tail(lines: &[String]) -> Vec<u8> {
        lines.join("\n").into_bytes()
    }

    const ROOT: &str = "/work/app";

    fn run(lines: &[String], turns: usize) -> Option<Vec<String>> {
        let roots = vec![PathBuf::from(ROOT)];
        let neutral = vec![PathBuf::from("/tmp")];
        drifted(&tail(lines), Path::new(ROOT), &roots, &neutral, turns)
    }

    fn outside(i: usize) -> String {
        call(
            "Read",
            json!({"file_path": format!("/home/u/notes/trip-{i}.md")}),
        )
    }

    #[test]
    fn places_paths_and_commands() {
        let roots = vec![PathBuf::from(ROOT)];
        let neutral = vec![PathBuf::from("/tmp")];
        let cwd = Path::new("/work/app/sub");
        let at = |name: &str, input: Value| {
            place(
                &json!({"name": name, "input": input}),
                cwd,
                &roots,
                &neutral,
            )
        };
        assert_eq!(at("Read", json!({"file_path": "src/a.rs"})), Place::Inside);
        assert_eq!(at("Grep", json!({"pattern": "x"})), Place::Inside);
        assert_eq!(
            at("Read", json!({"file_path": "/etc/hosts"})),
            Place::Outside("/etc/hosts".into())
        );
        assert_eq!(
            at("Read", json!({"file_path": "/tmp/x.log"})),
            Place::Neutral
        );
        assert_eq!(
            at("Bash", json!({"command": "ls /work"})),
            Place::Neutral,
            "above the project"
        );
        assert_eq!(at("Bash", json!({"command": "cargo test"})), Place::Neutral);
        assert_eq!(at("WebSearch", json!({"query": "weather"})), Place::Neutral);
        assert_eq!(
            at("Bash", json!({"command": "cp /srv/a.txt /work/app/b.txt"})),
            Place::Inside
        );
        assert_eq!(
            at(
                "Bash",
                json!({"command": "curl -o=/srv/out.json https://x.y/z"})
            ),
            Place::Outside("/srv/out.json".into())
        );
    }

    #[test]
    fn fires_only_when_the_last_counted_calls_are_all_outside() {
        let eight: Vec<String> = (0..8).map(outside).collect();
        let got = run(&eight, 8).unwrap();
        assert_eq!(got.len(), 8);
        assert!(got[0].ends_with("trip-0.md"));
        // One short: no verdict.
        assert!(run(&eight[1..], 8).is_none());
        // Neutral calls in between neither count nor break the run.
        let mut mixed = eight.clone();
        mixed.insert(3, call("Bash", json!({"command": "git status"})));
        mixed.insert(5, call("WebFetch", json!({"url": "https://x.y"})));
        assert!(run(&mixed, 8).is_some());
        // One call inside the project among the last eight: no.
        let mut one_in = eight.clone();
        one_in[6] = call("Read", json!({"file_path": "/work/app/README.md"}));
        assert!(run(&one_in, 8).is_none());
        // An inside call before the last eight does not matter...
        let mut before = vec![call("Read", json!({"file_path": "/work/app/a.rs"}))];
        before.extend(eight.clone());
        assert!(run(&before, 8).is_some());
        // ...but an edit inside the project anywhere in the tail does.
        let mut edited = vec![call("Edit", json!({"file_path": "/work/app/a.rs"}))];
        edited.extend(eight.clone());
        assert!(run(&edited, 8).is_none());
        assert!(run(&eight, 0).is_none(), "turns = 0 never fires");
    }

    #[test]
    fn subagents_and_garbage_are_ignored() {
        let mut lines: Vec<String> = (0..8).map(outside).collect();
        let side = json!({"type": "assistant", "isSidechain": true, "message": {"content": [
            {"type": "tool_use", "name": "Edit", "input": {"file_path": "/work/app/a.rs"}}
        ]}});
        lines.push(side.to_string());
        lines.insert(0, "{not json".into());
        assert!(run(&lines, 8).is_some());
    }
}
