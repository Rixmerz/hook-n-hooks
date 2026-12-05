//! `hk memory`: audit Claude Code's auto-memory folders
//! (`~/.claude/projects/*/memory`). A report only; it never edits a file.
//!
//! It flags what makes memory cost tokens or mislead:
//!
//! - index lines in `MEMORY.md` that point to a file that is gone;
//! - memory files the index does not list (never recalled);
//! - notes not modified in more than 90 days (check they still hold);
//! - feedback notes that state a standing rule ("always", "never",
//!   "siempre", "nunca"): a rule is applied more reliably from CLAUDE.md,
//!   which loads in every folder, than from a note that must be opened.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub const STALE_DAYS: u64 = 90;
const RULE_WORDS: &[&str] = &["always", "never", "siempre", "nunca"];

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Audit {
    pub dir: PathBuf,
    pub files: usize,
    pub missing: Vec<String>,
    pub unlisted: Vec<String>,
    pub stale: Vec<(String, u64)>,
    pub rules: Vec<String>,
}

impl Audit {
    pub fn is_clean(&self) -> bool {
        self.missing.is_empty()
            && self.unlisted.is_empty()
            && self.stale.is_empty()
            && self.rules.is_empty()
    }
}

/// Targets of the markdown links in an index: `[title](file.md)`.
pub fn index_links(index: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in index.lines() {
        let mut rest = line;
        while let Some(i) = rest.find("](") {
            let after = &rest[i + 2..];
            let Some(j) = after.find(')') else { break };
            let target = &after[..j];
            if !target.contains("://") && !target.is_empty() {
                out.push(target.to_string());
            }
            rest = &after[j..];
        }
    }
    out
}

/// The `type:` of a note's frontmatter, if any.
fn note_type(text: &str) -> Option<&str> {
    let body = text.strip_prefix("---")?;
    let end = body.find("\n---")?;
    body[..end]
        .lines()
        .find_map(|l| l.trim().strip_prefix("type:"))
        .map(str::trim)
}

/// A feedback note whose text states a standing rule.
pub fn states_rule(text: &str) -> bool {
    if note_type(text) != Some("feedback") {
        return false;
    }
    let lower = text.to_lowercase();
    lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| RULE_WORDS.contains(&w))
}

pub fn audit(dir: &Path, now: SystemTime) -> Audit {
    let index = std::fs::read_to_string(dir.join("MEMORY.md")).unwrap_or_default();
    let links = index_links(&index);
    let mut a = Audit {
        dir: dir.to_path_buf(),
        ..Audit::default()
    };
    a.missing = links
        .iter()
        .filter(|l| !dir.join(l).is_file())
        .cloned()
        .collect();
    let mut names: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .filter(|(n, p)| n.ends_with(".md") && n != "MEMORY.md" && p.is_file())
        .collect();
    names.sort();
    a.files = names.len();
    for (name, path) in names {
        if !links.iter().any(|l| l == &name) {
            a.unlisted.push(name.clone());
        }
        let age = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .unwrap_or(Duration::ZERO);
        let days = age.as_secs() / 86_400;
        if days > STALE_DAYS {
            a.stale.push((name.clone(), days));
        }
        if states_rule(&std::fs::read_to_string(&path).unwrap_or_default()) {
            a.rules.push(name);
        }
    }
    a
}

/// Every memory folder that has files.
pub fn dirs() -> Vec<PathBuf> {
    let root = crate::prune_sources::claude_dir().join("projects");
    let mut out: Vec<PathBuf> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().join("memory"))
        .filter(|d| {
            std::fs::read_dir(d)
                .map(|mut r| r.next().is_some())
                .unwrap_or(false)
        })
        .collect();
    out.sort();
    out
}

pub fn render(audits: &[Audit]) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut out = String::new();
    for a in audits {
        let dir = a.dir.display().to_string().replace(&home, "~");
        out.push_str(&format!("{dir}: {} notes\n", a.files));
        if a.is_clean() {
            out.push_str("  nothing to flag\n");
            continue;
        }
        let list = |label: &str, items: &[String], out: &mut String| {
            if !items.is_empty() {
                out.push_str(&format!("  {label}: {}\n", items.join(", ")));
            }
        };
        list("index points to missing files", &a.missing, &mut out);
        list("not in the index (never recalled)", &a.unlisted, &mut out);
        let stale: Vec<String> = a.stale.iter().map(|(n, d)| format!("{n} ({d}d)")).collect();
        list(
            &format!("not modified in over {STALE_DAYS} days"),
            &stale,
            &mut out,
        );
        list(
            "feedback stating a standing rule (could move to CLAUDE.md)",
            &a.rules,
            &mut out,
        );
    }
    if out.is_empty() {
        out.push_str("No auto-memory folders found.\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_index_links() {
        let idx = "- [A](a.md) — x\n- [Site](https://x.y) and [B](b.md)\n";
        assert_eq!(index_links(idx), vec!["a.md", "b.md"]);
    }

    #[test]
    fn spots_rules_only_in_feedback_notes() {
        let fb = "---\nname: x\nmetadata:\n  type: feedback\n---\nNever run sudo.";
        let pj = "---\nname: x\nmetadata:\n  type: project\n---\nNever mind.";
        assert!(states_rule(fb));
        assert!(!states_rule(pj));
        assert!(!states_rule(
            "---\ntype: feedback\n---\nPrefer short replies."
        ));
    }

    #[test]
    fn audits_a_memory_folder() {
        let dir = std::env::temp_dir().join(format!("hk-memory-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("MEMORY.md"), "- [A](a.md)\n- [Gone](gone.md)\n").unwrap();
        std::fs::write(dir.join("a.md"), "---\ntype: feedback\n---\nAlways use rg.").unwrap();
        std::fs::write(dir.join("b.md"), "x").unwrap();
        let later = SystemTime::now() + Duration::from_secs(100 * 86_400);
        let a = audit(&dir, later);
        assert_eq!(a.files, 2);
        assert_eq!(a.missing, vec!["gone.md"]);
        assert_eq!(a.unlisted, vec!["b.md"]);
        assert_eq!(a.stale.len(), 2);
        assert_eq!(a.rules, vec!["a.md"]);
        assert!(render(&[a]).contains("could move to CLAUDE.md"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
