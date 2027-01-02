//! Real tool calls recorded in a project's Claude Code session transcripts.
//!
//! Only calls count. A transcript also lists every tool that was merely
//! available (`deferred_tools_record` attachments); a substring search would
//! count those too and make an idle server look busy. So assistant lines are
//! parsed and only their `tool_use` blocks are read, plus the slash commands
//! the user typed.
//!
//! Subagent transcripts (`<session>/subagents/*.jsonl`) are scanned too: a
//! server only a subagent calls is still in use. They are not counted as
//! sessions.

use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Calls {
    /// Main sessions read.
    pub sessions: usize,
    /// Calls of any tool, built-in ones included.
    pub total: usize,
    /// MCP tool calls per server segment (`mcp__<segment>__tool`).
    pub mcp: BTreeMap<String, usize>,
    /// Skills, subagent types and slash commands, by full name
    /// (`po-agent:okrs`, `inacap`).
    pub named: BTreeMap<String, usize>,
    /// Every skill the sessions listed to the model (`skill_listing`
    /// attachments), whatever its source: bundled, synced, plugin or user.
    pub listed_skills: BTreeSet<String>,
}

/// The server segment Claude Code builds for a server named `name`:
/// characters outside `[A-Za-z0-9_-]` become `_`.
pub fn tool_segment(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn bump(map: &mut BTreeMap<String, usize>, key: &str) {
    if !key.is_empty() {
        *map.entry(key.to_string()).or_default() += 1;
    }
}

impl Calls {
    pub fn mcp_calls(&self, server: &str) -> usize {
        self.mcp.get(&tool_segment(server)).copied().unwrap_or(0)
    }

    pub fn named_calls(&self, name: &str) -> usize {
        self.named.get(name).copied().unwrap_or(0)
    }

    /// Calls that belong to the plugin named `name` (its manifest name):
    /// its MCP servers (`plugin_<name>_<server>`), tools it registers at
    /// runtime (`mcp__<name>__x`), and its skills, agents and commands
    /// (`<name>:x`).
    pub fn plugin_calls(&self, name: &str) -> usize {
        let seg = tool_segment(name);
        let server_prefix = format!("plugin_{seg}_");
        let named_prefix = format!("{name}:");
        let mcp: usize = self
            .mcp
            .iter()
            .filter(|(s, _)| s.starts_with(&server_prefix) || **s == seg)
            .map(|(_, n)| n)
            .sum();
        let named: usize = self
            .named
            .iter()
            .filter(|(k, _)| k.starts_with(&named_prefix))
            .map(|(_, n)| n)
            .sum();
        mcp + named
    }

    fn record_tool(&mut self, block: &Value) {
        self.total += 1;
        let name = block.get("name").and_then(Value::as_str).unwrap_or("");
        if let Some(rest) = name.strip_prefix("mcp__") {
            let seg = rest.split("__").next().unwrap_or(rest);
            bump(&mut self.mcp, seg);
            return;
        }
        let field = match name {
            "Skill" => "skill",
            "Agent" | "Task" => "subagent_type",
            _ => return,
        };
        if let Some(v) = block
            .pointer(&format!("/input/{field}"))
            .and_then(Value::as_str)
        {
            bump(&mut self.named, v.trim_start_matches('/'));
        }
    }

    fn record_listing(&mut self, line: &str) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let Some(a) = v.get("attachment").filter(|a| a["type"] == "skill_listing") else {
            return;
        };
        for n in a["names"].as_array().into_iter().flatten() {
            if let Some(n) = n.as_str() {
                self.listed_skills.insert(n.to_string());
            }
        }
    }

    /// Read one transcript line.
    pub fn scan_line(&mut self, line: &str) {
        if line.contains("\"skill_listing\"") {
            self.record_listing(line);
        }
        if line.contains("\"tool_use\"") {
            if let Ok(v) = serde_json::from_str::<Value>(line) {
                let blocks = v.pointer("/message/content").and_then(Value::as_array);
                for b in blocks.into_iter().flatten() {
                    if b.get("type").and_then(Value::as_str) == Some("tool_use") {
                        self.record_tool(b);
                    }
                }
            }
        }
        const CMD: &str = "<command-name>/";
        for (i, _) in line.match_indices(CMD) {
            let rest = &line[i + CMD.len()..];
            if let Some(end) = rest.find('<') {
                bump(&mut self.named, &rest[..end]);
            }
        }
    }

    pub fn scan_file(&mut self, path: &Path) {
        if let Ok(text) = std::fs::read_to_string(path) {
            text.lines().for_each(|l| self.scan_line(l));
        }
    }
}

/// The newest `n` main transcripts in `dir`, newest first.
pub fn newest_sessions(dir: &Path, n: usize) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    files.into_iter().take(n).map(|(_, p)| p).collect()
}

fn subagent_files(session: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(session.with_extension("").join("subagents")) else {
        return Vec::new();
    };
    rd.flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .collect()
}

/// Scan the newest `n` sessions in `dir` and their subagents.
pub fn scan(dir: &Path, n: usize) -> Calls {
    let mut calls = Calls::default();
    for session in newest_sessions(dir, n) {
        calls.sessions += 1;
        calls.scan_file(&session);
        for sub in subagent_files(&session) {
            calls.scan_file(&sub);
        }
    }
    calls
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(tool: &str, input: &str) -> String {
        format!(
            r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","name":"{tool}","input":{input}}}]}}}}"#
        )
    }

    #[test]
    fn counts_only_real_calls() {
        let mut c = Calls::default();
        c.scan_line(&line("mcp__srv-a__do", "{}"));
        c.scan_line(&line("mcp__plugin_pa_inner__x", "{}"));
        c.scan_line(&line("Skill", r#"{"skill":"pa:guide"}"#));
        c.scan_line(&line("Agent", r#"{"subagent_type":"pb:worker"}"#));
        c.scan_line(
            r#"{"type":"user","message":{"content":"<command-name>/my-skill</command-name>"}}"#,
        );
        // An availability listing is not a call.
        c.scan_line(
            r#"{"attachment":{"type":"deferred_tools_record","entries":[{"name":"mcp__idle__x"}]}}"#,
        );
        assert_eq!(c.mcp_calls("srv-a"), 1);
        assert_eq!(c.mcp_calls("idle"), 0);
        assert_eq!(c.plugin_calls("pa"), 2);
        assert_eq!(c.plugin_calls("pb"), 1);
        assert_eq!(c.named_calls("my-skill"), 1);
        c.scan_line(r#"{"attachment":{"type":"skill_listing","names":["a","p:b"]}}"#);
        assert_eq!(c.listed_skills.len(), 2);
    }

    #[test]
    fn connector_names_map_to_tool_segments() {
        let mut c = Calls::default();
        c.scan_line(&line("mcp__vendor_x_Mail_Box__send", "{}"));
        assert_eq!(c.mcp_calls("vendor.x Mail Box"), 1);
    }

    #[test]
    fn runtime_registered_tools_count_for_their_plugin() {
        let mut c = Calls::default();
        c.scan_line(&line("mcp__pc__note", "{}"));
        assert_eq!(c.plugin_calls("pc"), 1);
    }
}
