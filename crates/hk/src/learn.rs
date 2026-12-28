//! Learn from re-reads: did a summary hide something the agent needed?
//!
//! A compacted output pays only if the agent does not go back for what it
//! hid. Going back is visible: a Read of a saved log, `hk log`, or a shell
//! command that names a log under hk's logs folder, soon after the summary.
//! Each one is recorded in `stats.jsonl` as `kind = "reread"` against the
//! filter that wrote the log (the filter is the last part of the log's file
//! name). So does running the same `git diff`, `git show` or `git log` again
//! into a file, which gets past the summary without opening the log.
//!
//! `hk rereads` reports, per filter, the compacted runs, the re-reads and a
//! 90% Wilson interval of the re-read rate: a lower bound above
//! [`TIGHT`] says the filter hides too much; many runs and an upper bound
//! under [`ROOM`] say there is room to cut harder.
//!
//! [`scale`] turns the same numbers into a factor on the limits of the next
//! run of that filter in that project. By default it only loosens (more
//! lines, which never hides more); tightening is opt-in (`adapt.tighten`).
//! It reads only the end of `stats.jsonl`, so a large history costs nothing.

use crate::stats::{Record, Scope};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Lower bound of the re-read rate above which a filter is too tight.
pub const TIGHT: f64 = 0.15;
/// Upper bound under which a filter has room to cut harder.
pub const ROOM: f64 = 0.03;
/// Runs needed before any verdict or adaptation.
pub const MIN_RUNS: usize = 8;
/// Runs needed before tightening.
pub const MIN_RUNS_TIGHTEN: usize = 40;
/// Bytes of `stats.jsonl` read by [`scale`] (the most recent records).
const TAIL_BYTES: u64 = 512 * 1024;
/// Records older than this are ignored by [`scale`]: the filters change.
const WINDOW_S: u64 = 30 * 86_400;
/// z for a two-sided 90% interval.
const Z: f64 = 1.645;

/// The filter whose saved log this tool call reads again, if it does, and the
/// program or MCP tool that log is of.
pub fn reread(input: &Value) -> Option<(String, String)> {
    let path = reread_log(input)?;
    let filter = filter_of(&path)?;
    let prog = program_of(&path).unwrap_or_else(|| filter.clone());
    Some((filter, prog))
}

/// The program in the header `hk run` writes at the top of a log.
fn program_of(path: &str) -> Option<String> {
    let mut head = String::new();
    let f = std::fs::File::open(path).ok()?;
    std::io::BufReader::new(f.take(4096))
        .read_to_string(&mut head)
        .ok()?;
    let command = head
        .lines()
        .find_map(|l| l.strip_prefix("[hk] command: "))?;
    let first = command.split_whitespace().next()?;
    Some(crate::filters::program_name(first))
}

fn reread_log(input: &Value) -> Option<String> {
    let tool = input.get("tool_name")?.as_str()?;
    let ti = input.get("tool_input")?;
    let logs = crate::paths::logs_dir();
    let logs = logs.to_string_lossy();
    match tool {
        "Read" => {
            let p = ti.get("file_path")?.as_str()?;
            is_log_path(p, &logs).then(|| p.to_string())
        }
        "Bash" => {
            let cmd = ti.get("command")?.as_str()?;
            if let Some(p) = cmd
                .split_whitespace()
                .map(|w| w.trim_matches(|c| c == '"' || c == '\''))
                .find(|w| is_log_path(w, &logs))
            {
                return Some(p.to_string());
            }
            if names_hk_log(cmd) {
                // `hk log` without a path reads the session's newest log.
                let session = input.get("session_id").and_then(Value::as_str);
                let newest = crate::logcmd::list(session).into_iter().next()?;
                return Some(newest.to_string_lossy().into_owned());
            }
            None
        }
        _ => None,
    }
}

/// The filter whose runs [`rerun_filter`] looks for. Only git's read-only
/// commands: a test run again into a file usually follows a fix.
pub const RERUN_FILTER: &str = "git";
/// A run again later than this is about something else.
const RERUN_WINDOW_S: u64 = 600;

/// The filter whose summary this Bash call gets past by running the command
/// again with its output sent to a file. `runs` holds the session's compacted
/// runs ([`crate::session::note_run`]); the one matched is taken out, so a
/// summary counts as re-read once.
pub fn rerun_filter(command: &str, runs: &Path, now: u64) -> Option<String> {
    if !command.contains("git") || !command.contains('>') {
        return None;
    }
    let text = std::fs::read_to_string(runs).ok()?;
    let again: Vec<Vec<String>> = crate::shell::split_chain(command)?
        .iter()
        .filter_map(|p| crate::shell::sent_to_file(p.text))
        .filter_map(crate::shell::split_words)
        .collect();
    let mut lines: Vec<&str> = text.lines().collect();
    let (at, filter) = lines.iter().enumerate().rev().find_map(|(i, l)| {
        let v: Value = serde_json::from_str(l).ok()?;
        let argv: Vec<String> = serde_json::from_value(v["argv"].clone()).ok()?;
        (now.saturating_sub(v["ts"].as_u64()?) <= RERUN_WINDOW_S
            && again.iter().any(|w| same_git_query(w, &argv)))
        .then(|| Some((i, v["filter"].as_str()?.to_string())))?
    })?;
    lines.remove(at);
    crate::session::write(
        runs,
        &lines.iter().map(|l| format!("{l}\n")).collect::<String>(),
    );
    Some(filter)
}

/// The same git subcommand about the same thing: a revision or path in
/// common, or neither names one. Flags and other paths may differ, since the
/// agent often narrows the command when it asks again.
fn same_git_query(a: &[String], b: &[String]) -> bool {
    fn query(words: &[String]) -> Option<(String, Vec<&str>)> {
        let cmd = crate::filters::Cmd::from_argv(words)?;
        if cmd.program != "git" {
            return None;
        }
        let (sub, _) = crate::filters::git::subcommand(&cmd.args)?;
        let at = words.iter().position(|w| w == sub)?;
        let named = words[at + 1..]
            .iter()
            .map(String::as_str)
            .filter(|w| !w.starts_with('-') && *w != ".")
            .collect();
        Some((sub.to_string(), named))
    }
    let (Some((sa, a)), Some((sb, b))) = (query(a), query(b)) else {
        return false;
    };
    sa == sb
        && matches!(sa.as_str(), "diff" | "show" | "log")
        && ((a.is_empty() && b.is_empty()) || a.iter().any(|w| b.contains(w)))
}

fn is_log_path(p: &str, logs: &str) -> bool {
    p.ends_with(".log") && (p.starts_with(logs) || p.contains("/hk/logs/"))
}

/// `hk log`, `hk log last`, `bin/hk log 1:40`... but not `hk log list/path`,
/// which only name logs.
fn names_hk_log(cmd: &str) -> bool {
    let w: Vec<&str> = cmd.split_whitespace().collect();
    w.windows(2)
        .any(|p| crate::filters::program_name(p[0]) == "hk" && p[1] == "log")
        && !w.iter().any(|x| *x == "list" || *x == "path")
}

/// `<nanos>-<pid>-<session>-<filter>.log` -> `<filter>`.
fn filter_of(path: &str) -> Option<String> {
    let name = Path::new(path).file_name()?.to_str()?;
    let stem = name.strip_suffix(".log")?;
    let f = stem.rsplit('-').next()?;
    (!f.is_empty()).then(|| f.to_string())
}

/// 90% Wilson interval of k successes in n trials.
pub fn wilson(k: usize, n: usize) -> (f64, f64) {
    if n == 0 {
        return (0.0, 1.0);
    }
    let (k, n) = (k as f64, n as f64);
    let p = k / n;
    let d = 1.0 + Z * Z / n;
    let c = (p + Z * Z / (2.0 * n)) / d;
    let h = Z * ((p * (1.0 - p) + Z * Z / (4.0 * n)) / n).sqrt() / d;
    ((c - h).max(0.0), (c + h).min(1.0))
}

/// A compacted run: the agent saw a summary, not the whole output.
fn compacted(r: &Record) -> bool {
    r.kind.is_empty() && r.out < r.raw.min(crate::stats::BASH_OUTPUT_CAP)
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Tally {
    pub runs: usize,
    pub rereads: usize,
    pub saved_chars: usize,
}

impl Tally {
    pub fn interval(&self) -> (f64, f64) {
        wilson(self.rereads.min(self.runs), self.runs)
    }
}

pub fn tally<'a>(records: impl IntoIterator<Item = &'a Record>) -> BTreeMap<String, Tally> {
    let mut out: BTreeMap<String, Tally> = BTreeMap::new();
    for r in records {
        if compacted(r) {
            let t = out.entry(r.filter.clone()).or_default();
            t.runs += 1;
            t.saved_chars += r.saved_chars();
        } else if r.kind == "reread" {
            out.entry(r.filter.clone()).or_default().rereads += 1;
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Unknown,
    TooTight,
    Room,
    Ok,
}

pub fn verdict(t: &Tally) -> Verdict {
    if t.runs < MIN_RUNS {
        return Verdict::Unknown;
    }
    let (lo, hi) = t.interval();
    if lo > TIGHT {
        Verdict::TooTight
    } else if t.runs >= MIN_RUNS_TIGHTEN && hi < ROOM {
        Verdict::Room
    } else {
        Verdict::Ok
    }
}

/// `hk rereads`: one line per filter.
pub fn report(records: &[Record], scope: &Scope) -> String {
    let kept: Vec<&Record> = records.iter().filter(|r| scope.keeps(r)).collect();
    let t = tally(kept);
    if t.is_empty() {
        return "hk rereads: no compacted runs yet".into();
    }
    let mut s = String::from(
        "filter              runs  rereads  rate (90% interval)   saved tokens  verdict\n",
    );
    let mut rows: Vec<_> = t.into_iter().collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.1.runs));
    for (name, t) in rows {
        let (lo, hi) = t.interval();
        let rate = if t.runs > 0 {
            t.rereads as f64 / t.runs as f64
        } else {
            0.0
        };
        let v = match verdict(&t) {
            Verdict::Unknown => "too few runs",
            Verdict::TooTight => "too tight: limits loosen on their own",
            Verdict::Room => "room to cut (adapt.tighten = true)",
            Verdict::Ok => "ok",
        };
        s.push_str(&format!(
            "{name:<18} {:>5}  {:>7}  {:>4.0}% ({:>3.0}-{:>3.0}%)   {:>12}  {v}\n",
            t.runs,
            t.rereads,
            rate * 100.0,
            lo * 100.0,
            hi * 100.0,
            crate::stats::tokens(t.saved_chars),
        ));
    }
    s.push_str(&format!(
        "a re-read is a Read of a saved log or `hk log` after a summary; too tight: lower bound over {:.0}%",
        TIGHT * 100.0
    ));
    s
}

/// The factor for the next run's limits of `filter` in `project`.
pub fn factor(t: &Tally, tighten: bool) -> f64 {
    if t.runs < MIN_RUNS {
        return 1.0;
    }
    let (lo, hi) = t.interval();
    if lo > 2.0 * TIGHT {
        2.0
    } else if lo > TIGHT {
        1.5
    } else if tighten && t.runs >= MIN_RUNS_TIGHTEN && hi < ROOM {
        0.75
    } else {
        1.0
    }
}

/// [`factor`] from the end of `stats_file`, for this project and filter.
pub fn scale(stats_file: &Path, project: &str, filter: &str, tighten: bool, now: u64) -> f64 {
    let recs = tail_records(stats_file, TAIL_BYTES);
    let since = now.saturating_sub(WINDOW_S);
    // Re-reads carry the project of the cwd the agent read from, which is the
    // same project in practice; match on filter for them, on both for runs.
    let t = tally(recs.iter().filter(|r| {
        r.ts >= since && r.filter == filter && (r.kind == "reread" || r.project == project)
    }));
    t.get(filter).map_or(1.0, |t| factor(t, tighten))
}

/// Records in the last `bytes` of a stats file.
pub fn tail_records(path: &Path, bytes: u64) -> Vec<Record> {
    let Ok(mut f) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(bytes);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    // As bytes: the cut may fall inside a character.
    let mut raw = Vec::new();
    if f.take(bytes).read_to_end(&mut raw).is_err() {
        return Vec::new();
    }
    let buf = String::from_utf8_lossy(&raw);
    let body = if start > 0 {
        buf.split_once('\n').map_or("", |(_, rest)| rest)
    } else {
        &*buf
    };
    body.lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// Apply `f` to every limit that bounds how much is shown.
pub fn scaled(limits: &crate::config::Limits, f: f64) -> crate::config::Limits {
    let s = |n: usize| ((n as f64 * f).round() as usize).max(1);
    let mut l = limits.clone();
    l.generic_max_lines = s(l.generic_max_lines);
    l.diff_lines = s(l.diff_lines);
    l.head = s(l.head);
    l.tail = s(l.tail);
    l.max_errors = s(l.max_errors);
    l.stack_lines = s(l.stack_lines);
    l
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(filter: &str, raw: usize, out: usize) -> Record {
        Record {
            ts: 100,
            session: "s".into(),
            filter: filter.into(),
            raw,
            out,
            project: "/p".into(),
            exit: Some(0),
            ms: None,
            kind: String::new(),
            ver: String::new(),
            prog: String::new(),
        }
    }

    fn reread(filter: &str) -> Record {
        Record {
            kind: "reread".into(),
            raw: 0,
            out: 0,
            ..run(filter, 0, 0)
        }
    }

    #[test]
    fn filter_comes_from_the_log_name() {
        assert_eq!(
            filter_of("/x/hk/logs/1700-42-abc-def-cargo_test.log").as_deref(),
            Some("cargo_test")
        );
        assert_eq!(filter_of("/x/notes.txt"), None);
    }

    #[test]
    fn a_read_of_a_saved_log_is_a_reread() {
        let i = json!({"tool_name": "Read", "tool_input": {"file_path": "/home/u/.local/share/hk/logs/1-2-s-pytest.log"}});
        assert_eq!(super::reread(&i).map(|r| r.0).as_deref(), Some("pytest"));
        let i = json!({"tool_name": "Read", "tool_input": {"file_path": "/work/src/main.rs"}});
        assert_eq!(super::reread(&i), None);
        let i = json!({"tool_name": "Bash", "tool_input": {"command": "sed -n 1,80p /h/.local/share/hk/logs/1-2-s-build.log"}});
        assert_eq!(super::reread(&i).map(|r| r.0).as_deref(), Some("build"));
        let i = json!({"tool_name": "Bash", "tool_input": {"command": "hk log list"}});
        assert_eq!(super::reread(&i), None);
    }

    #[test]
    fn a_git_command_run_again_into_a_file_is_a_reread_once() {
        let runs = std::env::temp_dir().join(format!("hk-rerun-{}", std::process::id()));
        let argv = "git diff -U2 main...feat/auth -- . :!tests";
        let words: Vec<&str> = argv.split(' ').collect();
        let line = json!({"ts": 1000, "filter": "git", "argv": words}).to_string();
        let hit = |cmd: &str, now: u64| {
            std::fs::write(&runs, format!("{line}\n")).unwrap();
            rerun_filter(cmd, &runs, now)
        };
        for cmd in [
            "git diff -U2 main...feat/auth -- . :!tests > /tmp/d",
            "cd app && git -C . diff -U1 main...feat/auth -- lib >\"$S/19\"; cat $S/19",
            "for f in a b; do git diff main...feat/auth -- $f >> out.txt; done",
        ] {
            assert_eq!(hit(cmd, 1060).as_deref(), Some("git"), "{cmd}");
        }
        assert_eq!(rerun_filter(argv, &runs, 1060), None);
        assert_eq!(
            rerun_filter("git diff main...feat/auth > d", &runs, 1060),
            None,
            "the run was already counted"
        );
        for cmd in [
            "git diff main...feat/auth",
            "git diff main...feat/auth 2>/dev/null",
            "git diff main...feat/auth > /dev/null",
            "git diff main...feat/auth | grep x > d",
            "git diff main...other > d",
            "git show main...feat/auth > d",
            "echo 'git diff main...feat/auth > d'",
        ] {
            assert_eq!(hit(cmd, 1060), None, "{cmd}");
        }
        assert_eq!(hit("git diff main...feat/auth > d", 2000), None, "too late");
        let _ = std::fs::remove_file(&runs);
    }

    #[test]
    fn wilson_brackets_the_rate() {
        let (lo, hi) = wilson(5, 20);
        assert!(lo < 0.25 && 0.25 < hi && lo > 0.08 && hi < 0.5);
        assert_eq!(wilson(0, 0), (0.0, 1.0));
    }

    #[test]
    fn many_rereads_loosen_and_none_tighten_only_when_asked() {
        let mut rs: Vec<Record> = (0..20).map(|_| run("pytest", 9000, 300)).collect();
        rs.extend((0..8).map(|_| reread("pytest")));
        let t = tally(&rs)["pytest"];
        assert_eq!(verdict(&t), Verdict::TooTight);
        assert!(factor(&t, false) > 1.0);

        let quiet: Vec<Record> = (0..120).map(|_| run("build", 9000, 300)).collect();
        let t = tally(&quiet)["build"];
        assert_eq!(verdict(&t), Verdict::Room);
        assert_eq!(factor(&t, false), 1.0);
        assert_eq!(factor(&t, true), 0.75);
    }

    #[test]
    fn passthroughs_and_few_runs_are_not_judged() {
        let mut p = run("git", 100, 100);
        p.kind = "passthrough:git".into();
        let rs = vec![p, run("lint", 9000, 300), reread("lint")];
        let t = tally(&rs);
        assert!(!t.contains_key("git"));
        assert_eq!(factor(&t["lint"], true), 1.0);
    }

    #[test]
    fn scaling_keeps_every_limit_at_least_one() {
        let l = crate::config::Limits::default();
        let up = scaled(&l, 2.0);
        assert_eq!(up.head, l.head * 2);
        let down = scaled(&l, 0.01);
        assert!(down.head >= 1 && down.stack_lines >= 1);
    }

    #[test]
    fn tail_reads_whole_lines_only() {
        let dir = std::env::temp_dir().join(format!("hk-learn-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("stats.jsonl");
        let line = serde_json::to_string(&run("pytest", 9000, 300)).unwrap();
        std::fs::write(&p, format!("{line}\n").repeat(50)).unwrap();
        let n = tail_records(&p, (line.len() as u64 + 1) * 3 + 5).len();
        assert_eq!(n, 3);
        // A cut in the middle of a character loses that line, not the rest.
        let accented = line.replace("/p", "/ñandú");
        std::fs::write(&p, format!("{accented}\n").repeat(4)).unwrap();
        for extra in 1..accented.len() as u64 {
            let n = tail_records(&p, accented.len() as u64 + 1 + extra).len();
            assert_eq!(n, 1, "{extra}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
