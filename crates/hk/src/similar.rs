//! PostToolUse on Edit/Write: say when a function just written looks like one
//! the project already has, so it can be reused instead of duplicated.
//!
//! A function becomes a set of facts: the names it calls, the attributes it
//! reads, the capitalised names it uses (classes, constants), its parameters,
//! the exceptions it raises and the file paths it names. Two functions are
//! alike when their sets overlap (Jaccard). Measured on a 1,291-function
//! Python project (hyperrel's `--code` benchmark): from 0.7 the 45 pairs
//! found were real copies (the same `sh()` helper in three modules, the same
//! `set_cap` in three), below that shared patterns start to dominate.
//!
//! Python only, read with a line and token scanner: no process is spawned and
//! no parser is linked. The index is cached per project and refreshed by file
//! modification time, so a check costs a directory walk and a few set
//! comparisons. It only advises: nothing is blocked.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Directories never indexed.
const SKIP: &[&str] = &[
    "target",
    "node_modules",
    "dist",
    "build",
    "venv",
    "__pycache__",
    "site-packages",
];
/// A project this large is not walked on every edit.
const MAX_FILES: usize = 20_000;
/// Hits reported per edit.
const MAX_HITS: usize = 3;
const KEYWORDS: &[&str] = &[
    "if", "elif", "else", "for", "while", "return", "yield", "def", "class", "lambda", "and", "or",
    "not", "in", "is", "with", "as", "try", "except", "finally", "raise", "assert", "del", "pass",
    "break", "continue", "global", "nonlocal", "import", "from", "await", "async", "None", "True",
    "False", "match", "case",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Func {
    /// `Class.method` or `function`.
    pub name: String,
    /// 1-based lines of the `def` and of the last body line.
    pub line: usize,
    pub end: usize,
    pub facts: BTreeSet<String>,
}

/// Every function and method of a Python source, with its facts.
pub fn python_functions(src: &str) -> Vec<Func> {
    let lines: Vec<&str> = src.lines().collect();
    let mut classes: Vec<(usize, String)> = Vec::new();
    let mut out = Vec::new();
    for (i, raw) in lines.iter().enumerate() {
        let text = raw.trim_start();
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        let indent = raw.len() - text.len();
        classes.retain(|(ci, _)| *ci < indent);
        if let Some(rest) = text.strip_prefix("class ") {
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            classes.push((indent, name));
            continue;
        }
        let Some(rest) = text
            .strip_prefix("def ")
            .or_else(|| text.strip_prefix("async def "))
        else {
            continue;
        };
        let name: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if name.is_empty() {
            continue;
        }
        let (sig, body_start) = signature(&lines, i);
        let end = body_end(&lines, body_start, indent);
        let body = lines[body_start.min(lines.len())..end].join("\n");
        let mut facts = params(&sig);
        facts.extend(body_facts(&body));
        let qualified = match classes.last() {
            Some((_, c)) => format!("{c}.{name}"),
            None => name,
        };
        out.push(Func {
            name: qualified,
            line: i + 1,
            end: end.max(i + 1),
            facts,
        });
    }
    out
}

/// The `def` line through the `:` that ends it, and the first body line.
fn signature(lines: &[&str], start: usize) -> (String, usize) {
    let mut sig = String::new();
    let mut depth = 0i32;
    for (k, line) in lines.iter().enumerate().skip(start) {
        for c in line.chars() {
            match c {
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth -= 1,
                _ => {}
            }
        }
        sig.push_str(line);
        sig.push(' ');
        if depth <= 0 && line.trim_end().ends_with(':') {
            return (sig, k + 1);
        }
    }
    (sig, lines.len())
}

/// One past the last line indented deeper than the `def`.
fn body_end(lines: &[&str], from: usize, indent: usize) -> usize {
    let mut end = from;
    for (k, line) in lines.iter().enumerate().skip(from) {
        let text = line.trim_start();
        if text.is_empty() {
            continue;
        }
        if line.len() - text.len() <= indent {
            break;
        }
        end = k + 1;
    }
    end
}

fn params(sig: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let (Some(open), Some(close)) = (sig.find('('), sig.rfind(')')) else {
        return out;
    };
    if close <= open {
        return out;
    }
    let mut depth = 0;
    let mut cur = String::new();
    let mut parts = Vec::new();
    for c in sig[open + 1..close].chars() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    parts.push(cur);
    for p in parts {
        let name: String = p
            .trim()
            .trim_start_matches('*')
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if !name.is_empty() && name != "self" && name != "cls" {
            out.insert(format!("param:{name}"));
        }
    }
    out
}

/// calls, attr, uses, raises and path facts of a body, strings and comments
/// kept out of the names.
fn body_facts(body: &str) -> BTreeSet<String> {
    let chars: Vec<char> = body.chars().collect();
    let mut out = BTreeSet::new();
    let mut i = 0;
    let mut after_dot = false;
    let mut after_raise = false;
    while i < chars.len() {
        let c = chars[i];
        if c == '#' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '"' || c == '\'' {
            let (lit, next) = string_literal(&chars, i);
            if (lit.starts_with('/') || lit.starts_with("~/"))
                && !lit.contains(char::is_whitespace)
                && lit.len() < 120
            {
                out.insert(format!("path:{lit}"));
            }
            i = next;
            after_dot = false;
            continue;
        }
        if c.is_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            // a string prefix (f"", r'', b"") is not a name
            if i < chars.len() && (chars[i] == '"' || chars[i] == '\'') && word.len() <= 2 {
                continue;
            }
            let mut j = i;
            while j < chars.len() && chars[j] == ' ' {
                j += 1;
            }
            let called = j < chars.len() && chars[j] == '(';
            if word == "raise" {
                after_raise = true;
            } else if !KEYWORDS.contains(&word.as_str()) {
                if after_raise && !after_dot {
                    out.insert(format!("raises:{word}"));
                }
                if called {
                    out.insert(format!("calls:{word}"));
                } else if after_dot {
                    out.insert(format!("attr:{word}"));
                } else if word.starts_with(|c: char| c.is_uppercase()) {
                    out.insert(format!("uses:{word}"));
                }
                after_raise = false;
            }
            after_dot = false;
            continue;
        }
        if c == '\n' {
            after_raise = false;
        }
        if !c.is_whitespace() {
            after_dot = c == '.';
        }
        i += 1;
    }
    out
}

/// The text of a string literal starting at `i`, and the index after it.
fn string_literal(chars: &[char], i: usize) -> (String, usize) {
    let q = chars[i];
    let triple = chars.get(i + 1) == Some(&q) && chars.get(i + 2) == Some(&q);
    let mut k = if triple { i + 3 } else { i + 1 };
    let start = k;
    while k < chars.len() {
        if chars[k] == '\\' {
            k += 2;
            continue;
        }
        if chars[k] == q
            && (!triple || (chars.get(k + 1) == Some(&q) && chars.get(k + 2) == Some(&q)))
        {
            let lit: String = chars[start..k].iter().collect();
            return (lit, if triple { k + 3 } else { k + 1 });
        }
        if !triple && chars[k] == '\n' {
            break;
        }
        k += 1;
    }
    (String::new(), k.min(chars.len()))
}

pub fn jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    let inter = a.intersection(b).count();
    let union = a.len() + b.len() - inter;
    if union == 0 {
        0.0
    } else {
        inter as f64 / union as f64
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct FileEntry {
    mtime: u64,
    size: u64,
    funcs: Vec<Func>,
}

/// Functions of every Python file under a project root, by relative path.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Index {
    files: BTreeMap<String, FileEntry>,
}

fn cache_file(dir: &Path, root: &Path) -> PathBuf {
    // FNV-1a of the root path: one cache per project
    let mut h: u64 = 0xcbf29ce484222325;
    for b in root.to_string_lossy().bytes() {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    dir.join(format!("{h:016x}.json"))
}

fn python_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let name = e.file_name();
            let name = name.to_string_lossy();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if !name.starts_with('.') && !SKIP.contains(&name.as_ref()) {
                    stack.push(e.path());
                }
            } else if ft.is_file() && name.ends_with(".py") {
                out.push(e.path());
                if out.len() > MAX_FILES {
                    return Vec::new();
                }
            }
        }
    }
    out
}

fn stamp(path: &Path) -> Option<(u64, u64)> {
    let m = std::fs::metadata(path).ok()?;
    let mtime = m
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos() as u64;
    Some((mtime, m.len()))
}

impl Index {
    /// Load the cache in `dir`, refresh changed files, save if anything moved.
    pub fn refresh(root: &Path, dir: &Path) -> Index {
        let cache = cache_file(dir, root);
        let mut idx: Index = std::fs::read_to_string(&cache)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let mut changed = false;
        let mut seen = BTreeSet::new();
        for path in python_files(root) {
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let rel = rel.to_string_lossy().to_string();
            let Some((mtime, size)) = stamp(&path) else {
                continue;
            };
            seen.insert(rel.clone());
            if idx
                .files
                .get(&rel)
                .is_some_and(|e| e.mtime == mtime && e.size == size)
            {
                continue;
            }
            let funcs = std::fs::read_to_string(&path)
                .map(|s| python_functions(&s))
                .unwrap_or_default();
            idx.files.insert(rel, FileEntry { mtime, size, funcs });
            changed = true;
        }
        let before = idx.files.len();
        idx.files.retain(|k, _| seen.contains(k));
        changed |= idx.files.len() != before;
        if changed && crate::paths::create_private_dir(dir).is_ok() {
            if let Ok(text) = serde_json::to_string(&idx) {
                let tmp = cache.with_extension("tmp");
                if std::fs::write(&tmp, text).is_ok() {
                    let _ = std::fs::rename(&tmp, &cache);
                }
            }
        }
        idx
    }
}

#[derive(Debug, PartialEq)]
pub struct Hit {
    pub func: String,
    pub line: usize,
    pub other: String,
    pub other_path: String,
    pub other_line: usize,
    pub score: f64,
}

/// Functions of `file` (relative to the index root) touched by `snippets`
/// (all of them when `snippets` is None), each with its closest match
/// elsewhere in the project when that reaches `threshold`.
pub fn hits(
    idx: &Index,
    file: &str,
    source: &str,
    snippets: Option<&[String]>,
    threshold: f64,
    min_facts: usize,
) -> Vec<Hit> {
    let funcs = python_functions(source);
    let touched: Vec<&Func> = match snippets {
        None => funcs.iter().collect(),
        Some(snips) => {
            let spans: Vec<(usize, usize)> = snips
                .iter()
                .filter(|s| !s.trim().is_empty())
                .filter_map(|s| {
                    let at = source.find(s.as_str())?;
                    let l0 = source[..at].matches('\n').count() + 1;
                    Some((l0, l0 + s.matches('\n').count()))
                })
                .collect();
            funcs
                .iter()
                .filter(|f| spans.iter().any(|&(a, b)| f.line <= b && a <= f.end))
                .collect()
        }
    };
    let mut out: Vec<Hit> = Vec::new();
    for f in touched.into_iter().filter(|f| f.facts.len() >= min_facts) {
        let best = idx
            .files
            .iter()
            .flat_map(|(path, e)| e.funcs.iter().map(move |g| (path, g)))
            .filter(|(path, g)| !(path.as_str() == file && g.name == f.name))
            .filter(|(_, g)| g.facts.len() >= min_facts)
            .map(|(path, g)| (jaccard(&f.facts, &g.facts), path, g))
            .max_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        if let Some((score, path, g)) = best {
            if score >= threshold {
                out.push(Hit {
                    func: f.name.clone(),
                    line: f.line,
                    other: g.name.clone(),
                    other_path: path.clone(),
                    other_line: g.line,
                    score,
                });
            }
        }
    }
    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out.truncate(MAX_HITS);
    out
}

/// The note for an edited Python file, or None.
pub fn process(
    path: &Path,
    cfg: &crate::config::Config,
    snippets: Option<&[String]>,
) -> Option<String> {
    if !cfg.similar.enabled || path.extension().and_then(|e| e.to_str()) != Some("py") {
        return None;
    }
    let root = crate::paths::project_root(path.parent()?);
    let rel = path.strip_prefix(&root).ok()?.to_string_lossy().to_string();
    let source = std::fs::read_to_string(path).ok()?;
    let idx = Index::refresh(&root, &crate::paths::data_dir().join("similar"));
    let found = hits(
        &idx,
        &rel,
        &source,
        snippets,
        cfg.similar.threshold,
        cfg.similar.min_facts,
    );
    if found.is_empty() {
        return None;
    }
    let lines: Vec<String> = found
        .iter()
        .map(|h| {
            format!(
                "hk: `{}` ({}:{}) looks like `{}` ({}:{}), {:.0}% of their calls, names and params shared: reuse it, or keep both on purpose",
                h.func,
                rel,
                h.line,
                h.other,
                h.other_path,
                h.other_line,
                h.score * 100.0
            )
        })
        .collect();
    Some(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SH: &str = r#"
import subprocess

CMD_TIMEOUT = 10


def sh(*cmd):
    try:
        r = subprocess.run(cmd, capture_output=True, text=True, timeout=CMD_TIMEOUT)
    except (OSError, subprocess.TimeoutExpired):
        return None
    return r.stdout if r.returncode == 0 else None
"#;

    #[test]
    fn extracts_calls_attrs_names_params_paths_and_raises() {
        let src = r#"
class Plant:
    def read(self, path, *, timeout=2):
        # not_a_call(x)
        text = Path("/proc/meminfo").read_text()
        if not text:
            raise ValueError("empty")
        return self.parse(text).value
"#;
        let fs = python_functions(src);
        assert_eq!(fs.len(), 1);
        let f = &fs[0];
        assert_eq!(f.name, "Plant.read");
        assert_eq!((f.line, f.end), (3, 8));
        let want = [
            "param:path",
            "param:timeout",
            "calls:Path",
            "calls:read_text",
            "path:/proc/meminfo",
            "raises:ValueError",
            "calls:ValueError",
            "calls:parse",
            "attr:value",
        ];
        for w in want {
            assert!(f.facts.contains(w), "missing {w} in {:?}", f.facts);
        }
        assert!(!f
            .facts
            .iter()
            .any(|x| x.contains("not_a_call") || x.contains("self")));
    }

    #[test]
    fn multi_line_signatures_and_nested_classes_end_where_the_body_ends() {
        let src = "def f(\n    a,\n    b=(1, 2),\n):\n    return g(a)\n\n\ndef h():\n    pass\n";
        let fs = python_functions(src);
        assert_eq!(
            fs.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
            ["f", "h"]
        );
        assert_eq!(fs[0].end, 5);
        assert!(fs[0].facts.contains("param:b"));
        assert!(fs[0].facts.contains("calls:g"));
    }

    /// A throwaway directory, removed on drop.
    struct Tmp(PathBuf);
    impl Tmp {
        fn new(name: &str) -> Tmp {
            let d = std::env::temp_dir().join(format!("hk-similar-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Tmp(d)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn project(name: &str, files: &[(&str, &str)]) -> (Tmp, Tmp) {
        let root = Tmp::new(&format!("{name}-root"));
        for (p, text) in files {
            let path = root.path().join(p);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        (root, Tmp::new(&format!("{name}-cache")))
    }

    #[test]
    fn a_copied_helper_is_found_and_a_function_is_not_its_own_match() {
        let (root, cache) = project("copied", &[
            ("a/live.py", SH),
            ("b/live.py", SH),
            ("c.py", "def other():\n    return 1\n"),
        ]);
        let idx = Index::refresh(root.path(), cache.path());
        let found = hits(&idx, "a/live.py", SH, None, 0.7, 6);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].other_path, "b/live.py");
        assert_eq!(found[0].other, "sh");
        assert!((found[0].score - 1.0).abs() < 1e-9);
        let alone = Index::refresh(root.path(), Tmp::new("copied-cache2").path());
        let single = hits(&alone, "c.py", "def other():\n    return 1\n", None, 0.7, 6);
        assert!(single.is_empty());
    }

    #[test]
    fn small_or_different_functions_stay_quiet() {
        let different = "def g(x):\n    y = json.loads(x)\n    return y.get('a')\n";
        let (root, cache) = project("quiet", &[("a.py", SH), ("b.py", different)]);
        let idx = Index::refresh(root.path(), cache.path());
        assert!(hits(&idx, "b.py", different, None, 0.7, 6).is_empty()); // under min_facts
        assert!(hits(&idx, "b.py", different, None, 0.7, 1).is_empty()); // nothing alike
    }

    #[test]
    fn an_edit_checks_only_the_functions_it_touched() {
        let file = format!("{SH}\n\ndef unrelated(a, b, c, d, e, f):\n    return a\n");
        let (root, cache) = project("edit", &[("x.py", &file), ("y.py", SH)]);
        let idx = Index::refresh(root.path(), cache.path());
        let snip = vec!["    return a".to_string()];
        assert!(hits(&idx, "x.py", &file, Some(&snip), 0.7, 6).is_empty());
        let snip = vec!["except (OSError, subprocess.TimeoutExpired):".to_string()];
        assert_eq!(hits(&idx, "x.py", &file, Some(&snip), 0.7, 6).len(), 1);
    }

    #[test]
    fn the_cache_follows_changes_and_deletions() {
        let (root, cache) = project("cache", &[("a.py", SH), ("b.py", SH)]);
        assert_eq!(Index::refresh(root.path(), cache.path()).files.len(), 2);
        std::fs::remove_file(root.path().join("b.py")).unwrap();
        let idx = Index::refresh(root.path(), cache.path());
        assert_eq!(idx.files.len(), 1);
        assert!(hits(&idx, "a.py", SH, None, 0.7, 6).is_empty());
    }
}

#[cfg(test)]
mod calibrate {
    use super::*;

    /// `HK_SIMILAR_ROOT=/some/project cargo test -p hk --lib calibrate -- --ignored --nocapture`
    /// prints how many function pairs reach each threshold, and the top ones.
    #[test]
    #[ignore]
    fn pairs_by_threshold() {
        let root = PathBuf::from(std::env::var("HK_SIMILAR_ROOT").expect("HK_SIMILAR_ROOT"));
        let idx = Index::refresh(&root, &std::env::temp_dir().join("hk-similar-calibrate"));
        let all: Vec<(&String, &Func)> = idx
            .files
            .iter()
            .flat_map(|(p, e)| e.funcs.iter().map(move |f| (p, f)))
            .filter(|(p, f)| f.facts.len() >= 6 && !p.starts_with("tests"))
            .collect();
        let mut pairs = Vec::new();
        for i in 0..all.len() {
            for j in i + 1..all.len() {
                let s = jaccard(&all[i].1.facts, &all[j].1.facts);
                if s >= 0.5 {
                    pairs.push((s, i, j));
                }
            }
        }
        pairs.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
        println!("{} functions with 6+ facts", all.len());
        for t in [0.5, 0.6, 0.7, 0.8, 0.9] {
            println!("  >= {t}: {} pairs", pairs.iter().filter(|p| p.0 >= t).count());
        }
        for (s, i, j) in pairs.iter().filter(|p| p.0 >= 0.6 && p.0 < 0.75).take(15) {
            println!("  {s:.2} {}:{} ~ {}:{}", all[*i].0, all[*i].1.name, all[*j].0, all[*j].1.name);
        }
    }
}
