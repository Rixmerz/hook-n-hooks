//! `hk context`: where a project's context went, measured from its session
//! transcripts.
//!
//! Each session transcript records what was put in front of the model besides
//! the conversation: the skill listing, MCP server instructions, deferred tool
//! names, rule files loaded for a path, hook output, and every tool result.
//! This module sums their size per source over the newest sessions, so a cut
//! is chosen by numbers and checked by numbers afterwards.
//!
//! Sizes are characters / 4, a rough token estimate: good for ranking sources
//! against each other, not for billing.

use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Source {
    pub count: usize,
    pub chars: usize,
}

#[derive(Debug, Default, Clone)]
pub struct Tally {
    pub sessions: usize,
    pub sources: BTreeMap<String, Source>,
    /// Tool names by `tool_use` id, to label the results that answer them.
    tool_names: BTreeMap<String, String>,
}

/// All text inside `v`, joined: strings as they are, arrays and objects
/// walked. Keys are not counted.
fn text_len(v: &Value) -> usize {
    match v {
        Value::String(s) => s.len(),
        Value::Array(a) => a.iter().map(text_len).sum(),
        Value::Object(m) => m.values().map(text_len).sum(),
        _ => 0,
    }
}

fn first_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(first_text)
            .find(|s| !s.trim().is_empty())
            .unwrap_or_default(),
        Value::Object(m) => m.get("text").map(first_text).unwrap_or_default(),
        _ => String::new(),
    }
}

/// A short, stable label for a hook's output: its event and the start of
/// its first line, so the same advisory printed 26 times is one source.
fn hook_label(a: &Value) -> String {
    let name = a["hookName"].as_str().unwrap_or("hook");
    let text = first_text(&a["content"]);
    let line = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    let head: String = line.chars().take(40).collect();
    format!("hook {name}: {head}")
}

impl Tally {
    fn add(&mut self, label: impl Into<String>, chars: usize) {
        if chars == 0 {
            return;
        }
        let s = self.sources.entry(label.into()).or_default();
        s.count += 1;
        s.chars += chars;
    }

    fn attachment(&mut self, a: &Value) {
        let kind = a["type"].as_str().unwrap_or("");
        match kind {
            "skill_listing" => self.add("skill listing", text_len(&a["content"])),
            "mcp_instructions_delta" => {
                self.add("MCP server instructions", text_len(&a["addedBlocks"]))
            }
            "deferred_tools_delta" => self.add("deferred tool names", text_len(&a["addedNames"])),
            "nested_memory" => {
                // The absolute path: displayPath is relative to the cwd and
                // would split one file into several rows.
                let path = a["path"]
                    .as_str()
                    .or_else(|| a["displayPath"].as_str())
                    .unwrap_or("rules")
                    .replace(&std::env::var("HOME").unwrap_or_default(), "~");
                let body = &a["content"];
                let len = match body.get("content") {
                    Some(inner) => text_len(inner),
                    None => text_len(body),
                };
                self.add(format!("rules {path}"), len);
            }
            "hook_additional_context" | "hook_success" => {
                let len = text_len(&a["content"]);
                self.add(hook_label(a), len);
            }
            _ => {}
        }
    }

    fn message(&mut self, m: &Value) {
        for block in m["content"].as_array().into_iter().flatten() {
            match block["type"].as_str() {
                Some("tool_use") => {
                    if let (Some(id), Some(name)) = (block["id"].as_str(), block["name"].as_str()) {
                        self.tool_names.insert(id.to_string(), name.to_string());
                    }
                }
                Some("tool_result") => {
                    let id = block["tool_use_id"].as_str().unwrap_or("");
                    let name = self
                        .tool_names
                        .get(id)
                        .cloned()
                        .unwrap_or_else(|| "?".into());
                    self.add(format!("tool output {name}"), text_len(&block["content"]));
                }
                _ => {}
            }
        }
    }

    pub fn scan_line(&mut self, line: &str) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if let Some(a) = v.get("attachment").filter(|a| a.is_object()) {
            self.attachment(a);
        }
        if let Some(m) = v.get("message").filter(|m| m.is_object()) {
            self.message(m);
        }
    }

    pub fn render(&self, project: &str, top: usize) -> String {
        let mut rows: Vec<(&String, &Source)> = self.sources.iter().collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.1.chars));
        let total: usize = rows.iter().map(|r| r.1.chars).sum::<usize>().max(1);
        let per = self.sessions.max(1);
        let mut out = format!(
            "{project}: context by source over the last {} sessions (tokens ~ chars/4)\n  {:>9} {:>10} {:>5} {:>5}  source\n",
            self.sessions, "per sess", "total", "%", "times"
        );
        for (label, s) in rows.into_iter().take(top) {
            out.push_str(&format!(
                "  {:>9} {:>10} {:>4}% {:>5}  {label}\n",
                s.chars / 4 / per,
                s.chars / 4,
                s.chars * 100 / total,
                s.count
            ));
        }
        out
    }
}

/// Tally the newest `n` main sessions of `project`.
pub fn tally(project: &Path, n: usize) -> Tally {
    let dir = crate::prune_sources::transcripts_dir(&crate::prune_sources::project_key(project));
    let mut t = Tally::default();
    for session in crate::usage::newest_sessions(&dir, n) {
        t.sessions += 1;
        if let Ok(text) = std::fs::read_to_string(&session) {
            text.lines().for_each(|l| t.scan_line(l));
        }
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_repeated_hook_output_and_labels_tool_results() {
        let mut t = Tally::default();
        let hook = r#"{"attachment":{"type":"hook_additional_context","hookName":"PreToolUse:Bash","content":["Same advisory text"]}}"#;
        t.scan_line(hook);
        t.scan_line(hook);
        t.scan_line(r#"{"message":{"content":[{"type":"tool_use","id":"t1","name":"Read"}]}}"#);
        t.scan_line(r#"{"message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"12345678"}]}}"#);
        t.scan_line(r#"{"attachment":{"type":"skill_listing","content":"- a: b"}}"#);
        let hook_src = &t.sources["hook PreToolUse:Bash: Same advisory text"];
        assert_eq!((hook_src.count, hook_src.chars), (2, 36));
        assert_eq!(t.sources["tool output Read"].chars, 8);
        assert_eq!(t.sources["skill listing"].chars, 6);
    }
}
