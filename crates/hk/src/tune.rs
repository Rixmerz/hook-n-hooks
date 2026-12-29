//! Limits the agent sets itself, for outputs hk has no filter for.
//!
//! hk sees which programs and MCP tools keep printing large outputs that
//! nothing shortens. It cannot know whether the agent needed them whole; the
//! agent can, right after reading one. So PostToolUse tells the agent, beside
//! the output itself, and the agent answers with `hk tune set` or
//! `hk tune keep`, without a question to the person.
//!
//! A rule belongs to the project it was seen in, and to every project when
//! [`WIDE`] of them show the same. It only shortens what is shown: the whole
//! output stays in a log. When the agent keeps going back to that log, the
//! rule is dropped in that project. What the person wrote in an `hk.toml`
//! always wins.
//!
//! Kept as events in `<data>/tune.jsonl`, the last one per project and name
//! counting: sessions that write at the same time cannot undo each other, and
//! no repository gets a file it did not ask for.

use crate::config::{Config, McpTool};
use crate::learn::{wilson, TIGHT};
use crate::stats::{tokens, Record, BASH_OUTPUT_CAP};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Large outputs, sessions and tokens before the agent hears of a program.
const MIN_SEEN: usize = 5;
const MIN_SESSIONS: usize = 2;
const MIN_TOKENS: usize = 4_000;
/// Projects that must show a pattern for its rule to hold everywhere.
const WIDE: usize = 3;
/// Sessions told about one program before hk lets it be.
const MAX_TOLD: usize = 3;
/// Shortened runs before a rule can be judged by its re-reads.
const MIN_RUNS: usize = 4;
const WINDOW_S: u64 = 30 * 86_400;
const TAIL_BYTES: u64 = 2 * 1024 * 1024;

const LINES: std::ops::RangeInclusive<usize> = 20..=400;
const CHARS: std::ops::RangeInclusive<usize> = 1_000..=40_000;
const DEFAULT_LINES: usize = 40;
const DEFAULT_CHARS: usize = 4_000;

/// Programs whose output says nothing about the program: they print a file
/// the agent asked to read, or run whatever comes after them.
const NEVER: &[&str] = &[
    "awk",
    "bash",
    "bat",
    "cat",
    "cut",
    "diff",
    "do",
    "done",
    "echo",
    "env",
    "esac",
    "fi",
    "find",
    "for",
    "gh",
    "git",
    "grep",
    "head",
    "hk",
    "if",
    "jq",
    "less",
    "ls",
    "node",
    "pdftotext",
    "perl",
    "printf",
    "python",
    "python3",
    "rg",
    "ruby",
    "sed",
    "sh",
    "sort",
    "ssh",
    "strings",
    "tail",
    "then",
    "time",
    "timeout",
    "tr",
    "uniq",
    "wc",
    "while",
    "xargs",
    "yq",
    "zsh",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Act {
    /// The agent was told and has not answered.
    Told,
    /// Shorten to `limit`.
    Set,
    /// The agent needs it whole.
    Keep,
    /// Taken back by hk: the agent kept opening the log.
    Dropped,
    /// Forget what was decided.
    Undo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Event {
    ts: u64,
    /// The project's root, empty for every project.
    #[serde(default)]
    project: String,
    name: String,
    act: Act,
    #[serde(default)]
    limit: usize,
}

/// What stands for one name in one scope.
#[derive(Debug, Clone, Copy)]
struct State {
    act: Act,
    limit: usize,
    ts: u64,
    told: usize,
}

type States = BTreeMap<(String, String), State>;

fn file() -> PathBuf {
    crate::paths::data_dir().join("tune.jsonl")
}

fn states() -> States {
    let text = std::fs::read_to_string(file()).unwrap_or_default();
    fold(text.lines().filter_map(|l| serde_json::from_str(l).ok()))
}

fn fold(events: impl Iterator<Item = Event>) -> States {
    let mut out = States::new();
    for e in events {
        let key = (e.project, e.name);
        if e.act == Act::Undo {
            out.remove(&key);
            continue;
        }
        let s = out.entry(key).or_insert(State {
            act: e.act,
            limit: 0,
            ts: 0,
            told: 0,
        });
        if e.act == Act::Told {
            s.told += 1;
            continue;
        }
        *s = State {
            act: e.act,
            limit: e.limit,
            ts: e.ts,
            told: s.told,
        };
    }
    out
}

fn note(project: &str, name: &str, act: Act, limit: usize) -> std::io::Result<()> {
    crate::paths::create_private_dir(&crate::paths::data_dir())?;
    let event = Event {
        ts: crate::paths::now(),
        project: project.to_string(),
        name: name.to_string(),
        act,
        limit,
    };
    let mut line = serde_json::to_string(&event).map_err(std::io::Error::other)?;
    line.push('\n');
    crate::paths::private()
        .create(true)
        .append(true)
        .open(file())?
        .write_all(line.as_bytes())
}

/// The project `dir` is in. A linked worktree counts as the repository it was
/// made from: it is gone in a day, and what was learned there is not.
fn project_of(dir: &Path) -> String {
    let root = crate::paths::project_root(dir);
    let main = std::fs::read_to_string(root.join(".git"))
        .ok()
        .and_then(|s| {
            let git = PathBuf::from(s.strip_prefix("gitdir:")?.trim());
            let worktrees = git.parent()?;
            (worktrees.file_name()? == "worktrees")
                .then(|| worktrees.parent()?.parent().map(Path::to_path_buf))?
        });
    crate::paths::real(main.unwrap_or(root))
        .display()
        .to_string()
}

/// What stands for `name` in `project`: its own decision, else everyone's.
fn standing<'a>(states: &'a States, project: &str, name: &str) -> Option<&'a State> {
    [project, ""]
        .iter()
        .filter_map(|p| states.get(&(p.to_string(), name.to_string())))
        .find(|s| s.act != Act::Told)
}

fn rules(states: &States, project: &str) -> BTreeMap<String, State> {
    let names: BTreeSet<&String> = states.keys().map(|(_, n)| n).collect();
    names
        .into_iter()
        .filter_map(|n| Some((n.clone(), *standing(states, project, n)?)))
        .filter(|(_, s)| s.act == Act::Set)
        .collect()
}

fn is_mcp(name: &str) -> bool {
    name.starts_with("mcp__")
}

/// Whether the person's own `hk.toml` already says what to do with `name`.
fn decided_by_person(cfg: &Config, name: &str) -> bool {
    if is_mcp(name) {
        !cfg.mcp.enabled || crate::mcp::has_rule(cfg, name)
    } else {
        cfg.limits.commands.contains_key(name)
            || cfg.rewrite.generic_commands.iter().any(|c| c == name)
    }
}

/// Add the learned limits to a config that is otherwise complete.
pub fn apply(cfg: &mut Config, dir: &Path) {
    if !cfg.tune.enabled {
        return;
    }
    let states = states();
    if states.is_empty() {
        return;
    }
    for (name, s) in rules(&states, &project_of(dir)) {
        if decided_by_person(cfg, &name) {
            continue;
        }
        if is_mcp(&name) {
            cfg.mcp.tools.push(McpTool {
                name,
                max_chars: Some(s.limit),
                ..McpTool::default()
            });
        } else {
            cfg.limits.commands.insert(name, s.limit);
        }
    }
}

/// The program or tool a record of an untouched large output is about.
fn untouched(r: &Record) -> Option<&str> {
    match r.kind.strip_prefix("miss:")? {
        "mcp" => Some(&r.filter),
        k => k.strip_prefix("no-filter:"),
    }
}

/// A name that is safe to put in a command the agent is told to run.
fn tunable(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !NEVER.contains(&name)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
}

#[derive(Debug, Default)]
struct Seen {
    runs: usize,
    chars: usize,
    sessions: BTreeSet<String>,
}

impl Seen {
    fn enough(&self) -> bool {
        self.runs >= MIN_SEEN
            && self.sessions.len() >= MIN_SESSIONS
            && tokens(self.chars) >= MIN_TOKENS
    }
}

/// Untouched large outputs per name and project.
fn seen(records: &[Record], now: u64) -> BTreeMap<String, BTreeMap<String, Seen>> {
    let since = now.saturating_sub(WINDOW_S);
    let mut out: BTreeMap<String, BTreeMap<String, Seen>> = BTreeMap::new();
    for r in records.iter().filter(|r| r.ts >= since) {
        let Some(name) = untouched(r).filter(|n| tunable(n)) else {
            continue;
        };
        let s = out
            .entry(name.to_string())
            .or_default()
            .entry(r.project.clone())
            .or_default();
        s.runs += 1;
        s.chars += r.raw.min(BASH_OUTPUT_CAP);
        s.sessions.insert(r.session.clone());
    }
    out
}

/// Projects where a pattern came back, not where it was met once.
fn wide(by_project: &BTreeMap<String, Seen>) -> bool {
    by_project.values().filter(|s| s.runs >= 2).count() >= WIDE
}

fn records() -> Vec<Record> {
    crate::learn::tail_records(&crate::paths::stats_file(), TAIL_BYTES)
}

/// PostToolUse, after a large output of `name` went through untouched: what
/// to tell the agent, once per session.
pub fn advice(cfg: &Config, dir: &Path, session: &str, name: &str) -> Option<String> {
    if !cfg.tune.enabled || !tunable(name) || decided_by_person(cfg, name) {
        return None;
    }
    let project = project_of(dir);
    let states = states();
    let told = states
        .get(&(project.clone(), name.to_string()))
        .map_or(0, |s| s.told);
    if standing(&states, &project, name).is_some() || told >= MAX_TOLD {
        return None;
    }
    let mut seen = seen(&records(), crate::paths::now());
    let by_project = seen.remove(name)?;
    let here = by_project.get(&project)?;
    if !here.enough() || !crate::session::once(session, &format!("tune-{name}")) {
        return None;
    }
    let _ = note(&project, name, Act::Told, 0);
    Some(text(name, here, wide(&by_project)))
}

fn text(name: &str, here: &Seen, wide: bool) -> String {
    let flag = if is_mcp(name) {
        format!("--chars {DEFAULT_CHARS}")
    } else {
        format!("--lines {DEFAULT_LINES}")
    };
    let place = if wide {
        "every project, since several show it"
    } else {
        "this project only"
    };
    format!(
        "[hk] `{name}` has printed {} large outputs here, about {} tokens each, and nothing shortens them. Judge by the one above and decide yourself, without asking the user. If its start and end were enough: `hk tune set {name} {flag}` ({place}; the full output stays in a log, and hk drops the rule if you keep opening it). If you needed the middle: `hk tune keep {name}`, and hk will not bring it up again.",
        here.runs,
        tokens(here.chars) / here.runs.max(1),
    )
}

/// After the agent went back to a log of `name`: drop the rule here when it
/// does so too often to pay.
pub fn review(dir: &Path, prog: &str) {
    let project = project_of(dir);
    let states = states();
    let Some(name) = rules(&states, &project).into_keys().find(|n| same(prog, n)) else {
        return;
    };
    let name = name.as_str();
    let Some(rule) = standing(&states, &project, name).filter(|s| s.act == Act::Set) else {
        return;
    };
    let here = crate::paths::project_name(dir);
    let (runs, rereads) = pays(&records(), &[&project, &here], name, rule.ts);
    if runs >= MIN_RUNS && wilson(rereads.min(runs), runs).0 > TIGHT {
        let _ = note(&project, name, Act::Dropped, 0);
    }
}

/// Whether `prog`, from a record or a log's name, is `name`.
fn same(prog: &str, name: &str) -> bool {
    prog == name || (is_mcp(name) && prog == crate::mcp::log_name(name))
}

/// Shortened runs of `name` since `ts` and the times their log was opened.
fn pays(records: &[Record], projects: &[&str], name: &str, ts: u64) -> (usize, usize) {
    let of = |r: &&Record| {
        r.ts >= ts
            && projects.contains(&r.project.as_str())
            && (same(&r.prog, name) || same(&r.filter, name))
    };
    let short =
        |r: &&Record| (r.kind.is_empty() || r.kind == "mcp") && r.out < r.raw.min(BASH_OUTPUT_CAP);
    let mine = || records.iter().filter(of);
    (
        mine().filter(short).count(),
        mine().filter(|r| r.kind == "reread").count(),
    )
}

const USAGE: &str = "usage: hk tune [list | set NAME [--lines N | --chars N] [--project] | keep NAME | undo NAME] [--json]";

/// `hk tune`.
pub fn cli(args: &[String], dir: &Path, out: &mut dyn Write) -> i32 {
    match command(args, dir) {
        Ok(text) => {
            let _ = writeln!(out, "{text}");
            0
        }
        Err(e) => {
            eprintln!("hk tune: {e}");
            2
        }
    }
}

fn command(args: &[String], dir: &Path) -> Result<String, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let project = project_of(dir);
    let failed = |e: std::io::Error| format!("could not save: {e}");
    match words.as_slice() {
        [] | ["list"] => Ok(list(dir, &project)),
        ["set", name, rest @ ..] => {
            let name = valid(name)?;
            if decided_by_person(&Config::written(dir), name) {
                return Err(format!("the user's hk.toml already decides `{name}`"));
            }
            let (limit, only_here) = options(name, rest)?;
            let all = !only_here
                && seen(&records(), crate::paths::now())
                    .get(name)
                    .is_some_and(wide);
            let scope = if all { "" } else { project.as_str() };
            if all {
                // This project's own earlier answer would hide the new one.
                note(&project, name, Act::Undo, 0).map_err(failed)?;
            }
            note(scope, name, Act::Set, limit).map_err(failed)?;
            Ok(format!(
                "`{name}`: at most {limit} {} from now on, in {}; the full output stays in a log. Undo: hk tune undo {name}",
                unit(name),
                if all { "every project" } else { "this project" },
            ))
        }
        ["keep", name] => {
            let name = valid(name)?;
            note(&project, name, Act::Keep, 0).map_err(failed)?;
            Ok(format!("`{name}` stays whole in this project"))
        }
        ["undo", name] => {
            let states = states();
            let held: Vec<&str> = [project.as_str(), ""]
                .into_iter()
                .filter(|p| states.contains_key(&(p.to_string(), name.to_string())))
                .collect();
            // The project's own answer first: everyone's is for the next call.
            let Some(scope) = held.first() else {
                return Err(format!("nothing was decided about `{name}`"));
            };
            note(scope, name, Act::Undo, 0).map_err(failed)?;
            Ok(format!(
                "forgot what was decided about `{name}` in {}",
                if scope.is_empty() {
                    "every project"
                } else {
                    "this project"
                }
            ))
        }
        _ => Err(USAGE.into()),
    }
}

fn valid(name: &str) -> Result<&str, String> {
    if tunable(name) {
        Ok(name)
    } else {
        Err(format!(
            "`{name}` cannot be tuned: it prints what it was asked to read, or runs another program"
        ))
    }
}

fn unit(name: &str) -> &'static str {
    if is_mcp(name) {
        "characters"
    } else {
        "lines"
    }
}

fn options(name: &str, rest: &[&str]) -> Result<(usize, bool), String> {
    let (flag, range, mut limit) = if is_mcp(name) {
        ("--chars", CHARS, DEFAULT_CHARS)
    } else {
        ("--lines", LINES, DEFAULT_LINES)
    };
    let mut only_here = false;
    let mut words = rest.iter();
    while let Some(word) = words.next() {
        if *word == "--project" {
            only_here = true;
        } else if *word == flag {
            limit = words
                .next()
                .and_then(|n| n.parse().ok())
                .filter(|n| range.contains(n))
                .ok_or_else(|| {
                    format!(
                        "{flag} takes a number from {} to {}",
                        range.start(),
                        range.end()
                    )
                })?;
        } else {
            return Err(format!("`{word}` is not an option for `{name}`; {USAGE}"));
        }
    }
    Ok((limit, only_here))
}

fn list(dir: &Path, project: &str) -> String {
    let states = states();
    let records = records();
    let written = Config::written(dir);
    let here = crate::paths::project_name(dir);
    let mut out = Vec::new();
    for (name, s) in rules(&states, project) {
        let everyone = !states
            .get(&(project.to_string(), name.clone()))
            .is_some_and(|own| own.act == Act::Set);
        let (runs, rereads) = pays(&records, &[project, &here], &name, s.ts);
        let place = if everyone { "every project" } else { "here" };
        let hidden = if decided_by_person(&written, &name) {
            "; not used, your hk.toml decides it"
        } else {
            ""
        };
        out.push(format!(
            "set      {name}: {} {} ({place}); shortened {runs} time(s) here, log opened {rereads}{hidden}",
            s.limit,
            unit(&name),
        ));
    }
    for ((scope, name), s) in &states {
        if scope != project {
            continue;
        }
        match s.act {
            Act::Keep => out.push(format!("whole    {name}")),
            Act::Dropped => out.push(format!(
                "dropped  {name}: the log was opened too often, so it is shown whole again"
            )),
            Act::Told | Act::Set | Act::Undo => {}
        }
    }
    for (name, by_project) in seen(&records, crate::paths::now()) {
        let open =
            standing(&states, project, &name).is_none() && !decided_by_person(&written, &name);
        if let Some(s) = by_project.get(project).filter(|s| open && s.enough()) {
            out.push(format!(
                "open     {name}: {} large outputs, ~{} tokens{}",
                s.runs,
                tokens(s.chars),
                if wide(&by_project) {
                    " (seen in several projects)"
                } else {
                    ""
                },
            ));
        }
    }
    if out.is_empty() {
        return "hk tune: nothing learned here, and no large output keeps coming back".into();
    }
    if !written.tune.enabled {
        out.push("off: [tune] enabled = false".into());
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn miss(name: &str, project: &str, session: &str) -> Record {
        Record {
            ts: crate::paths::now(),
            session: session.into(),
            filter: name.into(),
            raw: 6_000,
            out: 6_000,
            project: project.into(),
            kind: if is_mcp(name) {
                "miss:mcp".into()
            } else {
                format!("miss:no-filter:{name}")
            },
            ..Record::default()
        }
    }

    fn put(records: &[Record]) {
        for r in records {
            crate::stats::append(&crate::paths::stats_file(), r).unwrap();
        }
    }

    /// A data folder and a project of its own; both go when it is dropped.
    struct Place(PathBuf);

    impl Place {
        fn new(name: &str) -> Place {
            let dir = std::env::temp_dir().join(format!("hk-tune-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("repo/.git")).unwrap();
            crate::paths::test_dir::set(&dir.join("data"));
            Place(dir)
        }
        fn repo(&self) -> PathBuf {
            self.0.join("repo")
        }
        fn project(&self) -> String {
            project_of(&self.repo())
        }
        fn run(&self, line: &str) -> Result<String, String> {
            let args: Vec<String> = line.split_whitespace().map(String::from).collect();
            command(&args, &self.repo())
        }
        fn cfg(&self) -> Config {
            let mut c = Config::default();
            apply(&mut c, &self.repo());
            c
        }
        fn advice(&self, session: &str, name: &str) -> Option<String> {
            advice(&self.cfg(), &self.repo(), session, name)
        }
    }

    impl Drop for Place {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_agent_hears_of_a_pattern_once_per_session_and_three_times_at_most() {
        let p = Place::new("told");
        let four: Vec<_> = (0..4)
            .map(|i| miss("acme", &p.project(), &format!("s{i}")))
            .collect();
        put(&four);
        assert!(
            p.advice("a", "acme").is_none(),
            "four are not yet a pattern"
        );
        put(&[miss("acme", &p.project(), "s9")]);
        let said = p.advice("a", "acme").unwrap();
        assert!(said.contains("hk tune set acme --lines 40") && said.contains("this project only"));
        assert!(p.advice("a", "acme").is_none(), "once per session");
        assert!(p.advice("b", "acme").is_some() && p.advice("c", "acme").is_some());
        assert!(p.advice("d", "acme").is_none(), "ignored three times");
    }

    #[test]
    fn one_session_is_no_pattern_and_readers_never_are() {
        let p = Place::new("readers");
        let same: Vec<_> = (0..9).map(|_| miss("acme", &p.project(), "one")).collect();
        put(&same);
        assert!(p.advice("a", "acme").is_none());
        let cat: Vec<_> = (0..9)
            .map(|i| miss("cat", &p.project(), &format!("s{i}")))
            .collect();
        put(&cat);
        assert!(p.advice("a", "cat").is_none());
        assert!(p.run("set cat").is_err() && p.run("set $(x)").is_err());
    }

    #[test]
    fn a_rule_holds_in_its_project_and_the_persons_file_wins() {
        let p = Place::new("scope");
        assert!(p
            .run("set acme --lines 50")
            .unwrap()
            .contains("this project"));
        assert_eq!(p.cfg().limits.commands.get("acme"), Some(&50));
        let mut elsewhere = Config::default();
        apply(&mut elsewhere, &p.0);
        assert!(elsewhere.limits.commands.is_empty());

        let mut own = Config::default();
        own.limits.commands.insert("acme".into(), 7);
        apply(&mut own, &p.repo());
        assert_eq!(own.limits.commands.get("acme"), Some(&7));

        let mut off = Config::default();
        off.tune.enabled = false;
        apply(&mut off, &p.repo());
        assert!(off.limits.commands.is_empty());

        p.run("undo acme").unwrap();
        assert!(p.cfg().limits.commands.is_empty());
        assert!(p.run("undo acme").is_err());
    }

    #[test]
    fn a_pattern_of_several_projects_gets_a_rule_everywhere_but_where_it_is_kept() {
        let p = Place::new("wide");
        for other in [p.project().as_str(), "/w/b", "/w/c"] {
            put(&[miss("acme", other, "x"), miss("acme", other, "y")]);
        }
        assert!(p.run("set acme").unwrap().contains("every project"));
        let mut elsewhere = Config::default();
        apply(&mut elsewhere, &p.0);
        assert_eq!(elsewhere.limits.commands.get("acme"), Some(&40));
        p.run("keep acme").unwrap();
        assert!(p.cfg().limits.commands.is_empty());
        assert!(p
            .run("set acme --project")
            .unwrap()
            .contains("this project"));
    }

    #[test]
    fn a_rule_whose_log_is_opened_too_often_is_dropped() {
        let p = Place::new("dropped");
        p.run("set acme").unwrap();
        let run = |kind: &str| Record {
            kind: kind.into(),
            prog: "acme".into(),
            filter: "generic".into(),
            out: 100,
            ..miss("acme", &p.project(), "s")
        };
        put(&[run(""), run(""), run(""), run("reread"), run("reread")]);
        review(&p.repo(), "acme");
        assert!(!p.cfg().limits.commands.is_empty(), "three runs say little");
        put(&[run("")]);
        review(&p.repo(), "acme");
        assert!(p.cfg().limits.commands.is_empty());
        assert!(p.run("list").unwrap().contains("dropped  acme"));
        assert!(p.advice("z", "acme").is_none());
    }

    #[test]
    fn an_mcp_tool_is_tuned_by_characters() {
        let p = Place::new("mcp");
        let name = "mcp__some-server__get_it";
        assert!(p.run(&format!("set {name} --lines 40")).is_err());
        assert!(p.run(&format!("set {name} --chars 5")).is_err());
        p.run(&format!("set {name} --chars 3000")).unwrap();
        let cfg = p.cfg();
        assert_eq!(cfg.mcp.tools[0].max_chars, Some(3_000));
        let mut own = Config::default();
        own.mcp.skip.push("mcp__some-server__*".into());
        apply(&mut own, &p.repo());
        assert!(own.mcp.tools.is_empty());
    }

    #[test]
    fn a_worktree_shares_the_rules_of_its_repository() {
        let p = Place::new("worktree");
        let tree = p.0.join("tree");
        std::fs::create_dir_all(&tree).unwrap();
        let git = p.repo().join(".git/worktrees/tree");
        std::fs::write(tree.join(".git"), format!("gitdir: {}\n", git.display())).unwrap();
        assert_eq!(project_of(&tree), p.project());
        // A submodule's `.git` is a file too, and it is a project of its own.
        let module = p.repo().join(".git/modules/x");
        std::fs::write(tree.join(".git"), format!("gitdir: {}\n", module.display())).unwrap();
        let own = crate::paths::real(tree.clone());
        assert_eq!(project_of(&tree), own.display().to_string());
    }
}
