//! PostToolUse for Bash: cut the middle out of very long lines.
//!
//! Most of what a command prints that no filter owns is source the agent asked
//! to read (`cat`, `sed -n`); hiding lines of it only makes the agent read
//! again. A line of thousands of characters is another matter: minified code
//! or one-line JSON. Its two ends are kept, and the whole output goes to a log
//! (0600, secrets masked) named in the last line.

use crate::config::Config;
use serde_json::{json, Value};

/// The name in stats and logs.
pub const NAME: &str = "long_lines";
/// Fewer characters than this are not worth a note and a log.
const MIN_SAVED: usize = 1_000;

/// The `tool_response` to show in place of the real one, or `None` to leave
/// it alone. Writes the log and the stats record.
pub fn shorten(input: &Value, cfg: &Config) -> Option<Value> {
    let max = cfg.limits.bash_line_chars;
    if max == 0 {
        return None;
    }
    let command = input.get("tool_input")?.get("command")?.as_str()?;
    if wants_it_whole(command) {
        return None;
    }
    let resp = input.get("tool_response")?;
    // Claude Code already keeps an output this large in a file of its own.
    let is = |k: &str| resp.get(k).is_some_and(|v| !v.is_null() && v != false);
    if is("isImage") || is("persistedOutputPath") {
        return None;
    }
    let stdout = resp.get("stdout")?.as_str()?;
    if !stdout.lines().any(|l| l.len() > max) {
        return None;
    }
    let raw = stdout.chars().count();
    let short = crate::text::cut_lines(stdout.to_string(), max);
    if short.chars().count() + MIN_SAVED > raw {
        return None;
    }
    // Without the log the cut text would be gone: leave the output as it is.
    let log = crate::mcp::save_text(NAME, stdout)?;
    let text = format!(
        "{}\n[hk] lines over {max} characters were cut; full output: {log}",
        short.trim_end()
    );
    crate::stats::note_hook(input, NAME, "bash", raw, text.chars().count());
    let mut out = resp.clone();
    out["stdout"] = json!(text);
    Some(out)
}

/// hk already shortened it, the user or agent asked for it raw, or it reads a
/// saved log to see what was cut.
fn wants_it_whole(command: &str) -> bool {
    command.contains(" run --filter ")
        || command.contains("hk:raw")
        || command.contains("HK_RAW=1")
        || command.contains("hk log")
        || command.contains(&*crate::paths::logs_dir().to_string_lossy())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(command: &str, resp: Value) -> Value {
        json!({"session_id": "s", "cwd": "/", "tool_name": "Bash",
               "tool_input": {"command": command}, "tool_response": resp})
    }

    #[test]
    fn leaves_alone_what_must_stay_whole() {
        let cfg = Config::default();
        let long = "x".repeat(9_000);
        let out = |s: &str| json!({"stdout": s, "stderr": "", "interrupted": false});
        for cmd in ["cat a.js # hk:raw", "HK_RAW=1 cat a.js", "hk log last"] {
            assert!(shorten(&ev(cmd, out(&long)), &cfg).is_none(), "{cmd}");
        }
        let many = "fn a() {}\n".repeat(2_000);
        assert!(shorten(&ev("cat a.rs", out(&many)), &cfg).is_none());
        let barely = "x".repeat(2_500);
        assert!(shorten(&ev("cat a.js", out(&barely)), &cfg).is_none());
        let mut image = out(&long);
        image["isImage"] = json!(true);
        assert!(shorten(&ev("cat a.png", image), &cfg).is_none());
        let mut kept = out(&long);
        kept["persistedOutputPath"] = json!("/tmp/x");
        assert!(shorten(&ev("cat a.js", kept), &cfg).is_none());
        let mut off = Config::default();
        off.limits.bash_line_chars = 0;
        assert!(shorten(&ev("cat a.js", out(&long)), &off).is_none());
        assert!(shorten(&ev("cat a.js", json!(long)), &cfg).is_none());
    }
}
