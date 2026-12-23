//! Whether the person trusted a folder in Claude Code.
//!
//! Claude Code asks once per folder and keeps the answer in `.claude.json`
//! (`projects.<path>.hasTrustDialogAccepted`); a trusted folder covers what is
//! below it. In a folder nobody trusted it ignores the `allow` rules of the
//! project's own settings. hk must not be a way around that: a cloned
//! repository's `.claude/settings.json` and `.claude/hk.toml` are text a
//! stranger wrote until the person says otherwise.
//!
//! When the answer cannot be read, the folder counts as not trusted.

use serde_json::Value;
use std::path::Path;

/// Whether `dir` or a folder above it was trusted in Claude Code.
pub fn trusted(dir: &Path) -> bool {
    std::fs::read_to_string(crate::prune_sources::claude_json())
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .is_some_and(|v| trusted_in(&v, dir))
}

fn trusted_in(claude_json: &Value, dir: &Path) -> bool {
    let Some(projects) = claude_json["projects"].as_object() else {
        return false;
    };
    let accepted = |d: &Path| {
        let key = d.to_string_lossy();
        // Claude Code writes forward slashes on Windows too.
        [key.to_string(), key.replace('\\', "/")].iter().any(|k| {
            projects
                .get(k)
                .and_then(|p| p["hasTrustDialogAccepted"].as_bool())
                == Some(true)
        })
    };
    // The folder may be reached through a symlink (macOS /var), so both names.
    let real = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    dir.ancestors().chain(real.ancestors()).any(accepted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn trust_covers_subfolders_and_nothing_else() {
        let v = json!({"projects": {
            "/w/mine": {"hasTrustDialogAccepted": true},
            "/w/asked": {"hasTrustDialogAccepted": false},
        }});
        assert!(trusted_in(&v, Path::new("/w/mine")));
        assert!(trusted_in(&v, Path::new("/w/mine/sub/dir")));
        for no in ["/w", "/w/mine2", "/w/asked", "/other"] {
            assert!(!trusted_in(&v, Path::new(no)), "{no}");
        }
        assert!(!trusted_in(&json!({}), Path::new("/w/mine")));
    }
}
