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
//!
//! `hk memory --promote <note> --to <CLAUDE.md>` is the one edit: it moves
//! such a note into the instructions file as a requirement (see [`promote`]).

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

/// The heading promoted notes go under.
pub const PROMOTED: &str = "## Promoted from memory";

/// A note's text without its frontmatter, trimmed.
fn body(text: &str) -> &str {
    let t = text.trim_start_matches('\u{feff}');
    match t
        .strip_prefix("---")
        .and_then(|rest| rest.find("\n---").map(|end| &rest[end + 4..]))
    {
        // The rest of the closing `---` line goes with it.
        Some(after) => after.split_once('\n').map_or("", |(_, b)| b).trim(),
        None => t.trim(),
    }
}

/// `body` as one markdown list item: `- ` on the first line, the rest
/// indented under it.
fn requirement(body: &str) -> String {
    let mut out = String::new();
    for (i, l) in body.lines().enumerate() {
        let l = l.trim_end();
        match (i, l.is_empty()) {
            (0, _) => out.push_str(&format!("- {l}\n")),
            (_, true) => out.push('\n'),
            _ => out.push_str(&format!("  {l}\n")),
        }
    }
    out
}

/// `doc` with `item` appended at the end of the [`PROMOTED`] section, which
/// is created at the end of the file when missing.
fn with_requirement(doc: &str, item: &str) -> String {
    let lines: Vec<&str> = doc.lines().collect();
    let Some(start) = lines.iter().position(|l| l.trim_end() == PROMOTED) else {
        let mut out = doc.trim_end().to_string();
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&format!("{PROMOTED}\n\n{item}"));
        return out;
    };
    // The section ends at the next heading of the same or a higher level.
    let end = lines[start + 1..]
        .iter()
        .position(|l| l.starts_with("# ") || l.starts_with("## "))
        .map_or(lines.len(), |i| start + 1 + i);
    let mut head: Vec<&str> = lines[..end].to_vec();
    while head.last().is_some_and(|l| l.trim().is_empty()) {
        head.pop();
    }
    let mut out = head.join("\n");
    out.push_str(if head.len() == start + 1 {
        "\n\n"
    } else {
        "\n"
    });
    out.push_str(item);
    if end < lines.len() {
        out.push('\n');
        out.push_str(&lines[end..].join("\n"));
        out.push('\n');
    }
    out
}

/// `hk memory --promote <note> --to <target>`: append the note's body (its
/// frontmatter stripped) to `target` as a requirement under [`PROMOTED`],
/// then delete the note and its line in that folder's `MEMORY.md`. With
/// `dry_run`, only say so. `target` must be a `CLAUDE.md` or `AGENTS.md`.
/// Returns what was (or would be) done.
pub fn promote(note: &Path, target: &Path, dry_run: bool) -> Result<String, String> {
    let name = |p: &Path| {
        p.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    if !matches!(name(target).as_str(), "CLAUDE.md" | "AGENTS.md") {
        return Err(format!(
            "{} is not a CLAUDE.md or AGENTS.md; a rule belongs in the instructions file",
            target.display()
        ));
    }
    if target
        .parent()
        .is_some_and(|d| !d.as_os_str().is_empty() && !d.is_dir())
    {
        return Err(format!("{}: no such folder", target.display()));
    }
    let note_name = name(note);
    if note_name == "MEMORY.md" || !note_name.ends_with(".md") {
        return Err(format!("{} is not a memory note", note.display()));
    }
    let text = std::fs::read_to_string(note).map_err(|e| format!("{}: {e}", note.display()))?;
    let b = body(&text);
    if b.is_empty() {
        return Err(format!("{} has no text to promote", note.display()));
    }
    let item = requirement(b);
    let doc = std::fs::read_to_string(target).unwrap_or_default();
    let index = note.with_file_name("MEMORY.md");
    let old_index = std::fs::read_to_string(&index).unwrap_or_default();
    let kept: Vec<&str> = old_index
        .lines()
        .filter(|l| !index_links(l).iter().any(|t| t == &note_name))
        .collect();
    let removed = old_index.lines().count() - kept.len();
    let verb = |done: &'static str, would: &'static str| if dry_run { would } else { done };
    let report = format!(
        "{} {} under \"{PROMOTED}\":\n{item}{} {}\n{} {removed} line(s) from {}\n",
        verb("appended to", "would append to"),
        target.display(),
        verb("deleted", "would delete"),
        note.display(),
        verb("removed", "would remove"),
        index.display()
    );
    if dry_run {
        return Ok(report);
    }
    // The rule is written first: a failure after it leaves a duplicate, never a loss.
    std::fs::write(target, with_requirement(&doc, &item))
        .map_err(|e| format!("{}: {e}", target.display()))?;
    std::fs::remove_file(note).map_err(|e| format!("{}: {e}", note.display()))?;
    if removed > 0 {
        let mut new_index = kept.join("\n");
        if old_index.ends_with('\n') {
            new_index.push('\n');
        }
        std::fs::write(&index, new_index).map_err(|e| format!("{}: {e}", index.display()))?;
    }
    Ok(report)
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
            "feedback stating a standing rule (could move to CLAUDE.md: hk memory --promote <note> --to <CLAUDE.md>)",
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

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hk-promote-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("memory")).unwrap();
        std::fs::create_dir_all(dir.join("repo")).unwrap();
        std::fs::write(
            dir.join("memory/MEMORY.md"),
            "- [Use rg](use-rg.md) — search\n- [Other](other.md) — keep me\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("memory/use-rg.md"),
            "---\nname: use rg\ntype: feedback\n---\n\nAlways search with rg.\nWhy: it is faster.\n",
        )
        .unwrap();
        dir
    }

    #[test]
    fn strips_frontmatter_and_builds_a_list_item() {
        assert_eq!(body("---\na: b\n---\n\nText.\n"), "Text.");
        assert_eq!(body("No frontmatter."), "No frontmatter.");
        assert_eq!(requirement("One.\n\nTwo."), "- One.\n\n  Two.\n");
    }

    #[test]
    fn appends_under_the_heading_creating_it_once() {
        let item = "- Never push to main.\n";
        assert_eq!(
            with_requirement("", item),
            "## Promoted from memory\n\n- Never push to main.\n"
        );
        let once = with_requirement("# Project\n\nIntro.\n", item);
        assert_eq!(
            once,
            "# Project\n\nIntro.\n\n## Promoted from memory\n\n- Never push to main.\n"
        );
        let twice = with_requirement(&format!("{once}\n## Later\n\nText.\n"), "- Second.\n");
        assert_eq!(
            twice,
            "# Project\n\nIntro.\n\n## Promoted from memory\n\n- Never push to main.\n- Second.\n\n## Later\n\nText.\n"
        );
    }

    #[test]
    fn promote_moves_the_note_into_the_instructions() {
        let d = folder("move");
        let note = d.join("memory/use-rg.md");
        let target = d.join("repo/CLAUDE.md");
        std::fs::write(&target, "# Repo\n").unwrap();
        let dry = promote(&note, &target, true).unwrap();
        assert!(
            dry.contains("would append to") && dry.contains("would remove 1 line(s)"),
            "{dry}"
        );
        assert!(note.is_file(), "a dry run writes nothing");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "# Repo\n");
        promote(&note, &target, false).unwrap();
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "# Repo\n\n## Promoted from memory\n\n- Always search with rg.\n  Why: it is faster.\n"
        );
        assert!(!note.exists());
        assert_eq!(
            std::fs::read_to_string(d.join("memory/MEMORY.md")).unwrap(),
            "- [Other](other.md) — keep me\n"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn promote_refuses_other_targets_and_non_notes() {
        let d = folder("refuse");
        let note = d.join("memory/use-rg.md");
        for bad in ["README.md", "claude.md", "CLAUDE.txt"] {
            let e = promote(&note, &d.join("repo").join(bad), false).unwrap_err();
            assert!(e.contains("not a CLAUDE.md or AGENTS.md"), "{e}");
        }
        assert!(promote(&note, &d.join("nope/CLAUDE.md"), false)
            .unwrap_err()
            .contains("no such folder"));
        assert!(promote(
            &d.join("memory/MEMORY.md"),
            &d.join("repo/AGENTS.md"),
            false
        )
        .unwrap_err()
        .contains("not a memory note"));
        assert!(note.is_file(), "nothing deleted after a refusal");
        promote(&note, &d.join("repo/AGENTS.md"), false).unwrap();
        assert!(
            d.join("repo/AGENTS.md").is_file(),
            "a missing target is created"
        );
        let _ = std::fs::remove_dir_all(&d);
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
