//! The SessionStart hint about what `hk prune` would switch off
//! (`[prune] hint_tokens`): one line when what a project loads but never
//! calls costs more than that many tokens per session.
//!
//! The audit reads `~/.claude.json` and the project's newest transcripts:
//! 0.2 to 0.7 s on projects with a long history, too slow for SessionStart.
//! So SessionStart only reads a cached result, and a stale or missing cache
//! is refreshed by a detached `hk prune --hint` (like `hk find reindex`); the
//! line shows from the next session on.
//!
//! The cost is estimated from the newest session's transcript: the size of
//! each never-called item's skill listing line, MCP server instructions and
//! deferred tool names, in characters / 4 (as `hk context` counts).

use crate::prune::{Kind, Report, Want};
use crate::usage::tool_segment;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A cache older than this is refreshed.
const FRESH_S: u64 = 24 * 3600;
/// No second refresh starts within this long of the last one.
const BUSY_S: u64 = 180;

/// Characters each listed thing takes in one session's transcript.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Listed {
    /// Skill listing line, by skill name (`plugin:skill` for a plugin's).
    pub skills: BTreeMap<String, usize>,
    /// Server instructions block, by server name as listed.
    pub instructions: BTreeMap<String, usize>,
    /// Deferred tool lines, by tool segment (`mcp__<segment>__tool`).
    pub tools: BTreeMap<String, usize>,
}

impl Listed {
    pub fn scan_line(&mut self, line: &str) {
        if !line.contains("\"attachment\"") {
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let a = &v["attachment"];
        let strings = |k: &str| -> Vec<String> {
            a[k].as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| s.as_str().map(String::from))
                .collect()
        };
        match a["type"].as_str() {
            Some("skill_listing") => {
                for l in a["content"].as_str().unwrap_or("").lines() {
                    // `- name: description`; a plugin's skill is `plugin:skill`.
                    if let Some((name, _)) = l.strip_prefix("- ").and_then(|r| r.split_once(": ")) {
                        *self.skills.entry(name.trim().to_string()).or_default() += l.len();
                    }
                }
            }
            Some("mcp_instructions_delta") => {
                for b in strings("addedBlocks") {
                    let name = b
                        .strip_prefix("## ")
                        .and_then(|r| r.lines().next())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    *self.instructions.entry(name).or_default() += b.len();
                }
            }
            Some("deferred_tools_delta") => {
                for t in strings("addedLines") {
                    if let Some(seg) = t.strip_prefix("mcp__").and_then(|r| r.split("__").next()) {
                        *self.tools.entry(seg.to_string()).or_default() += t.len();
                    }
                }
            }
            _ => {}
        }
    }

    /// Characters `item` takes per session.
    pub fn chars(&self, kind: Kind, name: &str, aliases: &[String]) -> usize {
        let sum = |m: &BTreeMap<String, usize>, f: &dyn Fn(&str) -> bool| -> usize {
            m.iter().filter(|(k, _)| f(k)).map(|(_, n)| n).sum()
        };
        match kind {
            Kind::Mcp | Kind::McpJson => {
                let seg = tool_segment(name);
                sum(&self.tools, &|k| k == seg) + sum(&self.instructions, &|k| k == name)
            }
            Kind::Skill => sum(&self.skills, &|k| k == name),
            Kind::Plugin => {
                let mut names: Vec<&str> = aliases.iter().map(String::as_str).collect();
                names.retain(|n| !n.contains('@'));
                names.dedup();
                names
                    .iter()
                    .map(|n| {
                        let seg = tool_segment(n);
                        let server = format!("plugin_{seg}_");
                        let named = format!("{n}:");
                        let block = format!("plugin:{n}:");
                        sum(&self.tools, &|k| k.starts_with(&server) || k == seg)
                            + sum(&self.skills, &|k| k.starts_with(&named))
                            + sum(&self.instructions, &|k| k.starts_with(&block))
                    })
                    .max()
                    .unwrap_or(0)
            }
        }
    }
}

/// What the cache holds: the estimate and the names behind it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hint {
    pub ts: u64,
    pub tokens: usize,
    pub names: Vec<String>,
}

/// Tokens per session of what `report` would switch off, as `listed` shows.
pub fn estimate(report: &Report, listed: &Listed, now: u64) -> Hint {
    let mut names = Vec::new();
    let mut chars = 0;
    for i in report
        .items
        .iter()
        .filter(|i| i.want == Want::Off && !i.off)
    {
        chars += listed.chars(i.kind, &i.name, &i.aliases);
        names.push(i.name.clone());
    }
    Hint {
        ts: now,
        tokens: chars / 4,
        names,
    }
}

fn cache_file(project: &Path) -> PathBuf {
    let key = crate::prune_sources::project_key(project);
    crate::paths::data_dir().join("prune-hint").join(format!(
        "{}.json",
        crate::prune_sources::encode_project(&key)
    ))
}

fn load(project: &Path) -> Option<Hint> {
    let v = crate::prune_sources::read_json(&cache_file(project))?;
    Some(Hint {
        ts: v["ts"].as_u64()?,
        tokens: v["tokens"].as_u64()? as usize,
        names: v["names"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| n.as_str().map(String::from))
            .collect(),
    })
}

/// `hk prune --hint`: audit `project` (writing nothing but the cache),
/// estimate, and cache the result.
pub fn refresh(project: &Path, opts: &crate::prune::Opts) -> Result<Hint, String> {
    let report = crate::prune::run(project, opts, false)?;
    let dir = crate::prune_sources::transcripts_dir(&crate::prune_sources::project_key(project));
    let mut listed = Listed::default();
    for t in crate::usage::newest_sessions(&dir, 1) {
        if let Ok(text) = std::fs::read_to_string(&t) {
            text.lines().for_each(|l| listed.scan_line(l));
        }
    }
    let hint = estimate(&report, &listed, crate::paths::now());
    let f = cache_file(project);
    if let Some(d) = f.parent() {
        crate::paths::create_private_dir(d).map_err(|e| e.to_string())?;
    }
    let v = json!({"ts": hint.ts, "tokens": hint.tokens, "names": hint.names});
    std::fs::write(&f, v.to_string()).map_err(|e| format!("{}: {e}", f.display()))?;
    Ok(hint)
}

/// Start a detached `hk prune --hint` for `project`, at most one per
/// [`BUSY_S`].
fn refresh_detached(project: &Path) {
    use std::process::{Command, Stdio};
    let data = crate::paths::data_dir();
    let _ = crate::paths::create_private_dir(&data);
    let mark = data.join("prune-hint.started");
    let busy = std::fs::metadata(&mark)
        .and_then(|m| m.modified())
        .is_ok_and(|t| t.elapsed().is_ok_and(|e| e.as_secs() < BUSY_S));
    if busy || std::fs::write(&mark, b"").is_err() {
        return;
    }
    if let Ok(exe) = std::env::current_exe() {
        // Null stdio: Claude Code waits for the hook's pipes to close.
        let _ = Command::new(exe)
            .args(["prune", "--hint"])
            .arg(project)
            .current_dir(project)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

/// The line for `hint`, when it is at least `min_tokens`.
pub fn line(hint: &Hint, min_tokens: u64) -> Option<String> {
    if hint.names.is_empty() || (hint.tokens as u64) < min_tokens {
        return None;
    }
    let mut names: Vec<&str> = hint.names.iter().take(5).map(String::as_str).collect();
    let more = format!("+{} more", hint.names.len().saturating_sub(5));
    if hint.names.len() > 5 {
        names.push(&more);
    }
    Some(format!(
        "[hk] this project loads ~{}k tokens per session it never calls ({}): `hk prune` lists them, \
         `hk prune --apply` switches them off here from the next session on.\n",
        hint.tokens.div_ceil(1000),
        names.join(", ")
    ))
}

/// SessionStart: the line from the cache; a stale or missing cache starts a
/// refresh in the background. `None` when `min_tokens` is 0.
pub fn session_note(project: &Path, min_tokens: u64, now: u64) -> Option<String> {
    if min_tokens == 0 {
        return None;
    }
    let cached = load(project);
    if cached
        .as_ref()
        .is_none_or(|h| now.saturating_sub(h.ts) > FRESH_S)
    {
        refresh_detached(project);
    }
    line(&cached?, min_tokens)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prune::Item;

    fn item(kind: Kind, name: &str, aliases: &[&str], want: Want) -> Item {
        Item {
            kind,
            name: name.into(),
            aliases: aliases.iter().map(|a| a.to_string()).collect(),
            calls: 0,
            off: false,
            want,
            reason: "",
        }
    }

    fn listed() -> Listed {
        let mut l = Listed::default();
        for line in [
            json!({"attachment": {"type": "skill_listing",
                "content": "- deploy: ship it\n- pdf:fill: fill a form\n- other: x"}}),
            json!({"attachment": {"type": "mcp_instructions_delta",
                "addedBlocks": ["## claude.ai Docs\nUse it well.", "## plugin:pdf:pdf\nPDF things."]}}),
            json!({"attachment": {"type": "deferred_tools_delta",
                "addedLines": ["mcp__claude_ai_Docs__read", "mcp__claude_ai_Docs__write: writes",
                    "mcp__plugin_pdf_pdf__merge", "Monitor"]}}),
        ] {
            l.scan_line(&line.to_string());
        }
        l
    }

    #[test]
    fn reads_each_kind_of_listing() {
        let l = listed();
        assert_eq!(l.skills["deploy"], "- deploy: ship it".len());
        assert_eq!(l.skills["pdf:fill"], "- pdf:fill: fill a form".len());
        assert_eq!(
            l.instructions["claude.ai Docs"],
            "## claude.ai Docs\nUse it well.".len()
        );
        assert_eq!(l.tools["claude_ai_Docs"], 25 + 34);
        assert!(!l.tools.contains_key("Monitor"));
    }

    #[test]
    fn estimates_only_what_would_be_switched_off() {
        let l = listed();
        let report = Report {
            project: "/p".into(),
            sessions: 5,
            calls: 0,
            items: vec![
                item(Kind::Mcp, "claude.ai Docs", &[], Want::Off),
                item(
                    Kind::Plugin,
                    "pdf@market",
                    &["pdf@market", "pdf", "pdf"],
                    Want::Off,
                ),
                item(Kind::Skill, "deploy", &[], Want::Leave),
            ],
            switched_off: vec![],
            switched_on: vec![],
        };
        let h = estimate(&report, &l, 7);
        let docs = 30 + 25 + 34;
        let pdf = "- pdf:fill: fill a form".len() + "## plugin:pdf:pdf\nPDF things.".len() + 26;
        assert_eq!(h.tokens, (docs + pdf) / 4);
        assert_eq!(h.names, ["claude.ai Docs", "pdf@market"]);
    }

    #[test]
    fn the_line_needs_names_and_the_threshold() {
        let h = Hint {
            ts: 0,
            tokens: 4_200,
            names: (0..7).map(|i| format!("s{i}")).collect(),
        };
        let l = line(&h, 3_000).unwrap();
        assert!(l.starts_with("[hk] this project loads ~5k tokens per session it never calls (s0, s1, s2, s3, s4, +2 more)"), "{l}");
        assert!(l.contains("`hk prune --apply`"), "{l}");
        assert!(line(&h, 5_000).is_none());
        assert!(line(&Hint { names: vec![], ..h }, 0).is_none());
    }
}
