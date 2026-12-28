//! PostToolUse for MCP tools: shrink large results with `updatedToolOutput`.
//!
//! Claude Code requires the replacement to keep the tool's output shape, so
//! the result is walked as JSON and only long strings are rewritten (a JSON
//! string becomes its shape summary, other text keeps its head and tail).
//! The full result goes to a local log (0600, secrets masked) whose path is
//! added to the first shortened string.

use crate::config::Config;
use crate::text::head_tail;
use serde_json::Value;
use std::io::Write;

/// Glob-ish match: `*` at the end matches any suffix.
fn matches(pattern: &str, name: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(p) => name.starts_with(p),
        None => pattern == name,
    }
}

/// Whether the config names `tool` already, to shorten or to leave alone.
pub fn has_rule(cfg: &Config, tool: &str) -> bool {
    cfg.mcp.skip.iter().any(|p| matches(p, tool))
        || cfg.mcp.tools.iter().any(|r| matches(&r.name, tool))
}

/// Characters of a result that went through as it was and is large enough to
/// be worth recording.
pub fn untouched_chars(input: &Value, cfg: &Config) -> Option<usize> {
    let tool = input.get("tool_name")?.as_str()?;
    if !cfg.misses.enabled || !cfg.mcp.enabled || has_rule(cfg, tool) {
        return None;
    }
    let resp = input.get("tool_response")?;
    let raw = serde_json::to_string(resp).ok()?.chars().count();
    let text = raw.saturating_sub(binary_chars(resp));
    (text >= cfg.misses.min_chars).then_some(text)
}

pub fn post_tool_use(input: &Value, cfg: &Config) -> Option<Value> {
    let tool = input.get("tool_name")?.as_str()?;
    if !tool.starts_with("mcp__") || !cfg.mcp.enabled {
        return None;
    }
    if cfg.mcp.skip.iter().any(|p| matches(p, tool)) {
        return None;
    }
    let rule = cfg.mcp.tools.iter().find(|r| matches(&r.name, tool));
    if rule.is_some_and(|r| r.skip) {
        return None;
    }
    let budget = rule.and_then(|r| r.max_chars).unwrap_or(cfg.mcp.max_chars);
    let head = rule.and_then(|r| r.head).unwrap_or(cfg.limits.head);
    let tail = rule.and_then(|r| r.tail).unwrap_or(cfg.limits.tail);
    let resp = input.get("tool_response")?;
    let raw = serde_json::to_string(resp).ok()?;
    // An image cannot be shortened, so its size says nothing about the rest.
    let raw_chars = raw.chars().count() - binary_chars(resp);
    if raw_chars <= budget {
        return None;
    }
    let log = save_log(tool, resp);
    let mut first = true;
    let shrunk = walk(resp, budget, &mut |s: &str| {
        let mut t = shrink_text(s, cfg, budget, head, tail);
        if first {
            if let Some(p) = &log {
                t = format!("[hk] MCP result shortened; full result: {p}\n{t}");
            }
            first = false;
        }
        t
    });
    let out_chars = serde_json::to_string(&shrunk).ok()?.chars().count() - binary_chars(&shrunk);
    if out_chars >= raw_chars {
        return None;
    }
    let name: String = tool.chars().take(60).collect();
    crate::stats::note_hook(input, &name, "mcp", raw_chars, out_chars);
    Some(serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "PostToolUse",
            "updatedToolOutput": shrunk,
        }
    }))
}

/// Encoded data (an image, a file): one unbroken base64 run or a `data:`
/// URL. Cut or prefixed, it is no longer an image, so it is left alone.
fn is_binary(s: &str) -> bool {
    const MIN: usize = 200;
    s.len() >= MIN
        && (s.starts_with("data:")
            || s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+/=-_".contains(&b)))
}

fn binary_chars(v: &Value) -> usize {
    match v {
        Value::String(s) if is_binary(s) => s.len(),
        Value::Array(a) => a.iter().map(binary_chars).sum(),
        Value::Object(o) => o.values().map(binary_chars).sum(),
        _ => 0,
    }
}

/// Rewrite every string longer than a share of the budget; keep the shape.
fn walk(v: &Value, budget: usize, f: &mut dyn FnMut(&str) -> String) -> Value {
    let limit = (budget / 4).max(500);
    match v {
        Value::String(s) if s.chars().count() > limit && !is_binary(s) => Value::String(f(s)),
        Value::Array(a) => Value::Array(a.iter().map(|x| walk(x, budget, f)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| (k.clone(), walk(x, budget, f)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn shrink_text(s: &str, cfg: &Config, budget: usize, head: usize, tail: usize) -> String {
    let t = s.trim_start();
    if t.starts_with('{') || t.starts_with('[') {
        if let Ok(v) = serde_json::from_str::<Value>(t) {
            let small = crate::filters::json::shrink(&v, 0);
            if let Ok(p) = serde_json::to_string_pretty(&small) {
                if p.len() < s.len() {
                    return format!("[hk] JSON shape (arrays cut to 3 items, totals kept):\n{p}");
                }
            }
        }
    }
    let max_lines = cfg.limits.generic_max_lines.max(head + tail);
    if let Some(t) = head_tail(s, max_lines, head, tail) {
        return t;
    }
    // One huge line: cut by characters.
    let keep = budget / 2;
    let total = s.chars().count();
    if total <= keep {
        return s.to_string();
    }
    let head: String = s.chars().take(keep).collect();
    format!("{head}… [hk] +{} chars", total - keep)
}

fn save_log(tool: &str, resp: &Value) -> Option<String> {
    save_text(tool, &serde_json::to_string_pretty(resp).ok()?)
}

/// How a tool is called in the name of its logs.
pub(crate) fn log_name(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(64)
        .collect()
}

/// Keep `body` in a private log, secrets masked; returns its path.
pub(crate) fn save_text(name: &str, body: &str) -> Option<String> {
    let dir = crate::paths::logs_dir();
    crate::paths::create_private_dir(&dir).ok()?;
    let safe = log_name(name);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let path = dir.join(format!("{nanos}-{}-{safe}.log", std::process::id()));
    let mut f = crate::paths::private()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .ok()?;
    writeln!(f, "{}", crate::redact::text(body)).ok()?;
    Some(path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shrinks_large_text_keeping_shape() {
        let dir = std::env::temp_dir().join(format!("hk-mcp-{}", std::process::id()));
        crate::paths::test_dir::set(&dir);
        let big: Vec<Value> = (0..2000).map(|i| json!({"id": i, "v": "x"})).collect();
        let text = serde_json::to_string(&big).unwrap();
        let input = json!({
            "tool_name": "mcp__idp__k8s",
            "tool_response": [{"type": "text", "text": text}],
        });
        let out = post_tool_use(&input, &Config::default()).unwrap();
        let o = &out["hookSpecificOutput"]["updatedToolOutput"];
        assert_eq!(o[0]["type"], "text");
        let t = o[0]["text"].as_str().unwrap();
        assert!(t.contains("full result:"), "{t}");
        assert!(t.contains("+1997 more (total 2000)"), "{t}");
        let small = json!({"tool_name": "mcp__x__y", "tool_response": "short"});
        assert!(post_tool_use(&small, &Config::default()).is_none());
        let bash = json!({"tool_name": "Bash", "tool_response": text});
        assert!(post_tool_use(&bash, &Config::default()).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn images_are_never_cut() {
        let dir = std::env::temp_dir().join(format!("hk-mcp-img-{}", std::process::id()));
        crate::paths::test_dir::set(&dir);
        let png = "iVBORw0KGgo".repeat(3000);
        let image = json!({"type": "image", "source": {"type": "base64", "data": png}});
        let page = |text: &str| {
            json!({"tool_name": "mcp__browser__shot",
                   "tool_response": [image, {"type": "text", "text": text}]})
        };
        // Alone, or with little text: untouched.
        assert!(post_tool_use(&page("done"), &Config::default()).is_none());
        // With a long text: only the text is shortened.
        let long = "a line of text\n".repeat(2000);
        let out = post_tool_use(&page(&long), &Config::default()).unwrap();
        let o = &out["hookSpecificOutput"]["updatedToolOutput"];
        assert_eq!(o[0], image);
        assert!(o[1]["text"].as_str().unwrap().len() < long.len() / 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn per_tool_rules_override_defaults() {
        let dir = std::env::temp_dir().join(format!("hk-mcp-rules-{}", std::process::id()));
        crate::paths::test_dir::set(&dir);
        let cfg = Config::parse(
            r#"
[[mcp.tools]]
name = "mcp__browser__get_page_text"
max_chars = 50000
head = 200
tail = 5

[[mcp.tools]]
name = "mcp__raw__*"
skip = true
"#,
        )
        .unwrap();
        let lines: Vec<String> = (0..3000)
            .map(|i| format!("line {i} {}", "z".repeat(20)))
            .collect();
        let text = lines.join("\n");
        let page = |tool: &str| json!({"tool_name": tool, "tool_response": [{"type": "text", "text": text}]});
        // Excluded tool: left alone.
        assert!(post_tool_use(&page("mcp__raw__dump"), &cfg).is_none());
        // Its own head/tail instead of the default 30/30.
        let out = post_tool_use(&page("mcp__browser__get_page_text"), &cfg).unwrap();
        let t = out["hookSpecificOutput"]["updatedToolOutput"][0]["text"]
            .as_str()
            .unwrap();
        assert!(t.contains("line 199 "), "{t}");
        assert!(!t.contains("line 200 "), "{t}");
        assert!(t.contains("line 2995 "), "{t}");
        // A larger budget leaves a mid-sized result alone.
        let mid: String = "y".repeat(20_000);
        let r = json!({"tool_name": "mcp__browser__get_page_text", "tool_response": mid});
        assert!(post_tool_use(&r, &cfg).is_none());
        // Other tools keep the default behaviour.
        let out = post_tool_use(&page("mcp__other__x"), &cfg).unwrap();
        let t = out["hookSpecificOutput"]["updatedToolOutput"][0]["text"]
            .as_str()
            .unwrap();
        assert!(!t.contains("line 100 "), "{t}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
