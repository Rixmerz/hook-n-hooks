//! Audit which MCP servers a project actually uses, and disable the rest for
//! that project only.
//!
//! Every MCP server costs context in every session: its tool names and its
//! instructions are sent even when no tool is called. This module reads the
//! project's own session transcripts (`~/.claude/projects/<encoded cwd>/`),
//! counts the `mcp__<server>__*` tool calls of the newest sessions, and adds
//! the servers that were never called to the project's `disabledMcpServers`
//! list in `~/.claude.json`. Nothing is uninstalled, other projects keep them,
//! and `hk prune --restore` gives back exactly what hk took away.
//!
//! Scope: only servers configured in `~/.claude.json` (user scope and this
//! project's local scope). Plugin servers and claude.ai connectors are not
//! touched: they are switched on and off elsewhere.
//!
//! Claude Code reads the list when a session starts, so a change takes effect
//! in the next session, never in the running one.

use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Settings of `[prune]` in hk.toml, already resolved.
#[derive(Debug, Clone)]
pub struct Opts {
    /// How many of the newest sessions to look at.
    pub sessions: usize,
    /// Below this many sessions there is not enough evidence to disable.
    pub min_sessions: usize,
    /// Servers never disabled, whatever the audit says.
    pub keep: Vec<String>,
    /// Plugin id or name -> marker file: on only where the file exists.
    pub require: BTreeMap<String, String>,
}

/// One configured server and how often the audited sessions called it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Usage {
    pub server: String,
    pub calls: usize,
    pub disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Audit {
    pub project: String,
    pub sessions: usize,
    pub servers: Vec<Usage>,
}

impl Audit {
    /// Enabled servers with no call in the audited sessions, minus `keep`.
    /// Empty while there are fewer than `min_sessions` sessions.
    pub fn unused(&self, opts: &Opts) -> Vec<String> {
        if self.sessions < opts.min_sessions.max(1) {
            return Vec::new();
        }
        self.servers
            .iter()
            .filter(|u| !u.disabled && u.calls == 0 && !opts.keep.contains(&u.server))
            .map(|u| u.server.clone())
            .collect()
    }

    pub fn render(&self, opts: &Opts) -> String {
        let mut out = format!(
            "MCP servers in {} (last {} sessions)\n",
            self.project, self.sessions
        );
        let w = self
            .servers
            .iter()
            .map(|u| u.server.len())
            .max()
            .unwrap_or(0);
        for u in &self.servers {
            let note = if u.disabled {
                "disabled here"
            } else if opts.keep.contains(&u.server) {
                "kept"
            } else if u.calls == 0 {
                "unused"
            } else {
                ""
            };
            out.push_str(&format!(
                "  {:<w$}  {:>6} calls  {note}\n",
                u.server,
                u.calls,
                w = w
            ));
        }
        if self.sessions < opts.min_sessions {
            out.push_str(&format!(
                "Only {} sessions here; nothing is disabled below {}.\n",
                self.sessions, opts.min_sessions
            ));
        }
        out
    }
}

pub(crate) fn home() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

/// `~/.claude.json`, or `$CLAUDE_CONFIG_DIR/.claude.json`.
pub fn claude_json() -> PathBuf {
    match std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        Some(d) => PathBuf::from(d).join(".claude.json"),
        None => home().join(".claude.json"),
    }
}

/// `~/.claude/projects`, or `$CLAUDE_CONFIG_DIR/projects`.
pub fn transcripts_root() -> PathBuf {
    match std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        Some(d) => PathBuf::from(d).join("projects"),
        None => home().join(".claude").join("projects"),
    }
}

/// Claude Code names a project's transcript folder after its path with every
/// character that is not ASCII alphanumeric replaced by `-`.
pub fn encode_project(path: &str) -> String {
    path.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// The server segment of tool names (`mcp__<segment>__tool`) for a server
/// named `name`: characters outside `[A-Za-z0-9_-]` become `_`.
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

/// Count `"name":"mcp__<segment>__` occurrences per segment in `text`.
pub fn count_calls(text: &str, counts: &mut BTreeMap<String, usize>) {
    const NEEDLE: &str = "\"name\":\"mcp__";
    let mut rest = text;
    while let Some(i) = rest.find(NEEDLE) {
        rest = &rest[i + NEEDLE.len()..];
        if let Some(end) = rest.find("__") {
            let seg = &rest[..end];
            if !seg.is_empty() && !seg.contains('"') {
                *counts.entry(seg.to_string()).or_default() += 1;
            }
        }
    }
}

/// The newest `n` transcripts of a project, newest first.
pub(crate) fn newest_transcripts(dir: &Path, n: usize) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    files.sort_by_key(|a| std::cmp::Reverse(a.0));
    files.into_iter().take(n).map(|(_, p)| p).collect()
}

/// The key of `project` in `~/.claude.json`'s `projects`: the exact path if
/// present, else its closest listed ancestor.
pub(crate) fn project_key(cfg: &Value, project: &Path) -> Option<String> {
    let projects = cfg.get("projects")?.as_object()?;
    project
        .ancestors()
        .filter_map(|p| p.to_str())
        .find(|p| projects.contains_key(*p))
        .map(String::from)
}

pub(crate) fn names(v: Option<&Value>) -> BTreeSet<String> {
    match v {
        Some(Value::Object(m)) => m.keys().cloned().collect(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|x| x.as_str().map(String::from))
            .collect(),
        _ => BTreeSet::new(),
    }
}

/// Audit `project` from an already parsed `~/.claude.json` and a transcripts
/// root. Split from [`run_audit`] so tests need no real home.
pub fn audit(cfg: &Value, root: &Path, project: &Path, opts: &Opts) -> Option<Audit> {
    let key = project_key(cfg, project)?;
    let entry = &cfg["projects"][&key];
    let mut configured = names(cfg.get("mcpServers"));
    configured.extend(names(entry.get("mcpServers")));
    let disabled = names(entry.get("disabledMcpServers"));

    let files = newest_transcripts(&root.join(encode_project(&key)), opts.sessions);
    let mut counts = BTreeMap::new();
    for f in &files {
        if let Ok(text) = std::fs::read_to_string(f) {
            count_calls(&text, &mut counts);
        }
    }
    let mut servers: Vec<Usage> = configured
        .into_iter()
        .map(|s| Usage {
            calls: counts.get(&tool_segment(&s)).copied().unwrap_or(0),
            disabled: disabled.contains(&s),
            server: s,
        })
        .collect();
    servers.sort_by(|a, b| b.calls.cmp(&a.calls).then(a.server.cmp(&b.server)));
    Some(Audit {
        project: key,
        sessions: files.len(),
        servers,
    })
}

pub fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

pub fn run_audit(project: &Path, opts: &Opts) -> Option<Audit> {
    audit(
        &read_json(&claude_json())?,
        &transcripts_root(),
        project,
        opts,
    )
}

/// Add `servers` to (or, with `restore`, remove them from) the project's
/// `disabledMcpServers` in `cfg`. Returns the names that actually changed.
pub fn edit_disabled(cfg: &mut Value, key: &str, servers: &[String], restore: bool) -> Vec<String> {
    let Some(entry) = cfg
        .get_mut("projects")
        .and_then(|p| p.get_mut(key))
        .and_then(Value::as_object_mut)
    else {
        return Vec::new();
    };
    let list = entry
        .entry("disabledMcpServers")
        .or_insert_with(|| Value::Array(Vec::new()));
    if !list.is_array() {
        *list = Value::Array(Vec::new());
    }
    let arr = list.as_array_mut().expect("just made an array");
    let mut changed = Vec::new();
    for s in servers {
        let pos = arr.iter().position(|v| v.as_str() == Some(s));
        match (restore, pos) {
            (false, None) => {
                arr.push(Value::String(s.clone()));
                changed.push(s.clone());
            }
            (true, Some(i)) => {
                arr.remove(i);
                changed.push(s.clone());
            }
            _ => {}
        }
    }
    changed
}

/// Write `cfg` to `path` through a temporary file and a rename, so a reader
/// never sees half a file. Keeps the original file's permissions.
pub fn write_json(path: &Path, cfg: &Value) -> std::io::Result<()> {
    let tmp = path.with_extension("json.hk-tmp");
    let body = serde_json::to_string_pretty(cfg).map_err(std::io::Error::other)?;
    std::fs::write(&tmp, body)?;
    if let Ok(meta) = std::fs::metadata(path) {
        let _ = std::fs::set_permissions(&tmp, meta.permissions());
    }
    std::fs::rename(&tmp, path)
}

/// What hk disabled, per project, so `--restore` never re-enables a server
/// the user disabled by hand.
fn ledger_file() -> PathBuf {
    crate::paths::data_dir().join("prune.json")
}

pub(crate) fn ledger() -> Map<String, Value> {
    match read_json(&ledger_file()) {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

pub(crate) fn save_ledger(m: &Map<String, Value>) -> std::io::Result<()> {
    crate::paths::create_private_dir(&crate::paths::data_dir())?;
    std::fs::write(
        ledger_file(),
        serde_json::to_string_pretty(m).unwrap_or_default(),
    )
}

/// Disable the unused servers of `project`. Returns the audit and the names
/// disabled now (empty when there was nothing to do).
pub fn apply(project: &Path, opts: &Opts) -> Result<(Audit, Vec<String>), String> {
    let path = claude_json();
    let mut cfg = read_json(&path).ok_or_else(|| format!("cannot read {}", path.display()))?;
    let audit = audit(&cfg, &transcripts_root(), project, opts)
        .ok_or_else(|| format!("{} is not a known Claude Code project", project.display()))?;
    let changed = edit_disabled(&mut cfg, &audit.project, &audit.unused(opts), false);
    if changed.is_empty() {
        return Ok((audit, changed));
    }
    write_json(&path, &cfg).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    let mut led = ledger();
    let mut mine = names(led.get(&audit.project));
    mine.extend(changed.iter().cloned());
    led.insert(
        audit.project.clone(),
        Value::Array(mine.into_iter().map(Value::String).collect()),
    );
    save_ledger(&led).map_err(|e| format!("cannot write the hk ledger: {e}"))?;
    Ok((audit, changed))
}

/// Re-enable every server hk disabled in `project`. Returns their names.
pub fn restore(project: &Path) -> Result<Vec<String>, String> {
    let path = claude_json();
    let mut cfg = read_json(&path).ok_or_else(|| format!("cannot read {}", path.display()))?;
    let key = project_key(&cfg, project)
        .ok_or_else(|| format!("{} is not a known Claude Code project", project.display()))?;
    let mut led = ledger();
    let mine: Vec<String> = names(led.get(&key)).into_iter().collect();
    let changed = edit_disabled(&mut cfg, &key, &mine, true);
    if !changed.is_empty() {
        write_json(&path, &cfg).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    led.remove(&key);
    save_ledger(&led).map_err(|e| format!("cannot write the hk ledger: {e}"))?;
    Ok(changed)
}

/// Everything one `hk prune` run found and changed.
#[derive(Debug, Clone)]
pub struct Report {
    pub audit: Audit,
    pub plugins: Vec<crate::prune_plugins::PluginUsage>,
    pub mcp_off: Vec<String>,
    pub plugins_off: Vec<String>,
    pub plugins_back: Vec<String>,
}

impl Report {
    pub fn render(&self, opts: &Opts) -> String {
        let enough = self.audit.sessions >= opts.min_sessions;
        let mut out = self.audit.render(opts);
        out.push_str(&crate::prune_plugins::render(
            &self.plugins,
            enough,
            &opts.keep,
        ));
        out
    }

    /// The disabled and re-enabled names, one clause each; empty when none.
    pub fn changes(&self) -> String {
        let mut parts = Vec::new();
        if !self.mcp_off.is_empty() {
            parts.push(format!("MCP servers off: {}", self.mcp_off.join(", ")));
        }
        if !self.plugins_off.is_empty() {
            parts.push(format!("plugins off: {}", self.plugins_off.join(", ")));
        }
        if !self.plugins_back.is_empty() {
            parts.push(format!("plugins back on: {}", self.plugins_back.join(", ")));
        }
        parts.join("; ")
    }
}

/// Audit MCP servers and plugins of `project`; with `write`, disable what
/// is unused and re-enable plugins whose `require` file appeared.
pub fn run(project: &Path, opts: &Opts, write: bool) -> Result<Report, String> {
    let path = claude_json();
    let cfg = read_json(&path).ok_or_else(|| format!("cannot read {}", path.display()))?;
    let audit = audit(&cfg, &transcripts_root(), project, opts)
        .ok_or_else(|| format!("{} is not a known Claude Code project", project.display()))?;
    let key = PathBuf::from(&audit.project);
    let plugins = crate::prune_plugins::audit(&key, opts.sessions, &opts.require);
    let mut report = Report {
        audit,
        plugins,
        mcp_off: Vec::new(),
        plugins_off: Vec::new(),
        plugins_back: Vec::new(),
    };
    if !write {
        return Ok(report);
    }
    report.mcp_off = apply(project, opts)?.1;
    let enough = report.audit.sessions >= opts.min_sessions;
    report.plugins_back = crate::prune_plugins::revive_required(&key, &opts.require)?;
    report.plugins_off = crate::prune_plugins::apply(&key, &report.plugins, enough, &opts.keep)?;
    Ok(report)
}

/// Undo every change hk made for `project`: MCP servers and plugins.
pub fn restore_all(project: &Path) -> Result<Vec<String>, String> {
    let mut back = restore(project)?;
    let cfg = read_json(&claude_json()).unwrap_or(Value::Null);
    let key = project_key(&cfg, project).map_or_else(|| project.to_path_buf(), PathBuf::from);
    back.extend(crate::prune_plugins::restore(&key)?);
    Ok(back)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn opts() -> Opts {
        Opts {
            sessions: 10,
            min_sessions: 2,
            keep: vec!["kept".into()],
            require: BTreeMap::new(),
        }
    }

    #[test]
    fn encodes_like_claude_code() {
        assert_eq!(encode_project("/home/a.b/c_d"), "-home-a-b-c-d");
        assert_eq!(tool_segment("claude.ai Gmail"), "claude_ai_Gmail");
        assert_eq!(tool_segment("easy-cine"), "easy-cine");
    }

    #[test]
    fn counts_tool_calls_per_server() {
        let mut c = BTreeMap::new();
        count_calls(
            r#"{"name":"mcp__neon__run_sql"} {"name":"mcp__neon__x"} {"name":"mcp__easy-cine__y"} {"name":"Bash"}"#,
            &mut c,
        );
        assert_eq!(c.get("neon"), Some(&2));
        assert_eq!(c.get("easy-cine"), Some(&1));
        assert_eq!(c.len(), 2);
    }

    #[test]
    fn audit_finds_unused_and_respects_keep_and_min_sessions() {
        let dir = std::env::temp_dir().join(format!("hk-prune-{}", std::process::id()));
        let proj = "/w/p";
        let tdir = dir.join(encode_project(proj));
        std::fs::create_dir_all(&tdir).unwrap();
        std::fs::write(tdir.join("a.jsonl"), r#"{"name":"mcp__used__t"}"#).unwrap();
        std::fs::write(tdir.join("b.jsonl"), "{}").unwrap();
        let cfg = json!({
            "mcpServers": {"used": {}, "idle": {}, "kept": {}},
            "projects": {proj: {"mcpServers": {"local": {}}, "disabledMcpServers": ["old"]}}
        });
        let a = audit(&cfg, &dir, Path::new("/w/p/sub"), &opts()).unwrap();
        assert_eq!(a.sessions, 2);
        assert_eq!(
            a.unused(&opts()),
            vec!["idle".to_string(), "local".to_string()]
        );
        let strict = Opts {
            min_sessions: 3,
            ..opts()
        };
        assert!(a.unused(&strict).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn edit_disabled_adds_and_restores_only_what_changed() {
        let mut cfg = json!({"projects": {"/p": {"disabledMcpServers": ["mine"]}}});
        let added = edit_disabled(&mut cfg, "/p", &["a".into(), "mine".into()], false);
        assert_eq!(added, vec!["a".to_string()]);
        let back = edit_disabled(&mut cfg, "/p", &["a".into()], true);
        assert_eq!(back, vec!["a".to_string()]);
        assert_eq!(cfg["projects"]["/p"]["disabledMcpServers"], json!(["mine"]));
    }
}
