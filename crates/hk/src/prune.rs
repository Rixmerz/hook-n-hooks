//! `hk prune`: switch off, per project, what a project loads but never calls.
//!
//! Every MCP server, claude.ai connector, plugin and user skill costs context
//! in every session: tool names, server instructions and skill descriptions
//! are sent even when nothing is called. This module counts the real calls of
//! the project's newest sessions (see [`crate::usage`]) and switches off what
//! was never called, for that project only, through the same settings
//! Claude Code's own `/mcp`, `/plugin` and `/skills` toggles use:
//!
//! - MCP server or claude.ai connector: `disabledMcpServers` in the project's
//!   entry of `~/.claude.json`.
//! - `.mcp.json` server: `disabledMcpjsonServers` in the project's
//!   `.claude/settings.local.json`.
//! - Plugin: `enabledPlugins: {id: false}` in that same local file.
//! - Skill (bundled, synced, anthropic or user): `skillOverrides:
//!   {name: "name-only"}` in that same local file. The model still sees its
//!   name and can call it, the user keeps the slash command; only the
//!   description leaves the listing. A plugin's skills go with their plugin.
//!
//! Global settings are never edited, and nothing is uninstalled.
//!
//! A ledger records what hk switched off, so `--restore` gives back exactly
//! that. When the user switches one of those back on by hand, hk notices on
//! its next run and never switches it off again in that project.
//!
//! Claude Code reads these settings when a session starts: a change takes
//! effect in the next session.

use crate::prune_sources::{self as src, names, read_json};
use crate::usage::Calls;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Settings of `[prune]` in hk.toml, already resolved.
#[derive(Debug, Clone, Default)]
pub struct Opts {
    /// How many of the newest sessions to look at.
    pub sessions: usize,
    /// Below this many sessions there is not enough evidence to disable,
    /// unless they made [`Opts::min_calls`].
    pub min_sessions: usize,
    /// Tool calls that are enough evidence, in however few sessions; 0 = none.
    pub min_calls: usize,
    /// Names never switched off.
    pub keep: Vec<String>,
    /// Name -> marker file: on only where the file exists in the project.
    pub require: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Mcp,
    McpJson,
    Plugin,
    Skill,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Mcp, Kind::McpJson, Kind::Plugin, Kind::Skill];

    pub fn key(self) -> &'static str {
        match self {
            Kind::Mcp => "mcp",
            Kind::McpJson => "mcpjson",
            Kind::Plugin => "plugin",
            Kind::Skill => "skill",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Kind::Mcp => "MCP servers and claude.ai connectors",
            Kind::McpJson => "Project .mcp.json servers",
            Kind::Plugin => "Plugins",
            Kind::Skill => "Skills (bundled, synced and user)",
        }
    }
}

/// What hk wants for one item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    Off,
    On,
    Leave,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub kind: Kind,
    pub name: String,
    /// Other names `keep` and `require` may use (a plugin's short and
    /// manifest names).
    pub aliases: Vec<String>,
    pub calls: usize,
    pub off: bool,
    pub want: Want,
    pub reason: &'static str,
}

const DISABLED_MCP: &str = "disabledMcpServers";
const DISABLED_MCPJSON: &str = "disabledMcpjsonServers";
const PLUGINS: &str = "enabledPlugins";
const SKILLS: &str = "skillOverrides";
/// Listed by name only, without its description: the model still knows the
/// skill exists and can call it, the user keeps `/name`, and the listing
/// loses the description, which is most of its cost. `hk find` gives the
/// description back on demand.
const SKILL_HIDDEN: &str = "name-only";

fn obj(v: &mut Value) -> &mut Map<String, Value> {
    if !v.is_object() {
        *v = Value::Object(Map::new());
    }
    match v {
        Value::Object(m) => m,
        _ => unreachable!("just made an object"),
    }
}

fn arr(v: &mut Value) -> &mut Vec<Value> {
    if !v.is_array() {
        *v = Value::Array(Vec::new());
    }
    match v {
        Value::Array(a) => a,
        _ => unreachable!("just made an array"),
    }
}

/// Add `name` to (or remove it from) the string array `field` of `doc`.
fn set_in_list(doc: &mut Value, field: &str, name: &str, off: bool) -> bool {
    let list = arr(obj(doc).entry(field).or_insert(Value::Null));
    let pos = list.iter().position(|v| v.as_str() == Some(name));
    match (off, pos) {
        (true, None) => list.push(Value::String(name.to_string())),
        (false, Some(i)) => {
            list.remove(i);
        }
        _ => return false,
    }
    true
}

/// Set `doc[field][name] = off_value`, or remove it when it holds
/// `off_value` (a value the user set to anything else is left alone).
fn set_in_map(doc: &mut Value, field: &str, name: &str, off_value: Value, off: bool) -> bool {
    let root = obj(doc);
    let map = obj(root.entry(field).or_insert(Value::Null));
    let is_off = map.get(name) == Some(&off_value);
    let changed = if off && !is_off {
        map.insert(name.to_string(), off_value);
        true
    } else if !off && is_off {
        map.remove(name);
        true
    } else {
        false
    };
    if map.is_empty() {
        root.remove(field);
    }
    changed
}

/// Write `doc` to `path` through a temporary file and a rename, so a reader
/// never sees half a file. Keeps the original file's permissions.
pub fn write_json(path: &Path, doc: &Value) -> Result<(), String> {
    let tmp = path.with_extension("json.hk-tmp");
    let body = serde_json::to_string_pretty(doc).map_err(|e| e.to_string())?;
    crate::paths::write_private(&tmp, &(body + "\n"))
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    if let Ok(meta) = std::fs::metadata(path) {
        let _ = std::fs::set_permissions(&tmp, meta.permissions());
    }
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// The project's two settings documents, edited in memory.
struct Docs {
    key: String,
    project: PathBuf,
    claude_path: PathBuf,
    claude: Value,
    local_path: PathBuf,
    local: Value,
    local_state: src::LocalFile,
    claude_dirty: bool,
    local_dirty: bool,
}

impl Docs {
    fn load(project: &Path) -> Result<Docs, String> {
        let claude_path = src::claude_json();
        let claude = read_json(&claude_path)
            .ok_or_else(|| format!("cannot read {}", claude_path.display()))?;
        // A project Claude Code has not listed yet (print mode does not list
        // one) gets its entry created on first write.
        let key = src::project_key(project);
        let project = PathBuf::from(&key);
        let local_path = project.join(".claude").join("settings.local.json");
        let local = read_json(&local_path).unwrap_or_else(|| Value::Object(Map::new()));
        let local_state = src::local_file_state(&project);
        Ok(Docs {
            key,
            project,
            claude_path,
            claude,
            local_path,
            local,
            local_state,
            claude_dirty: false,
            local_dirty: false,
        })
    }

    fn entry(&mut self) -> &mut Value {
        let projects = obj(obj(&mut self.claude)
            .entry("projects")
            .or_insert(Value::Null));
        projects.entry(self.key.clone()).or_insert(Value::Null)
    }

    fn is_off(&self, kind: Kind, name: &str) -> bool {
        match kind {
            Kind::Mcp => names(self.claude["projects"][&self.key].get(DISABLED_MCP)).contains(name),
            Kind::McpJson => names(self.local.get(DISABLED_MCPJSON)).contains(name),
            Kind::Plugin => self.local[PLUGINS][name] == Value::Bool(false),
            // "off" is a choice of the user's; hk's own value counts too.
            Kind::Skill => matches!(
                self.local[SKILLS][name].as_str(),
                Some("off" | "user-invocable-only" | SKILL_HIDDEN)
            ),
        }
    }

    fn set(&mut self, kind: Kind, name: &str, off: bool) -> bool {
        let changed = match kind {
            Kind::Mcp => set_in_list(self.entry(), DISABLED_MCP, name, off),
            Kind::McpJson => set_in_list(&mut self.local, DISABLED_MCPJSON, name, off),
            Kind::Plugin => set_in_map(&mut self.local, PLUGINS, name, Value::Bool(false), off),
            Kind::Skill => set_in_map(&mut self.local, SKILLS, name, SKILL_HIDDEN.into(), off),
        };
        if changed && kind == Kind::Mcp {
            self.claude_dirty = true;
        } else if changed {
            self.local_dirty = true;
        }
        changed
    }

    fn save(&self) -> Result<(), String> {
        if self.claude_dirty {
            // Claude Code rewrites this file all the time: put this project's
            // list in what it holds now, not in the copy read a moment ago.
            let mut now = read_json(&self.claude_path)
                .ok_or_else(|| format!("cannot read {}", self.claude_path.display()))?;
            let list = self.claude["projects"][&self.key].get(DISABLED_MCP);
            let entry = obj(obj(&mut now).entry("projects").or_insert(Value::Null))
                .entry(self.key.clone())
                .or_insert(Value::Null);
            match list {
                Some(l) => {
                    obj(entry).insert(DISABLED_MCP.to_string(), l.clone());
                }
                None => {
                    obj(entry).remove(DISABLED_MCP);
                }
            }
            write_json(&self.claude_path, &now)?;
        }
        if self.local_dirty {
            if self.local_state == src::LocalFile::Exposed {
                src::exclude_local_file(&self.project)?;
            }
            if let Some(dir) = self.local_path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            write_json(&self.local_path, &self.local)?;
        }
        Ok(())
    }
}

/// What hk switched off (`off`) and what the user switched back on after
/// that (`kept`), per kind, for one project.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Ledger {
    pub off: BTreeMap<String, BTreeSet<String>>,
    pub kept: BTreeMap<String, BTreeSet<String>>,
}

fn ledger_file() -> PathBuf {
    crate::paths::data_dir().join("prune.json")
}

fn read_ledgers() -> Map<String, Value> {
    match read_json(&ledger_file()) {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

fn parse_sets(v: Option<&Value>) -> BTreeMap<String, BTreeSet<String>> {
    v.and_then(Value::as_object)
        .map(|m| m.iter().map(|(k, v)| (k.clone(), names(Some(v)))).collect())
        .unwrap_or_default()
}

fn sets_json(sets: &BTreeMap<String, BTreeSet<String>>) -> Value {
    Value::Object(
        sets.iter()
            .filter(|(_, s)| !s.is_empty())
            .map(|(k, s)| (k.clone(), s.iter().cloned().collect()))
            .collect(),
    )
}

fn in_set(field: &BTreeMap<String, BTreeSet<String>>, kind: Kind, name: &str) -> bool {
    field.get(kind.key()).is_some_and(|s| s.contains(name))
}

impl Ledger {
    fn load(key: &str) -> Ledger {
        let all = read_ledgers();
        let entry = all.get(key);
        Ledger {
            off: parse_sets(entry.and_then(|e| e.get("off"))),
            kept: parse_sets(entry.and_then(|e| e.get("kept"))),
        }
    }

    fn save(&self, key: &str) -> Result<(), String> {
        let mut all = read_ledgers();
        all.insert(
            key.to_string(),
            serde_json::json!({"off": sets_json(&self.off), "kept": sets_json(&self.kept)}),
        );
        crate::paths::create_private_dir(&crate::paths::data_dir()).map_err(|e| e.to_string())?;
        write_json(&ledger_file(), &Value::Object(all))
    }

    fn mark(&mut self, kind: Kind, name: &str, off: bool) {
        let set = self.off.entry(kind.key().to_string()).or_default();
        if off {
            set.insert(name.to_string());
        } else {
            set.remove(name);
        }
    }

    /// Items hk switched off that are on again were switched on by the
    /// user: move them to `kept` so hk leaves them alone from now on.
    fn notice_user_choices(&mut self, still_off: impl Fn(Kind, &str) -> bool) {
        for kind in Kind::ALL {
            let mine: Vec<String> = self
                .off
                .get(kind.key())
                .map(|s| s.iter().cloned().collect())
                .unwrap_or_default();
            for name in mine.into_iter().filter(|n| !still_off(kind, n)) {
                self.mark(kind, &name, false);
                self.kept
                    .entry(kind.key().to_string())
                    .or_default()
                    .insert(name);
            }
        }
    }
}

/// Every item the project loads, with its calls and current state.
fn inventory(docs: &Docs, calls: &Calls, hk_off_skills: &BTreeSet<String>) -> Vec<Item> {
    let item = |kind, name: String, aliases: Vec<String>, calls| Item {
        off: docs.is_off(kind, &name),
        kind,
        name,
        aliases,
        calls,
        want: Want::Leave,
        reason: "",
    };
    let mut out = Vec::new();
    for s in src::mcp_servers(&docs.claude, &docs.key) {
        let n = calls.mcp_calls(&s);
        out.push(item(Kind::Mcp, s, vec![], n));
    }
    for s in src::mcpjson_servers(&docs.project) {
        let n = calls.mcp_calls(&s);
        out.push(item(Kind::McpJson, s, vec![], n));
    }
    for p in src::plugins(&docs.project) {
        let mut n = calls.plugin_calls(&p.name);
        if p.short() != p.name {
            n += calls.plugin_calls(p.short());
        }
        let aliases = p.aliases().iter().map(|a| a.to_string()).collect();
        out.push(item(Kind::Plugin, p.id.clone(), aliases, n));
    }
    // Skills: every one the sessions listed, plus user skills (a project
    // with no session yet), plus those hk already switched off (they are no
    // longer listed).
    let plugins = src::plugin_names();
    let mut skills: BTreeMap<String, usize> = BTreeMap::new();
    for listed in &calls.listed_skills {
        if let Some(key) = src::override_key(listed, &plugins) {
            *skills.entry(key).or_default() += calls.named_calls(listed);
        }
    }
    for s in src::user_skills()
        .into_iter()
        .chain(hk_off_skills.iter().cloned())
    {
        skills.entry(s).or_default();
    }
    for (s, listed_calls) in skills {
        let n = listed_calls.max(calls.named_calls(&s));
        out.push(item(Kind::Skill, s, vec![], n));
    }
    out
}

fn matches(item: &Item, name: &str) -> bool {
    item.name == name || item.aliases.iter().any(|a| a == name)
}

struct Ctx<'a> {
    opts: &'a Opts,
    ledger: &'a Ledger,
    project: &'a Path,
    /// Whether the sessions read say enough about what the project needs.
    enough: bool,
    /// False when the local settings file is committed: only `~/.claude.json`
    /// items can change then.
    local_ok: bool,
    /// Plugins and skills no project has used for a long time.
    idle: BTreeSet<(Kind, String)>,
}

/// Whether the sessions read say what the project needs: several of them, or a
/// few long ones. One session can hold months of work and never be closed.
fn enough(opts: &Opts, calls: &Calls) -> bool {
    calls.sessions >= opts.min_sessions.max(1)
        || opts.min_calls > 0 && calls.total >= opts.min_calls
}

/// Decide what hk wants for `item`.
fn decide(item: &Item, ctx: &Ctx) -> (Want, &'static str) {
    if ctx.opts.keep.iter().any(|k| matches(item, k)) {
        return (Want::Leave, "kept by config");
    }
    if in_set(&ctx.ledger.kept, item.kind, &item.name) {
        return (Want::Leave, "switched back on by you");
    }
    if item.kind != Kind::Mcp && !ctx.local_ok {
        return (Want::Leave, "settings.local.json is committed here");
    }
    let rule = ctx
        .opts
        .require
        .iter()
        .find(|(k, _)| matches(item, k))
        .map(|(_, file)| ctx.project.join(file).exists());
    let hk_off = in_set(&ctx.ledger.off, item.kind, &item.name);
    match rule {
        Some(false) => (Want::Off, "required file missing"),
        Some(true) if hk_off => (Want::On, "required file present"),
        Some(true) => (Want::Leave, "required file present"),
        None if item.calls > 0 => (Want::Leave, ""),
        // A folder with little work says little; the whole machine says more.
        None if !ctx.enough && ctx.idle.contains(&(item.kind, item.name.clone())) => {
            (Want::Off, "unused in any project")
        }
        None if !ctx.enough => (Want::Leave, "unused, too few sessions and calls to act"),
        None => (Want::Off, "unused"),
    }
}

/// Everything one `hk prune` run found and changed.
#[derive(Debug, Clone)]
pub struct Report {
    pub project: String,
    pub sessions: usize,
    /// Tool calls in those sessions.
    pub calls: usize,
    pub items: Vec<Item>,
    pub switched_off: Vec<String>,
    pub switched_on: Vec<String>,
}

impl Report {
    /// Items the audit would switch off.
    pub fn would_switch_off(&self) -> Vec<String> {
        self.items
            .iter()
            .filter(|i| i.want == Want::Off && !i.off)
            .map(|i| i.name.clone())
            .collect()
    }

    pub fn render(&self) -> String {
        let mut out = format!(
            "{} ({} tool calls in the last {} sessions)\n",
            self.project, self.calls, self.sessions
        );
        let w = self.items.iter().map(|i| i.name.len()).max().unwrap_or(0);
        for kind in Kind::ALL {
            let rows: Vec<&Item> = self.items.iter().filter(|i| i.kind == kind).collect();
            if rows.is_empty() {
                continue;
            }
            out.push_str(kind.title());
            out.push('\n');
            for i in rows {
                let state = if i.off { "off" } else { "on " };
                out.push_str(&format!(
                    "  {state}  {:<w$}  {:>6}  {}\n",
                    i.name,
                    i.calls,
                    i.reason,
                    w = w
                ));
            }
        }
        out
    }

    /// One clause per change; empty when nothing changed.
    pub fn changes(&self) -> String {
        let mut parts = Vec::new();
        if !self.switched_off.is_empty() {
            parts.push(format!("switched off: {}", self.switched_off.join(", ")));
        }
        if !self.switched_on.is_empty() {
            parts.push(format!("switched back on: {}", self.switched_on.join(", ")));
        }
        parts.join("; ")
    }
}

/// Apply what `report` wants to `docs` and `ledger`.
fn apply(report: &mut Report, docs: &mut Docs, ledger: &mut Ledger) {
    for i in report.items.iter_mut() {
        let off = match i.want {
            Want::Off => true,
            Want::On => false,
            Want::Leave => continue,
        };
        if !docs.set(i.kind, &i.name, off) {
            continue;
        }
        ledger.mark(i.kind, &i.name, off);
        i.off = off;
        if off {
            report.switched_off.push(i.name.clone());
        } else {
            report.switched_on.push(i.name.clone());
        }
    }
}

fn idle(cfg: &Value, items: &[Item]) -> BTreeSet<(Kind, String)> {
    let skills: Vec<&str> = items
        .iter()
        .filter(|i| i.kind == Kind::Skill)
        .map(|i| i.name.as_str())
        .collect();
    let plugins = src::idle_plugins(cfg).into_iter();
    let skills = src::idle_skills(cfg, &skills, crate::paths::now()).into_iter();
    plugins
        .map(|p| (Kind::Plugin, p))
        .chain(skills.map(|s| (Kind::Skill, s)))
        .collect()
}

/// Until 1.23 the skills of a plugin synced from claude.ai were switched off
/// one by one, which Claude Code ignores: only their plugin can be. Take those
/// entries back out.
fn drop_dead_overrides(docs: &mut Docs, ledger: &mut Ledger) {
    let plugins = src::plugin_names();
    let own = src::user_skills();
    let dead: Vec<String> = ledger
        .off
        .get(Kind::Skill.key())
        .into_iter()
        .flatten()
        .filter(|s| match s.split_once(':') {
            Some((p, _)) => plugins.contains(p),
            None => plugins.contains(*s) && !own.contains(*s),
        })
        .cloned()
        .collect();
    for s in dead {
        docs.set(Kind::Skill, &s, false);
        ledger.mark(Kind::Skill, &s, false);
    }
}

/// Audit `project`; with `write`, apply what the audit wants.
pub fn run(project: &Path, opts: &Opts, write: bool) -> Result<Report, String> {
    let mut docs = Docs::load(project)?;
    let calls = crate::usage::scan(&src::transcripts_dir(&docs.key), opts.sessions);
    let mut ledger = Ledger::load(&docs.key);
    ledger.notice_user_choices(|k, n| docs.is_off(k, n));
    drop_dead_overrides(&mut docs, &mut ledger);
    let hk_off_skills = ledger
        .off
        .get(Kind::Skill.key())
        .cloned()
        .unwrap_or_default();
    let mut items = inventory(&docs, &calls, &hk_off_skills);
    let ctx = Ctx {
        opts,
        ledger: &ledger,
        project: &docs.project,
        enough: enough(opts, &calls),
        local_ok: docs.local_state != src::LocalFile::Tracked,
        idle: idle(&docs.claude, &items),
    };
    for i in items.iter_mut() {
        (i.want, i.reason) = decide(i, &ctx);
    }
    items.sort_by(|a, b| (a.kind, b.calls, &a.name).cmp(&(b.kind, a.calls, &b.name)));
    let mut report = Report {
        project: docs.key.clone(),
        sessions: calls.sessions,
        calls: calls.total,
        items,
        switched_off: Vec::new(),
        switched_on: Vec::new(),
    };
    if write {
        apply(&mut report, &mut docs, &mut ledger);
        docs.save()?;
        ledger.save(&docs.key)?;
    }
    Ok(report)
}

/// Switch back on everything hk switched off in `project`.
pub fn restore(project: &Path) -> Result<Vec<String>, String> {
    let mut docs = Docs::load(project)?;
    let mut ledger = Ledger::load(&docs.key);
    let mut back = Vec::new();
    for kind in Kind::ALL {
        for name in ledger.off.remove(kind.key()).unwrap_or_default() {
            if docs.set(kind, &name, false) {
                back.push(name);
            }
        }
    }
    docs.save()?;
    ledger.save(&docs.key)?;
    Ok(back)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(kind: Kind, name: &str, calls: usize) -> Item {
        Item {
            kind,
            name: name.into(),
            aliases: vec![format!("{name}-alias")],
            calls,
            off: false,
            want: Want::Leave,
            reason: "",
        }
    }

    fn ctx<'a>(opts: &'a Opts, ledger: &'a Ledger, sessions: usize) -> Ctx<'a> {
        let calls = Calls {
            sessions,
            ..Calls::default()
        };
        Ctx {
            opts,
            ledger,
            project: Path::new("/nonexistent-hk-project"),
            enough: enough(opts, &calls),
            local_ok: true,
            idle: [(Kind::Plugin, "old".to_string())].into(),
        }
    }

    #[test]
    fn unused_goes_off_only_with_enough_sessions() {
        let opts = Opts {
            min_sessions: 3,
            ..Opts::default()
        };
        let l = Ledger::default();
        let idle = item(Kind::Mcp, "idle", 0);
        assert_eq!(decide(&idle, &ctx(&opts, &l, 3)).0, Want::Off);
        assert_eq!(decide(&idle, &ctx(&opts, &l, 2)).0, Want::Leave);
        let busy = item(Kind::Mcp, "busy", 4);
        assert_eq!(decide(&busy, &ctx(&opts, &l, 3)).0, Want::Leave);
    }

    #[test]
    fn one_long_session_is_enough() {
        let opts = Opts {
            min_sessions: 5,
            min_calls: 300,
            ..Opts::default()
        };
        let of = |sessions, total| Calls {
            sessions,
            total,
            ..Calls::default()
        };
        assert!(enough(&opts, &of(1, 300)));
        assert!(!enough(&opts, &of(4, 299)));
        assert!(enough(&opts, &of(5, 0)));
        let only_sessions = Opts {
            min_calls: 0,
            ..opts
        };
        assert!(!enough(&only_sessions, &of(1, 9_000)));
    }

    #[test]
    fn few_sessions_still_drop_a_plugin_no_project_uses() {
        let opts = Opts {
            min_sessions: 3,
            ..Opts::default()
        };
        let l = Ledger::default();
        let want = |kind, name, calls| decide(&item(kind, name, calls), &ctx(&opts, &l, 0)).0;
        assert_eq!(want(Kind::Plugin, "old", 0), Want::Off);
        assert_eq!(want(Kind::Plugin, "old", 1), Want::Leave);
        assert_eq!(want(Kind::Plugin, "recent", 0), Want::Leave);
        assert_eq!(want(Kind::Mcp, "old", 0), Want::Leave);
    }

    #[test]
    fn keep_and_user_choice_win_over_require_and_usage() {
        let opts = Opts {
            min_sessions: 1,
            keep: vec!["p-alias".into()],
            require: [("q".to_string(), "missing.md".to_string())].into(),
            ..Opts::default()
        };
        let mut l = Ledger::default();
        let p = item(Kind::Plugin, "p", 0);
        let q = item(Kind::Plugin, "q", 9);
        assert_eq!(decide(&p, &ctx(&opts, &l, 5)).0, Want::Leave);
        assert_eq!(decide(&q, &ctx(&opts, &l, 5)).0, Want::Off);
        l.kept
            .entry("plugin".into())
            .or_default()
            .insert("q".into());
        assert_eq!(decide(&q, &ctx(&opts, &l, 5)).0, Want::Leave);
    }

    #[test]
    fn user_reenable_moves_item_to_kept() {
        let mut l = Ledger::default();
        l.mark(Kind::Skill, "s", true);
        l.mark(Kind::Mcp, "m", true);
        l.notice_user_choices(|k, _| k == Kind::Mcp);
        assert!(in_set(&l.kept, Kind::Skill, "s"));
        assert!(!in_set(&l.off, Kind::Skill, "s"));
        assert!(in_set(&l.off, Kind::Mcp, "m"));
    }

    #[test]
    fn settings_edits_touch_only_their_own_entries() {
        let mut doc = json!({"permissions": {"allow": []}, "enabledPlugins": {"x@m": true}});
        assert!(set_in_map(
            &mut doc,
            PLUGINS,
            "a@m",
            Value::Bool(false),
            true
        ));
        assert!(set_in_map(
            &mut doc,
            PLUGINS,
            "a@m",
            Value::Bool(false),
            false
        ));
        // A value the user chose is not removed on restore.
        assert!(!set_in_map(
            &mut doc,
            PLUGINS,
            "x@m",
            Value::Bool(false),
            false
        ));
        assert_eq!(doc["enabledPlugins"], json!({"x@m": true}));
        assert!(set_in_list(&mut doc, DISABLED_MCPJSON, "s", true));
        assert!(!set_in_list(&mut doc, DISABLED_MCPJSON, "s", true));
        assert!(set_in_list(&mut doc, DISABLED_MCPJSON, "s", false));
        assert!(doc.get("permissions").is_some());
    }
}
