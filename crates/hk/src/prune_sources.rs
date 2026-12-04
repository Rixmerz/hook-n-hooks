//! Where `hk prune` finds what a project loads: every source is read from
//! Claude Code's own files, nothing is listed in code.
//!
//! - MCP servers of user and local scope: `mcpServers` in `~/.claude.json`.
//! - claude.ai connectors: `claudeAiMcpEverConnected` in `~/.claude.json`,
//!   already named the way Claude Code names them (`claude.ai Gmail`).
//! - Project servers: the project's `.mcp.json`.
//! - Plugins: `enabledPlugins` in the user and project settings, resolved
//!   through `plugins/installed_plugins.json` to their install folder and
//!   manifest name. Plugins that ship only hooks or an LSP cost no context
//!   and are skipped, and so is the plugin hk itself runs from.
//! - User skills: `~/.claude/skills/*/SKILL.md`.

use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

fn config_dir_env() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// `~/.claude`, or `$CLAUDE_CONFIG_DIR`.
pub fn claude_dir() -> PathBuf {
    config_dir_env().unwrap_or_else(|| home().join(".claude"))
}

/// `~/.claude.json`, or `$CLAUDE_CONFIG_DIR/.claude.json`.
pub fn claude_json() -> PathBuf {
    config_dir_env()
        .map(|d| d.join(".claude.json"))
        .unwrap_or_else(|| home().join(".claude.json"))
}

/// Claude Code names a project's transcript folder after its path with every
/// character that is not ASCII alphanumeric replaced by `-`.
pub fn encode_project(path: &str) -> String {
    path.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

pub fn transcripts_dir(project_key: &str) -> PathBuf {
    claude_dir()
        .join("projects")
        .join(encode_project(project_key))
}

/// The key of `project` in `~/.claude.json`'s `projects`: the exact path if
/// present, else its closest listed ancestor.
pub fn project_key(cfg: &Value, project: &Path) -> Option<String> {
    let projects = cfg.get("projects")?.as_object()?;
    project
        .ancestors()
        .filter_map(|p| p.to_str())
        .find(|p| projects.contains_key(*p))
        .map(String::from)
}

/// Keys of an object, or strings of an array.
pub fn names(v: Option<&Value>) -> BTreeSet<String> {
    match v {
        Some(Value::Object(m)) => m.keys().cloned().collect(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|x| x.as_str().map(String::from))
            .collect(),
        _ => BTreeSet::new(),
    }
}

/// User-scope, local-scope and claude.ai servers, in that order.
pub fn mcp_servers(cfg: &Value, key: &str) -> BTreeSet<String> {
    let mut out = names(cfg.get("mcpServers"));
    out.extend(names(cfg.pointer(&format!(
        "/projects/{}/mcpServers",
        key.replace('~', "~0").replace('/', "~1")
    ))));
    out.extend(names(cfg.get("claudeAiMcpEverConnected")));
    out
}

/// Servers declared in the project's `.mcp.json`.
pub fn mcpjson_servers(project: &Path) -> BTreeSet<String> {
    names(
        read_json(&project.join(".mcp.json"))
            .as_ref()
            .and_then(|v| v.get("mcpServers")),
    )
}

/// A plugin that costs context in every session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plugin {
    /// `name@marketplace`, as in `enabledPlugins`.
    pub id: String,
    /// The manifest name, which prefixes its tools and skills.
    pub name: String,
}

impl Plugin {
    /// The id's name part; usually, not always, equal to `name`.
    pub fn short(&self) -> &str {
        self.id.split('@').next().unwrap_or(&self.id)
    }

    /// Names a `keep` or `require` entry may use for this plugin.
    pub fn aliases(&self) -> [&str; 3] {
        [self.id.as_str(), self.short(), self.name.as_str()]
    }
}

/// Plugin ids switched on in the user and the project's shared settings.
/// The local settings file is left out: that is where hk switches them off.
fn enabled_ids(project: &Path) -> Vec<String> {
    let mut state: BTreeMap<String, bool> = BTreeMap::new();
    for file in [
        claude_dir().join("settings.json"),
        project.join(".claude").join("settings.json"),
    ] {
        let Some(Value::Object(m)) =
            read_json(&file).and_then(|v| v.get("enabledPlugins").cloned())
        else {
            continue;
        };
        for (id, on) in m {
            state.insert(id, on.as_bool().unwrap_or(false));
        }
    }
    state
        .into_iter()
        .filter(|(_, on)| *on)
        .map(|(id, _)| id)
        .collect()
}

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
    let shipped = ["skills", "agents", "commands", ".mcp.json", "mcp.json"]
        .iter()
        .any(|p| dir.join(p).exists());
    shipped
        || read_json(&dir.join(".claude-plugin").join("plugin.json"))
            .is_some_and(|m| m.get("mcpServers").is_some())
}

/// The plugin hk runs from: never switched off by itself.
fn is_hk(dir: &Path) -> bool {
    dir.join("bin").join("hk").exists() || dir.join("crates").join("hk").exists()
}

pub fn plugins(project: &Path) -> Vec<Plugin> {
    let paths = install_paths();
    enabled_ids(project)
        .into_iter()
        .filter_map(|id| {
            let dir = paths.get(&id)?;
            if !costs_context(dir) || is_hk(dir) {
                return None;
            }
            let manifest = read_json(&dir.join(".claude-plugin").join("plugin.json"));
            let name = manifest
                .as_ref()
                .and_then(|m| m.get("name"))
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or_else(|| id.split('@').next().unwrap_or(&id).to_string());
            Some(Plugin { id, name })
        })
        .collect()
}

/// The `name:` line of a SKILL.md front matter.
fn skill_name(skill_md: &Path) -> Option<String> {
    let text = std::fs::read_to_string(skill_md).ok()?;
    text.lines()
        .skip(1)
        .take_while(|l| l.trim() != "---")
        .find_map(|l| l.strip_prefix("name:"))
        .map(|n| n.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
        .filter(|n| !n.is_empty())
}

/// User skills: folders of `~/.claude/skills` with a SKILL.md at the top.
pub fn user_skills() -> BTreeSet<String> {
    let Ok(rd) = std::fs::read_dir(claude_dir().join("skills")) else {
        return BTreeSet::new();
    };
    rd.flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .filter_map(|e| {
            let md = e.path().join("SKILL.md");
            md.is_file().then(|| {
                skill_name(&md).unwrap_or_else(|| e.file_name().to_string_lossy().into_owned())
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn encodes_like_claude_code() {
        assert_eq!(encode_project("/home/a.b/c_d"), "-home-a-b-c-d");
    }

    #[test]
    fn mcp_servers_cover_user_local_and_connectors() {
        let cfg = json!({
            "mcpServers": {"u": {}},
            "claudeAiMcpEverConnected": ["vendor.x Mail"],
            "projects": {"/w/p": {"mcpServers": {"l": {}}}}
        });
        let all: Vec<String> = mcp_servers(&cfg, "/w/p").into_iter().collect();
        assert_eq!(all, vec!["l", "u", "vendor.x Mail"]);
        assert_eq!(
            project_key(&cfg, Path::new("/w/p/sub")).as_deref(),
            Some("/w/p")
        );
    }
}
