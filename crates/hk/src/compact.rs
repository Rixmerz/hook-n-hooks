//! A conscious compaction (`[compact]`): at a good moment, the agent is told
//! that the context is large and may compact itself, saying what must survive
//! and what to go on with; hk keeps that request and puts it back afterwards.
//!
//! hk cannot run `/compact`. What it does, all from facts and no model:
//!
//! 1. **Measure** at Stop: the context size is the usage of the last assistant
//!    entry in the *end* of the transcript (the last [`TAIL_BYTES`] only, so a
//!    transcript of hundreds of MB costs the same as a small one).
//! 2. **Decide** ([`decide`], pure): level `worth` from 50% of the window or
//!    `compact.worth_tokens`, whichever is lower, and only at a natural break
//!    (this Stop's verify neither sent the stop back nor found failures);
//!    level `pressing` from 80% or `compact.pressing_tokens`, whatever the
//!    tree, but never in a Stop in which verify sent the stop back. At most one
//!    request per level and none within 30 minutes of the last one or of a
//!    compaction hk saw. Never in a stop that already follows a block.
//! 3. **Tell**: with the plugin's module loaded (it registers the `compact`
//!    tool and says so with `hk compact loaded`), the stop is sent back once
//!    with the numbers and the offer; without it, the person gets a
//!    `systemMessage` and nothing blocks.
//! 4. **Keep**: the tool call is `hk compact request`: the agent's `keep` and
//!    `then`, secrets masked and cut, stored per session. `hk compact next`
//!    hands the module the instructions for `/compact` (the agent's `keep`
//!    plus the person's last requests that [`crate::session`] already stores)
//!    once the turn is over, and later the `then` prompt, once.
//! 5. **Put back**: SessionStart after a compaction adds the `keep` text, once,
//!    if it was written within six hours.
//!
//! State is per session under `<data>/session/` (`.compact`, `.request`,
//! `.module`), so `session::prune` deletes it with the rest.

use crate::config::Config;
use serde_json::{json, Value};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// How much of a transcript's end is read for the latest usage.
pub const TAIL_BYTES: u64 = 2 * 1024 * 1024;
const WINDOW: u64 = 200_000;
const WINDOW_1M: u64 = 1_000_000;
const WORTH_PCT: u64 = 50;
const PRESSING_PCT: u64 = 80;
/// No second request, and none after a compaction, within this long.
const COOLDOWN_S: u64 = 30 * 60;
/// A request older than this is neither put back nor continued.
const FRESH_S: u64 = 6 * 3600;
/// What the agent may ask to keep, and its prompt to itself, in characters.
const KEEP_CHARS: usize = 4000;
const THEN_CHARS: usize = 2000;
const WHY_CHARS: usize = 200;
/// The instructions handed to `/compact`.
const INSTRUCTIONS_CHARS: usize = 8000;
/// How long the prompt cache keeps a prefix: 5 minutes, or an hour when the
/// transcript's usage shows 1-hour cache writes.
const TTL_S: u64 = 300;
const TTL_LONG_S: u64 = 3600;
/// Room for the summary request to start before the cache goes cold.
const WARM_MARGIN_S: u64 = 30;
/// What a request costs relative to one input token at the full input price
/// (the published ratios, the same for every model; hk keeps no price list and
/// never states a dollar figure): a cache read, a cache write, an output token.
pub(crate) const READ_W: f64 = 0.1;
pub(crate) const WRITE_W: f64 = 1.25;
/// A cache write that lasts an hour.
pub(crate) const WRITE_LONG_W: f64 = 2.0;
pub(crate) const OUT_W: f64 = 5.0;
/// Assumed size of the summary the compaction writes, in output tokens.
pub(crate) const SUMMARY_OUT: f64 = 3_000.0;
/// Assumed size of the context right after a compaction (the summary, the
/// system prompt and the kept messages), in tokens.
const AFTER_TOKENS: u64 = 20_000;
/// The summary and messages a requested compaction leaves (median of 247). One
/// that Claude Code prepares ahead also keeps the messages since it began.
const KEPT_TOKENS: u64 = 40_000;

// --- what the transcript says ---------------------------------------------

/// The context of an assistant message: input, cache read and cache creation
/// tokens.
pub fn size(usage: &Value) -> u64 {
    [
        "input_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
    ]
    .iter()
    .map(|k| usage.get(k).and_then(Value::as_u64).unwrap_or(0))
    .sum()
}

/// What the end of a transcript shows.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Context {
    /// The size of the last assistant entry that has one.
    pub tokens: u64,
    pub model: Option<String>,
    /// The largest size in the tail.
    pub peak: u64,
    /// When that entry was written (unix seconds), if its timestamp reads.
    pub at: Option<u64>,
    /// How long the prompt cache keeps the prefix, as the cache writes in the
    /// tail say: [`TTL_LONG_S`] after a 1-hour write, else [`TTL_S`].
    pub ttl: u64,
}

/// The last [`TAIL_BYTES`] of `path`, from the first whole line on. Seeks to
/// the end: the file is never read whole.
pub(crate) fn tail(path: &Path) -> Option<Vec<u8>> {
    tail_of(path, TAIL_BYTES)
}

/// [`tail`], of at most `max` bytes.
pub(crate) fn tail_of(path: &Path, max: u64) -> Option<Vec<u8>> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(max);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.take(max).read_to_end(&mut buf).ok()?;
    if start > 0 {
        // The first line was cut in two.
        match buf.iter().position(|b| *b == b'\n') {
            Some(i) => {
                buf.drain(..=i);
            }
            None => buf.clear(),
        }
    }
    Some(buf)
}

/// The context in the lines of `tail`. Entries that are not the main
/// conversation's assistant messages, errors the harness wrote and entries
/// with no usage are skipped.
pub fn context_of(tail: &[u8]) -> Option<Context> {
    let mut out: Option<Context> = None;
    let mut ttl = TTL_S;
    for line in tail.split(|b| *b == b'\n') {
        if !line.windows(7).any(|w| w == b"\"usage\"") {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if v.get("type").and_then(Value::as_str) != Some("assistant")
            || v.get("isSidechain").and_then(Value::as_bool) == Some(true)
            || v.get("isApiErrorMessage").and_then(Value::as_bool) == Some(true)
        {
            continue;
        }
        let message = v.get("message");
        let tokens = message.and_then(|m| m.get("usage")).map(size).unwrap_or(0);
        if tokens == 0 {
            continue;
        }
        let c = out.get_or_insert_with(Context::default);
        c.tokens = tokens;
        c.peak = c.peak.max(tokens);
        c.at = v
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_iso);
        let split = message
            .and_then(|m| m.get("usage"))
            .and_then(|u| u.get("cache_creation"));
        let n = |key: &str| split.and_then(|s| s.get(key)).and_then(Value::as_u64);
        if n("ephemeral_1h_input_tokens").unwrap_or(0) > 0 {
            ttl = TTL_LONG_S;
        } else if n("ephemeral_5m_input_tokens").unwrap_or(0) > 0 {
            ttl = TTL_S;
        }
        c.ttl = ttl;
        c.model = message
            .and_then(|m| m.get("model"))
            .and_then(Value::as_str)
            .map(String::from);
    }
    out
}

pub fn read_context(path: &Path) -> Option<Context> {
    context_of(&tail(path)?)
}

/// The window a session runs in: 1,000,000 when the model id says `[1m]` or
/// the session already showed more than 200,000 tokens (`peak`), else 200,000.
/// A 1M session that has not yet passed 200k and whose model id does not say
/// so reads as a 200k one.
pub fn window_of(model: Option<&str>, peak: u64) -> u64 {
    let named = model.is_some_and(|m| m.to_ascii_lowercase().contains("[1m]"));
    if named || peak > WINDOW {
        WINDOW_1M
    } else {
        WINDOW
    }
}

// --- what it costs ---------------------------------------------------------

/// Whether the prompt cache still holds the context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cache {
    Warm,
    Cold,
    /// The last entry has no readable timestamp.
    Unknown,
}

impl Cache {
    fn word(self) -> &'static str {
        match self {
            Cache::Warm => "warm",
            Cache::Cold => "cold",
            Cache::Unknown => "unknown",
        }
    }
}

/// Warm while the last assistant entry is younger than the TTL minus
/// [`WARM_MARGIN_S`]. Computed from the transcript, never assumed.
pub fn cache_of(c: &Context, now: u64) -> Cache {
    match c.at {
        None => Cache::Unknown,
        Some(at) if now.saturating_sub(at) + WARM_MARGIN_S < c.ttl => Cache::Warm,
        Some(_) => Cache::Cold,
    }
}

/// What a cache write costs at the lifetime the transcript shows.
fn write_price(c: &Context) -> f64 {
    if c.ttl == TTL_LONG_S {
        WRITE_LONG_W
    } else {
        WRITE_W
    }
}

/// What compacting now costs and saves, in input-token equivalents.
#[derive(Debug, Clone, PartialEq)]
pub struct Economics {
    /// The summary request (the context re-read at the cache-read price when
    /// warm, at the full input price when cold), its output, and the new
    /// context written to the cache.
    pub cost: f64,
    /// What each later turn saves by reading `tokens - after` fewer cached
    /// tokens.
    pub per_turn: f64,
    /// The context size after compacting that these numbers assume.
    pub after: u64,
    /// The price of a cache write that these numbers assume.
    pub write: f64,
    /// `cost` as the number of turns of reading this context.
    pub cost_in_turns: f64,
    /// Turns until the saving pays for the cost; `None` when nothing is saved.
    pub payback: Option<u64>,
}

/// Pure arithmetic over the documented weights. `after` is the size after
/// the compaction: measured ([`learned_after`]) or assumed ([`AFTER_TOKENS`]).
/// `write` is what this session pays for a cache write ([`write_price`]).
pub fn economics(tokens: u64, after: u64, warm: bool, write: f64) -> Economics {
    let c = tokens as f64;
    let read = if warm { READ_W } else { 1.0 };
    let cost = c * read + SUMMARY_OUT * OUT_W + after as f64 * write;
    let per_turn = tokens.saturating_sub(after) as f64 * READ_W;
    Economics {
        cost,
        per_turn,
        after,
        write,
        cost_in_turns: cost / (c * READ_W).max(1.0),
        payback: (per_turn > 0.0).then(|| (cost / per_turn).ceil() as u64),
    }
}

/// The one line of facts the agent and the person get.
pub fn numbers(tokens: u64, window: u64, cache: Cache, e: &Economics) -> String {
    let cache = match cache {
        Cache::Warm => "cache warm",
        Cache::Cold => "cache cold",
        Cache::Unknown => "cache state unknown",
    };
    let pays = match e.payback {
        Some(n) => format!("pays for itself after ~{n} more turns"),
        None => "saves nothing per turn".to_string(),
    };
    format!(
        "context {} tokens ({}% of the {} window), {cache}; compacting now costs about as much as {:.1} turns at this size and {pays} (estimate in input-token equivalents: cache read {READ_W}x, cache write {}x, output {OUT_W}x; summary ~{}k tokens, context ~{} after)",
        k(tokens),
        percent(tokens, window),
        k(window),
        e.cost_in_turns,
        e.write,
        SUMMARY_OUT as u64 / 1000,
        k(e.after),
    )
}

// --- the size after a compaction, measured -----------------------------------

/// Measured samples used by [`learned_after`]; fewer means [`AFTER_TOKENS`].
const MIN_AFTER_SAMPLES: usize = 3;
/// The most recent samples kept.
const MAX_AFTER_SAMPLES: usize = 20;

/// The first context size after the last compaction in `tail`, with the
/// compaction entry's uuid: the boundary is a `system` entry with subtype
/// `compact_boundary` (or the user entry flagged `isCompactSummary`), and the
/// size is the first main-conversation assistant usage after it, less what a
/// compaction prepared ahead kept beyond [`KEPT_TOKENS`]: hk weighs one that
/// is asked for, which does not.
pub fn after_of(tail: &[u8]) -> Option<(String, u64)> {
    let mut boundary: Option<String> = None;
    let mut extra = 0;
    let mut found: Option<(String, u64)> = None;
    for line in tail.split(|b| *b == b'\n') {
        let is_boundary = line.windows(16).any(|w| w == b"compact_boundary")
            || line.windows(16).any(|w| w == b"isCompactSummary");
        let has_usage = line.windows(7).any(|w| w == b"\"usage\"");
        if !is_boundary && !(has_usage && boundary.is_some()) {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let compacted = v.get("subtype").and_then(Value::as_str) == Some("compact_boundary")
            || v.get("isCompactSummary").and_then(Value::as_bool) == Some(true);
        if compacted {
            if let Some(m) = v.get("compactMetadata") {
                let kept = m.get("postTokens").and_then(Value::as_u64).unwrap_or(0);
                let ahead = m.get("precomputed").and_then(Value::as_bool) == Some(true);
                extra = if ahead {
                    kept.saturating_sub(KEPT_TOKENS)
                } else {
                    0
                };
            }
            let id = v
                .get("uuid")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if boundary.is_none() || !id.is_empty() {
                boundary = Some(id);
            }
            continue;
        }
        if v.get("type").and_then(Value::as_str) != Some("assistant")
            || v.get("isSidechain").and_then(Value::as_bool) == Some(true)
        {
            continue;
        }
        let tokens = v.pointer("/message/usage").map(size).unwrap_or(0);
        if tokens > 0 {
            if let Some(id) = boundary.take() {
                found = Some((id, tokens.saturating_sub(extra)));
            }
        }
    }
    found
}

fn after_file() -> PathBuf {
    crate::paths::data_dir().join("compact-after.jsonl")
}

fn after_samples() -> Vec<(String, u64)> {
    std::fs::read_to_string(after_file())
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<(String, u64)>(l).ok())
        .collect()
}

/// Record the size after the transcript's last compaction, once per compaction.
pub fn observe_after(transcript: &Path) {
    let Some((id, tokens)) = tail(transcript).as_deref().and_then(after_of) else {
        return;
    };
    let mut rows = after_samples();
    if !id.is_empty() && rows.iter().any(|(i, _)| *i == id) {
        return;
    }
    rows.push((id, tokens));
    let start = rows.len().saturating_sub(MAX_AFTER_SAMPLES);
    let body: String = rows[start..]
        .iter()
        .filter_map(|r| serde_json::to_string(r).ok())
        .map(|l| l + "\n")
        .collect();
    if let Some(dir) = after_file().parent() {
        let _ = crate::paths::create_private_dir(dir);
    }
    let _ = std::fs::write(after_file(), body);
}

/// The median measured context size after a compaction, or [`AFTER_TOKENS`]
/// until [`MIN_AFTER_SAMPLES`] compactions were seen.
pub fn learned_after() -> u64 {
    median_after(
        &after_samples()
            .into_iter()
            .map(|(_, t)| t)
            .collect::<Vec<_>>(),
    )
}

fn median_after(v: &[u64]) -> u64 {
    if v.len() < MIN_AFTER_SAMPLES {
        return AFTER_TOKENS;
    }
    let mut v = v.to_vec();
    v.sort_unstable();
    v[v.len() / 2]
}

// --- the decision ---------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Worth,
    Pressing,
}

/// The floor of a level: its share of the window or its token count,
/// whichever is lower.
fn floor(window: u64, pct: u64, tokens: u64) -> u64 {
    (window / 100 * pct).min(tokens)
}

pub fn level_of(tokens: u64, window: u64, cfg: &crate::config::Compact) -> Option<Level> {
    if tokens == 0 {
        return None;
    }
    if tokens >= floor(window, PRESSING_PCT, cfg.pressing_tokens) {
        Some(Level::Pressing)
    } else if tokens >= floor(window, WORTH_PCT, cfg.worth_tokens) {
        Some(Level::Worth)
    } else {
        None
    }
}

/// What this Stop's verify did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tree {
    /// Passed, nothing changed or already judged: a natural break.
    Clean,
    /// Found failures it already knew of, or gave up.
    Red,
    /// Sent the stop back.
    Blocked,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct State {
    /// The largest context seen above the 200k window (0 when none).
    pub peak: u64,
    /// When each level was last requested (0: not since the context dropped
    /// or a compaction).
    pub worth: u64,
    pub pressing: u64,
    /// The last request or compaction.
    pub last: u64,
}

/// Whether to tell the agent now, and at which level. Pure.
pub fn decide(
    level: Option<Level>,
    tree: Tree,
    stop_hook_active: bool,
    st: &State,
    now: u64,
) -> Option<Level> {
    let level = level?;
    if stop_hook_active || tree == Tree::Blocked {
        return None;
    }
    if level == Level::Worth && tree != Tree::Clean {
        return None;
    }
    let asked = match level {
        Level::Worth => st.worth,
        Level::Pressing => st.pressing,
    };
    if asked != 0 || (st.last != 0 && now.saturating_sub(st.last) < COOLDOWN_S) {
        return None;
    }
    Some(level)
}

// --- files ----------------------------------------------------------------

fn state_path(session: &str) -> PathBuf {
    crate::session::file(session, "compact")
}

fn request_path(session: &str) -> PathBuf {
    crate::session::file(session, "request")
}

fn module_path(session: &str) -> PathBuf {
    crate::session::file(session, "module")
}

fn load_state(session: &str) -> Option<State> {
    let text = std::fs::read_to_string(state_path(session)).ok()?;
    let mut st = State::default();
    for l in text.lines() {
        let Some((k, v)) = l.split_once('=') else {
            continue;
        };
        let v = v.trim().parse().unwrap_or(0);
        match k {
            "peak" => st.peak = v,
            "worth" => st.worth = v,
            "pressing" => st.pressing = v,
            "last" => st.last = v,
            _ => {}
        }
    }
    Some(st)
}

fn save_state(session: &str, st: &State) {
    crate::session::write(
        &state_path(session),
        &format!(
            "peak={}\nworth={}\npressing={}\nlast={}\n",
            st.peak, st.worth, st.pressing, st.last
        ),
    );
}

/// What the agent asked for with the `compact` tool.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Request {
    pub at: u64,
    pub why: String,
    pub keep: String,
    pub then: String,
    /// `asked` (stored), `running` (handed to the module) or `compacted`
    /// (a compaction was seen; only `then` may be left).
    pub phase: String,
    /// When the module was handed the instructions.
    pub ran: u64,
}

fn load_request(session: &str) -> Option<Request> {
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(request_path(session)).ok()?).ok()?;
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let n = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
    Some(Request {
        at: n("at"),
        why: s("why"),
        keep: s("keep"),
        then: s("then"),
        phase: s("phase"),
        ran: n("ran"),
    })
}

fn save_request(session: &str, r: &Request) {
    let v = json!({"at": r.at, "why": r.why, "keep": r.keep, "then": r.then,
        "phase": r.phase, "ran": r.ran});
    crate::session::write(&request_path(session), &v.to_string());
}

fn drop_request(session: &str) {
    let _ = std::fs::remove_file(request_path(session));
}

// --- text -----------------------------------------------------------------

/// `text` with secrets masked line by line, a private key block dropped
/// whole, and cut to `max` characters (after masking, so a cut cannot leave
/// half of a secret). Empty when there is nothing left.
pub fn mask(text: &str, max: usize) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut in_key = false;
    for l in text.lines() {
        if in_key {
            in_key = !l.contains("-----END");
            continue;
        }
        if l.contains("-----BEGIN") {
            in_key = !l.contains("-----END");
        }
        lines.push(crate::redact::line(l.trim_end()));
    }
    let joined = lines.join("\n");
    let t = joined.trim();
    if t.chars().count() > max {
        let mut cut: String = t.chars().take(max.saturating_sub(1)).collect();
        cut.push('…');
        cut
    } else {
        t.to_string()
    }
}

fn one_line(text: &str, max: usize) -> String {
    let m = mask(text, max.saturating_mul(4));
    let one = m.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > max {
        let mut cut: String = one.chars().take(max - 1).collect();
        cut.push('…');
        cut
    } else {
        one
    }
}

fn k(tokens: u64) -> String {
    format!("{}k", tokens / 1000)
}

// --- Stop -----------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The agent decides, with the `compact` tool.
    Agent,
    /// Only the person is told.
    Suggest,
    Off,
}

/// `HK_COMPACT_MODE` wins over the configuration: a program that runs Claude
/// Code and compacts its sessions itself sets it to `off`.
pub fn mode(cfg: &Config) -> Mode {
    match std::env::var("HK_COMPACT_MODE").as_deref() {
        Ok("off") => return Mode::Off,
        Ok("suggest") if cfg.compact.enabled => return Mode::Suggest,
        _ => {}
    }
    if !cfg.compact.enabled {
        return Mode::Off;
    }
    match cfg.compact.mode.as_str() {
        "off" => Mode::Off,
        "suggest" => Mode::Suggest,
        _ => Mode::Agent,
    }
}

/// What a Stop adds.
#[derive(Debug, PartialEq, Eq)]
pub enum Advice {
    /// Send the stop back with this reason.
    Block(String),
    /// Let the stop through and show the person this.
    Say(String),
}

fn percent(tokens: u64, window: u64) -> u64 {
    tokens * 100 / window.max(1)
}

/// Whether the advice is worth giving at `level`: at `worth` only with a warm
/// cache and a saving that pays for the compaction within `horizon` turns;
/// at `pressing` always (the harness compacts soon anyway, at a cold price).
pub fn pays(level: Level, cache: Cache, e: &Economics, horizon: u64) -> bool {
    level == Level::Pressing || (cache == Cache::Warm && e.payback.is_some_and(|n| n <= horizon))
}

fn reason(level: Level, line: &str) -> String {
    let when = match level {
        Level::Worth => "This is a good moment to compact",
        Level::Pressing => {
            "The window is filling up and Claude Code will compact by itself, possibly mid-work"
        }
    };
    format!(
        "hk compact: {line}. {when}. \
         Compact if more turns than that remain and this conversation's detail is no longer needed: \
         call the `compact` tool of this plugin (mcp__hook-n-hooks__compact), put in `keep` what must \
         survive (decisions, what the person said word for word, dead ends, what is done and what is left) \
         and in `then` the prompt you go on with afterwards. It runs when your turn ends, and hk puts `keep` \
         back after it. Otherwise just stop again: the call is yours."
    )
}

/// The facts about the context of the transcript at `path`, as
/// [`numbers`] states them: for the `compact` tool's answer. `None` when the
/// transcript has no usage.
pub fn facts(path: &Path, session: &str, now: u64) -> Option<String> {
    let ctx = read_context(path)?;
    let known = load_state(session).map_or(0, |s| s.peak);
    let window = window_of(ctx.model.as_deref(), ctx.peak.max(known));
    let cache = cache_of(&ctx, now);
    let e = economics(
        ctx.tokens,
        learned_after(),
        cache == Cache::Warm,
        write_price(&ctx),
    );
    Some(numbers(ctx.tokens, window, cache, &e))
}

/// The Stop-time step: measure and, when [`decide`] says so, advise. Writes
/// nothing unless it advises, the context dropped back below the first level
/// after an advice, or the session passed 200k tokens.
pub fn ask(input: &Value, session: &str, cfg: &Config, tree: Tree, now: u64) -> Option<Advice> {
    let mode = mode(cfg);
    let stop_active = input
        .get("stop_hook_active")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if mode == Mode::Off || stop_active || tree == Tree::Blocked {
        return None;
    }
    let transcript = Path::new(input.get("transcript_path")?.as_str()?);
    observe_after(transcript);
    let ctx = read_context(transcript)?;
    let mut state = load_state(session).unwrap_or_default();
    let window = window_of(ctx.model.as_deref(), ctx.peak.max(state.peak));
    let level = level_of(ctx.tokens, window, &cfg.compact);
    let mut dirty = false;
    if ctx.peak > WINDOW && ctx.peak > state.peak {
        state.peak = ctx.peak;
        dirty = true;
    }
    if level.is_none() && (state.worth != 0 || state.pressing != 0) {
        // The context dropped: the next climb may ask again.
        state.worth = 0;
        state.pressing = 0;
        dirty = true;
    }
    let cache = cache_of(&ctx, now);
    let econ = economics(
        ctx.tokens,
        learned_after(),
        cache == Cache::Warm,
        write_price(&ctx),
    );
    // An agent that already chose is not advised again.
    let chose = load_request(session).is_some_and(|r| r.phase != "compacted");
    let go = match level {
        Some(l) if !chose && pays(l, cache, &econ, cfg.compact.max_payback_turns) => {
            decide(level, tree, stop_active, &state, now)
        }
        _ => None,
    };
    let Some(level) = go else {
        if dirty {
            save_state(session, &state);
        }
        return None;
    };
    state.worth = now;
    if level == Level::Pressing {
        state.pressing = now;
    }
    state.last = now;
    save_state(session, &state);
    let line = numbers(ctx.tokens, window, cache, &econ);
    let detail = format!(
        "level={} tokens={} window={} cache={} cost_turns={:.1} payback={}",
        if level == Level::Worth {
            "worth"
        } else {
            "pressing"
        },
        ctx.tokens,
        window,
        cache.word(),
        econ.cost_in_turns,
        econ.payback.map_or("none".into(), |n| n.to_string())
    );
    if mode == Mode::Agent && module_path(session).is_file() {
        tally(session, "asked", &detail);
        return Some(Advice::Block(reason(level, &line)));
    }
    tally(session, "suggested", &detail);
    Some(Advice::Say(format!(
        "hk: context at {} tokens ({}%), cache {}. A good moment to run /compact.",
        k(ctx.tokens),
        percent(ctx.tokens, window),
        cache.word()
    )))
}

/// `YYYY-MM-DDTHH:MM:SS[.fff]Z` (or `+00:00`) as unix seconds.
pub(crate) fn parse_iso(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || !(b[10] == b'T' || b[10] == b' ') {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (h, mi, sec) = (n(11..13)?, n(14..16)?, n(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    // Days from the civil date (Howard Hinnant's algorithm).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + h * 3600 + mi * 60 + sec).ok()
}

// --- the tool, the module and the compaction ------------------------------

/// Whether the module registered the `compact` tool in this session.
pub fn module_loaded(session: &str) -> bool {
    module_path(session).is_file()
}

/// Whether the agent already asked for a compaction that has not happened.
pub fn pending(session: &str) -> bool {
    load_request(session).is_some_and(|r| r.phase != "compacted")
}

/// `hk compact loaded`: the module registered its tool in this session.
pub fn loaded(session: &str) {
    crate::session::write(&module_path(session), &crate::paths::now().to_string());
}

/// `hk compact request`: store what the agent asked for. Masks secrets and
/// cuts the sizes. An error says what to fix.
pub fn request(session: &str, why: &str, keep: &str, then: &str) -> Result<(), String> {
    let why = one_line(why, WHY_CHARS);
    if why.is_empty() {
        return Err("`why` is empty: say in one line why now".into());
    }
    save_request(
        session,
        &Request {
            at: crate::paths::now(),
            why,
            keep: mask(keep, KEEP_CHARS),
            then: mask(then, THEN_CHARS),
            phase: "asked".into(),
            ran: 0,
        },
    );
    tally(session, "requested", "");
    Ok(())
}

/// The person's last requests of the session, as `session` stores them.
fn prompts(session: &str) -> Vec<String> {
    std::fs::read_to_string(crate::session::file(session, "prompts"))
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect()
}

/// What `/compact` is told: the agent's `keep` and the person's last requests.
fn instructions(r: &Request, prompts: &[String]) -> String {
    let mut s = format!(
        "This compaction was chosen by the session itself ({}). Keep verbatim in the summary what the \
         person asked and decided, the exact next step and the notes below; summarize the rest briefly. \
         hk puts the notes back after the compaction.\n",
        r.why
    );
    if !r.keep.is_empty() {
        s.push_str(&format!("Notes of the session:\n{}\n", r.keep));
    }
    if !prompts.is_empty() {
        s.push_str("The person's latest requests:\n");
        for p in prompts {
            s.push_str(&format!("  - {p}\n"));
        }
    }
    mask(&s, INSTRUCTIONS_CHARS)
}

/// The `/compact` line to show the person when no call could run it.
fn line(r: &Request) -> String {
    let notes = one_line(&r.keep, 500);
    if notes.is_empty() {
        "/compact Keep verbatim what the person asked and decided and the exact next step.".into()
    } else {
        format!(
            "/compact Keep verbatim what the person asked and decided and the exact next step. Also keep: {notes}"
        )
    }
}

/// `hk compact next`: what the module does now that no turn runs, as JSON:
/// `action` `submit` (compact with `instructions`; `line` is the `/compact`
/// text to show if that fails) or `continue` (submit `text` as a prompt), and
/// `wait`, whether to ask again soon. Each is handed out once.
pub fn next(session: &str, cfg: &Config, now: u64) -> Value {
    let idle = json!({"wait": false});
    if mode(cfg) != Mode::Agent {
        return idle;
    }
    let Some(mut r) = load_request(session) else {
        return idle;
    };
    if now.saturating_sub(r.at) > FRESH_S {
        drop_request(session);
        return idle;
    }
    match r.phase.as_str() {
        "asked" => {
            let out = json!({"action": "submit", "why": r.why, "wait": true,
                "instructions": instructions(&r, &prompts(session)), "line": line(&r)});
            r.phase = "running".into();
            r.ran = now;
            save_request(session, &r);
            out
        }
        "running" => json!({"wait": now.saturating_sub(r.ran) < COOLDOWN_S}),
        _ if !r.then.is_empty() => {
            drop_request(session);
            tally(session, "continued", "");
            json!({"action": "continue", "wait": false,
                "text": format!("[hk] your own prompt to yourself, written before the compaction: {}", r.then)})
        }
        _ => {
            drop_request(session);
            idle
        }
    }
}

/// SessionStart after a compaction: note it (cooldown, the next climb may
/// ask again) and put back, once, what the agent asked to keep.
pub fn session_start(session: &str, cfg: &Config, now: u64) -> Option<String> {
    if mode(cfg) == Mode::Off {
        return None;
    }
    let mut st = load_state(session).unwrap_or_default();
    st.worth = 0;
    st.pressing = 0;
    st.last = now;
    save_state(session, &st);
    tally(session, "compacted", "");
    let mut r = load_request(session)?;
    if now.saturating_sub(r.at) > FRESH_S {
        drop_request(session);
        return None;
    }
    let note = (!r.keep.is_empty()).then(|| {
        format!(
            "[hk] memory you asked to keep before this compaction (continue from here):\n{}\n",
            r.keep
        )
    });
    r.keep.clear();
    r.phase = "compacted".into();
    if r.then.is_empty() {
        drop_request(session);
    } else {
        save_request(session, &r);
    }
    if note.is_some() {
        tally(session, "put-back", "");
    }
    note
}

/// `hk compact show`: the stored request of a session, for a person to read.
pub fn show(session: &str) -> String {
    match load_request(session) {
        None => "No compaction request stored for this session.".into(),
        Some(r) => format!(
            "why: {}\nphase: {}\nkeep:\n{}\nthen:\n{}",
            r.why, r.phase, r.keep, r.then
        ),
    }
}

// --- stats ----------------------------------------------------------------

fn tally_file() -> PathBuf {
    crate::paths::data_dir().join("compact").join("tally.txt")
}

/// One line per outcome: `<unix time> <outcome> <session> <detail>`.
fn tally(session: &str, outcome: &str, detail: &str) {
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
        let _ = writeln!(f, "{} {outcome} {session} {detail}", crate::paths::now());
    }
}

/// How many `asked` rows the agent let pass: no `requested` in the same
/// session after it, before that session's next advice or within [`FRESH_S`].
fn ignored(rows: &[(u64, &str, &str, &str)]) -> usize {
    rows.iter()
        .enumerate()
        .filter(|(_, r)| r.1 == "asked")
        .filter(|(i, a)| {
            let end = rows[i + 1..]
                .iter()
                .find(|r| r.2 == a.2 && (r.1 == "asked" || r.1 == "suggested"))
                .map_or(a.0 + FRESH_S, |r| r.0.min(a.0 + FRESH_S));
            !rows[i + 1..]
                .iter()
                .any(|r| r.2 == a.2 && r.1 == "requested" && r.0 >= a.0 && r.0 <= end)
        })
        .count()
}

/// `hk compact stats`: the outcomes, and for each advice the numbers it was
/// given and whether a compaction followed, so the thresholds can be judged.
pub fn stats() -> String {
    let text = std::fs::read_to_string(tally_file()).unwrap_or_default();
    let rows: Vec<(u64, &str, &str, &str)> = text
        .lines()
        .filter_map(|l| {
            let mut it = l.splitn(4, ' ');
            let at = it.next()?.parse().ok()?;
            Some((at, it.next()?, it.next()?, it.next().unwrap_or("")))
        })
        .collect();
    let count = |k: &str| rows.iter().filter(|r| r.1 == k).count();
    let advice: Vec<_> = rows
        .iter()
        .filter(|r| r.1 == "asked" || r.1 == "suggested")
        .collect();
    if rows.is_empty() {
        return "No compaction advice recorded yet.".into();
    }
    let mut out = format!(
        "Compaction at a good moment:\n  asked:      {}  (a stop sent back, offering the `compact` tool)\n  suggested:  {}  (the person was told; no module, or mode = \"suggest\")\n  requested:  {}  (the agent called the `compact` tool)\n  put back:   {}  (`keep` handed back after a compaction)\n  continued:  {}  (`then` handed to the module)\n  compactions seen: {}",
        count("asked"),
        count("suggested"),
        count("requested"),
        count("put-back"),
        count("continued"),
        count("compacted"),
    );
    out.push_str(&format!(
        "\n  ignored:    {}  (asked, and the agent did not call the tool before the next advice or within 6 h)",
        ignored(&rows)
    ));
    if !advice.is_empty() {
        out.push_str("\nAdvice given (newest last), and whether a compaction followed within 6 h:");
    }
    for (at, kind, session, detail) in advice.iter().rev().take(10).rev().map(|r| **r) {
        let followed = rows
            .iter()
            .any(|r| r.1 == "compacted" && r.2 == session && r.0 >= at && r.0 - at <= FRESH_S);
        out.push_str(&format!(
            "\n  {kind}: {detail}; compaction followed: {}",
            if followed { "yes" } else { "no" }
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignored_counts_advice_the_agent_let_pass() {
        let rows = vec![
            (100, "asked", "s1", ""),
            (200, "asked", "s1", ""),
            (210, "requested", "s1", ""),
            (300, "asked", "s2", ""),
            (300 + FRESH_S + 1, "requested", "s2", ""),
            (400, "asked", "s3", ""),
            (410, "requested", "other", ""),
        ];
        // s1's first advice was ignored (the request came after the second);
        // s2 answered too late; s3 never answered in its own session.
        assert_eq!(ignored(&rows), 3);
        assert_eq!(ignored(&rows[1..3]), 0);
    }
    use crate::config::Compact;

    fn cfg() -> Compact {
        Compact::default()
    }

    #[test]
    fn size_sums_the_three_input_counters() {
        let u = json!({"input_tokens": 3, "cache_read_input_tokens": 100,
            "cache_creation_input_tokens": 20, "output_tokens": 999});
        assert_eq!(size(&u), 123);
        assert_eq!(size(&json!({})), 0);
        assert_eq!(size(&json!({"input_tokens": "x"})), 0);
    }

    #[test]
    fn window_is_200k_unless_named_or_shown_larger() {
        assert_eq!(window_of(Some("claude-sonnet-4"), 150_000), 200_000);
        assert_eq!(window_of(None, 200_000), 200_000);
        assert_eq!(window_of(None, 200_001), 1_000_000);
        assert_eq!(window_of(Some("claude-opus[1M]"), 10), 1_000_000);
    }

    #[test]
    fn levels_use_the_lower_of_share_and_count() {
        let c = cfg();
        // 200k window: 50% = 100k < 150k; 80% = 160k < 300k.
        assert_eq!(level_of(99_999, 200_000, &c), None);
        assert_eq!(level_of(100_000, 200_000, &c), Some(Level::Worth));
        assert_eq!(level_of(160_000, 200_000, &c), Some(Level::Pressing));
        // 1M window: the counts are lower than 500k and 800k.
        assert_eq!(level_of(149_999, 1_000_000, &c), None);
        assert_eq!(level_of(150_000, 1_000_000, &c), Some(Level::Worth));
        assert_eq!(level_of(300_000, 1_000_000, &c), Some(Level::Pressing));
        assert_eq!(level_of(0, 200_000, &c), None);
    }

    #[test]
    fn worth_waits_for_a_break_pressing_does_not() {
        let st = State::default();
        let d = |l, t, a| decide(l, t, a, &st, 10_000);
        assert_eq!(
            d(Some(Level::Worth), Tree::Clean, false),
            Some(Level::Worth)
        );
        assert_eq!(d(Some(Level::Worth), Tree::Red, false), None);
        assert_eq!(
            d(Some(Level::Pressing), Tree::Red, false),
            Some(Level::Pressing)
        );
        // Verify goes first: never in the stop it sent back.
        assert_eq!(d(Some(Level::Pressing), Tree::Blocked, false), None);
        assert_eq!(d(Some(Level::Worth), Tree::Blocked, false), None);
        // Never in a stop that follows a block.
        assert_eq!(d(Some(Level::Pressing), Tree::Clean, true), None);
        assert_eq!(d(None, Tree::Clean, false), None);
    }

    #[test]
    fn once_per_level_and_a_cooldown() {
        let now = 100_000;
        let asked = State {
            worth: now - 10,
            last: now - 10,
            ..State::default()
        };
        assert_eq!(
            decide(Some(Level::Worth), Tree::Clean, false, &asked, now),
            None
        );
        // Pressing is its own level, but not within 30 minutes of the last request.
        assert_eq!(
            decide(Some(Level::Pressing), Tree::Clean, false, &asked, now),
            None
        );
        let later = now + COOLDOWN_S;
        assert_eq!(
            decide(Some(Level::Pressing), Tree::Clean, false, &asked, later),
            Some(Level::Pressing)
        );
        // Worth stays asked until the context drops or a compaction resets it.
        assert_eq!(
            decide(Some(Level::Worth), Tree::Clean, false, &asked, later),
            None
        );
        // A compaction seen 5 minutes ago holds everything back.
        let compacted = State {
            last: now - 300,
            ..State::default()
        };
        assert_eq!(
            decide(Some(Level::Worth), Tree::Clean, false, &compacted, now),
            None
        );
    }

    fn entry(kind: &str, usage: &str, extra: &str) -> String {
        format!(r#"{{"type":"{kind}"{extra},"message":{{"model":"m1","usage":{usage}}}}}"#)
    }

    #[test]
    fn reads_the_last_assistant_usage_and_skips_noise() {
        let u = |n: u64| format!(r#"{{"input_tokens":{n},"cache_read_input_tokens":0}}"#);
        let text = [
            entry("assistant", &u(50_000), ""),
            entry("assistant", &u(120_000), ""),
            entry("user", &u(900_000), ""),
            entry("assistant", &u(900_000), r#","isSidechain":true"#),
            entry("assistant", &u(0), r#","isApiErrorMessage":true"#),
            "garbled {".into(),
            String::new(),
        ]
        .join("\n");
        let c = context_of(text.as_bytes()).unwrap();
        assert_eq!((c.tokens, c.peak), (120_000, 120_000));
        assert_eq!(c.model.as_deref(), Some("m1"));
        assert_eq!(context_of(b"nothing\n{}\n"), None);
        assert_eq!(context_of(b""), None);
    }

    #[test]
    fn only_the_end_of_a_big_file_is_read() {
        let dir = std::env::temp_dir().join(format!("hk-compact-tail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("t.jsonl");
        let filler = format!("{{\"type\":\"user\",\"x\":\"{}\"}}\n", "y".repeat(900));
        let mut text = filler.repeat(12_000); // ~11 MB
        text.push_str(&entry("assistant", r#"{"input_tokens":77}"#, ""));
        text.push('\n');
        std::fs::write(&f, &text).unwrap();
        let t = tail(&f).unwrap();
        assert!(t.len() as u64 <= TAIL_BYTES, "{}", t.len());
        assert!(t.starts_with(b"{\"type\""), "starts at a whole line");
        assert_eq!(read_context(&f).unwrap().tokens, 77);
        assert_eq!(read_context(&dir.join("missing")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn masks_secrets_drops_key_blocks_and_cuts_after_masking() {
        let m = mask(
            "use DB_PASSWORD=hunter2hunter2 now\n-----BEGIN OPENSSH PRIVATE KEY-----\nAAAAB3NzaC1yc2E\n-----END OPENSSH PRIVATE KEY-----\nlast line",
            4000,
        );
        assert!(!m.contains("hunter2") && !m.contains("AAAAB3"), "{m}");
        assert!(
            m.contains("DB_PASSWORD=***") && m.ends_with("last line"),
            "{m}"
        );
        let long = mask(&"é".repeat(5000), 100);
        assert_eq!(long.chars().count(), 100);
        assert!(long.ends_with('…'));
        assert_eq!(mask("  \n ", 10), "");
        assert_eq!(one_line("a\n  b\tc", 50), "a b c");
    }

    #[test]
    fn instructions_hold_keep_and_the_persons_requests() {
        let r = Request {
            why: "between tasks".into(),
            keep: "decided: use sqlite".into(),
            ..Request::default()
        };
        let i = instructions(&r, &["add a retry".to_string()]);
        assert!(
            i.contains("between tasks") && i.contains("decided: use sqlite"),
            "{i}"
        );
        assert!(i.contains("  - add a retry"), "{i}");
        assert!(line(&r).starts_with("/compact ") && line(&r).contains("use sqlite"));
        assert!(!line(&Request::default()).contains("Also keep"));
    }

    #[test]
    fn reasons_state_the_numbers() {
        let e = economics(163_400, AFTER_TOKENS, true, WRITE_W);
        let l = numbers(163_400, 200_000, Cache::Warm, &e);
        assert!(
            l.contains("context 163k tokens (81% of the 200k window), cache warm"),
            "{l}"
        );
        assert!(l.contains("pays for itself after ~4 more turns"), "{l}");
        let r = reason(Level::Worth, &l);
        assert!(
            r.contains("good moment") && r.contains("the call is yours"),
            "{r}"
        );
        assert!(reason(Level::Pressing, &l).contains("filling up"));
    }

    #[test]
    fn break_even_is_arithmetic_on_the_weights() {
        // Warm: 163,400*0.1 + 3,000*5 + 20,000*1.25 = 56,340; saves 14,340 a turn.
        let w = economics(163_400, 20_000, true, WRITE_W);
        assert!((w.cost - 56_340.0).abs() < 1e-6, "{}", w.cost);
        assert!((w.per_turn - 14_340.0).abs() < 1e-6);
        assert_eq!(w.payback, Some(4));
        assert!((w.cost_in_turns - 56_340.0 / 16_340.0).abs() < 1e-9);
        // Cold: the whole context at the full input price: 163,400 + 15,000 + 25,000.
        let c = economics(163_400, 20_000, false, WRITE_W);
        assert!((c.cost - 203_400.0).abs() < 1e-6);
        assert_eq!(c.payback, Some(15));
        // Written for an hour: 16,340 + 15,000 + 20,000*2.
        let long = economics(163_400, 20_000, true, WRITE_LONG_W);
        assert!((long.cost - 71_340.0).abs() < 1e-6);
        assert!(numbers(163_400, 200_000, Cache::Warm, &long).contains("cache write 2x"));
        // Nothing saved when the context is no larger than the assumed size.
        assert_eq!(economics(20_000, 20_000, true, WRITE_W).payback, None);
        assert_eq!(economics(0, 20_000, true, WRITE_W).payback, None);
    }

    #[test]
    fn worth_needs_a_warm_cache_and_a_payback_inside_the_horizon() {
        let warm = economics(163_400, 20_000, true, WRITE_W); // pays after 4
        let cold = economics(163_400, 20_000, false, WRITE_W); // after 15
        assert!(pays(Level::Worth, Cache::Warm, &warm, 10));
        assert!(
            pays(Level::Worth, Cache::Warm, &warm, 4),
            "the boundary is inclusive"
        );
        assert!(!pays(Level::Worth, Cache::Warm, &warm, 3));
        assert!(!pays(Level::Worth, Cache::Cold, &warm, 10));
        assert!(!pays(Level::Worth, Cache::Unknown, &warm, 10));
        assert!(!pays(Level::Worth, Cache::Warm, &cold, 10));
        assert!(!pays(
            Level::Worth,
            Cache::Warm,
            &economics(10, 20_000, true, WRITE_W),
            10
        ));
        // Pressing advises either way, and the line says it is cold.
        assert!(pays(Level::Pressing, Cache::Cold, &cold, 10));
        assert!(numbers(163_400, 200_000, Cache::Cold, &cold).contains("cache cold"));
        assert!(numbers(163_400, 200_000, Cache::Unknown, &cold).contains("unknown"));
    }

    #[test]
    fn the_cache_is_warm_for_the_ttl_minus_a_margin() {
        let at = parse_iso("2026-12-08T10:00:00.123Z");
        assert_eq!(at, Some(1_796_724_000));
        let c = |ttl| Context {
            at,
            ttl,
            ..Context::default()
        };
        let t = at.unwrap();
        assert_eq!(cache_of(&c(300), t + 100), Cache::Warm);
        assert_eq!(cache_of(&c(300), t + 270), Cache::Cold, "inside the margin");
        assert_eq!(cache_of(&c(300), t + 3000), Cache::Cold);
        assert_eq!(cache_of(&c(3600), t + 3000), Cache::Warm);
        assert_eq!(cache_of(&Context::default(), t), Cache::Unknown);
        assert_eq!(parse_iso("garbage"), None);
        assert_eq!(parse_iso("2026-13-08T10:00:00Z"), None);
        assert_eq!(parse_iso("1970-01-01T00:00:00Z"), Some(0));
    }

    #[test]
    fn the_ttl_follows_the_cache_writes_in_the_tail() {
        let one_hour = r#"{"input_tokens":5,"cache_creation":{"ephemeral_1h_input_tokens":9,"ephemeral_5m_input_tokens":0}}"#;
        let five = r#"{"input_tokens":5,"cache_creation":{"ephemeral_1h_input_tokens":0,"ephemeral_5m_input_tokens":9}}"#;
        let ts = r#","timestamp":"2026-12-08T10:00:00.000Z""#;
        let a = entry("assistant", one_hour, ts);
        let b = entry("assistant", r#"{"input_tokens":6}"#, ts);
        assert_eq!(
            context_of(format!("{a}\n{b}").as_bytes()).unwrap().ttl,
            3600
        );
        let c = entry("assistant", five, ts);
        assert_eq!(context_of(format!("{a}\n{c}").as_bytes()).unwrap().ttl, 300);
        assert_eq!(context_of(b.as_bytes()).unwrap().ttl, 300);
        assert_eq!(context_of(b.as_bytes()).unwrap().at, Some(1_796_724_000));
    }

    #[test]
    fn size_after_a_compaction_is_the_next_assistant_usage() {
        let tail = [
            r#"{"type":"assistant","message":{"usage":{"input_tokens":150000}}}"#,
            r#"{"type":"system","subtype":"compact_boundary","uuid":"b1"}"#,
            r#"{"type":"user","isCompactSummary":true,"uuid":"u1","message":{}}"#,
            r#"{"type":"assistant","isSidechain":true,"message":{"usage":{"input_tokens":5}}}"#,
            r#"{"type":"assistant","message":{"usage":{"input_tokens":1000,"cache_read_input_tokens":17000}}}"#,
            r#"{"type":"assistant","message":{"usage":{"input_tokens":40000}}}"#,
        ]
        .join("\n");
        assert_eq!(after_of(tail.as_bytes()), Some(("u1".to_string(), 18_000)));
        assert_eq!(
            after_of(b"{\"type\":\"assistant\",\"message\":{\"usage\":{\"input_tokens\":9}}}"),
            None
        );
    }

    #[test]
    fn what_an_automatic_compaction_keeps_is_not_counted() {
        let tail = |metadata: &str| {
            format!(
                "{{\"type\":\"system\",\"subtype\":\"compact_boundary\",\"uuid\":\"b\",\"compactMetadata\":{metadata}}}\n\
                 {{\"type\":\"user\",\"isCompactSummary\":true,\"uuid\":\"u\"}}\n\
                 {{\"type\":\"assistant\",\"message\":{{\"usage\":{{\"input_tokens\":160000}}}}}}"
            )
        };
        let after = |m: &str| after_of(tail(m).as_bytes()).map(|(_, t)| t);
        assert_eq!(
            after(r#"{"precomputed":true,"postTokens":68000}"#),
            Some(132_000)
        );
        assert_eq!(after(r#"{"postTokens":68000}"#), Some(160_000));
        assert_eq!(
            after(r#"{"precomputed":true,"postTokens":30000}"#),
            Some(160_000)
        );
    }

    #[test]
    fn learned_after_needs_three_samples() {
        assert_eq!(median_after(&[30_000, 31_000]), AFTER_TOKENS);
        assert_eq!(median_after(&[30_000, 50_000, 31_000]), 31_000);
    }
}
