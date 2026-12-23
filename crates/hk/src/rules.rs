//! Path-scoped rules for files edited through the shell (`[rules]`).
//!
//! Claude Code loads a rule with `paths:` when a matching file is read or
//! edited with its own tools. A file written by `sed -i`, a redirection or a
//! script triggers nothing, so the code gets written without the rules that
//! were meant for it. hk sees the file change (see [`crate::hook`]) and hands
//! Claude the rules that match, once per session and rule.
//!
//! Rules Claude Code loads by itself are reported to hk by the
//! `InstructionsLoaded` hook and are not repeated.

use serde_json::Value;
use std::path::{Path, PathBuf};

/// Claude Code cuts the context a hook adds at 10,000 characters: past this
/// many, the remaining rules are named and Claude reads them.
const MAX_CHARS: usize = 7_000;

/// A rule file with a `paths:` list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub file: PathBuf,
    pub paths: Vec<String>,
    body: String,
}

/// The `paths:` of a rule's frontmatter and the text after it.
fn parse(text: &str) -> Option<(Vec<String>, String)> {
    let rest = text.strip_prefix("---")?.trim_start_matches('\r');
    let (front, body) = rest.strip_prefix('\n')?.split_once("\n---")?;
    let body = body.split_once('\n').map_or("", |(_, b)| b);
    let clean = |s: &str| s.trim().trim_matches(['"', '\'']).to_string();
    let mut paths = Vec::new();
    let mut inside = false;
    for l in front.lines() {
        if let Some(v) = l.strip_prefix("paths:") {
            inside = true;
            let v = v.trim();
            let v = v
                .strip_prefix('[')
                .and_then(|v| v.strip_suffix(']'))
                .unwrap_or(v);
            paths.extend(split_list(v).iter().map(|p| clean(p)));
        } else if let Some(item) = l.trim_start().strip_prefix("- ").filter(|_| inside) {
            paths.push(clean(item));
        } else if !l.starts_with([' ', '\t', '#']) {
            inside = false;
        }
    }
    paths.retain(|p| !p.is_empty());
    (!paths.is_empty()).then(|| (paths, body.trim().to_string()))
}

/// Split at commas outside `{}`.
fn split_list(s: &str) -> Vec<&str> {
    let (mut out, mut depth, mut from) = (Vec::new(), 0usize, 0);
    for (i, c) in s.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                out.push(&s[from..i]);
                from = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[from..]);
    out
}

/// `a.{ts,tsx}` -> `a.ts`, `a.tsx`.
fn expand(glob: &str) -> Vec<String> {
    let Some(open) = glob.find('{') else {
        return vec![glob.to_string()];
    };
    let mut depth = 0;
    let Some(close) = glob[open..].char_indices().find_map(|(i, c)| {
        depth += i32::from(c == '{') - i32::from(c == '}');
        (depth == 0).then_some(open + i)
    }) else {
        return vec![glob.to_string()];
    };
    split_list(&glob[open + 1..close])
        .iter()
        .flat_map(|x| expand(&format!("{}{x}{}", &glob[..open], &glob[close + 1..])))
        .collect()
}

/// `**` crosses folders, `*` and `?` do not.
fn glob(pattern: &[char], path: &[char]) -> bool {
    match pattern {
        [] => path.is_empty(),
        ['*', '*', '/', rest @ ..] => {
            glob(rest, path)
                || (0..path.len()).any(|i| path[i] == '/' && glob(rest, &path[i + 1..]))
        }
        ['*', '*', rest @ ..] => (0..=path.len()).any(|i| glob(rest, &path[i..])),
        ['*', rest @ ..] => (0..=path.len())
            .take_while(|i| *i == 0 || path[i - 1] != '/')
            .any(|i| glob(rest, &path[i..])),
        ['?', rest @ ..] => matches!(path, [c, p @ ..] if *c != '/' && glob(rest, p)),
        [c, rest @ ..] => matches!(path, [d, p @ ..] if c == d && glob(rest, p)),
    }
}

fn matches(rule: &Rule, rel: &str) -> bool {
    let path: Vec<char> = rel.chars().collect();
    rule.paths.iter().flat_map(|p| expand(p)).any(|p| {
        let p: Vec<char> = p.trim_start_matches("./").chars().collect();
        glob(&p, &path)
    })
}

fn read_dir(dir: &Path, depth: usize, out: &mut Vec<Rule>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            if depth > 0 {
                read_dir(&p, depth - 1, out);
            }
        } else if p.extension().is_some_and(|e| e == "md") {
            if let Some((paths, body)) = std::fs::read_to_string(&p).ok().and_then(|t| parse(&t)) {
                out.push(Rule {
                    file: p,
                    paths,
                    body,
                });
            }
        }
    }
}

/// The user's and the project's rules that apply to `file`.
pub fn applying(file: &Path, root: &Path) -> Vec<Rule> {
    let mut all = Vec::new();
    read_dir(
        &crate::prune_sources::claude_dir().join("rules"),
        4,
        &mut all,
    );
    read_dir(&root.join(".claude").join("rules"), 4, &mut all);
    let Ok(rel) = file.strip_prefix(root) else {
        return Vec::new();
    };
    let rel = rel.to_string_lossy().replace('\\', "/");
    all.retain(|r| matches(r, &rel));
    all
}

fn seen_file(session: &str) -> PathBuf {
    crate::session::file(session, "rules")
}

fn seen(session: &str) -> Vec<String> {
    std::fs::read_to_string(seen_file(session))
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect()
}

fn mark(session: &str, file: &Path) -> bool {
    let mut all = seen(session);
    let f = file.display().to_string();
    if all.contains(&f) {
        return false;
    }
    all.push(f);
    crate::session::write(&seen_file(session), &(all.join("\n") + "\n"));
    true
}

/// After a compaction the rules handed over are gone from the context.
pub fn forget(session: &str) {
    let _ = std::fs::remove_file(seen_file(session));
}

fn tally_file() -> PathBuf {
    crate::paths::data_dir().join("rules.txt")
}

fn tally(how: &str, rule: &Path) {
    use std::io::Write;
    let f = tally_file();
    let _ = f.parent().map(crate::paths::create_private_dir);
    if let Ok(mut f) = crate::paths::private().create(true).append(true).open(f) {
        let name = rule.file_name().unwrap_or_default().to_string_lossy();
        let _ = writeln!(f, "{} {how} {name}", crate::paths::now());
    }
}

/// `InstructionsLoaded`: Claude Code put a path-scoped rule in the context.
pub fn loaded(input: &Value, session: &str) {
    let path = input["file_path"].as_str().map(Path::new);
    let Some(p) = path.filter(|_| input["load_reason"] == "path_glob_match") else {
        return;
    };
    if mark(session, p) {
        tally("claude", p);
    }
}

/// The rules for `files` that this session has not got yet, to hand to
/// Claude. Marks them as handed.
pub fn hand_over(files: &[PathBuf], root: &Path, session: &str) -> Option<String> {
    let mut out = String::new();
    let mut left = Vec::new();
    for rule in files.iter().flat_map(|f| applying(f, root)) {
        if !mark(session, &rule.file) {
            continue;
        }
        tally("hk", &rule.file);
        if out.chars().count() + rule.body.chars().count() > MAX_CHARS {
            left.push(rule.file.display().to_string());
        } else {
            out.push_str(&format!(
                "[hk] rules for the file you just changed through the shell ({}):\n{}\n\n",
                rule.file.display(),
                rule.body
            ));
        }
    }
    if !left.is_empty() {
        out.push_str(&format!(
            "[hk] more rules apply to the file you just changed; read them now: {}\n",
            left.join(", ")
        ));
    }
    if out.is_empty() {
        return None;
    }
    out.push_str(
        "[hk] Check what you wrote against these rules and fix what does not follow them.",
    );
    Some(out)
}

/// `hk rules [FILE]`: the rules that apply to a file, or how rules reached
/// Claude so far.
pub fn report(file: Option<&Path>, cwd: &Path) -> String {
    let Some(file) = file else {
        let text = std::fs::read_to_string(tally_file()).unwrap_or_default();
        let count = |how: &str| {
            text.lines()
                .filter(|l| l.split(' ').nth(1) == Some(how))
                .count()
        };
        return format!(
            "Path-scoped rules that reached Claude:\n  loaded by Claude Code: {}\n  \
             handed over by hk after a shell edit: {}",
            count("claude"),
            count("hk")
        );
    };
    let file = cwd.join(file);
    let rules = applying(&file, &crate::paths::project_root(cwd));
    if rules.is_empty() {
        return format!("No path-scoped rule applies to {}.", file.display());
    }
    let names: Vec<String> = rules.iter().map(|r| r.file.display().to_string()).collect();
    names.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_every_way_to_write_paths() {
        let list = "---\ndescription: x\npaths:\n  - \"**/*.py\"\n  - 'a/*.md'\n---\n# T\nbody\n";
        assert_eq!(
            parse(list),
            Some((vec!["**/*.py".into(), "a/*.md".into()], "# T\nbody".into()))
        );
        let line = "---\npaths: **/*.{ts,tsx}, src/**\n---\nb";
        assert_eq!(parse(line).unwrap().0, ["**/*.{ts,tsx}", "src/**"]);
        let flow = "---\npaths: [\"*.rs\", 'b']\nother:\n  - no\n---\nb";
        assert_eq!(parse(flow).unwrap().0, ["*.rs", "b"]);
        // Always loaded: not hk's business.
        assert_eq!(parse("---\ndescription: x\n---\nb"), None);
        assert_eq!(parse("# no frontmatter"), None);
    }

    #[test]
    fn globs_match_like_claude_codes() {
        let rule = |p: &str| Rule {
            file: PathBuf::new(),
            paths: vec![p.into()],
            body: String::new(),
        };
        for (p, f, want) in [
            ("**/*.py", "a.py", true),
            ("**/*.py", "x/y/a.py", true),
            ("**/*.py", "a.pyi", false),
            ("*.py", "x/a.py", false),
            ("**/*.{ts,tsx}", "x/a.tsx", true),
            ("src/**", "src/x/a.go", true),
            ("src/**/*.go", "src/a.go", true),
            ("**/Dockerfile*", "d/Dockerfile.dev", true),
            (
                ".github/workflows/*.y?ml",
                ".github/workflows/ci.yaml",
                true,
            ),
            (
                ".github/workflows/*.y?ml",
                ".github/workflows/a/ci.yaml",
                false,
            ),
        ] {
            assert_eq!(matches(&rule(p), f), want, "{p} {f}");
        }
    }
}
