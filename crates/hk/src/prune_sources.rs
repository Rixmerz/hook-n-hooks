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
//! - Plugins synced from the claude.ai account: `plugins/synced/<account>/*`,
//!   named `<name>@synced`. No settings file lists them: they are on unless
//!   one says `false`.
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

/// The user's home folder, when the environment names one.
pub fn home_dir() -> Option<PathBuf> {
    let set = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    set("HOME")
        .or_else(|| set("USERPROFILE"))
        .map(PathBuf::from)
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

/// The key of `project` in `~/.claude.json`'s `projects`: its exact path.
/// Claude Code keys projects, and names transcript folders, by the exact
/// launch folder; a subfolder is a project of its own, never its parent.
pub fn project_key(project: &Path) -> String {
    project.to_string_lossy().into_owned()
}

/// What git says about the project's local settings file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalFile {
    /// Not in a repository, or ignored: safe to write.
    Private,
    /// In a repository and not ignored yet: write it after excluding it.
    Exposed,
    /// Committed: Claude Code ignores some of its keys, and an edit would
    /// show up as a change to commit. hk leaves it alone.
    Tracked,
}

fn git(project: &Path, args: &[&str]) -> Option<std::process::Output> {
    std::process::Command::new("git")
        .arg("-C")
        .arg(project)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
}

pub const LOCAL_SETTINGS: &str = ".claude/settings.local.json";

pub fn local_file_state(project: &Path) -> LocalFile {
    let in_repo =
        git(project, &["rev-parse", "--is-inside-work-tree"]).is_some_and(|o| o.status.success());
    if !in_repo {
        return LocalFile::Private;
    }
    if git(project, &["ls-files", "--error-unmatch", LOCAL_SETTINGS])
        .is_some_and(|o| o.status.success())
    {
        return LocalFile::Tracked;
    }
    let ignored =
        git(project, &["check-ignore", "-q", LOCAL_SETTINGS]).is_some_and(|o| o.status.success());
    if ignored {
        LocalFile::Private
    } else {
        LocalFile::Exposed
    }
}

/// Add the local settings file to the repository's `.git/info/exclude`,
/// which is never committed, so `git add -A` cannot pick it up.
pub fn exclude_local_file(project: &Path) -> Result<(), String> {
    let out = git(project, &["rev-parse", "--git-path", "info/exclude"])
        .filter(|o| o.status.success())
        .ok_or("cannot find the repository's info/exclude")?;
    let rel = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let path = project.join(rel);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&format!("/{LOCAL_SETTINGS}\n"));
    std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))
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
    let mut state: BTreeMap<String, bool> =
        synced_paths().into_keys().map(|id| (id, true)).collect();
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

/// Plugins synced from the claude.ai account, by the id Claude Code gives them.
fn synced_paths() -> BTreeMap<String, PathBuf> {
    let folders = |dir: PathBuf| {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
    };
    folders(claude_dir().join("plugins").join("synced"))
        .flat_map(folders)
        .filter_map(|dir| {
            let manifest = read_json(&dir.join(".claude-plugin").join("plugin.json"))?;
            Some((format!("{}@synced", manifest["name"].as_str()?), dir))
        })
        .collect()
}

fn install_paths() -> BTreeMap<String, PathBuf> {
    let mut all = synced_paths();
    all.extend(marketplace_paths());
    all
}

fn marketplace_paths() -> BTreeMap<String, PathBuf> {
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

/// Installed plugins by manifest name: their id and install folder.
pub fn installed_plugins() -> BTreeMap<String, (String, PathBuf)> {
    install_paths()
        .into_iter()
        .map(|(id, dir)| {
            let manifest = read_json(&dir.join(".claude-plugin").join("plugin.json"));
            let name = manifest
                .as_ref()
                .and_then(|m| m["name"].as_str())
                .map(String::from)
                .unwrap_or_else(|| id.split('@').next().unwrap_or(&id).to_string());
            (name, (id, dir))
        })
        .collect()
}

/// Session starts without a use after which a plugin counts as unused on this
/// machine.
const IDLE_STARTS: u64 = 50;

/// Plugins Claude Code has not used in its last [`IDLE_STARTS`] starts, in any
/// project, by its own count (`pluginUsage` in `~/.claude.json`, which also
/// starts counting when a plugin is installed).
pub fn idle_plugins(cfg: &Value) -> BTreeSet<String> {
    let Some(starts) = cfg["numStartups"].as_u64() else {
        return BTreeSet::new();
    };
    cfg["pluginUsage"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, u)| {
            u["lastUsedNumStartups"]
                .as_u64()
                .is_some_and(|last| starts.saturating_sub(last) >= IDLE_STARTS)
        })
        .map(|(id, _)| id.clone())
        .collect()
}

/// Seconds without a use after which a skill counts as unused, and the age a
/// user's own skill needs first: a new one has had no chance yet.
const IDLE_SECS: u64 = 30 * 86_400;

/// Those of `skills` no project has used for [`IDLE_SECS`], by Claude Code's
/// own count (`skillUsage` in `~/.claude.json`, which only lists used ones).
/// Empty on a machine with too few starts for that to mean anything.
pub fn idle_skills(cfg: &Value, skills: &[&str], now: u64) -> BTreeSet<String> {
    if cfg["numStartups"].as_u64().unwrap_or(0) < IDLE_STARTS {
        return BTreeSet::new();
    }
    let used = |s: &str| {
        cfg["skillUsage"][s]["lastUsedAt"]
            .as_u64()
            .is_some_and(|ms| now.saturating_sub(ms / 1000) < IDLE_SECS)
    };
    let new = new_user_skills(now);
    skills
        .iter()
        .filter(|s| !used(s) && !new.contains(**s))
        .map(|s| s.to_string())
        .collect()
}

/// User skills whose SKILL.md was written in the last [`IDLE_SECS`].
fn new_user_skills(now: u64) -> BTreeSet<String> {
    std::fs::read_dir(claude_dir().join("skills"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let md = e.path().join("SKILL.md");
            let written = std::fs::metadata(&md).ok()?.modified().ok()?;
            let at = written
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_secs();
            (now.saturating_sub(at) < IDLE_SECS).then(|| {
                skill_name(&md).unwrap_or_else(|| e.file_name().to_string_lossy().into_owned())
            })
        })
        .collect()
}

/// Every installed plugin's manifest and id names, enabled or not: skills
/// they prefix belong to a plugin and go on and off with it.
pub fn plugin_names() -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for (id, dir) in install_paths() {
        out.insert(id.split('@').next().unwrap_or(&id).to_string());
        let manifest = read_json(&dir.join(".claude-plugin").join("plugin.json"));
        if let Some(n) = manifest.as_ref().and_then(|m| m["name"].as_str()) {
            out.insert(n.to_string());
        }
    }
    out
}

/// The `skillOverrides` key for a listed skill, or `None` for a plugin's
/// skill, which `skillOverrides` does not switch off (the plugin does).
/// Checked against Claude Code: bundled and `anthropic-skills:x` skills take
/// their full name; a synced skill listed as `x:x` takes `x`.
pub fn override_key(listed: &str, plugins: &BTreeSet<String>) -> Option<String> {
    match listed.split_once(':') {
        None => Some(listed.to_string()),
        Some((p, _)) if plugins.contains(p) => None,
        Some((p, s)) if p == s => Some(s.to_string()),
        Some(_) => Some(listed.to_string()),
    }
}

/// The `name:` line of a SKILL.md front matter.
pub fn skill_name(skill_md: &Path) -> Option<String> {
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
        assert_eq!(project_key(Path::new("/w/p/sub")), "/w/p/sub");
        let plugins: BTreeSet<String> = ["pl".to_string()].into();
        assert_eq!(override_key("solo", &plugins).as_deref(), Some("solo"));
        assert_eq!(override_key("pl:x", &plugins), None);
        assert_eq!(override_key("s:s", &plugins).as_deref(), Some("s"));
        assert_eq!(override_key("v:x", &plugins).as_deref(), Some("v:x"));
    }

    #[test]
    fn a_plugin_is_idle_after_many_starts_without_a_use() {
        let cfg = json!({"numStartups": 100, "pluginUsage": {
            "old@m": {"lastUsedNumStartups": 50, "usageCount": 3},
            "recent@m": {"lastUsedNumStartups": 51, "usageCount": 0},
            "unknown@m": {}}});
        assert_eq!(idle_plugins(&cfg), ["old@m".to_string()].into());
        assert!(idle_plugins(&json!({})).is_empty());
    }

    #[test]
    fn a_skill_is_idle_when_no_project_used_it_lately() {
        let now = 100 * 86_400;
        let at = |days: u64| json!({"lastUsedAt": days * 86_400 * 1000});
        let mut cfg = json!({"numStartups": 80, "skillUsage": {"hk-a": at(90), "hk-b": at(10)}});
        let all = ["hk-a", "hk-b", "hk-c"];
        let idle: Vec<String> = idle_skills(&cfg, &all, now).into_iter().collect();
        assert_eq!(idle, ["hk-b", "hk-c"]);
        cfg["numStartups"] = 5.into();
        assert!(idle_skills(&cfg, &all, now).is_empty());
    }

    #[test]
    fn local_settings_get_excluded_in_a_repo_that_does_not_ignore_them() {
        let dir = std::env::temp_dir().join(format!("hk-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| git(&dir, args).is_some_and(|o| o.status.success());
        if !run(&["init", "-q"]) {
            return; // no git on this machine: nothing to check
        }
        // Ignore the user's global excludes, which may already list the file.
        assert!(run(&["config", "core.excludesFile", "/dev/null"]));
        assert_eq!(local_file_state(&dir), LocalFile::Exposed);
        exclude_local_file(&dir).unwrap();
        assert_eq!(local_file_state(&dir), LocalFile::Private);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
