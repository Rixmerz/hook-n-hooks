//! Stop-time verification (`[verify]`): when Claude stops, run the
//! tests that cover what changed and, if they fail, send the failures back
//! so the turn goes on instead of ending on broken code.
//!
//! This is the one place where hk holds Claude back, so it is bounded on
//! every side:
//!
//! - Nothing runs when the session changed nothing (see [`crate::base`]: what
//!   it committed or deleted counts, what was already uncommitted before it
//!   does not), or when the changes are the ones the last check judged.
//! - Nothing runs in plan mode, and the commands of a project's
//!   `.claude/hk.toml` run only in a folder the person trusted.
//! - A stop is sent back at most `verify.max_blocks` times in a row. After
//!   that, or when Claude stops again without touching a file, the stop goes
//!   through and the user is told the tests still fail.
//! - With `verify.coverage`, passing Python, vitest or jest tests that execute none of some
//!   changed lines are sent back the same way (see [`crate::coverage`]).
//! - A command that cannot start, runs past `verify.timeout_secs`, or ran no
//!   test (see [`tests_run`]) never holds a stop back: it is reported and the
//!   stop goes through.
//!
//! The commands are `verify.commands` when set, else those of
//! [`crate::affected`]. Each runs through `hk run`, so its full log is saved
//! and its output is compacted like any other test run.
//!
//! `verify.also` adds project-specific checks that run after those commands
//! (even when none applies to the change), without coverage. Exit 1 means the
//! check failed and is sent back like a test failure; any other non-zero exit
//! or a command that cannot start means it could not run, which is reported
//! and never holds the stop back.

use crate::base::Changes;
use crate::config::Config;
use crate::text::count_before;
use serde_json::{json, Value};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// Said when a project's own `[verify]` is left out ([`Config::load_for_hook`]).
pub const UNTRUSTED: &str = "hk: what this project's .claude/hk.toml says about the check (its \
     commands, or turning it off) was ignored: the folder is not trusted in Claude Code (open \
     `claude` in it once and accept).";

/// Remembers the project's `[verify]` as the session found it.
pub fn note_config(session: &str, cwd: &Path) {
    crate::session::write(
        &crate::session::file(session, "verify-config"),
        &format!("{:?}", Config::project_verify(cwd)),
    );
}

/// Whether the project's own file turns the check off.
pub fn off_in_project(cwd: &Path) -> bool {
    Config::project_verify(cwd).get("enabled") == Some(&toml::Value::Boolean(false))
}

/// What the person must know about who decides the Stop check: that the
/// project turned it off (once a session, when something changed), or that its
/// `[verify]` is not the one the session began with. Claude can write that
/// file, so silence here would let a turn end on red with nobody told.
pub fn config_note(root: &Path, session: &str, cwd: &Path, cfg: &Config) -> Option<String> {
    let now = format!("{:?}", Config::project_verify(cwd));
    let file = crate::session::file(session, "verify-config");
    let before = std::fs::read_to_string(&file).ok();
    let changed = before.is_some_and(|b| b != now);
    if changed {
        crate::session::write(&file, &now);
    }
    // Off in the person's own config is not news to them.
    if off_in_project(cwd) && !cfg.verify.enabled {
        if crate::base::since(root, session).is_empty() {
            return None;
        }
        return (crate::session::once(session, "verify-off") || changed).then(|| {
            "hk verify: off in this folder (`verify.enabled = false` in .claude/hk.toml): nothing \
             tested what Claude changed."
                .to_string()
        });
    }
    changed.then(|| {
        let runs = match cfg.verify.commands.join("`, `") {
            c if c.is_empty() => "the tests hk finds".to_string(),
            c => format!("`{c}`"),
        };
        format!(
            "hk verify: `[verify]` in .claude/hk.toml changed during this session; the check now \
             runs {runs}."
        )
    })
}

/// What the last check of a session saw.
#[derive(Debug, Default, PartialEq, Eq)]
struct State {
    fingerprint: u64,
    passed: bool,
    /// The tests passed but ran none of some changed lines (`verify.coverage`).
    /// Then `passed` is false: the tree is judged, not clean.
    uncovered: bool,
    /// Nothing tested it (a command that could not run or ran no test, or no
    /// test covers it).
    /// Then `passed` is true: judged, and nothing failed.
    unchecked: bool,
    /// Stops sent back in a row.
    blocks: u32,
}

fn state_file(session: &str) -> PathBuf {
    crate::paths::data_dir()
        .join("verify")
        .join(format!("{session}.txt"))
}

fn load(session: &str) -> Option<State> {
    let s = std::fs::read_to_string(state_file(session)).ok()?;
    let mut it = s.split_whitespace();
    let fingerprint = it.next()?.parse().ok()?;
    let verdict = it.next()?;
    Some(State {
        fingerprint,
        passed: verdict == "pass",
        uncovered: verdict == "uncovered",
        blocks: it.next()?.parse().ok()?,
        unchecked: it.next() == Some("unchecked"),
    })
}

fn save(session: &str, st: &State) {
    let f = state_file(session);
    if let Some(d) = f.parent() {
        let _ = crate::paths::create_private_dir(d);
    }
    let verdict = match (st.passed, st.uncovered) {
        (true, _) => "pass",
        (false, true) => "uncovered",
        (false, false) => "fail",
    };
    // Last, where an hk that does not know the word never looks.
    let unchecked = if st.unchecked { " unchecked" } else { "" };
    let line = format!("{} {verdict} {}{unchecked}", st.fingerprint, st.blocks);
    let _ = std::fs::write(f, line);
}

/// Where the failing check of a project is remembered for the next session.
fn project_file(root: &Path) -> PathBuf {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    // One folder, one file: the hook and `hk verdict` may reach it by a link.
    std::fs::canonicalize(root)
        .unwrap_or_else(|_| root.to_path_buf())
        .hash(&mut h);
    crate::paths::data_dir()
        .join("verify")
        .join(format!("project-{:016x}.txt", h.finish()))
}

/// The tree a failure was seen on: the commit and what differs from it.
fn tree(root: &Path) -> u64 {
    let changed = crate::base::working_tree(root).all();
    let head = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "HEAD"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    fingerprint(&changed, &[head])
}

fn remember(root: &Path, failing: Option<&str>) {
    let f = project_file(root);
    match failing {
        Some(cmd) => {
            if let Some(d) = f.parent() {
                let _ = crate::paths::create_private_dir(d);
            }
            let _ = std::fs::write(f, format!("{} {}\n{cmd}", crate::paths::now(), tree(root)));
        }
        None => {
            let _ = std::fs::remove_file(f);
        }
    }
}

/// SessionStart: one line when the last check of this project failed, so a
/// new session does not start by trusting a red tree.
pub fn session_note(root: &Path) -> Option<String> {
    let s = std::fs::read_to_string(project_file(root)).ok()?;
    let (ts, cmd) = s.split_once('\n')?;
    let (ts, seen) = ts.split_once(' ').unwrap_or((ts, ""));
    let age = crate::paths::now().saturating_sub(ts.parse().ok()?);
    // Fixed by hand, or on another branch: do not send Claude after it.
    let moved = if seen == tree(root).to_string() {
        ""
    } else {
        "; the files have changed since, so run it again before trusting this"
    };
    Some(format!(
        "[hk] verify: `{cmd}` was failing when the last session stopped ({} ago){moved}",
        ago(age)
    ))
}

fn ago(secs: u64) -> String {
    match secs {
        s if s < 3600 => format!("{} min", s / 60),
        s if s < 86_400 => format!("{} h", s / 3600),
        s => format!("{} d", s / 86_400),
    }
}

/// A value that changes whenever a changed file or the command list does.
fn fingerprint(files: &[PathBuf], cmds: &[String]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    cmds.hash(&mut h);
    for f in files {
        f.hash(&mut h);
        if let Ok(m) = std::fs::metadata(f) {
            m.len().hash(&mut h);
            m.modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .hash(&mut h);
        }
    }
    h.finish()
}

/// How one command ended.
enum Ran {
    /// How many tests its output counts, when it says ([`tests_run`]).
    Pass(Option<u64>),
    /// Exit code and what `hk run` printed.
    Fail(i32, String),
    /// Could not start, or still running at the deadline.
    Unknown(String),
}

/// How an `also` command's result counts: only exit 1 is a failed check. Any
/// other code (2 is what such tools use for "could not run") is not a verdict.
fn also_verdict(r: Ran, cmd: &str) -> Ran {
    match r {
        Ran::Fail(1, text) => Ran::Fail(1, text),
        Ran::Fail(code, _) => Ran::Unknown(format!("`{cmd}` could not run (exit {code})")),
        other => other,
    }
}

/// Failures that are not a verdict on the code. pytest 5 is "no tests were
/// collected" (a changed test file whose tests are all deselected, or only
/// helpers): nothing ran, so nothing failed. Not 2 or 4: collection errors
/// and conftest errors also report a changed module that no longer imports
/// (a syntax error, a renamed symbol), and the exit code does not say which.
/// Others exit 1 and say it. Only the runner itself is believed: behind
/// `npm test`, something else may have failed in the same output.
fn no_verdict(argv: &[String], code: i32, out: &str) -> Option<&'static str> {
    let found_none = match crate::filters::Cmd::from_argv(argv)?.program.as_str() {
        "pytest" => code == 5,
        "jest" | "vitest" => NO_TESTS.iter().any(|m| out.contains(m)),
        "ng" => out.contains("No tests found matching the following patterns"),
        "mocha" => out.contains("Error: No test files found"),
        "playwright" => out.contains("Error: No tests found"),
        "deno" => out.contains("error: No test modules found"),
        "bun" => out.contains("error: 0 test files matching"),
        _ => false,
    };
    found_none.then_some("ran no tests")
}

fn is_pytest(argv: &[String]) -> bool {
    crate::filters::Cmd::from_argv(argv).is_some_and(|c| c.program == "pytest")
}

/// How many tests a passing run executed, from what it printed (compacted by
/// `hk run` or not); `None` when the output does not say. `Some(0)` is the
/// case that matters: `cargo test`, `go test`, `deno test` and `node --test`
/// exit 0 with no test at all, most runners with every test skipped, and that
/// is not a pass.
pub fn tests_run(output: &str) -> Option<u64> {
    let mut total: Option<u64> = None;
    let mut some = false;
    for line in output.lines().map(str::trim) {
        let n = if let Some(passed) = summed_up(line) {
            Some(passed)
        } else if line.ends_with("[no test files]") || line.ends_with("[no tests to run]") {
            Some(0)
        } else if line.starts_with("ok  \t") {
            // A Go package that ran its tests does not say how many.
            some = true;
            None
        } else {
            NO_TESTS.iter().any(|m| line.contains(m)).then_some(0)
        };
        if let Some(n) = n {
            total = Some(total.unwrap_or(0) + n);
        }
    }
    // Ran some, but the output does not count them: not zero, and not known.
    total.filter(|n| *n > 0 || !some)
}

/// How many tests passed, from the line in which a runner sums up a run that
/// went well: with all of them skipped, none.
fn summed_up(line: &str) -> Option<u64> {
    let counts = line
        .strip_prefix("test result: ok. ") // libtest
        .or_else(|| line.strip_prefix("ok | ")) // Deno
        .or_else(|| line.strip_prefix("Tests  ")) // vitest
        .or_else(|| {
            line.strip_prefix("Tests: ")
                .filter(|l| l.contains(" total"))
        }); // jest
    if let Some(counts) = counts {
        return Some(count_before(counts, " passed").unwrap_or(0));
    }
    let only = line
        .strip_prefix("# pass ") // node --test, in TAP
        .or_else(|| line.strip_prefix("\u{2139} pass ")) // and in its spec reporter
        .or_else(|| line.strip_suffix(" pass")) // bun
        .or_else(|| line.split_once(" passing (").map(|(n, _)| n)); // mocha
    if let Some(n) = only.and_then(|n| n.trim().parse().ok()) {
        return Some(n);
    }
    // hk itself, pytest (`=== 3 passed, 1 skipped in 0.02s ===`) and
    // Playwright start by counting. The same mark before a name is one test.
    let text = line
        .trim_start_matches("\u{2713} ")
        .trim_matches(['=', ' ']);
    let word = text.trim_start_matches(|c: char| c.is_ascii_digit());
    let counts =
        word.len() < text.len() && (word.starts_with(" passed") || word.starts_with(" skipped"));
    counts.then(|| count_before(text, " passed").unwrap_or(0))
}

/// What jest and vitest print when they found no test, before the exit code:
/// 1, or 0 with `--passWithNoTests`.
const NO_TESTS: [&str; 2] = [
    "No tests found, exiting with code ",
    "No test files found, exiting with code ",
];

/// Run one command line through `hk run` in `root`, killed at `deadline`.
fn run_one(
    hk: &Path,
    cmd: &str,
    root: &Path,
    session: &str,
    deadline: Instant,
    env: &[(String, String)],
) -> Ran {
    // `NAME=value` words in front are the command's environment, not its
    // program; `hk run` takes an argv, and a line it cannot split goes
    // through the shell.
    let (assigned, line) = crate::affected::split_env(cmd);
    let assigned: Vec<(String, String)> = crate::shell::split_words(assigned)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|w| {
            w.split_once('=')
                .map(|(k, v)| (k.to_string(), v.to_string()))
        })
        .collect();
    let argv = crate::shell::split_words(line)
        .filter(|w| !w.is_empty() && !crate::shell::needs_shell(line))
        .unwrap_or_else(|| vec!["sh".into(), "-c".into(), cmd.into()]);
    let out_path = crate::paths::data_dir()
        .join("verify")
        .join(format!("{session}-{}.out", std::process::id()));
    if let Some(d) = out_path.parent() {
        let _ = crate::paths::create_private_dir(d);
    }
    // The output goes to a file, not a pipe: nobody reads while we wait.
    let Ok(out) = std::fs::File::create(&out_path) else {
        return Ran::Unknown(format!("`{cmd}`: could not write its output"));
    };
    let Ok(err) = out.try_clone() else {
        return Ran::Unknown(format!("`{cmd}`: could not write its output"));
    };
    let mut c = Command::new(hk);
    c.args(["run", "--session", session, "--"])
        .args(&argv)
        .current_dir(root)
        .env("NO_COLOR", "1")
        .env("CI", "1")
        .envs(env.iter().map(|(k, v)| (k, v)))
        .envs(assigned.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err);
    // So a timeout also stops the test runner's children.
    crate::proc::own_group(&mut c);
    let mut child = match c.spawn() {
        Ok(ch) => ch,
        Err(e) => return Ran::Unknown(format!("`{cmd}`: {e}")),
    };
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                crate::proc::kill_group(&mut child);
                break None;
            }
        }
    };
    let text = std::fs::read_to_string(&out_path).unwrap_or_default();
    let _ = std::fs::remove_file(&out_path);
    match status {
        None => Ran::Unknown(format!("`{cmd}` was still running at the time limit")),
        Some(s) if s.success() => Ran::Pass(tests_run(&text)),
        // 127: `hk run` could not start the program. Not a test failure.
        Some(s) if s.code() == Some(127) => Ran::Unknown(format!("`{cmd}` could not be started")),
        Some(s) => match s.code().and_then(|c| no_verdict(&argv, c, &text)) {
            Some(why) => Ran::Unknown(format!("`{cmd}` {why} (exit {})", s.code().unwrap_or(0))),
            // 2 and 4: stopped while collecting, before any test.
            None => match (is_pytest(&argv) && matches!(s.code(), Some(2 | 4)))
                .then(|| crate::pyenv::missing(root, &text))
            {
                Some(Some(lacks)) => Ran::Unknown(format!(
                    "`{cmd}`: its Python lacks `{lacks}`, which the project declares; install the \
                     dependencies, or set `verify.commands` in .claude/hk.toml"
                )),
                _ => Ran::Fail(s.code().unwrap_or(1), text.trim_end().to_string()),
            },
        },
    }
}

/// What a check runs, and what it leaves out.
struct Work {
    cmds: Vec<String>,
    /// How many of `cmds`, from the first, are tests (or commands the user
    /// chose); the rest only prove that the files compile.
    tests: usize,
    /// What to say about files and languages nothing tested.
    note: Option<String>,
}

/// The commands to run: `verify.commands`, else the tests of `hk affected`
/// plus, for changed files no test covers, a command that proves they
/// compile. With `verify.commands` nothing is noted: the user said what
/// checks the project.
fn work(root: &Path, cfg: &Config, changes: &Changes) -> Work {
    if !cfg.verify.commands.is_empty() {
        return Work {
            cmds: cfg.verify.commands.clone(),
            tests: cfg.verify.commands.len(),
            note: None,
        };
    }
    let plan = crate::affected::plan(root, changes);
    let note = notes(&plan);
    let tests = plan.tests.len();
    let mut cmds = plan.tests;
    cmds.extend(plan.checks);
    Work { cmds, tests, note }
}

/// The notice for changed source files that no test covers, and for the
/// languages skipped. Passing with nothing said would read as "tested".
fn notes(plan: &crate::affected::Plan) -> Option<String> {
    let list = |files: &[String]| {
        let mut names: Vec<&str> = files.iter().take(5).map(String::as_str).collect();
        let extra = format!("+{} more", files.len().saturating_sub(5));
        if files.len() > 5 {
            names.push(&extra);
        }
        names.join(", ")
    };
    let mut lines = Vec::new();
    for (files, what) in [
        (&plan.whole, "the whole suite of their project ran"),
        (&plan.untested, "only checked that they compile"),
        (&plan.unchecked, "nothing checked them"),
    ] {
        if !files.is_empty() {
            lines.push(format!("hk verify: no test covers {}; {what}", list(files)));
        }
    }
    lines.extend(plan.skipped.iter().map(|s| format!("hk verify: {s}")));
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// The last line of a failure send-back (`verify.lesson`).
const LESSON: &str = "If the cause is a rule no file in the repository states, add it to the project's instructions as a requirement a change must meet.";

/// A failed command with its exit code and compacted output, and whether it
/// is a `verify.also` check rather than a test command.
type Failure = (String, i32, String, bool);

/// What running the commands of a check found.
#[derive(Default)]
struct Found {
    failure: Option<Failure>,
    /// Commands whose result is not known, and why.
    unknown: Vec<String>,
    /// Test commands that passed after running at least one test, or whose
    /// output does not say how many they ran.
    tested: usize,
    /// Test commands that exited 0 without running any test.
    empty: Vec<String>,
    /// Tests that ran, while every test command says how many.
    count: Option<u64>,
}

impl Found {
    /// Why this is not a pass although nothing failed: the test commands ran
    /// no test at all. A crate without tests beside one whose tests ran is
    /// said, not held against the check.
    fn untested(&self) -> Option<String> {
        (self.tested == 0 && !self.empty.is_empty())
            .then(|| format!("`{}` ran no tests", self.empty.join("`, `")))
    }
}

/// Run the commands in order, stopping at the first failure, then, if none
/// failed, the `verify.also` checks (without `env`). The first `tests` of
/// `cmds` are the ones that count as tests. All share one time budget.
fn run_all(
    hk: &Path,
    (cmds, tests): (&[String], usize),
    root: &Path,
    session: &str,
    cfg: &Config,
    env: &[(String, String)],
) -> Found {
    let deadline = Instant::now() + Duration::from_secs(cfg.verify.timeout_secs);
    let mut found = Found {
        count: (tests > 0).then_some(0),
        ..Found::default()
    };
    for (i, cmd) in cmds.iter().enumerate() {
        match run_one(hk, cmd, root, session, deadline, env) {
            Ran::Pass(Some(0)) if i < tests => found.empty.push(cmd.clone()),
            Ran::Pass(n) if i < tests => {
                found.tested += 1;
                found.count = found.count.zip(n).map(|(all, n)| all + n);
            }
            Ran::Pass(_) => {}
            Ran::Unknown(why) => found.unknown.push(why),
            Ran::Fail(code, text) => {
                found.failure = Some((cmd.clone(), code, text, false));
                return found;
            }
        }
    }
    for cmd in &cfg.verify.also {
        match also_verdict(run_one(hk, cmd, root, session, deadline, &[]), cmd) {
            Ran::Pass(_) => {}
            Ran::Unknown(why) => found.unknown.push(why),
            Ran::Fail(code, text) => {
                found.failure = Some((cmd.clone(), code, text, true));
                return found;
            }
        }
    }
    found
}

/// Everything that decides what a check runs, for the fingerprint.
fn all_commands(cmds: &[String], cfg: &Config) -> Vec<String> {
    let mut all = cmds.to_vec();
    all.extend(cfg.verify.also.iter().cloned());
    all
}

fn tally_file() -> PathBuf {
    crate::paths::data_dir().join("verify").join("tally.txt")
}

/// One line per Stop-time check: `<unix time> <outcome>`.
fn tally(outcome: &str) {
    use std::io::Write;
    let f = tally_file();
    if let Some(d) = f.parent() {
        let _ = crate::paths::create_private_dir(d);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(f)
    {
        let _ = writeln!(f, "{} {outcome}", crate::paths::now());
    }
}

/// `hk verify --stats`: what the Stop-time checks found so far. The number
/// that matters is `sent back`: turns that would have ended on failing tests.
pub fn stats() -> String {
    let text = std::fs::read_to_string(tally_file()).unwrap_or_default();
    let count = |k: &str| {
        text.lines()
            .filter(|l| l.ends_with(&format!(" {k}")))
            .count()
    };
    let (pass, untested, back, gave, unchecked, uncovered) = (
        count("pass"),
        count("untested"),
        count("sent-back"),
        count("gave-up"),
        count("unchecked"),
        count("uncovered"),
    );
    let total = pass + untested + back + gave + unchecked + uncovered;
    if total == 0 {
        return "No Stop-time checks recorded yet.".into();
    }
    format!(
        "Stop-time checks: {total}\n  passed:      {pass}\n  untested:    {untested}  (passed, but no test covers some changed file)\n  sent back:   {back}  (a turn that would have ended on failing tests)\n  gave up:     {gave}  (still failing after `verify.max_blocks`)\n  not checked: {unchecked}  (could not start, or ran past `verify.timeout_secs`)\n  uncovered:   {uncovered}  (tests passed, but no test executes some changed lines; `verify.coverage`)"
    )
}

/// What a check asked for by hand, or by another program, found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Passed,
    Failed,
    /// Nothing tested it: no change, no test, only compiled, or a command
    /// that could not run. A caller must not read it as a pass.
    NotChecked,
}

/// The result of [`check`]. `hk verdict` prints it as one object, which is
/// what other programs read: its keys only ever grow, and `hk_verdict` changes
/// if one ever means something else.
#[derive(Debug)]
pub struct Verdict {
    pub answer: Answer,
    /// Tests that ran, on a pass whose commands all say how many.
    pub tests: Option<u64>,
    pub commands: Vec<String>,
    /// Why it was not checked, or the output of what failed.
    pub text: String,
    /// Which state of the files a session's last Stop judged.
    pub tree: Option<u64>,
}

impl Verdict {
    fn not_checked(commands: Vec<String>, why: impl Into<String>) -> Self {
        Verdict {
            answer: Answer::NotChecked,
            tests: None,
            commands,
            text: why.into(),
            tree: None,
        }
    }

    /// The exit code: 0 passed, 1 failed, 2 not checked.
    pub fn code(&self) -> i32 {
        match self.answer {
            Answer::Passed => 0,
            Answer::Failed => 1,
            Answer::NotChecked => 2,
        }
    }

    pub fn json(&self) -> Value {
        json!({
            "hk_verdict": 1,
            "verdict": match self.answer {
                Answer::Passed => "passed",
                Answer::Failed => "failed",
                Answer::NotChecked => "not_checked",
            },
            "tests": self.tests,
            "commands": self.commands,
            "text": self.text,
            // As text: JSON numbers lose digits past 2^53.
            "tree": self.tree.map(|t| t.to_string()),
        })
    }
}

/// `hk verify` and `hk verdict`: run the check now, whatever
/// `verify.enabled` says and whether or not this tree was checked before.
/// `run` is the caller's own command, judged like any test command and
/// whatever changed. `say` gets each line worth showing as it is known.
pub fn check(
    root: &Path,
    cfg: &Config,
    hk: &Path,
    base: Option<&str>,
    run: Option<&str>,
    say: &mut dyn FnMut(&str),
) -> Verdict {
    let (Work { cmds, tests, note }, also) = match run {
        Some(cmd) => {
            let work = Work {
                cmds: vec![cmd.to_string()],
                tests: 1,
                note: None,
            };
            (work, false)
        }
        None => {
            let (changes, what) = match crate::base::by_hand(root, base) {
                Ok(v) => v,
                Err(e) => return Verdict::not_checked(Vec::new(), e),
            };
            if changes.is_empty() {
                return Verdict::not_checked(Vec::new(), format!("no changed files ({what})."));
            }
            say(&format!(
                "Checking {what} ({} file(s)).",
                changes.all().len()
            ));
            (work(root, cfg, &changes), !cfg.verify.also.is_empty())
        }
    };
    if let Some(n) = &note {
        say(n);
    }
    if cmds.is_empty() && !also {
        let why = "no command checks the changed files (set `verify.commands`).";
        return Verdict::not_checked(cmds, why);
    }
    let mut cfg = cfg.clone();
    if !also {
        cfg.verify.also.clear();
    }
    let found = run_all(hk, (&cmds, tests), root, "manual", &cfg, &[]);
    let commands = all_commands(&cmds, &cfg);
    if let Some((cmd, _, text, _)) = found.failure {
        return Verdict {
            answer: Answer::Failed,
            tests: None,
            commands,
            text: format!("$ {cmd}\n{text}"),
            tree: None,
        };
    }
    let mut why = found.unknown.clone();
    why.extend(found.untested().map(|w| format!("{w}.")));
    if !why.is_empty() {
        return Verdict::not_checked(commands, why.join("\nnot checked: "));
    }
    say(&format!("✓ {}", commands.join(" && ")));
    for cmd in &found.empty {
        say(&format!("`{cmd}` ran no tests."));
    }
    if tests == 0 && !also {
        return Verdict::not_checked(commands, "the files compile, but no test ran.");
    }
    Verdict {
        answer: Answer::Passed,
        tests: found.count,
        commands,
        text: note.unwrap_or_default(),
        tree: None,
    }
}

/// `hk verdict --last --session ID`: how the last Stop of a session was judged,
/// without running anything, for whoever decides what comes after the turn.
pub fn last(root: &Path, session: &str, cfg: &Config) -> Verdict {
    // What an earlier Stop found is no news once nobody checks any more.
    if !cfg.verify.enabled {
        return Verdict::not_checked(Vec::new(), "the check is off.");
    }
    let failing = || {
        std::fs::read_to_string(project_file(root))
            .ok()
            .and_then(|s| s.split_once('\n').map(|(_, cmd)| cmd.to_string()))
    };
    let judged = load(session);
    let tree = judged.as_ref().map(|s| s.fingerprint);
    let (answer, text) = match judged {
        None => (Answer::NotChecked, "no check of this session yet."),
        Some(s) if s.unchecked => (Answer::NotChecked, "nothing tested the last turn."),
        Some(s) if s.uncovered => (Answer::Passed, "some changed lines are not covered."),
        Some(s) if s.passed => (Answer::Passed, ""),
        // The change that failed is gone, so that stop had nothing to judge.
        Some(_) if crate::base::since(root, session).is_empty() => {
            (Answer::NotChecked, "what failed was undone.")
        }
        Some(_) => (
            Answer::Failed,
            "the tests still failed when the turn ended.",
        ),
    };
    let commands = match answer {
        Answer::Failed => failing().into_iter().collect(),
        _ => Vec::new(),
    };
    Verdict {
        answer,
        tests: None,
        commands,
        text: text.into(),
        tree,
    }
}

/// [`check`] as a person reads it. Returns the exit code.
pub fn run_now(root: &Path, cfg: &Config, hk: &Path, base: Option<&str>) -> i32 {
    let v = check(root, cfg, hk, base, None, &mut |line| println!("{line}"));
    match v.answer {
        Answer::Passed => {}
        Answer::Failed => println!("{}", v.text),
        Answer::NotChecked => println!("not checked: {}", v.text),
    }
    v.code()
}

/// Whether `out`, what [`stop`] just returned, says the tree is failing: it
/// sent the stop back, gave up, or named a failure it already knew. A pass,
/// an untested note and a check that could not run are not failures.
pub fn failing(session: &str, out: &Value) -> bool {
    out.as_object().is_some_and(|o| !o.is_empty()) && load(session).is_some_and(|s| !s.passed)
}

/// The Stop hook's verification step. Returns the JSON to print, if any.
pub fn stop(root: &Path, session: &str, cfg: &Config, hk: &Path) -> Option<Value> {
    if !cfg.verify.enabled {
        return None;
    }
    let changes = crate::base::since(root, session);
    if changes.is_empty() {
        return None;
    }
    let files = changes.files.clone();
    let Work {
        mut cmds,
        note,
        tests,
    } = work(root, cfg, &changes);
    if cmds.is_empty() && note.is_none() && cfg.verify.also.is_empty() {
        return None;
    }
    // Opt-in: measure which changed lines the tests execute. Anything that
    // stops it from working leaves the commands as they are.
    let cov = if cfg.verify.coverage && cfg.verify.commands.is_empty() {
        crate::coverage::prepare(root, &cmds, &files, session)
    } else {
        None
    };
    if let Some(c) = &cov {
        cmds = c.cmds.clone();
    }
    let fp = fingerprint(&changes.all(), &all_commands(&cmds, cfg));
    let last = load(session).unwrap_or_default();
    if last.fingerprint == fp {
        // Judged already. A failure Claude did not act on is the user's to
        // see, not a reason to send the same stop back again.
        if last.passed {
            return None;
        }
        if last.uncovered {
            save(session, &State { blocks: 0, ..last });
            return Some(json!({
                "systemMessage": "hk verify: no test executes some of this turn's changed lines (see the last stop)."
            }));
        }
        // The turn ends here, so the next one starts its own count.
        save(session, &State { blocks: 0, ..last });
        let what = if cfg.verify.also.is_empty() {
            "tests"
        } else {
            "checks"
        };
        return Some(
            json!({ "systemMessage": format!("hk verify: the {what} of this turn's changes still fail.") }),
        );
    }

    let env = cov.as_ref().map(|c| c.env()).unwrap_or_default();
    let found = run_all(hk, (&cmds, tests), root, session, cfg, &env);
    let untested = found.untested();
    let Found {
        failure,
        mut unknown,
        empty,
        ..
    } = found;
    // Tests ran, but not for all of it: said like any file no test covers.
    let note = if untested.is_none() && !empty.is_empty() {
        let ran_none = format!("hk verify: `{}` ran no tests", empty.join("`, `"));
        Some(note.map_or(ran_none.clone(), |n| format!("{n}\n{ran_none}")))
    } else {
        note
    };
    unknown.extend(untested);
    // Formatters and test runners may have touched files: judge what is
    // there now, so the next stop does not run the same check again.
    let fp = fingerprint(
        &crate::base::since(root, session).all(),
        &all_commands(&cmds, cfg),
    );
    let Some((cmd, code, text, is_also)) = failure else {
        let missed = match (&cov, unknown.is_empty()) {
            (Some(c), true) => crate::coverage::uncovered(root, &files, c),
            _ => None,
        }
        .filter(|m| !m.is_empty());
        if let Some(c) = &cov {
            c.clean();
        }
        if let Some(missed) = missed {
            remember(root, None);
            return Some(uncovered_stop(session, fp, &last, cfg, &missed));
        }
        save(
            session,
            &State {
                fingerprint: fp,
                passed: true,
                uncovered: false,
                // Only compiled, or in no language hk can test: no test ran.
                unchecked: !unknown.is_empty() || (tests == 0 && cfg.verify.also.is_empty()),
                blocks: 0,
            },
        );
        if unknown.is_empty() {
            remember(root, None);
            crate::base::passed(root, session);
            tally(if note.is_some() { "untested" } else { "pass" });
            return note.map(|n| json!({ "systemMessage": n }));
        }
        tally("unchecked");
        return Some(json!({
            "systemMessage": format!("hk verify: not checked: {}", unknown.join("; "))
        }));
    };
    if let Some(c) = &cov {
        c.clean();
    }
    remember(root, Some(&cmd));
    let blocks = last.blocks + 1;
    let give_up = blocks > cfg.verify.max_blocks;
    save(
        session,
        &State {
            fingerprint: fp,
            passed: false,
            uncovered: false,
            unchecked: false,
            blocks: if give_up { 0 } else { blocks },
        },
    );
    tally(if give_up { "gave-up" } else { "sent-back" });
    if give_up {
        return Some(json!({
            "systemMessage": format!(
                "hk verify: `{cmd}` still fails (exit {code}) after {} attempt(s); letting the turn end.",
                cfg.verify.max_blocks
            )
        }));
    }
    let what = if is_also {
        "a check configured in `verify.also` fails after this turn's changes. Fix the cause, or \
         say plainly why it cannot pass yet; do not weaken the check to get past this."
    } else {
        "the tests covering this turn's changes fail. Fix the cause, or say \
         plainly why they cannot pass yet; do not weaken or skip a test to get past this."
    };
    // Only here: a failed check is the moment its cause is known, and a
    // requirement is acted on where a note is not.
    let lesson = if cfg.verify.lesson {
        format!("\n{LESSON}")
    } else {
        String::new()
    };
    Some(json!({
        "decision": "block",
        "reason": format!("hk verify: {what}\n$ {cmd}\n{text}{lesson}"),
    }))
}

/// The tests passed but ran none of `missed`: sent back like a failure, with
/// the same bound on how often, and judged once like any other tree.
fn uncovered_stop(
    session: &str,
    fp: u64,
    last: &State,
    cfg: &Config,
    missed: &crate::coverage::Lines,
) -> Value {
    let blocks = last.blocks + 1;
    let give_up = blocks > cfg.verify.max_blocks;
    save(
        session,
        &State {
            fingerprint: fp,
            passed: false,
            uncovered: true,
            unchecked: false,
            blocks: if give_up { 0 } else { blocks },
        },
    );
    tally("uncovered");
    let lines = crate::coverage::describe(missed);
    if give_up {
        return json!({
            "systemMessage": format!(
                "hk verify: the tests pass, but no test executes these changed lines: {lines}. Letting the turn end."
            )
        });
    }
    json!({
        "decision": "block",
        "reason": format!(
            "hk verify: the tests pass, but no test executes these changed lines: {lines}. \
             Add a test that covers them, or say why they need none."
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_follows_content_and_commands() {
        let dir = std::env::temp_dir().join(format!("hk-verify-fp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.txt");
        std::fs::write(&f, "one").unwrap();
        let cmds = vec!["t".to_string()];
        let a = fingerprint(std::slice::from_ref(&f), &cmds);
        assert_eq!(a, fingerprint(std::slice::from_ref(&f), &cmds));
        assert_ne!(a, fingerprint(std::slice::from_ref(&f), &["u".to_string()]));
        std::fs::write(&f, "longer").unwrap();
        assert_ne!(a, fingerprint(&[f], &cmds));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn also_fails_only_on_exit_one() {
        assert!(matches!(
            also_verdict(Ran::Pass(None), "c"),
            Ran::Pass(None)
        ));
        assert!(matches!(
            also_verdict(Ran::Fail(1, "out".into()), "c"),
            Ran::Fail(1, t) if t == "out"
        ));
        for code in [2, 3, 126, 255] {
            assert!(
                matches!(also_verdict(Ran::Fail(code, "x".into()), "c"), Ran::Unknown(w) if w.contains(&format!("exit {code}")))
            );
        }
        assert!(matches!(
            also_verdict(Ran::Unknown("u".into()), "c"),
            Ran::Unknown(w) if w == "u"
        ));
    }

    #[test]
    fn counts_the_tests_a_passing_run_says_it_ran() {
        for (out, want) in [
            ("✓ 0 passed\n[hk] filter=cargo_test exit=0", Some(0)),
            ("✓ 12 passed, 1 ignored", Some(12)),
            // Unit tests, then doc-tests, as cargo prints them.
            (
                "test result: ok. 3 passed; 0 failed\ntest result: ok. 0 passed; 0 failed",
                Some(3),
            ),
            ("?   \tx\t[no test files]", Some(0)),
            ("ok  \tx\t0.003s [no tests to run]", Some(0)),
            ("?   \tx\t[no test files]\nok  \tx/y\t0.003s", None),
            ("✓ 1 package(s) ok", None),
            ("TAP version 13\n1..0\n# tests 0\n# pass 0", Some(0)),
            ("ℹ tests 4\nℹ pass 4", Some(4)),
            ("No tests found, exiting with code 0", Some(0)),
            ("No test files found, exiting with code 0", Some(0)),
            (
                "running 0 tests from ./m_test.ts\n\nok | 0 passed | 0 failed (2ms)",
                Some(0),
            ),
            ("ok | 2 passed | 0 failed (3ms)", Some(2)),
            (" 2 pass\n 0 fail\nRan 2 tests across 1 file.", Some(2)),
            ("..  [100%]\n2 passed in 0.01s", Some(2)),
            ("==== 3 passed, 1 skipped in 0.02s ====", Some(3)),
            // Every test skipped: nothing was tested either.
            ("s  [100%]\n1 skipped in 0.00s", Some(0)),
            ("Tests:       1 skipped, 1 total", Some(0)),
            ("# tests 1\n# pass 0\n# skipped 1", Some(0)),
            (" 0 pass\n 1 skip\n 0 fail", Some(0)),
            ("  - b\n\n  0 passing (1ms)\n  1 pending", Some(0)),
            ("Running 1 test using 1 worker\n°\n  1 skipped", Some(0)),
            // What a test is called says nothing of the run.
            (
                "✓ ignores skipped rows\n✓ shows 0 passed\n\n  2 passing (2ms)",
                Some(2),
            ),
            ("✓ ignores skipped rows\n✓ shows 0 passed", None),
            // Someone's own script: hk cannot tell, and does not guess.
            ("all good", None),
            ("", None),
        ] {
            assert_eq!(tests_run(out), want, "{out}");
        }
    }

    #[test]
    fn a_run_without_any_test_is_not_a_pass() {
        let found = |tested, empty: &[&str]| Found {
            tested,
            empty: empty.iter().map(|s| s.to_string()).collect(),
            ..Found::default()
        };
        assert_eq!(
            found(0, &["cargo test -p a"]).untested().as_deref(),
            Some("`cargo test -p a` ran no tests")
        );
        assert_eq!(found(1, &["cargo test -p a"]).untested(), None);
        // Only compiled, or only `verify.also`: said elsewhere.
        assert_eq!(found(0, &[]).untested(), None);
    }

    #[test]
    fn finding_no_test_is_not_a_failure() {
        let argv = |s: &str| crate::shell::split_words(s).unwrap();
        for c in ["pytest tests/a.py", "python3 -m pytest", "uv run pytest -q"] {
            assert_eq!(no_verdict(&argv(c), 5, ""), Some("ran no tests"), "{c}");
            // 1 is a failed test; 2 and 4 may be a changed module that no
            // longer imports; 3 is pytest itself failing.
            for code in [1, 2, 3, 4] {
                assert_eq!(no_verdict(&argv(c), code, ""), None, "{c} {code}");
            }
        }
        assert_eq!(no_verdict(&argv("cargo test"), 5, ""), None);
        assert_eq!(no_verdict(&argv("sh check.sh"), 5, ""), None);
        let jest = "No tests found, exiting with code 1\nRun with `--passWithNoTests`";
        for (c, out) in [
            ("deno test -A", "error: No test modules found"),
            (
                "bun test",
                "bun test v1\nerror: 0 test files matching **{.test",
            ),
            ("npx jest", jest),
            ("vitest run", "No test files found, exiting with code 1"),
            (
                "npx ng test --no-watch",
                "Error: No tests found matching the following patterns:",
            ),
            ("npx mocha", "Error: No test files found: \"test\""),
            ("playwright test", "Error: No tests found"),
        ] {
            assert_eq!(no_verdict(&argv(c), 1, out), Some("ran no tests"), "{c}");
            assert_eq!(no_verdict(&argv(c), 1, "1 failed"), None, "{c}");
        }
        // One package had no tests; another may have failed.
        assert_eq!(no_verdict(&argv("pnpm -r run test"), 1, jest), None);
    }

    #[test]
    fn ages_read_naturally() {
        assert_eq!(ago(120), "2 min");
        assert_eq!(ago(7200), "2 h");
        assert_eq!(ago(200_000), "2 d");
    }
}
