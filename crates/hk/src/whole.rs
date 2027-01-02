//! What hk saved of everything a session spent, for `hk stats`.
//!
//! The stats file knows how much shorter hk made the outputs it handled, which
//! says little about the bill: most tokens are the context read again on every
//! call. This module reads the transcripts and puts three things on that scale:
//!
//! - what the shortened outputs saved, when printed and each time they would
//!   have been read again until the next compaction;
//! - what hk's own messages cost, counted the same way;
//! - what the compactions the agent asked for through hk saved, as if without
//!   them the context had grown until Claude Code compacted it. Where it does
//!   so is read from the compactions that it ran by itself; only without any is
//!   it the window. That is a ceiling: some would have been run by hand.
//!
//! Everything is weighted by the published price ratios `compact.rs` uses, in
//! input-token equivalents. Output sizes are characters / 4.

use crate::compact::{parse_iso, window_of, OUT_W, READ_W, SUMMARY_OUT, WRITE_LONG_W, WRITE_W};
use crate::stats::{Record, Scope};
use serde::Deserialize;
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

/// Seconds after hk's record by which the transcript has the tool result.
const MATCH_S: u64 = 30;
/// A compaction this soon after the agent called the `compact` tool is hk's.
const ASKED_S: u64 = 900;
/// Share of the window at which Claude Code would have compacted on its own.
const FULL: f64 = 0.95;
const MAX_THREADS: usize = 8;

#[derive(Deserialize)]
struct Line<'a> {
    #[serde(rename = "type", borrow, default)]
    kind: Cow<'a, str>,
    #[serde(borrow, default)]
    subtype: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    message: Option<Message<'a>>,
    #[serde(default)]
    attachment: Option<Value>,
    #[serde(rename = "compactMetadata", default)]
    compaction: Option<Compaction>,
}

#[derive(Deserialize)]
struct Compaction {
    #[serde(default)]
    trigger: String,
    #[serde(rename = "preTokens", default)]
    before: u64,
}

#[derive(Deserialize)]
struct Message<'a> {
    #[serde(borrow, default)]
    id: Option<Cow<'a, str>>,
    #[serde(default)]
    usage: Option<Usage>,
}

#[derive(Deserialize, Default, Clone, Copy)]
struct Usage {
    #[serde(default)]
    input_tokens: Option<u64>,
    #[serde(default)]
    cache_creation_input_tokens: Option<u64>,
    #[serde(default)]
    cache_read_input_tokens: Option<u64>,
    #[serde(default)]
    output_tokens: Option<u64>,
    #[serde(default)]
    cache_creation: Option<Writes>,
}

#[derive(Deserialize, Default, Clone, Copy)]
struct Writes {
    #[serde(default)]
    ephemeral_1h_input_tokens: Option<u64>,
}

impl Usage {
    fn context(&self) -> u64 {
        self.input_tokens.unwrap_or(0)
            + self.cache_creation_input_tokens.unwrap_or(0)
            + self.cache_read_input_tokens.unwrap_or(0)
    }

    /// Tokens written to the cache, and what they cost.
    fn written(&self) -> (f64, f64) {
        let all = self.cache_creation_input_tokens.unwrap_or(0);
        let long = self
            .cache_creation
            .and_then(|c| c.ephemeral_1h_input_tokens)
            .unwrap_or(0)
            .min(all);
        let cost = WRITE_W * (all - long) as f64 + WRITE_LONG_W * long as f64;
        (all as f64, cost)
    }

    fn weighted(&self) -> f64 {
        let n = |v: Option<u64>| v.unwrap_or(0) as f64;
        n(self.input_tokens)
            + self.written().1
            + READ_W * n(self.cache_read_input_tokens)
            + OUT_W * n(self.output_tokens)
    }
}

/// What one transcript shows, each list in time order.
#[derive(Default)]
struct Scan {
    session: String,
    /// (time, message id, usage): one per call, its last usage.
    calls: Vec<(u64, String, Usage)>,
    results: Vec<u64>,
    compactions: Vec<u64>,
    /// How large the context was when Claude Code compacted it by itself.
    automatic: Vec<u64>,
    asked: Vec<u64>,
    /// (time, characters) of what hk put in the context.
    notes: Vec<(u64, usize)>,
}

fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(text_of).collect::<Vec<_>>().join("\n"),
        Value::Object(o) => o.get("blockingError").map(text_of).unwrap_or_default(),
        _ => String::new(),
    }
}

/// Characters hk put in the context through this attachment.
fn note_chars(a: &Value) -> Option<usize> {
    let kind = a["type"].as_str()?;
    // A hook's plain output reaches Claude only at the start of a session.
    let reaches = match kind {
        "hook_additional_context" | "hook_blocking_error" => true,
        "hook_success" => a["hookEvent"] == "SessionStart",
        _ => false,
    };
    if !reaches {
        return None;
    }
    let text = match a.get("content") {
        Some(c) => text_of(c),
        None => text_of(&a["blockingError"]),
    };
    (text.contains("[hk]") || text.starts_with("hk ")).then(|| text.chars().count())
}

impl Scan {
    fn line(&mut self, line: &str, since: u64) {
        const MARKS: [&str; 4] = [
            "\"usage\"",
            "\"tool_result\"",
            "\"compact_boundary\"",
            "\"hook_",
        ];
        if !MARKS.iter().any(|m| line.contains(m)) {
            return;
        }
        let Ok(l) = serde_json::from_str::<Line>(line) else {
            return;
        };
        let Some(ts) = l.timestamp.as_deref().and_then(parse_iso) else {
            return;
        };
        if ts < since {
            return;
        }
        match &*l.kind {
            "assistant" => {
                let Some(m) = l.message else { return };
                if let (Some(id), Some(u)) = (m.id, m.usage) {
                    // One entry per content block, all with the call's usage.
                    match self.calls.last_mut().filter(|c| c.1 == id) {
                        Some(c) => c.2 = u,
                        None if u.context() > 0 => self.calls.push((ts, id.into_owned(), u)),
                        None => {}
                    }
                }
                if line.contains("hook-n-hooks__compact\"") && line.contains("\"tool_use\"") {
                    self.asked.push(ts);
                }
            }
            "user" => self.results.push(ts),
            "system" if l.subtype.as_deref() == Some("compact_boundary") => {
                self.compactions.push(ts);
                let own = l.compaction.filter(|c| c.trigger == "auto");
                self.automatic
                    .extend(own.map(|c| c.before).filter(|b| *b > 0));
            }
            "attachment" => {
                if let Some(n) = l.attachment.as_ref().and_then(note_chars) {
                    self.notes.push((ts, n));
                }
            }
            _ => {}
        }
    }

    fn file(path: &Path, since: u64) -> Scan {
        let mut s = Scan {
            session: session_of(path),
            ..Scan::default()
        };
        let Ok(f) = std::fs::File::open(path) else {
            return s;
        };
        let mut r = BufReader::with_capacity(1 << 20, f);
        let mut buf = Vec::new();
        while r.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
            if let Ok(l) = std::str::from_utf8(&buf) {
                s.line(l, since);
            }
            buf.clear();
        }
        s
    }

    /// Calls after `t` and before the next compaction.
    fn calls_after(&self, t: u64) -> &[(u64, String, Usage)] {
        let end = self
            .compactions
            .iter()
            .find(|c| **c >= t)
            .copied()
            .unwrap_or(u64::MAX);
        let from = self.calls.partition_point(|c| c.0 < t);
        let to = self.calls.partition_point(|c| c.0 < end).max(from);
        &self.calls[from..to]
    }

    /// What `tokens` more in the context at `t` cost: written once, then read
    /// on every later call until a compaction.
    fn cost(&self, t: u64, tokens: f64) -> f64 {
        let reads = self.calls_after(t).len().saturating_sub(1) as f64;
        tokens * (self.write_price() + READ_W * reads)
    }

    /// What a token written to the cache costs here, on average.
    fn write_price(&self) -> f64 {
        let (tokens, cost) = self
            .calls
            .iter()
            .map(|c| c.2.written())
            .fold((0.0, 0.0), |a, w| (a.0 + w.0, a.1 + w.1));
        if tokens > 0.0 {
            cost / tokens
        } else {
            WRITE_W
        }
    }

    /// Where Claude Code would have compacted: where it did in this session, or
    /// else in the others, `usual`.
    fn full(&self, usual: Option<u64>) -> f64 {
        let peak = self.calls.iter().map(|c| c.2.context()).max().unwrap_or(0);
        let window = window_of(None, peak) as f64 * FULL;
        median(&self.automatic)
            .or(usual)
            .map_or(window, |t| window.min(t as f64))
    }

    /// Net tokens saved by each compaction hk asked for.
    fn compaction_savings(&self, usual: Option<u64>) -> Vec<f64> {
        let full = self.full(usual);
        let price = self.write_price();
        self.compactions
            .iter()
            .filter(|c| self.asked.iter().any(|a| a <= c && *c - a < ASKED_S))
            .filter_map(|&c| {
                let i = self.calls.partition_point(|x| x.0 < c);
                let before = self.calls[..i].last()?.2.context() as f64;
                let after = self.calls_after(c + 1);
                let start = after.first()?.2.context() as f64;
                let dropped = before - start;
                let turns = after
                    .iter()
                    .take_while(|x| x.2.context() as f64 + dropped < full)
                    .count() as f64;
                let cost = |before: f64| READ_W * before + OUT_W * SUMMARY_OUT + price * start;
                // Had the context filled up, Claude Code's own one was due.
                let avoided = if turns < after.len() as f64 {
                    cost(full)
                } else {
                    0.0
                };
                Some(dropped * READ_W * turns + avoided - cost(before))
            })
            .collect()
    }
}

fn median(v: &[u64]) -> Option<u64> {
    let mut v = v.to_vec();
    v.sort_unstable();
    v.get(v.len() / 2).copied()
}

/// `<session>.jsonl`, or a file under `<session>/` for a subagent.
fn session_of(path: &Path) -> String {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned());
    path.ancestors()
        .find(|p| p.ends_with("subagents"))
        .and_then(|p| name(p.parent()?))
        .or_else(|| path.file_stem().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

/// Every transcript under `dir` written to since `since`.
fn transcripts(dir: &Path, since: u64, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        let Ok(t) = e.file_type() else { continue };
        if t.is_dir() {
            transcripts(&p, since, out);
        } else if t.is_file() && p.extension().is_some_and(|x| x == "jsonl") {
            let recent = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                .is_none_or(|d| d.as_secs() >= since);
            if recent {
                out.push(p);
            }
        }
    }
}

fn scan_all(files: &[PathBuf], since: u64) -> Vec<Scan> {
    let n = std::thread::available_parallelism()
        .map_or(1, |n| n.get().div_ceil(2))
        .min(MAX_THREADS);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut scans: Vec<(usize, Scan)> = std::thread::scope(|s| {
        let workers: Vec<_> = (0..n)
            .map(|_| {
                s.spawn(|| {
                    let mut mine = Vec::new();
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(f) = files.get(i) else { break };
                        mine.push((i, Scan::file(f, since)));
                    }
                    mine
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap_or_default())
            .collect()
    });
    scans.sort_by_key(|s| s.0);
    let mut scans: Vec<Scan> = scans.into_iter().map(|s| s.1).collect();
    // A resumed or forked session copies the lines of the one it came from.
    let (mut calls, mut notes, mut cuts) = (HashSet::new(), HashSet::new(), HashSet::new());
    for s in &mut scans {
        s.calls.retain(|c| calls.insert(c.1.clone()));
        s.notes.retain(|n| notes.insert(*n));
        s.compactions.retain(|c| cuts.insert(*c));
        s.calls.sort_by_key(|c| c.0);
        s.compactions.sort_unstable();
        s.results.sort_unstable();
    }
    scans
}

/// All in input-token equivalents.
#[derive(Debug, Default, PartialEq)]
pub struct Whole {
    pub calls: usize,
    pub spent: f64,
    pub cuts: f64,
    pub notes: f64,
    pub compactions: usize,
    pub compacted: f64,
}

/// `None` when no transcript covers the records in `scope`.
pub fn measure(records: &[Record], scope: &Scope) -> Option<Whole> {
    let recs: Vec<&Record> = records.iter().filter(|r| scope.keeps(r)).collect();
    let first = recs.iter().map(|r| r.ts).min()?;
    let since = scope.since.unwrap_or(first);
    let mut files = Vec::new();
    transcripts(
        &crate::prune_sources::claude_dir().join("projects"),
        since,
        &mut files,
    );
    if scope.session.is_some() || scope.project.is_some() {
        let sessions: HashSet<&str> = recs.iter().map(|r| r.session.as_str()).collect();
        files.retain(|f| sessions.contains(session_of(f).as_str()));
    }
    files.sort();
    let w = total(&recs, &scan_all(&files, since));
    (w.calls > 0).then_some(w)
}

fn total(recs: &[&Record], scans: &[Scan]) -> Whole {
    let mut w = Whole::default();
    let mut by_session: BTreeMap<&str, Vec<&Scan>> = BTreeMap::new();
    let automatic: Vec<u64> = scans.iter().flat_map(|s| s.automatic.clone()).collect();
    let usual = median(&automatic);
    for s in scans {
        by_session.entry(&s.session).or_default().push(s);
        w.calls += s.calls.len();
        w.spent += s.calls.iter().map(|c| c.2.weighted()).sum::<f64>();
        w.notes += s
            .notes
            .iter()
            .map(|(t, n)| s.cost(*t, *n as f64 / 4.0))
            .sum::<f64>();
        let saved = s.compaction_savings(usual);
        w.compactions += saved.len();
        w.compacted += saved.iter().sum::<f64>();
    }
    for r in recs.iter().filter(|r| r.is_run()) {
        let tokens = (r.shown() as f64 - r.out as f64) / 4.0;
        // The session or subagent whose next tool result is this one's.
        let at = by_session
            .get(r.session.as_str())
            .into_iter()
            .flatten()
            .filter_map(|s| {
                let i = s.results.partition_point(|t| *t + 1 < r.ts);
                let t = *s.results.get(i)?;
                (t <= r.ts + MATCH_S).then_some((t, *s))
            })
            .min_by_key(|(t, _)| *t);
        w.cuts += match at {
            Some((t, s)) => s.cost(t, tokens),
            None => tokens * WRITE_W,
        };
    }
    w
}

impl Whole {
    pub fn net(&self) -> f64 {
        self.cuts - self.notes + self.compacted
    }

    /// `v` as a share of what would have been spent without hk.
    fn share(&self, v: f64) -> f64 {
        let without = self.spent + self.net();
        if without > 0.0 {
            100.0 * v / without
        } else {
            0.0
        }
    }

    pub fn render(&self) -> String {
        let row =
            |name: &str, v: f64, note: &str| format!("  {name:<30} {:>+6.1}%{note}", self.share(v));
        let mut out = vec![
            format!(
                "Of everything Claude Code spent ({} calls, tokens weighted by price), hk saved:",
                self.calls
            ),
            row("shorter outputs", self.cuts, ""),
            row("hk's own messages", -self.notes, ""),
        ];
        if self.compactions > 0 {
            out.push(row(
                &format!("compactions it asked for ({})", self.compactions),
                self.compacted,
                "  at most: as if without hk only Claude Code had compacted",
            ));
        }
        out.push(row("total", self.net(), ""));
        out.join("\n")
    }

    pub fn json(&self) -> Value {
        let pct = |v: f64| (self.share(v) * 100.0).round() / 100.0;
        json!({
            "calls": self.calls,
            "spent": self.spent.round(),
            "outputs_percent": pct(self.cuts),
            "messages_percent": pct(-self.notes),
            "compactions": self.compactions,
            "compactions_percent_at_most": pct(self.compacted),
            "total_percent": pct(self.net()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: u64) -> String {
        format!("1970-01-01T00:{:02}:{:02}.000Z", s / 60, s % 60)
    }

    fn call(t: u64, id: &str, context: u64) -> String {
        json!({"type": "assistant", "timestamp": at(t), "message": {"id": id, "content": [],
            "usage": {"input_tokens": 0, "cache_read_input_tokens": context,
                      "cache_creation_input_tokens": 0, "output_tokens": 0}}})
        .to_string()
    }

    fn scan(lines: &[String]) -> Scan {
        let mut s = Scan {
            session: "s".into(),
            ..Scan::default()
        };
        lines.iter().for_each(|l| s.line(l, 0));
        s
    }

    fn result(t: u64) -> String {
        json!({"type": "user", "timestamp": at(t),
            "message": {"content": [{"type": "tool_result", "content": "x"}]}})
        .to_string()
    }

    fn compaction(t: u64) -> String {
        json!({"type": "system", "subtype": "compact_boundary", "timestamp": at(t)}).to_string()
    }

    #[test]
    fn a_cut_counts_once_when_written_and_on_every_later_read() {
        let s = scan(&[
            call(1, "a", 1_000),
            result(5),
            call(6, "b", 1_000),
            call(7, "c", 1_000),
            // The same call again, one entry per content block.
            call(7, "c", 1_000),
            compaction(8),
            call(9, "d", 1_000),
        ]);
        assert_eq!(s.calls.len(), 4);
        let r = Record {
            ts: 5,
            session: "s".into(),
            raw: 4_400,
            out: 400,
            ..Record::default()
        };
        let w = total(&[&r], &[s]);
        // 1,000 tokens: written for `b`, read for `c`, gone for `d`.
        assert!((w.cuts - 1_350.0).abs() < 1e-6, "{w:?}");
        assert!((w.spent - 400.0).abs() < 1e-6, "{w:?}");
        assert_eq!(w.compactions, 0, "nobody asked hk for that one");
    }

    #[test]
    fn only_what_hk_put_in_the_context_is_its_cost() {
        let note = |kind: &str, event: &str, content: Value| {
            json!({"type": "attachment", "timestamp": at(2), "attachment":
                {"type": kind, "hookEvent": event, "content": content}})
            .to_string()
        };
        let s = scan(&[
            note("hook_success", "SessionStart", json!("[hk] repo map")),
            note(
                "hook_success",
                "PostToolUse",
                json!("[hk] not shown to Claude"),
            ),
            note(
                "hook_additional_context",
                "PostToolUse",
                json!(["[hk] rules"]),
            ),
            note(
                "hook_additional_context",
                "PostToolUse",
                json!(["another plugin"]),
            ),
            json!({"type": "attachment", "timestamp": at(3), "attachment":
                {"type": "hook_blocking_error", "hookEvent": "Stop",
                 "blockingError": {"blockingError": "hk compact: now"}}})
            .to_string(),
        ]);
        assert_eq!(s.notes, vec![(2, 13), (2, 10), (3, 15)]);
    }

    #[test]
    fn a_compaction_saves_until_the_window_would_have_been_full() {
        let asked = json!({"type": "assistant", "timestamp": at(2), "message": {"id": "a",
            "content": [{"type": "tool_use", "name": "mcp__hook-n-hooks__compact"}],
            "usage": {"cache_read_input_tokens": 150_000}}})
        .to_string();
        let mut lines = vec![asked, compaction(3)];
        for i in 0..10 {
            lines.push(call(4 + i, &format!("c{i}"), 50_000 + 10_000 * i));
        }
        let saved = scan(&lines).compaction_savings(None);
        // 100k fewer tokens on each call until 190k: 50k..80k, four of them.
        // Then Claude Code would have paid for a compaction of its own.
        let cost = |before: f64| 0.1 * before + 15_000.0 + 62_500.0;
        assert_eq!(saved.len(), 1);
        assert!(
            (saved[0] - (4.0 * 10_000.0 + cost(190_000.0) - cost(150_000.0))).abs() < 1e-6,
            "{saved:?}"
        );
    }

    fn automatic(t: u64, before: u64) -> String {
        json!({"type": "system", "subtype": "compact_boundary", "timestamp": at(t),
            "compactMetadata": {"trigger": "auto", "preTokens": before}})
        .to_string()
    }

    #[test]
    fn without_hk_the_context_grows_only_to_where_claude_code_compacts() {
        let mut lines = vec![
            call(1, "peak", 400_000),
            automatic(2, 360_000),
            json!({"type": "assistant", "timestamp": at(3), "message": {"id": "a",
                "content": [{"type": "tool_use", "name": "mcp__hook-n-hooks__compact"}],
                "usage": {"cache_read_input_tokens": 300_000}}})
            .to_string(),
            compaction(4),
        ];
        for i in 0..5 {
            lines.push(call(5 + i, &format!("c{i}"), 100_000 + 50_000 * i));
        }
        let s = scan(&lines);
        assert_eq!(s.automatic, vec![360_000]);
        // 200k fewer on the first two calls, and then an automatic one was due.
        let cost = |before: f64| 0.1 * before + 15_000.0 + 1.25 * 100_000.0;
        let wanted = 2.0 * 20_000.0 + cost(360_000.0) - cost(300_000.0);
        let saved = s.compaction_savings(Some(900_000));
        assert!((saved[0] - wanted).abs() < 1e-6, "{saved:?}, not {wanted}");
        // A session with none of its own goes by the others, up to its window.
        let other = scan(&[call(1, "a", 300_000)]);
        assert_eq!(other.full(Some(360_000)), 360_000.0);
        assert_eq!(other.full(None), 950_000.0);
        assert_eq!(scan(&[call(1, "a", 9_000)]).full(Some(360_000)), 190_000.0);
    }

    #[test]
    fn a_cache_write_for_an_hour_costs_more() {
        let usage = |long: u64| Usage {
            cache_creation_input_tokens: Some(1_000),
            cache_creation: Some(Writes {
                ephemeral_1h_input_tokens: Some(long),
            }),
            ..Usage::default()
        };
        assert_eq!(usage(0).weighted(), 1_250.0);
        assert_eq!(usage(1_000).weighted(), 2_000.0);
        let mut s = scan(&[call(1, "a", 1_000)]);
        assert_eq!(s.write_price(), WRITE_W);
        s.calls[0].2 = usage(500);
        assert_eq!(s.write_price(), 1.625);
    }

    #[test]
    fn a_subagent_belongs_to_its_session() {
        assert_eq!(session_of(Path::new("/p/abc.jsonl")), "abc");
        assert_eq!(
            session_of(Path::new("/p/abc/subagents/agent-1.jsonl")),
            "abc"
        );
        assert_eq!(
            session_of(Path::new("/p/abc/subagents/w/agent-1.jsonl")),
            "abc"
        );
    }
}
