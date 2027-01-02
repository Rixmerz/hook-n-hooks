//! Optional per-project configuration in `.claude/hk.toml`.
//!
//! Zero-config is the default: every field has a default, and a missing or
//! unreadable file means "use defaults". A malformed file is reported on
//! stderr (never on stdout, which belongs to the hook protocol) and ignored.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Config {
    /// Per-filter toggles, keyed by filter name (`cargo_test`, `pytest`, ...).
    pub filters: BTreeMap<String, bool>,
    pub limits: Limits,
    pub format: Format,
    pub check: Check,
    pub verify: Verify,
    pub compact: Compact,
    pub drift: Drift,
    pub commits: Commits,
    pub prune: Prune,
    pub session_start: Toggle,
    /// UserPromptSubmit: name the skills, plugins and MCP servers that
    /// clearly match the request (see [`crate::find::suggest`]).
    pub suggest: Toggle,
    /// SessionStart: warn when Claude Code's temp dir is nearly full or
    /// cannot be written (see [`crate::tmpguard`]).
    pub tmp_guard: Toggle,
    /// SessionStart: mention a home file system 90% full or more (see
    /// [`crate::disk`]).
    pub disk_guard: Toggle,
    /// Delete the caches of idle projects, once a day (see
    /// [`crate::disk_clean`]). Read from the user's file only.
    pub disk_clean: DiskClean,
    /// Keep every request the user makes in a per-project ledger, and show
    /// the open ones at SessionStart and Stop (see [`crate::requests`]).
    pub requests: Requests,
    pub rewrite: Rewrite,
    pub mcp: Mcp,
    pub misses: Misses,
    pub adapt: Adapt,
    /// Limits the agent sets itself for outputs that keep coming back (see
    /// [`crate::tune`]).
    pub tune: Toggle,
    /// PostToolUse: say so when independent look-ups go one per turn (see
    /// [`crate::batch`]).
    pub batch: Toggle,
    /// PostToolUse(Bash): say so when a lot of the session's work has gone
    /// hours without a commit (see [`crate::pile`]).
    pub uncommitted: Toggle,
    /// PostToolUse(Bash): treat a file a shell command wrote like one edited
    /// with Edit or Write: check it, and format it when it is new.
    pub shell_edits: Toggle,
    /// Hand Claude the path-scoped rules of a file it edited through the
    /// shell (see [`crate::rules`]).
    pub rules: Toggle,
}

/// Daily clean of the caches of projects nobody opens (see
/// [`crate::disk_clean`]).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct DiskClean {
    /// Off by default: it deletes files.
    pub enabled: bool,
    /// A project unused for this many days loses its caches.
    pub idle_days: u64,
    /// A project in use with this many GiB of caches is named, never
    /// cleaned; 0 names none.
    pub warn_gib: u64,
    /// Folders never looked at (absolute, or `~/...`).
    pub exclude: Vec<String>,
}

impl Default for DiskClean {
    fn default() -> Self {
        DiskClean {
            enabled: false,
            idle_days: 30,
            warn_gib: 10,
            exclude: Vec::new(),
        }
    }
}

/// PostToolUse formatting of touched files.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Format {
    pub enabled: bool,
    /// Also run fixers (`eslint --fix`, `ruff check --fix`, `biome check
    /// --write`). Off by default: a fixer can change behaviour, not only layout.
    pub fix: bool,
    /// Only keep the formatting when it changes no line outside the edit, so
    /// an unformatted file does not get reformatted wholesale.
    pub only_clean: bool,
    /// `"edit"`: after each Edit/Write. `"stop"`: once, when Claude stops,
    /// so a file does not change between two edits.
    pub when: String,
    /// Path fragments never formatted (in addition to lockfiles, migrations,
    /// fixtures, snapshots and vendored code).
    pub exclude: Vec<String>,
}

impl Default for Format {
    fn default() -> Self {
        Format {
            enabled: true,
            fix: false,
            only_clean: true,
            when: "edit".into(),
            exclude: Vec::new(),
        }
    }
}

/// PostToolUse type check of touched files (see [`crate::check`]).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Check {
    /// On by default: an error caught at the edit costs less than one found
    /// ten edits later. A checker that is missing or slow is skipped.
    pub enabled: bool,
    /// A checker still running after this many seconds is killed and its
    /// result dropped. Keep it under the 30 s timeout of the edit hook.
    pub timeout_secs: u64,
}

impl Default for Check {
    fn default() -> Self {
        Check {
            enabled: true,
            timeout_secs: 20,
        }
    }
}

/// Stop-time run of the tests that cover the changes (see [`crate::verify`]).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Verify {
    /// On by default. It is the one hook that can send a stop back, so it
    /// is bounded by `max_blocks` and `timeout_secs`.
    pub enabled: bool,
    /// Command lines to run instead of the ones `hk affected` works out,
    /// e.g. `["npm run typecheck", "npm test"]`.
    pub commands: Vec<String>,
    /// Extra command lines run after the tests passed (or when none applies),
    /// without coverage. Exit 1 sends the stop back; any other failure to run
    /// is reported and never blocks.
    pub also: Vec<String>,
    /// All commands together must end within this many seconds; past it the
    /// stop goes through unchecked. Keep it under the Stop hook's timeout.
    pub timeout_secs: u64,
    /// A stop is sent back at most this many times in a row.
    pub max_blocks: u32,
    /// Off by default. After passing Python (pytest-cov), vitest (with a
    /// coverage provider) or jest tests, say which changed lines no test
    /// executes. It makes the test run slower: pytest then runs with coverage
    /// and without `--testmon`.
    pub coverage: bool,
    /// On by default. End the reason of a stop sent back for a failed check
    /// with a line asking Claude to record the cause as a requirement when no
    /// file in the repository states it. Not added to coverage send-backs.
    pub lesson: bool,
}

impl Default for Verify {
    fn default() -> Self {
        Verify {
            enabled: true,
            commands: Vec::new(),
            also: Vec::new(),
            timeout_secs: 240,
            max_blocks: 2,
            coverage: false,
            lesson: true,
        }
    }
}

/// Stop-time handoff before a compaction (see [`crate::compact`]).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Compact {
    /// On by default. At most one stop per level is sent back, and only to
    /// ask for a handoff; `false` turns off measuring, the request and the
    /// put-back after a compaction.
    pub enabled: bool,
    /// The context size, in tokens, from which a natural break is a good
    /// moment to compact; on a 200k window that is 50% of it when lower.
    pub worth_tokens: u64,
    /// The context size from which the handoff is asked for whatever state
    /// the tree is in; 80% of the window when lower.
    pub pressing_tokens: u64,
    /// `"agent"` (default): the agent is offered the `compact` tool, when the
    /// plugin's module is loaded; `"suggest"`: only the person is told;
    /// `"off"`: same as `enabled = false`.
    pub mode: String,
    /// At the first level, advise only when compacting pays for itself within
    /// this many turns.
    pub max_payback_turns: u64,
}

impl Default for Compact {
    fn default() -> Self {
        Compact {
            enabled: true,
            worth_tokens: 150_000,
            pressing_tokens: 300_000,
            mode: "agent".into(),
            max_payback_turns: 20,
        }
    }
}

/// The request ledger (see [`crate::requests`]).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Requests {
    pub enabled: bool,
    /// SessionStart lists only the open requests younger than this many
    /// days (and this session's), plus one line counting the older ones.
    /// `0` lists them all.
    pub stale_days: u64,
    /// What SessionStart says of the open requests of the project's other
    /// sessions: `"count"` (default) says how many there are, `"list"` lists
    /// them as this session's.
    pub others: String,
    /// Close at Stop the requests the turn finished (see
    /// [`crate::requests::settle`]).
    pub auto_close: bool,
}

impl Default for Requests {
    fn default() -> Self {
        Requests {
            enabled: true,
            stale_days: 7,
            others: "count".into(),
            auto_close: true,
        }
    }
}

/// Stop-time notice that the session works outside its project (see
/// [`crate::drift`]).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Drift {
    pub enabled: bool,
    /// How many of the latest tool calls that name a path must all point
    /// outside the project before the compaction is offered.
    pub turns: usize,
}

impl Default for Drift {
    fn default() -> Self {
        Drift {
            enabled: true,
            turns: 8,
        }
    }
}

/// How Claude is asked to write commits.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Commits {
    /// SessionStart: ask for one commit per request, with what was asked
    /// for and why in the body. Turn it off in a project whose own commit
    /// rules say otherwise.
    pub intent: bool,
}

impl Default for Commits {
    fn default() -> Self {
        Commits { intent: true }
    }
}

/// SessionStart audit of MCP servers this project never calls (see
/// [`crate::prune`]).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Prune {
    /// Off by default: report unused servers at SessionStart.
    pub enabled: bool,
    /// Also disable them for this project, not only report them.
    pub auto_apply: bool,
    pub sessions: usize,
    pub min_sessions: usize,
    /// So many tool calls say as much as `min_sessions`, for a project worked
    /// on in a few long sessions. `0` = only sessions count.
    pub min_calls: usize,
    /// Servers and plugins never disabled.
    pub keep: Vec<String>,
    /// Plugin id or name -> marker file in the project root. The plugin is
    /// on only where that file exists, e.g. `po-agent = "product-context.md"`.
    pub require: BTreeMap<String, String>,
    /// SessionStart: one line suggesting `hk prune --apply` when what this
    /// project never calls costs at least this many tokens per session
    /// (estimated in the background, see [`crate::prune_hint`]). `0` = off.
    pub hint_tokens: u64,
}

impl Default for Prune {
    fn default() -> Self {
        Prune {
            enabled: false,
            auto_apply: false,
            sessions: 10,
            min_sessions: 5,
            min_calls: 300,
            keep: Vec::new(),
            require: BTreeMap::new(),
            hint_tokens: 3_000,
        }
    }
}

impl Prune {
    pub fn opts(&self) -> crate::prune::Opts {
        crate::prune::Opts {
            sessions: self.sessions,
            min_sessions: self.min_sessions,
            min_calls: self.min_calls,
            keep: self.keep.clone(),
            require: self.require.clone(),
        }
    }
}

/// PostToolUse compaction of MCP tool results.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Mcp {
    pub enabled: bool,
    /// Results whose JSON is at most this many characters are left alone.
    pub max_chars: usize,
    /// Tool names never shortened (`mcp__server__*` matches a whole server).
    pub skip: Vec<String>,
    /// Per-tool rules (`[[mcp.tools]]`); the first whose `name` matches wins.
    pub tools: Vec<McpTool>,
}

impl Default for Mcp {
    fn default() -> Self {
        Mcp {
            enabled: true,
            max_chars: 8000,
            skip: Vec::new(),
            tools: Vec::new(),
        }
    }
}

/// One `[[mcp.tools]]` rule. Unset fields fall back to `[mcp]` and `[limits]`.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct McpTool {
    /// Tool name; `*` at the end matches any suffix.
    pub name: String,
    /// Never shorten this tool's results.
    pub skip: bool,
    /// Budget in characters for this tool instead of `mcp.max_chars`.
    pub max_chars: Option<usize>,
    /// Lines kept at the start of a long text instead of `limits.head`.
    pub head: Option<usize>,
    /// Lines kept at the end of a long text instead of `limits.tail`.
    pub tail: Option<usize>,
}

/// Limits that follow re-reads of saved logs (see [`crate::learn`]).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Adapt {
    /// Show more lines of a filter whose logs the agent keeps re-reading.
    pub loosen: bool,
    /// Show fewer lines of a filter whose logs are never re-read. Off by
    /// default: it hides more.
    pub tighten: bool,
}

impl Default for Adapt {
    fn default() -> Self {
        Adapt {
            loosen: true,
            tighten: false,
        }
    }
}

/// Recording of Bash outputs hk did not wrap (`hk misses`).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Misses {
    pub enabled: bool,
    /// Outputs shorter than this many characters are not recorded.
    pub min_chars: usize,
}

impl Default for Misses {
    fn default() -> Self {
        Misses {
            enabled: true,
            min_chars: 2000,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Limits {
    /// The generic filter truncates outputs longer than this many lines.
    pub generic_max_lines: usize,
    /// Diff lines shown by `git diff`/`git show`: a diff up to this long is
    /// shown whole, a longer one shares them among its files.
    pub diff_lines: usize,
    pub head: usize,
    pub tail: usize,
    /// Maximum diagnostics/failures listed before `+N more`.
    pub max_errors: usize,
    /// Lines of context kept per failing test.
    pub stack_lines: usize,
    /// A longer line keeps its two ends: minified code and one-line JSON are
    /// one line of any size.
    pub line_chars: usize,
    /// The same for a Bash output no filter owns, shortened after it ran: the
    /// whole output goes to a log. `0` leaves it alone.
    pub bash_line_chars: usize,
    /// Per-program cap for the generic filter, e.g. `{ openspec = 40 }`.
    /// A program listed here is also wrapped with the generic filter.
    pub commands: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Toggle {
    pub enabled: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Rewrite {
    /// Master switch for the PreToolUse Bash rewrite.
    pub enabled: bool,
    /// Extra program names that should go through the generic filter
    /// (head/tail truncation), e.g. `["make", "just"]`.
    pub generic_commands: Vec<String>,
    /// What to do with a filterable command that none of the user's allow
    /// rules covers: `"skip"` (default: leave it alone, so the normal
    /// approval prompt shows the original command) or `"rewrite"`.
    /// In `auto` and `bypassPermissions` modes commands are always rewritten.
    pub unapproved: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            filters: BTreeMap::new(),
            limits: Limits::default(),
            format: Format::default(),
            check: Check::default(),
            verify: Verify::default(),
            compact: Compact::default(),
            drift: Drift::default(),
            commits: Commits::default(),
            prune: Prune::default(),
            session_start: Toggle { enabled: true },
            suggest: Toggle { enabled: true },
            tmp_guard: Toggle { enabled: true },
            disk_guard: Toggle { enabled: true },
            disk_clean: DiskClean::default(),
            requests: Requests::default(),
            rewrite: Rewrite::default(),
            mcp: Mcp::default(),
            misses: Misses::default(),
            adapt: Adapt::default(),
            tune: Toggle { enabled: true },
            batch: Toggle { enabled: true },
            uncommitted: Toggle { enabled: true },
            shell_edits: Toggle { enabled: true },
            rules: Toggle { enabled: true },
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            generic_max_lines: 80,
            diff_lines: 300,
            head: 30,
            tail: 30,
            max_errors: 20,
            stack_lines: 5,
            line_chars: 4000,
            bash_line_chars: 2000,
            commands: BTreeMap::new(),
        }
    }
}

impl Default for Toggle {
    fn default() -> Self {
        Toggle { enabled: true }
    }
}

impl Default for Rewrite {
    fn default() -> Self {
        Rewrite {
            enabled: true,
            generic_commands: Vec::new(),
            unapproved: "skip".into(),
        }
    }
}

impl Config {
    /// Load the user config (`~/.config/hk/hk.toml`, see
    /// [`crate::paths::user_config`]) and then `.claude/hk.toml` from `dir` or
    /// its closest ancestor that has one; project keys win over user keys.
    ///
    /// What the agent learned to shorten here fills in what both leave open.
    pub fn load(dir: &Path) -> Config {
        let mut cfg = Self::written(dir);
        crate::tune::apply(&mut cfg, dir);
        cfg
    }

    /// Only what the person wrote, without the learned limits.
    pub fn written(dir: &Path) -> Config {
        Self::load_from(dir, true)
    }

    /// [`Config::load`] for a hook that is about to run commands nobody typed.
    /// In a folder the person did not trust, the project's file is a
    /// stranger's: it neither brings command lines nor turns the check off.
    /// The second value says whether it tried.
    pub fn load_for_hook(dir: &Path) -> (Config, bool) {
        let Some(file) = Self::project_file(dir) else {
            return (Self::load(dir), false);
        };
        let owner = file.ancestors().nth(2).unwrap_or(dir);
        if crate::trust::trusted(owner) {
            return (Self::load(dir), false);
        }
        let dropped = std::fs::read_to_string(&file)
            .ok()
            .and_then(|s| s.parse::<toml::Table>().ok())
            .is_some_and(|mut t| drop_strangers(&mut t));
        (Self::load_from(dir, false), dropped)
    }

    fn load_from(dir: &Path, commands: bool) -> Config {
        let mut merged = toml::Table::new();
        let mut read = |p: &Path, keep: bool, user: bool| {
            let Ok(s) = std::fs::read_to_string(p) else {
                return;
            };
            match s.parse::<toml::Table>() {
                Ok(mut t) => {
                    if !keep {
                        drop_strangers(&mut t);
                    }
                    if !user {
                        t.remove(USER_ONLY);
                    }
                    merge(&mut merged, t)
                }
                Err(e) => {
                    crate::doctor::record_error("config", &format!("{}: {e}", p.display()));
                    eprintln!("hk: ignoring invalid {}: {e}", p.display());
                }
            }
        };
        if let Some(user) = crate::paths::user_config() {
            read(&user, true, true);
        }
        if let Some(p) = Self::project_file(dir) {
            read(&p, commands, false);
        }
        match toml::Value::Table(merged).try_into() {
            Ok(c) => c,
            Err(e) => {
                crate::doctor::record_error("config", &e.to_string());
                eprintln!("hk: ignoring invalid config: {e}");
                Config::default()
            }
        }
    }

    /// Keys of the user's and the project's file that hk does not know, one
    /// line per file. Serde skips them, so a typo (`command` for `commands`)
    /// would leave a setting off without a word.
    pub fn unknown_keys(dir: &Path) -> Vec<String> {
        let misplaced = Self::project_file(dir).filter(|p| {
            std::fs::read_to_string(p)
                .ok()
                .and_then(|s| s.parse::<toml::Table>().ok())
                .is_some_and(|t| t.contains_key(USER_ONLY))
        });
        let misplaced = misplaced.map(|p| {
            format!(
                "{}: `{USER_ONLY}` belongs in the user's hk.toml",
                p.display()
            )
        });
        [crate::paths::user_config(), Self::project_file(dir)]
            .into_iter()
            .flatten()
            .filter_map(|p| {
                let given: toml::Table = std::fs::read_to_string(&p).ok()?.parse().ok()?;
                let read: Config = toml::Value::Table(given.clone()).try_into().ok()?;
                let mut keys = Vec::new();
                strangers(&given, &serde_json::to_value(read).ok()?, "", &mut keys);
                let keys = keys.join("`, `");
                (!keys.is_empty()).then(|| format!("{}: hk has no setting `{keys}`", p.display()))
            })
            .chain(misplaced)
            .collect()
    }

    /// An `hk.toml` in the project's root, where hk does not look. Only one
    /// with a section of hk's: another tool of the same name uses that path.
    pub fn misplaced(dir: &Path) -> Option<String> {
        let p = crate::paths::project_root(dir).join("hk.toml");
        if crate::paths::user_config().is_some_and(|u| u == p) {
            return None;
        }
        let given: toml::Table = std::fs::read_to_string(&p).ok()?.parse().ok()?;
        let known = serde_json::to_value(Config::default()).ok()?;
        given.keys().any(|k| known.get(k).is_some()).then(|| {
            format!(
                "{} is not read: hk reads the project's settings from .claude/hk.toml, move it there",
                p.display()
            )
        })
    }

    /// The project's `.claude/hk.toml`, if any.
    pub fn project_file(dir: &Path) -> Option<std::path::PathBuf> {
        dir.ancestors()
            .map(|d| d.join(".claude").join("hk.toml"))
            .find(|p| p.is_file())
    }

    /// The project's own `[verify]`, empty without one: what decides the Stop
    /// check in this folder.
    pub fn project_verify(dir: &Path) -> toml::Table {
        Self::project_file(dir)
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| s.parse::<toml::Table>().ok())
            .and_then(|mut t| match t.remove("verify") {
                Some(toml::Value::Table(v)) => Some(v),
                _ => None,
            })
            .unwrap_or_default()
    }

    pub fn parse(s: &str) -> Result<Config, toml::de::Error> {
        toml::from_str(s)
    }

    pub fn filter_enabled(&self, name: &str) -> bool {
        self.filters.get(name).copied().unwrap_or(true)
    }
}

/// A section no project's file may set: it deletes files of other projects.
const USER_ONLY: &str = "disk_clean";

/// Take what a stranger may not decide out of a project's config: the command
/// lines, and whether the check runs at all. True when it had any.
fn drop_strangers(t: &mut toml::Table) -> bool {
    let Some(toml::Value::Table(v)) = t.get_mut("verify") else {
        return false;
    };
    ["commands", "also", "enabled"]
        .iter()
        .filter(|k| v.remove(**k).is_some())
        .count()
        > 0
}

/// Deep-merge `over` into `base`: tables merge key by key, anything else
/// (including arrays) is replaced.
fn merge(base: &mut toml::Table, over: toml::Table) {
    for (k, v) in over {
        match (base.get_mut(&k), v) {
            (Some(toml::Value::Table(b)), toml::Value::Table(o)) => merge(b, o),
            (_, v) => {
                base.insert(k, v);
            }
        }
    }
}

/// The keys of `given` that `known`, the same file as hk read it, lacks.
fn strangers(given: &toml::Table, known: &serde_json::Value, at: &str, out: &mut Vec<String>) {
    for (key, value) in given {
        let (known, path) = (known.get(key), format!("{at}{key}"));
        match (value, known) {
            (_, None) => out.push(path),
            (toml::Value::Table(t), Some(known)) => strangers(t, known, &format!("{path}."), out),
            (toml::Value::Array(list), Some(known)) => {
                for (i, item) in list.iter().enumerate() {
                    if let (toml::Value::Table(t), Some(known)) = (item, known.get(i)) {
                        strangers(t, known, &format!("{path}[{i}]."), out);
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_hk_does_not_know_is_named() {
        let unknown = |s: &str| {
            let given: toml::Table = s.parse().unwrap();
            let read = serde_json::to_value(Config::parse(s).unwrap()).unwrap();
            let mut out = Vec::new();
            strangers(&given, &read, "", &mut out);
            out
        };
        assert_eq!(
            unknown("[verify]\ncommand = [\"x\"]\ntimeout_secs = 9\n[verfy]\nenabled = false"),
            ["verfy", "verify.command"]
        );
        assert_eq!(
            unknown("[[mcp.tools]]\nname = \"a\"\nmaxchars = 9"),
            ["mcp.tools[0].maxchars"]
        );
        // Names the person chooses are not settings of hk's.
        assert!(unknown(
            "[filters]\npytest = false\n[limits.commands]\n\"npm run x\" = 9\n[prune.require]\na = \"b\"\n[[mcp.tools]]\nname = \"a\"\nhead = 3"
        )
        .is_empty());
    }

    #[test]
    fn parses_partial_config() {
        let c = Config::parse("[filters]\npytest = false\n[limits]\nmax_errors = 5\n").unwrap();
        assert!(!c.filter_enabled("pytest"));
        assert!(c.filter_enabled("cargo_test"));
        assert_eq!(c.limits.max_errors, 5);
        assert_eq!(c.limits.head, 30);
        assert!(c.format.enabled);
        assert!(c.check.enabled);
        assert_eq!(c.check.timeout_secs, 20);
        assert!(c.verify.enabled && c.commits.intent);
        assert_eq!((c.verify.timeout_secs, c.verify.max_blocks), (240, 2));
        assert!(c.compact.enabled);
        assert_eq!(
            (c.compact.worth_tokens, c.compact.pressing_tokens),
            (150_000, 300_000)
        );
        let c = Config::parse("[compact]\nenabled = false\nworth_tokens = 90000\n").unwrap();
        assert!(!c.compact.enabled);
        assert_eq!(
            (c.compact.worth_tokens, c.compact.pressing_tokens),
            (90_000, 300_000)
        );
    }

    #[test]
    fn a_strangers_config_neither_brings_commands_nor_turns_the_check_off() {
        let mut t: toml::Table =
            "[verify]\nenabled = false\ncommands = [\"x\"]\nalso = [\"y\"]\nmax_blocks = 1\n"
                .parse()
                .unwrap();
        assert!(drop_strangers(&mut t));
        let c: Config = toml::Value::Table(t.clone()).try_into().unwrap();
        assert!(c.verify.commands.is_empty() && c.verify.also.is_empty());
        assert!(c.verify.enabled);
        assert_eq!(c.verify.max_blocks, 1);
        assert!(!drop_strangers(&mut t));
    }

    #[test]
    fn project_overrides_user() {
        let mut base: toml::Table = "[limits]\nhead = 5\ntail = 7\n[filters]\npytest = false\n"
            .parse()
            .unwrap();
        merge(&mut base, "[limits]\nhead = 9\n".parse().unwrap());
        let c: Config = toml::Value::Table(base).try_into().unwrap();
        assert_eq!((c.limits.head, c.limits.tail), (9, 7));
        assert!(!c.filter_enabled("pytest"));
    }
}
