//! Local, append-only savings stats. Nothing ever leaves the machine.
//!
//! Each filtered run appends one JSON line to `stats.jsonl`:
//! `{"ts":1700000000,"session":"abc","filter":"cargo_test","raw":12345,"out":40}`
//! where `raw` and `out` are character counts. Tokens are estimated as
//! `chars / 4`. Of a Bash output over [`BASH_OUTPUT_CAP`] only [`PREVIEW`]
//! counts, because Claude Code itself shows no more of it: counting the rest
//! would overstate the savings.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

/// Claude Code's default `BASH_MAX_OUTPUT_LENGTH`.
pub const BASH_OUTPUT_CAP: usize = 30_000;
/// Of a longer output Claude Code keeps a file, and shows this much of it.
pub const PREVIEW: usize = 2_200;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Record {
    pub ts: u64,
    pub session: String,
    pub filter: String,
    pub raw: usize,
    pub out: usize,
    /// Project root (closest `.git` ancestor) the command ran in.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<i32>,
    /// Wall time in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms: Option<u64>,
    /// Empty for an `hk run`; `miss:<reason>` for a Bash output hk did not
    /// wrap (see `hk misses`), `mcp` for a compacted MCP result, `bash` for a
    /// Bash output shortened after it ran.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
    /// The hk that wrote an `mcp` record. Without it, a screenshot's data may
    /// have been counted as text (see [`Record::counts_an_image`]).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ver: String,
    /// The program of a run or of a re-read log, or the MCP tool: the filter
    /// alone does not say whose output it was when it is `generic`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prog: String,
}

/// Append a record from a PostToolUse hook, which has the hook's `input`.
pub fn note_hook(input: &serde_json::Value, filter: &str, kind: &str, raw: usize, out: usize) {
    let text = |k: &str| input.get(k).and_then(|v| v.as_str()).unwrap_or("");
    let rec = Record {
        ts: crate::paths::now(),
        session: text("session_id").to_string(),
        filter: filter.to_string(),
        raw,
        out,
        project: crate::paths::project_name(Path::new(text("cwd"))),
        kind: kind.to_string(),
        ver: env!("CARGO_PKG_VERSION").to_string(),
        ..Record::default()
    };
    let _ = append(&crate::paths::stats_file(), &rec);
}

impl Record {
    /// Before 1.20 hk counted, and cut, the data of a screenshot as if it were
    /// text. A picture costs a fixed, small number of tokens, so what those
    /// records say was saved never was.
    pub fn counts_an_image(&self) -> bool {
        self.kind == "mcp"
            && self.ver.is_empty()
            && ["__computer", "browser_batch", "screenshot"]
                .iter()
                .any(|t| self.filter.contains(t))
    }

    /// A run whose output hk had a hand in: neither a miss nor a re-read.
    pub fn is_run(&self) -> bool {
        !is_miss(self) && self.kind != "reread" && !self.counts_an_image()
    }

    /// Chars that would have reached the context without hk.
    pub fn shown(&self) -> usize {
        if self.raw > BASH_OUTPUT_CAP && self.kind != "mcp" {
            PREVIEW
        } else {
            self.raw.min(BASH_OUTPUT_CAP)
        }
    }

    pub fn saved_chars(&self) -> usize {
        self.shown().saturating_sub(self.out)
    }

    /// Chars hk added: a wrapped output longer than the raw one costs tokens.
    pub fn lost_chars(&self) -> usize {
        self.out.saturating_sub(self.shown())
    }
}

pub fn tokens(chars: usize) -> usize {
    chars / 4
}

pub fn append(path: &Path, rec: &Record) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        crate::paths::create_private_dir(dir)?;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    let mut line = serde_json::to_string(rec).map_err(std::io::Error::other)?;
    line.push('\n');
    f.write_all(line.as_bytes())
}

pub fn load(path: &Path) -> Vec<Record> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Agg {
    pub runs: usize,
    pub raw: usize,
    pub out: usize,
    pub saved: usize,
    pub lost: usize,
}

impl Agg {
    fn add(&mut self, r: &Record) {
        self.runs += 1;
        self.raw += r.shown();
        self.out += r.out;
        self.saved += r.saved_chars();
        self.lost += r.lost_chars();
    }

    /// Saved minus lost, in tokens; negative when hk cost more than it saved.
    pub fn net_tokens(&self) -> i64 {
        tokens(self.saved) as i64 - tokens(self.lost) as i64
    }
}

/// Which records a report covers.
#[derive(Debug, Default)]
pub struct Scope<'a> {
    pub session: Option<&'a str>,
    /// Matches when the record's project ends with this text.
    pub project: Option<&'a str>,
    /// Only records at or after this Unix time (`--since`).
    pub since: Option<u64>,
}

impl Scope<'_> {
    pub fn keeps(&self, r: &Record) -> bool {
        self.keep(r)
    }

    fn keep(&self, r: &Record) -> bool {
        self.session.is_none_or(|s| r.session == s)
            && self.project.is_none_or(|p| r.project.ends_with(p))
            && self.since.is_none_or(|t| r.ts >= t)
    }
}

/// Parse `--since`: a duration back from `now` (`30m`, `12h`, `7d`, `2w`)
/// or a date `YYYY-MM-DD` (midnight UTC). Returns a Unix time.
pub fn parse_since(s: &str, now: u64) -> Option<u64> {
    let s = s.trim();
    if let Some((y, rest)) = s.split_once('-') {
        let (m, d) = rest.split_once('-')?;
        let (y, m, d): (i64, u32, u32) = (y.parse().ok()?, m.parse().ok()?, d.parse().ok()?);
        if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
            return None;
        }
        let days = days_from_civil(y, m, d);
        return u64::try_from(days).ok().map(|d| d * 86_400);
    }
    let unit = s.chars().last()?;
    let n: u64 = s[..s.len() - unit.len_utf8()].parse().ok()?;
    let secs = match unit {
        'm' => 60,
        'h' => 3_600,
        'd' => 86_400,
        'w' => 604_800,
        _ => return None,
    };
    Some(now.saturating_sub(n.checked_mul(secs)?))
}

/// Days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = i64::from((m + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn is_miss(r: &Record) -> bool {
    r.kind.starts_with("miss:")
}

/// Passthrough runs per filter tried, most first. Records written before
/// 1.15 carry no filter and are left out.
fn passthrough_by_filter(recs: &[&Record]) -> Vec<(String, usize)> {
    let mut by: BTreeMap<String, usize> = BTreeMap::new();
    for r in recs {
        if let Some(f) = r.kind.strip_prefix("passthrough:") {
            *by.entry(f.to_string()).or_default() += 1;
        }
    }
    let mut v: Vec<_> = by.into_iter().collect();
    v.sort_by_key(|x| std::cmp::Reverse(x.1));
    v
}

/// Render the `hk stats` report.
pub fn report(records: &[Record], session: Option<&str>) -> String {
    report_scoped(
        records,
        &Scope {
            session,
            project: None,
            since: None,
        },
    )
}

pub fn report_scoped(records: &[Record], scope: &Scope) -> String {
    let recs: Vec<&Record> = records
        .iter()
        .filter(|r| scope.keep(r) && r.is_run())
        .collect();
    if recs.is_empty() {
        return "hk: no stats recorded yet".to_string();
    }
    let mut total = Agg::default();
    let mut by_filter: BTreeMap<String, Agg> = BTreeMap::new();
    let mut by_session: BTreeMap<&str, (u64, Agg)> = BTreeMap::new();
    let mut by_project: BTreeMap<&str, Agg> = BTreeMap::new();
    for r in &recs {
        total.add(r);
        let fname = if r.kind == "mcp" {
            "mcp".to_string()
        } else {
            r.filter.clone()
        };
        by_filter.entry(fname).or_default().add(r);
        let e = by_session
            .entry(&r.session)
            .or_insert((r.ts, Agg::default()));
        e.0 = e.0.max(r.ts);
        e.1.add(r);
        let proj = if r.project.is_empty() {
            "(unknown)"
        } else {
            &r.project
        };
        by_project.entry(proj).or_default().add(r);
    }
    let mut out = Vec::new();
    out.push(format!(
        "Estimated tokens saved: {} over {} run(s) ({} -> {} chars, tokens = chars/4)",
        total.net_tokens(),
        total.runs,
        total.raw,
        total.out
    ));
    if total.lost > 0 {
        out.push(format!(
            "  net of {} tokens lost where the wrapped output was longer than the raw one",
            tokens(total.lost)
        ));
    }
    if total.raw > 0 && total.out < total.raw {
        out.push(format!(
            "  {}% shorter: a share of the output hk shortened or tried to, not of all your tokens",
            (total.raw - total.out) * 100 / total.raw
        ));
    }
    let missed: usize = records
        .iter()
        .filter(|r| scope.keep(r) && is_miss(r))
        .map(Record::shown)
        .sum();
    if missed > 0 {
        out.push(format!(
            "  another {} tokens of large outputs went through untouched (`hk misses`)",
            tokens(missed)
        ));
    }
    let images = records
        .iter()
        .filter(|r| scope.keep(r) && r.counts_an_image())
        .count();
    if images > 0 {
        out.push(format!(
            "  {images} browser result(s) from before 1.23 left out: hk may have counted a screenshot as text"
        ));
    }
    out.push(String::new());
    out.push(format!(
        "{:<16} {:>6} {:>12}",
        "filter", "runs", "tokens saved"
    ));
    let mut filters: Vec<_> = by_filter.into_iter().collect();
    filters.sort_by_key(|f| std::cmp::Reverse(f.1.net_tokens()));
    for (name, a) in filters {
        out.push(format!("{name:<16} {:>6} {:>12}", a.runs, a.net_tokens()));
    }
    let through = passthrough_by_filter(&recs);
    if !through.is_empty() {
        let list: Vec<String> = through.iter().map(|(f, n)| format!("{f} {n}")).collect();
        out.push(format!(
            "passthrough = wrapped but printed unchanged; by filter tried: {}",
            list.join(", ")
        ));
    }
    out.push(String::new());
    out.push(format!(
        "{:<38} {:>6} {:>12}",
        "project (top 10)", "runs", "tokens saved"
    ));
    let mut projects: Vec<_> = by_project.into_iter().collect();
    projects.sort_by_key(|p| std::cmp::Reverse(p.1.net_tokens()));
    for (name, a) in projects.into_iter().take(10) {
        let short = shorten(name, 38);
        out.push(format!("{short:<38} {:>6} {:>12}", a.runs, a.net_tokens()));
    }
    out.push(String::new());
    out.push(format!(
        "{:<38} {:>6} {:>12}",
        "session (latest 10)", "runs", "tokens saved"
    ));
    let mut sessions: Vec<_> = by_session.into_iter().collect();
    sessions.sort_by_key(|s| std::cmp::Reverse(s.1 .0));
    for (name, (_, a)) in sessions.into_iter().take(10) {
        out.push(format!("{name:<38} {:>6} {:>12}", a.runs, a.net_tokens()));
    }
    out.join("\n")
}

/// Keep the end of a long path, which is the part that tells projects apart.
fn shorten(s: &str, n: usize) -> String {
    let len = s.chars().count();
    if len <= n {
        return s.to_string();
    }
    let tail: String = s.chars().skip(len - (n - 1)).collect();
    format!("…{tail}")
}

/// `hk stats --json`: totals per filter, project and session.
pub fn report_json(records: &[Record], scope: &Scope) -> serde_json::Value {
    let mut by: BTreeMap<&str, BTreeMap<String, Agg>> = BTreeMap::new();
    let mut total = Agg::default();
    for r in records.iter().filter(|r| scope.keep(r) && r.is_run()) {
        total.add(r);
        by.entry("filters")
            .or_default()
            .entry(r.filter.clone())
            .or_default()
            .add(r);
        by.entry("projects")
            .or_default()
            .entry(r.project.clone())
            .or_default()
            .add(r);
        by.entry("sessions")
            .or_default()
            .entry(r.session.clone())
            .or_default()
            .add(r);
    }
    let agg = |a: &Agg| serde_json::json!({"runs": a.runs, "raw_chars": a.raw, "out_chars": a.out, "tokens_saved": a.net_tokens(), "tokens_lost": tokens(a.lost)});
    let mut out = serde_json::json!({"total": agg(&total)});
    for (k, m) in by {
        out[k] = m
            .iter()
            .map(|(n, a)| (n.clone(), agg(a)))
            .collect::<serde_json::Map<_, _>>()
            .into();
    }
    out
}

/// `hk misses`: large Bash outputs hk did not wrap, grouped by reason, so
/// the next filter is picked from data.
pub fn misses(records: &[Record], scope: &Scope) -> String {
    let mut by: BTreeMap<(&str, &str), (usize, usize)> = BTreeMap::new();
    for r in records.iter().filter(|r| scope.keep(r) && is_miss(r)) {
        let reason = r.kind.trim_start_matches("miss:");
        let reason = reason.split(':').next().unwrap_or(reason);
        let e = by.entry((reason, &r.filter)).or_default();
        e.0 += 1;
        e.1 += r.shown();
    }
    if by.is_empty() {
        return "hk: no unwrapped large outputs recorded".into();
    }
    let mut rows: Vec<_> = by.into_iter().collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.1 .1));
    let mut out = vec![format!(
        "{:<14} {:<20} {:>6} {:>12}",
        "reason", "program", "runs", "~tokens"
    )];
    for ((reason, prog), (n, chars)) in rows.into_iter().take(30) {
        out.push(format!(
            "{reason:<14} {prog:<20} {n:>6} {:>12}",
            tokens(chars)
        ));
    }
    out.push(String::new());
    out.push("reasons: no-filter = no filter knows the program; shape = redirection, subshell or other pipe; unparsable = heredoc, background or comment; permissions = a filter exists but your rules did not allow the rewrite; watch = long-running mode; mcp = under the limit of `[mcp] max_chars`".into());
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn since_parses_dates_and_durations() {
        assert_eq!(parse_since("1970-01-02", 0), Some(86_400));
        assert_eq!(parse_since("2026-12-10", 0), Some(1_796_860_800));
        assert_eq!(parse_since("7d", 1_000_000), Some(1_000_000 - 7 * 86_400));
        assert_eq!(parse_since("12h", 100_000), Some(100_000 - 12 * 3_600));
        assert_eq!(parse_since("30m", 10), Some(0));
        assert_eq!(parse_since("2w", 2_000_000), Some(2_000_000 - 1_209_600));
        assert_eq!(parse_since("yesterday", 0), None);
        assert_eq!(parse_since("2026-13-01", 0), None);
        assert_eq!(parse_since("5y", 0), None);
    }

    fn rec(session: &str, filter: &str, raw: usize, out: usize) -> Record {
        Record {
            ts: 1,
            session: session.into(),
            filter: filter.into(),
            raw,
            out,
            project: String::new(),
            ..Record::default()
        }
    }

    #[test]
    fn caps_raw_at_bash_limit() {
        assert_eq!(rec("s", "f", 30_000, 0).saved_chars(), BASH_OUTPUT_CAP);
        // Claude Code shows the start of a longer one, and keeps the rest.
        assert_eq!(rec("s", "f", 30_001, 200).saved_chars(), PREVIEW - 200);
        assert_eq!(rec("s", "f", 100_000, 3_000).lost_chars(), 3_000 - PREVIEW);
        let mut mcp = rec("s", "f", 100_000, 0);
        mcp.kind = "mcp".into();
        assert_eq!(mcp.saved_chars(), BASH_OUTPUT_CAP);
        assert_eq!(rec("s", "f", 10, 40).saved_chars(), 0);
        assert_eq!(rec("s", "f", 10, 40).lost_chars(), 30);
    }

    #[test]
    fn report_counts_a_longer_output_as_a_loss() {
        let rs = vec![rec("a", "ruff", 72, 532), rec("a", "pytest", 400, 0)];
        let r = report(&rs, None);
        assert!(
            r.starts_with("Estimated tokens saved: -15 over 2 run(s)"),
            "{r}"
        );
        assert!(r.contains("net of 115 tokens lost"), "{r}");
        let j = report_json(&rs, &Scope::default());
        assert_eq!(j["total"]["tokens_lost"], 115);
        assert_eq!(j["total"]["tokens_saved"], -15);
    }

    #[test]
    fn old_screenshots_and_rereads_are_no_savings() {
        let shot = |ver: &str| Record {
            kind: "mcp".into(),
            ver: ver.into(),
            ..rec("a", "mcp__claude-in-chrome__computer", 28_000, 4_000)
        };
        let reread = Record {
            kind: "reread".into(),
            ..rec("a", "pytest", 0, 0)
        };
        let rs = vec![rec("a", "pytest", 4000, 1000), shot(""), reread];
        let r = report(&rs, None);
        assert!(
            r.starts_with("Estimated tokens saved: 750 over 1 run(s)"),
            "{r}"
        );
        assert!(
            r.contains("75% shorter") && r.contains("1 browser result(s)"),
            "{r}"
        );
        assert_eq!(report_json(&rs, &Scope::default())["total"]["runs"], 1);
        // Counted right since: its text is text.
        let r = report(&[shot("1.23.0")], None);
        assert!(
            r.starts_with("Estimated tokens saved: 6000 over 1 run(s)"),
            "{r}"
        );
    }

    #[test]
    fn report_aggregates() {
        let rs = vec![rec("a", "pytest", 4000, 0), rec("b", "cargo_test", 800, 0)];
        let r = report(&rs, None);
        assert!(r.starts_with("Estimated tokens saved: 1200 over 2 run(s)"));
        assert!(report(&rs, Some("b")).contains("200 over 1 run(s)"));
    }

    #[test]
    fn report_names_the_filter_behind_passthroughs() {
        let mut a = rec("a", "passthrough", 40, 40);
        a.kind = "passthrough:listing".into();
        let mut b = a.clone();
        b.raw = 10;
        let mut c = rec("a", "passthrough", 5, 5);
        c.kind = "passthrough:git".into();
        let old = rec("a", "passthrough", 5, 5);
        let r = report(&[a, b, c, old], None);
        assert!(r.contains("passthrough") && r.contains("4 run(s)"), "{r}");
        assert!(r.contains("by filter tried: listing 2, git 1"), "{r}");
        assert!(!report(&[rec("a", "pytest", 400, 0)], None).contains("filter tried"));
    }

    #[test]
    fn misses_do_not_count_as_savings() {
        let mut m = rec("a", "openspec", 9000, 9000);
        m.kind = "miss:no-filter:openspec".into();
        let rs = vec![rec("a", "pytest", 4000, 0), m];
        assert!(report(&rs, None).contains("over 1 run(s)"));
        let r = misses(&rs, &Scope::default());
        assert!(r.contains("no-filter") && r.contains("openspec"), "{r}");
        let j = report_json(&rs, &Scope::default());
        assert_eq!(j["total"]["runs"], 1);
    }
}
