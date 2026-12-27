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
/// many, the remaining rules are named and Claude reads them. What is left is
/// for those names.
const MAX_CHARS: usize = 9_300;
/// The room for them.
const MAX_NAMES: usize = 500;

/// The `priority:` of a rule that does not say one. Claude Code ignores the
/// field. hk hands the lowest number first, so a set can hold back the rules
/// that only apply to some of the files their `paths:` match.
const PRIORITY: i64 = 50;

/// A rule file with a `paths:` list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub file: PathBuf,
    pub paths: Vec<String>,
    priority: i64,
    body: String,
}

/// The `priority:` of a rule's frontmatter.
fn priority(text: &str) -> i64 {
    text.lines()
        .skip(1)
        .take_while(|l| l.trim_end() != "---")
        .find_map(|l| l.strip_prefix("priority:")?.trim().parse().ok())
        .unwrap_or(PRIORITY)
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

/// The characters `[...]` stands for, and what follows it; `None` when the
/// `[` never closes, which makes the whole pattern invalid.
fn bracket(rest: &[char]) -> Option<(&[char], &[char])> {
    // A `]` right after `[` or `[!` is one of the characters.
    let from = usize::from(matches!(rest, ['!' | '^', ..])) + 1;
    let close = (from..rest.len()).find(|i| rest[*i] == ']')?;
    Some((&rest[..close], &rest[close + 1..]))
}

fn in_bracket(set: &[char], c: char) -> bool {
    let (not, set) = match set {
        ['!' | '^', set @ ..] => (true, set),
        set => (false, set),
    };
    let mut found = false;
    let mut i = 0;
    while i < set.len() {
        match set[i..] {
            [a, '-', b, ..] => {
                found |= (a..=b).contains(&c);
                i += 3;
            }
            [a, ..] => {
                found |= a == c;
                i += 1;
            }
            [] => break,
        }
    }
    found != not
}

/// `**` crosses folders, `*`, `?` and `[...]` do not; `\\` takes the next
/// character as it is.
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
        ['[', rest @ ..] => bracket(rest).is_some_and(|(set, rest)| {
            matches!(path, [c, p @ ..] if *c != '/' && in_bracket(set, *c) && glob(rest, p))
        }),
        ['\\', c, rest @ ..] => matches!(path, [d, p @ ..] if c == d && glob(rest, p)),
        [c, rest @ ..] => matches!(path, [d, p @ ..] if c == d && glob(rest, p)),
    }
}

fn matches(rule: &Rule, rel: &str) -> bool {
    let path: Vec<char> = rel.chars().collect();
    rule.paths.iter().flat_map(|p| expand(p)).any(|p| {
        let p = p.trim_start_matches("./");
        // As in Claude Code: a pattern without a slash matches at any depth,
        // and one that starts with it only from the base directory.
        let p = match p.strip_prefix('/') {
            Some(rooted) => rooted.to_string(),
            None if p.contains('/') => p.to_string(),
            None => format!("**/{p}"),
        };
        glob(&p.chars().collect::<Vec<char>>(), &path)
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
            let text = std::fs::read_to_string(&p).unwrap_or_default();
            if let Some((paths, body)) = parse(&text) {
                out.push(Rule {
                    file: p,
                    paths,
                    priority: priority(&text),
                    body,
                });
            }
        }
    }
}

/// The user's and the project's rules that apply to `file`, the ones that say
/// most about it first: by `priority`, then the narrowest `paths`, then the
/// longest, which is the hardest to find room for later.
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
    all.sort_by_key(|r| {
        let width: usize = r.paths.iter().map(|p| expand(p).len()).sum();
        (r.priority, width, std::cmp::Reverse(r.body.len()))
    });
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
/// Claude with the `used` characters the hook already has to say. Marks the
/// ones handed. One that found no room is only named, and is handed the next
/// time there is; one that never fits is named once.
pub fn hand_over(files: &[PathBuf], root: &Path, session: &str, used: usize) -> Option<String> {
    let room = MAX_CHARS.saturating_sub(used);
    let mut out = String::new();
    let mut left: Vec<String> = Vec::new();
    for rule in files.iter().flat_map(|f| applying(f, root)) {
        let name = rule.file.display().to_string();
        if left.contains(&name) || seen(session).contains(&name) {
            continue;
        }
        let block = format!(
            "[hk] rules for the file you just changed through the shell ({name}):\n{}\n\n",
            rule.body
        );
        let size = block.chars().count();
        if out.chars().count() + size <= room {
            mark(session, &rule.file);
            tally("hk", &rule.file);
            out.push_str(&block);
            continue;
        }
        if size > MAX_CHARS {
            mark(session, &rule.file);
        }
        tally("named", &rule.file);
        left.push(name);
    }
    if !left.is_empty() {
        out.push_str(&to_read(&left));
    }
    if out.is_empty() {
        return None;
    }
    out.push_str(
        "[hk] Check what you wrote against these rules and fix what does not follow them.",
    );
    Some(out)
}

/// The rules that found no room, by name. Past the cut Claude Code shows
/// none of what the hook says whole, so a long list ends early.
fn to_read(left: &[String]) -> String {
    let mut said =
        String::from("[hk] more rules apply to the file you just changed; read them now: ");
    for (i, name) in left.iter().enumerate() {
        if i > 0 && said.chars().count() + name.chars().count() > MAX_NAMES {
            let rest = left.len() - i;
            said.push_str(&format!(" and {rest} more (`hk rules FILE` lists them)"));
            break;
        }
        if i > 0 {
            said.push_str(", ");
        }
        said.push_str(name);
    }
    said.push('\n');
    said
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
             handed over by hk after a shell edit: {}\n  only named, for lack of room: {}",
            count("claude"),
            count("hk"),
            count("named")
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
    fn a_long_list_of_names_stays_under_the_cut() {
        let left: Vec<String> = (0..40)
            .map(|i| format!("/home/ana/projects/shop/.claude/rules/good-practices/{i}.md"))
            .collect();
        let said = to_read(&left);
        assert!(said.chars().count() + MAX_CHARS + 100 < 10_000, "{said}");
        assert!(said.contains("/0.md, ") && said.contains(" more (`hk rules FILE`"));
        assert!(to_read(&left[..2])
            .ends_with("/0.md, /home/ana/projects/shop/.claude/rules/good-practices/1.md\n"));
    }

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
        assert_eq!(priority("---\npaths: a\npriority: 80\n---\nb"), 80);
        assert_eq!(priority("---\npaths: a\n---\npriority: 3"), PRIORITY);
        // Always loaded: not hk's business.
        assert_eq!(parse("---\ndescription: x\n---\nb"), None);
        assert_eq!(parse("# no frontmatter"), None);
    }

    #[test]
    fn globs_match_like_claude_codes() {
        let rule = |p: &str| Rule {
            file: PathBuf::new(),
            paths: vec![p.into()],
            priority: PRIORITY,
            body: String::new(),
        };
        for (p, f, want) in [
            ("**/*.py", "a.py", true),
            ("**/*.py", "x/y/a.py", true),
            ("**/*.py", "a.pyi", false),
            ("*.py", "x/a.py", true),
            ("/*.py", "a.py", true),
            ("/*.py", "x/a.py", false),
            ("src/*.py", "x/src/a.py", false),
            ("**/[ab]*.py", "x/b1.py", true),
            ("**/[!ab]*.py", "x/b1.py", false),
            ("**/v[0-9].py", "v7.py", true),
            // An unclosed `[` matches nothing; escaped, it is itself.
            ("photos [2024/**", "photos [2024/a.png", false),
            ("photos \\[2024/**", "photos [2024/a.png", true),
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
