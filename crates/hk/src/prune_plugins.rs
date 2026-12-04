//! The plugin half of `hk prune`: disable, per project, the plugins whose
//! skills, subagents and MCP tools that project never calls.
//!
//! A plugin's skill descriptions, agent descriptions and MCP tool names are
//! sent in every session. Plugins that ship only hooks or an LSP cost no
//! context and are never touched. A plugin is switched off for one project by
//! writing `"enabledPlugins": {"<id>": false}` to that project's
//! `.claude/settings.local.json`, the personal, uncommitted settings file;
//! the user's global settings are never edited.
//!
//! `require` rules bind a plugin to a marker file: the plugin stays on in
//! projects that have the file and goes off in projects that do not, whatever
//! the usage says (for example `po-agent` follows `product-context.md`).

use crate::prune::{names, newest_transcripts, read_json, write_json};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const ENABLED: &str = "enabledPlugins";

/// One enabled plugin that costs context, and its verdict for a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginUsage {
    pub id: String,
    pub calls: usize,
    /// `Some(true)`: a `require` rule keeps it; `Some(false)`: the rule's
    /// file is missing here, so it goes off whatever the calls say.
    pub required: Option<bool>,
}

impl PluginUsage {
    pub fn should_disable(&self, enough_sessions: bool, keep: &[String]) -> bool {
        if keep
            .iter()
            .any(|k| k == &self.id || k == plugin_name(&self.id))
        {
            return false;
        }
        match self.required {
            Some(present) => !present,
            None => enough_sessions && self.calls == 0,
        }
    }
}

/// `livespec@rixmerz` -> `livespec`.
pub fn plugin_name(id: &str) -> &str {
    id.split('@').next().unwrap_or(id)
}

fn claude_dir() -> PathBuf {
    match std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => crate::prune::home().join(".claude"),
    }
}

/// The project's personal settings file, where hk writes.
pub fn local_settings(project: &Path) -> PathBuf {
    project.join(".claude").join("settings.local.json")
}

/// Plugin ids enabled for `project`: the user's `enabledPlugins`, overridden
/// by the project's shared and local settings.
pub fn enabled_plugins(project: &Path) -> Vec<String> {
    let mut state: BTreeMap<String, bool> = BTreeMap::new();
    for file in [
        claude_dir().join("settings.json"),
        project.join(".claude").join("settings.json"),
        local_settings(project),
    ] {
        if let Some(Value::Object(m)) = read_json(&file).and_then(|v| v.get(ENABLED).cloned()) {
            for (id, on) in m {
                state.insert(id, on.as_bool().unwrap_or(false));
            }
        }
    }
    state
        .into_iter()
        .filter(|(_, on)| *on)
        .map(|(id, _)| id)
        .collect()
}

/// Install folders from `installed_plugins.json`, keyed by plugin id.
fn install_paths() -> BTreeMap<String, PathBuf> {
    let file = claude_dir().join("plugins").join("installed_plugins.json");
    let Some(Value::Object(plugins)) = read_json(&file).and_then(|v| v.get("plugins").cloned())
    else {
        return BTreeMap::new();
    };
    plugins
        .into_iter()
        .filter_map(|(id, v)| {
            let path = v.get(0)?.get("installPath")?.as_str()?;
            Some((id, PathBuf::from(path)))
        })
        .collect()
}

/// True when the plugin ships anything the model sees each session.
pub fn costs_context(dir: &Path) -> bool {
    let has = |p: &str| dir.join(p).exists();
    if ["skills", "agents", "commands", ".mcp.json", "mcp.json"]
        .iter()
        .any(|p| has(p))
    {
        return true;
    }
    read_json(&dir.join(".claude-plugin").join("plugin.json"))
        .is_some_and(|m| m.get("mcpServers").is_some())
}

fn bump(counts: &mut BTreeMap<String, usize>, name: &str) {
    if !name.is_empty() && !name.contains('"') {
        *counts.entry(name.to_string()).or_default() += 1;
    }
}

/// Count calls per plugin name in a transcript: skills (`"skill":"p:x"`),
/// subagents (`"subagent_type":"p:x"`) and MCP tools
/// (`"name":"mcp__plugin_p_server__x"` or `"name":"mcp__p__x"`).
pub fn count_plugin_calls(text: &str, counts: &mut BTreeMap<String, usize>) {
    for needle in ["\"skill\":\"", "\"subagent_type\":\""] {
        for (i, _) in text.match_indices(needle) {
            let rest = &text[i + needle.len()..];
            if let Some(end) = rest.find(':').filter(|e| !rest[..*e].contains('"')) {
                bump(counts, &rest[..end]);
            }
        }
    }
    // Plugin servers are `mcp__plugin_<name>_<server>`; plugins that register
    // tools at runtime (locks, easel) show up as plain `mcp__<name>`.
    const MCP: &str = "\"name\":\"mcp__";
    for (i, _) in text.match_indices(MCP) {
        let rest = &text[i + MCP.len()..];
        let (rest, stop) = match rest.strip_prefix("plugin_") {
            Some(r) => (r, "_"),
            None => (rest, "__"),
        };
        if let Some(end) = rest.find(stop) {
            bump(counts, &rest[..end]);
        }
    }
}

/// Audit the plugins of `project` (a project key from `~/.claude.json`).
pub fn audit(
    project: &Path,
    sessions: usize,
    require: &BTreeMap<String, String>,
) -> Vec<PluginUsage> {
    let paths = install_paths();
    let dir = crate::prune::transcripts_root()
        .join(crate::prune::encode_project(&project.to_string_lossy()));
    let mut counts = BTreeMap::new();
    for f in newest_transcripts(&dir, sessions) {
        if let Ok(text) = std::fs::read_to_string(f) {
            count_plugin_calls(&text, &mut counts);
        }
    }
    let mut out: Vec<PluginUsage> = enabled_plugins(project)
        .into_iter()
        .filter(|id| paths.get(id).is_some_and(|p| costs_context(p)))
        .map(|id| {
            let name = plugin_name(&id).to_string();
            let rule = require.get(&id).or_else(|| require.get(&name));
            PluginUsage {
                calls: counts.get(&name).copied().unwrap_or(0),
                required: rule.map(|file| project.join(file).exists()),
                id,
            }
        })
        .collect();
    out.sort_by(|a, b| b.calls.cmp(&a.calls).then(a.id.cmp(&b.id)));
    out
}

/// Set (or, with `restore`, remove) `enabledPlugins[id] = false` in `doc`.
/// Returns the ids that changed. On restore only `false` entries go.
pub fn edit_settings(doc: &mut Value, ids: &[String], restore: bool) -> Vec<String> {
    if !doc.is_object() {
        *doc = Value::Object(Map::new());
    }
    let Some(root) = doc.as_object_mut() else {
        return Vec::new();
    };
    let map = root
        .entry(ENABLED)
        .or_insert_with(|| Value::Object(Map::new()));
    if !map.is_object() {
        *map = Value::Object(Map::new());
    }
    let Some(map) = map.as_object_mut() else {
        return Vec::new();
    };
    let mut changed = Vec::new();
    for id in ids {
        let current = map.get(id).and_then(Value::as_bool);
        if restore && current == Some(false) {
            map.remove(id);
            changed.push(id.clone());
        } else if !restore && current != Some(false) {
            map.insert(id.clone(), Value::Bool(false));
            changed.push(id.clone());
        }
    }
    if map.is_empty() {
        root.remove(ENABLED);
    }
    changed
}

fn ledger_key(project: &Path) -> String {
    format!("{}#plugins", project.display())
}

/// Write `ids` as disabled (or restored) into the project's local settings
/// and keep the ledger in step. Returns the ids that changed.
fn write_change(project: &Path, ids: &[String], restore: bool) -> Result<Vec<String>, String> {
    let file = local_settings(project);
    let mut doc = read_json(&file).unwrap_or_else(|| Value::Object(Map::new()));
    let changed = edit_settings(&mut doc, ids, restore);
    if changed.is_empty() {
        return Ok(changed);
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    write_json(&file, &doc).map_err(|e| format!("cannot write {}: {e}", file.display()))?;
    let mut led = crate::prune::ledger();
    let key = ledger_key(project);
    let mut mine = names(led.get(&key));
    for id in &changed {
        if restore {
            mine.remove(id);
        } else {
            mine.insert(id.clone());
        }
    }
    led.insert(
        key,
        Value::Array(mine.into_iter().map(Value::String).collect()),
    );
    crate::prune::save_ledger(&led).map_err(|e| format!("cannot write the hk ledger: {e}"))?;
    Ok(changed)
}

/// Disable the plugins `usage` marks for `project`.
pub fn apply(
    project: &Path,
    usage: &[PluginUsage],
    enough_sessions: bool,
    keep: &[String],
) -> Result<Vec<String>, String> {
    let ids: Vec<String> = usage
        .iter()
        .filter(|u| u.should_disable(enough_sessions, keep))
        .map(|u| u.id.clone())
        .collect();
    write_change(project, &ids, false)
}

/// Re-enable every plugin hk disabled in `project`.
pub fn restore(project: &Path) -> Result<Vec<String>, String> {
    let mine: Vec<String> = names(crate::prune::ledger().get(&ledger_key(project)))
        .into_iter()
        .collect();
    write_change(project, &mine, true)
}

/// Re-enable the plugins hk disabled for a missing `require` file that is
/// present now, so adding `product-context.md` brings `po-agent` back.
pub fn revive_required(
    project: &Path,
    require: &BTreeMap<String, String>,
) -> Result<Vec<String>, String> {
    let mine = names(crate::prune::ledger().get(&ledger_key(project)));
    let back: Vec<String> = mine
        .into_iter()
        .filter(|id| {
            require
                .get(id)
                .or_else(|| require.get(plugin_name(id)))
                .is_some_and(|f| project.join(f).exists())
        })
        .collect();
    write_change(project, &back, true)
}

pub fn render(usage: &[PluginUsage], enough_sessions: bool, keep: &[String]) -> String {
    let mut out = String::from("Plugins that cost context\n");
    let w = usage.iter().map(|u| u.id.len()).max().unwrap_or(0);
    for u in usage {
        let note = match u.required {
            Some(true) => "required file present",
            Some(false) => "required file missing",
            None if u.should_disable(enough_sessions, keep) => "unused",
            None => "",
        };
        out.push_str(&format!(
            "  {:<w$}  {:>6} calls  {note}\n",
            u.id,
            u.calls,
            w = w
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn counts_skills_agents_and_plugin_mcp_tools() {
        let mut c = BTreeMap::new();
        count_plugin_calls(
            r#"{"skill":"po-agent:okrs"} {"subagent_type":"livespec:livespec"} {"name":"mcp__plugin_delta-cube_deltacodecube__x"} {"skill":"simplify"} {"name":"mcp__neon__x"}"#,
            &mut c,
        );
        assert_eq!(c.get("po-agent"), Some(&1));
        assert_eq!(c.get("livespec"), Some(&1));
        assert_eq!(c.get("delta-cube"), Some(&1));
        assert_eq!(c.get("neon"), Some(&1));
        assert_eq!(c.len(), 4);
    }

    #[test]
    fn require_rule_beats_usage_and_keep_beats_both() {
        let u = |calls, required| PluginUsage {
            id: "po-agent@m".into(),
            calls,
            required,
        };
        assert!(u(9, Some(false)).should_disable(true, &[]));
        assert!(!u(0, Some(true)).should_disable(true, &[]));
        assert!(u(0, None).should_disable(true, &[]));
        assert!(!u(0, None).should_disable(false, &[]));
        assert!(!u(0, Some(false)).should_disable(true, &["po-agent".into()]));
    }

    #[test]
    fn edit_settings_keeps_other_keys_and_user_choices() {
        let mut doc = json!({"permissions": {"allow": []}, "enabledPlugins": {"x@m": true}});
        let off = edit_settings(&mut doc, &["a@m".into(), "x@m".into()], false);
        assert_eq!(off, vec!["a@m".to_string(), "x@m".to_string()]);
        let back = edit_settings(&mut doc, &["a@m".into()], true);
        assert_eq!(back, vec!["a@m".to_string()]);
        assert_eq!(doc["enabledPlugins"], json!({"x@m": false}));
        assert!(doc.get("permissions").is_some());
    }
}
