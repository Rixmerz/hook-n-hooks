//! Learn from re-reads: did a summary hide something the agent needed?
//!
//! A compacted output pays only if the agent does not go back for what it
//! hid. Going back is visible: a Read of a saved log, `hk log`, or a shell
//! command that names a log under hk's logs folder, soon after the summary.
//! Each one is recorded in `stats.jsonl` as `kind = "reread"` against the
//! filter that wrote the log (the filter is the last part of the log's file
//! name).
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

/// The filter whose saved log this tool call reads again, if it does.
pub fn reread_filter(input: &Value) -> Option<String> {
    let tool = input.get("tool_name")?.as_str()?;
    let ti = input.get("tool_input")?;
    let logs = crate::paths::logs_dir();
    let logs = logs.to_string_lossy();
    match tool {
        "Read" => {
            let p = ti.get("file_path")?.as_str()?;
            is_log_path(p, &logs).then(|| filter_of(p)).flatten()
        }
        "Bash" => {
            let cmd = ti.get("command")?.as_str()?;
            if let Some(p) = cmd
                .split_whitespace()
                .map(|w| w.trim_matches(|c| c == '"' || c == '\''))
                .find(|w| is_log_path(w, &logs))
            {
                return filter_of(p);
            }
            if names_hk_log(cmd) {
                // `hk log` without a path reads the session's newest log.
                let session = input.get("session_id").and_then(Value::as_str);
                let newest = crate::logcmd::list(session).into_iter().next()?;
                return filter_of(&newest.to_string_lossy());
            }
            None
        }
        _ => None,
    }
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
    let mut buf = String::new();
    if f.take(bytes).read_to_string(&mut buf).is_err() {
        return Vec::new();
    }
    let body = if start > 0 {
        buf.split_once('\n').map_or("", |(_, rest)| rest)
    } else {
        &buf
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
        assert_eq!(reread_filter(&i).as_deref(), Some("pytest"));
        let i = json!({"tool_name": "Read", "tool_input": {"file_path": "/work/src/main.rs"}});
        assert_eq!(reread_filter(&i), None);
        let i = json!({"tool_name": "Bash", "tool_input": {"command": "sed -n 1,80p /h/.local/share/hk/logs/1-2-s-build.log"}});
        assert_eq!(reread_filter(&i).as_deref(), Some("build"));
        let i = json!({"tool_name": "Bash", "tool_input": {"command": "hk log list"}});
        assert_eq!(reread_filter(&i), None);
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
        let _ = std::fs::remove_dir_all(dir);
    }
}
