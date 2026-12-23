//! Minimal, conservative parsing of Bash tool commands for the rewrite.
//!
//! A command line is first split into its `&&`/`||`/`;` list
//! ([`split_chain`]); each part is then rewritten on its own when it is a
//! *simple* command: optional `NAME=value` assignments, then words. Two pipeline shapes are also
//! recognised (see [`parse_pipeline`]): a trailing `2>&1`, and
//! `cmd 2>&1 | tail|head -N` or `cmd 2>&1 | grep ...`. Anything else with
//! pipes, redirections, lists, subshells, command substitution, or newlines
//! is left untouched. The suffix after the assignments is passed to
//! `hk run` verbatim, so Bash still does the real quoting and expansion; our
//! tokenisation is only used to pick a filter.

#[derive(Debug, PartialEq, Eq)]
pub struct Simple<'a> {
    /// `cd DIR && ` including the trailing space, or empty.
    pub prefix: &'a str,
    /// `A=1 B=2 ` including the trailing space, or empty.
    pub env: &'a str,
    /// The command itself, verbatim.
    pub rest: &'a str,
    /// `rest` split into words with quotes removed.
    pub words: Vec<String>,
}

pub fn parse(command: &str) -> Option<Simple<'_>> {
    let command = command.trim();
    let (prefix, body) = split_cd_prefix(command);
    if has_metachars(body) {
        return None;
    }
    let words = split_words(body)?;
    let n_env = words.iter().take_while(|w| is_assignment(w)).count();
    if n_env == words.len() {
        return None;
    }
    // Locate the verbatim start of the first non-assignment word.
    let mut idx = 0;
    for _ in 0..n_env {
        idx = skip_word(body, idx);
    }
    let rest_start = idx + body[idx..].len() - body[idx..].trim_start().len();
    let first = &words[n_env];
    if first.contains('$') || first.contains('`') {
        return None;
    }
    Some(Simple {
        prefix,
        env: &body[..rest_start],
        rest: &body[rest_start..],
        words: words[n_env..].to_vec(),
    })
}

/// What follows the left command of a recognised pipeline.
#[derive(Debug, PartialEq, Eq)]
pub enum PipeKind {
    /// `| tail -N` or `| head -N`: keeps a bounded slice of the output.
    Slice,
    /// `| grep ...`: selects lines.
    Grep,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Pipe<'a> {
    pub kind: PipeKind,
    /// The right-hand stage, verbatim (`tail -20`).
    pub stage: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Pipeline<'a> {
    /// The left command, without its `2>&1`.
    pub left: Simple<'a>,
    /// True when the left command merged stderr into stdout (`2>&1` or `|&`).
    pub merged: bool,
    pub pipe: Option<Pipe<'a>>,
}

/// Parse a simple command, optionally followed by `2>&1`, optionally piped
/// into one `tail`/`head`/`grep` stage. When stderr was not merged into the
/// pipe, the caller must run `hk run --stdout-only` so the stage still sees
/// stdout alone.
pub fn parse_pipeline(command: &str) -> Option<Pipeline<'_>> {
    let command = command.trim();
    let (prefix, body) = split_cd_prefix(command);
    let (left, right, pipe_amp) = match top_level_pipe(body) {
        Some(i) if body[i + 1..].starts_with('&') => (&body[..i], Some(&body[i + 2..]), true),
        Some(i) => (&body[..i], Some(&body[i + 1..]), false),
        None => (body, None, false),
    };
    let left = left.trim_end();
    let (left, merged) = match left.strip_suffix("2>&1") {
        Some(l) if l.ends_with(char::is_whitespace) => (l.trim_end(), true),
        _ => (left, false),
    };
    let mut simple = parse(left)?;
    if !simple.prefix.is_empty() {
        return None; // `cd a && cd b && ...`
    }
    simple.prefix = prefix;
    let merged = merged || pipe_amp;
    let pipe = match right {
        None => None,
        Some(r) => {
            let stage = r.trim();
            if stage.is_empty() || has_metachars(stage) {
                return None;
            }
            let words = split_words(stage)?;
            let kind = match words.first().map(String::as_str)? {
                "tail" | "head" if is_slice_args(&words[1..]) => PipeKind::Slice,
                "grep" | "egrep" | "fgrep" => PipeKind::Grep,
                _ => return None,
            };
            Some(Pipe { kind, stage })
        }
    };
    Some(Pipeline {
        left: simple,
        merged,
        pipe,
    })
}

/// `-20`, `-n 20`, `-n20`, `--lines=20`, `--lines 20`: a bounded slice of stdin.
fn is_slice_args(args: &[String]) -> bool {
    let num = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    match args {
        [a] => {
            a.strip_prefix("-n").is_some_and(num)
                || a.strip_prefix('-').is_some_and(num)
                || a.strip_prefix("--lines=").is_some_and(num)
        }
        [f, n] => (f == "-n" || f == "--lines") && num(n),
        _ => false,
    }
}

/// Byte index of the single top-level `|` (not `||`, not quoted). `None`
/// when there is no pipe or more than one.
fn top_level_pipe(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut found = None;
    let (mut sq, mut dq) = (false, false);
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' if !sq => i += 1,
            b'\'' if !dq => sq = !sq,
            b'"' if !sq => dq = !dq,
            b'|' if !sq && !dq => {
                if b.get(i + 1) == Some(&b'|') || found.is_some() {
                    return None;
                }
                found = Some(i);
            }
            _ => {}
        }
        i += 1;
    }
    found
}

/// One command of a `&&` / `||` / `;` / newline list.
#[derive(Debug, PartialEq, Eq)]
pub struct Part<'a> {
    /// The command, verbatim, including surrounding whitespace.
    pub text: &'a str,
    /// The separator that follows it (`&&`, `||`, `;`, a newline), or empty.
    pub sep: &'a str,
}

/// Split a command line into its top-level list. Separators inside quotes,
/// `$(...)`, subshells and backticks are ignored. Returns `None` for shapes
/// we refuse to touch at all: heredocs, background `&`, comments, `case`
/// arms and unbalanced quotes or parentheses.
pub fn split_chain(s: &str) -> Option<Vec<Part<'_>>> {
    let b = s.as_bytes();
    let (mut sq, mut dq, mut bt) = (false, false, false);
    let mut depth = 0i32;
    let mut parts = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if sq {
            if c == b'\'' {
                sq = false;
            }
            i += 1;
            continue;
        }
        let sep_len = match c {
            b'\\' => {
                i += 2;
                continue;
            }
            b'"' => {
                dq = !dq;
                0
            }
            _ if dq => 0,
            b'\'' => {
                sq = true;
                0
            }
            b'`' => {
                bt = !bt;
                0
            }
            _ if bt => 0,
            b'(' => {
                depth += 1;
                0
            }
            b')' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
                0
            }
            b'<' if b.get(i + 1) == Some(&b'<') => return None,
            b'#' if i == 0 || b[i - 1].is_ascii_whitespace() => return None,
            _ if depth > 0 => 0,
            b'&' if b.get(i + 1) == Some(&b'&') => 2,
            b'&' => {
                let prev = i.checked_sub(1).map(|j| b[j]);
                // `2>&1`, `&>file`, `|&`: redirections, not separators.
                if !matches!(prev, Some(b'>' | b'|')) && b.get(i + 1) != Some(&b'>') {
                    return None; // background job
                }
                0
            }
            b'|' if b.get(i + 1) == Some(&b'|') => 2,
            b';' if b.get(i + 1) == Some(&b';') => return None,
            b';' | b'\n' => 1,
            _ => 0,
        };
        if sep_len > 0 {
            parts.push(Part {
                text: &s[start..i],
                sep: &s[i..i + sep_len],
            });
            i += sep_len;
            start = i;
        } else {
            i += 1;
        }
    }
    if sq || dq || bt || depth != 0 {
        return None;
    }
    parts.push(Part {
        text: &s[start..],
        sep: "",
    });
    Some(parts)
}

/// The command of a list part whose output goes to a file (`cmd > f`,
/// `cmd >> f`, `cmd &> f`), without the redirection. `None` when it goes
/// anywhere else (`/dev/null`, another descriptor) or through a pipe first.
/// A leading `do`, `then` or `else` is dropped.
pub fn sent_to_file(part: &str) -> Option<&str> {
    let s = part.trim();
    let s = ["do ", "then ", "else "]
        .iter()
        .find_map(|k| s.strip_prefix(k))
        .unwrap_or(s);
    let b = s.as_bytes();
    let (mut sq, mut dq) = (false, false);
    let mut end = None;
    let mut to_file = false;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' if !sq => i += 1,
            b'\'' if !dq => sq = !sq,
            b'"' if !sq => dq = !dq,
            b'|' if !sq && !dq => return None,
            b'>' if !sq && !dq => {
                let fd = i.checked_sub(1).map(|j| b[j]);
                let start = if matches!(fd, Some(b'1' | b'2' | b'&')) {
                    i - 1
                } else {
                    i
                };
                end.get_or_insert(start);
                let target = s[i + 1..].trim_start_matches('>').trim_start();
                let named = !target.is_empty() && !target.starts_with('&');
                to_file |= fd != Some(b'2') && named && !target.starts_with("/dev/null");
            }
            _ => {}
        }
        i += 1;
    }
    end.filter(|_| to_file).map(|e| s[..e].trim_end())
}

/// Split `cd some/dir && cmd` into (`cd some/dir && `, `cmd`).
fn split_cd_prefix(command: &str) -> (&str, &str) {
    if let Some(after_cd) = command.strip_prefix("cd ") {
        if let Some(pos) = after_cd.find("&&") {
            let dir = after_cd[..pos].trim();
            if !dir.is_empty() && !has_metachars(dir) && !dir.contains(char::is_whitespace) {
                let split = 3 + pos + 2;
                let body = command[split..].trim_start();
                let prefix_len = command.len() - body.len();
                return (&command[..prefix_len], body);
            }
        }
    }
    ("", command)
}

/// True when `s` contains shell syntax outside of single quotes that we do
/// not want to reason about.
fn has_metachars(s: &str) -> bool {
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '\\' if !in_single => {
                chars.next();
            }
            '\n' | '\r' => return true,
            _ if in_single => {}
            '`' => return true,
            '$' if chars.peek() == Some(&'(') => return true,
            '|' | '&' | ';' | '<' | '>' | '(' | ')' if !in_double => return true,
            _ => {}
        }
    }
    in_single || in_double
}

/// Whether a command line may write project files: a redirection to a file,
/// or a program that often does. A cheap test before asking git.
pub fn may_write(command: &str) -> bool {
    const WRITERS: &[&str] = &[
        "sed", "perl", "python", "python3", "ruby", "node", "deno", "bun", "php", "tee", "cp",
        "mv", "patch", "dd", "touch", "install", "awk", "gawk", "ex", "ed", "truncate", "unzip",
        "tar", "sh", "bash", "rsync",
    ];
    let mut s = command.replace("2>&1", " ").replace(">&2", " ");
    for x in ["&>/dev/null", "2>/dev/null", ">/dev/null", "> /dev/null"] {
        s = s.replace(x, " ");
    }
    s.contains('>')
        || s.split(|c: char| c.is_whitespace() || "|&;()'\"/".contains(c))
            .any(|w| WRITERS.contains(&w))
}

/// Whether a command line needs a shell: an operator, a redirection or an
/// expansion outside single quotes.
pub fn needs_shell(s: &str) -> bool {
    let mut single = false;
    let mut double = false;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' if !double => single = !single,
            _ if single => {}
            '"' => double = !double,
            '\\' => {
                chars.next();
            }
            '$' | '`' => return true,
            '|' | '&' | ';' | '<' | '>' | '*' | '?' | '~' | '(' if !double => return true,
            _ => {}
        }
    }
    false
}

fn is_assignment(w: &str) -> bool {
    match w.split_once('=') {
        Some((name, _)) => {
            !name.is_empty()
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !name.starts_with(|c: char| c.is_ascii_digit())
        }
        None => false,
    }
}

/// Split into words, honouring single quotes, double quotes and backslashes.
pub fn split_words(s: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut has = false;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                has = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        x => cur.push(x),
                    }
                }
            }
            '"' => {
                has = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => cur.push(chars.next()?),
                        x => cur.push(x),
                    }
                }
            }
            '\\' => {
                has = true;
                cur.push(chars.next()?);
            }
            c if c.is_whitespace() => {
                if has {
                    words.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                has = true;
                cur.push(c);
            }
        }
    }
    if has {
        words.push(cur);
    }
    Some(words)
}

/// Byte index just past the word starting at or after `i` (quotes respected).
fn skip_word(s: &str, i: usize) -> usize {
    let bytes = s.as_bytes();
    let mut j = i;
    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
        j += 1;
    }
    let mut quote: Option<u8> = None;
    while j < bytes.len() {
        let b = bytes[j];
        match quote {
            Some(q) if b == q => quote = None,
            Some(b'"') if b == b'\\' => j += 1,
            Some(_) => {}
            None if b == b'\'' || b == b'"' => quote = Some(b),
            None if b == b'\\' => j += 1,
            None if b.is_ascii_whitespace() => break,
            None => {}
        }
        j += 1;
    }
    j.min(s.len())
}

/// Quote a path for Bash (single quotes; works in Git Bash on Windows too).
pub fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writers_are_told_from_readers() {
        for s in [
            "sed -i s/a/b/ x.py",
            "printf hi > x.py",
            "cat <<'E' >> a.ts\nx\nE",
            "cd a && python3 - <<E\nE",
        ] {
            assert!(may_write(s), "{s}");
        }
        for s in ["cat a.py", "cargo test 2>&1 | tail", "grep x y 2>/dev/null"] {
            assert!(!may_write(s), "{s}");
        }
    }

    #[test]
    fn quoted_dollars_need_no_shell() {
        assert!(!needs_shell("npx vitest related --run 'app/posts.$id.tsx'"));
        assert!(!needs_shell(r#"sh -c 'a && b' "x;y""#));
        for s in ["a $X", "a \"$X\"", "a && b", "a > f", "ls *.py"] {
            assert!(needs_shell(s), "{s}");
        }
    }

    #[test]
    fn parses_simple_commands() {
        let p = parse("cargo test --lib").unwrap();
        assert_eq!((p.prefix, p.env, p.rest), ("", "", "cargo test --lib"));
        assert_eq!(p.words, vec!["cargo", "test", "--lib"]);
    }

    #[test]
    fn keeps_cd_and_env_outside() {
        let p =
            parse("cd crates/hk && RUST_LOG=debug FOO='a b' cargo test -- --nocapture").unwrap();
        assert_eq!(p.prefix, "cd crates/hk && ");
        assert_eq!(p.env, "RUST_LOG=debug FOO='a b' ");
        assert_eq!(p.rest, "cargo test -- --nocapture");
    }

    #[test]
    fn keeps_quoted_args() {
        let p = parse(r#"pytest -k "not slow" tests/"#).unwrap();
        assert_eq!(p.words, vec!["pytest", "-k", "not slow", "tests/"]);
        assert!(parse("pytest -k 'a|b'").is_some());
    }

    #[test]
    fn rejects_compound_commands() {
        for c in [
            "cargo test | tail",
            "cargo test 2>&1",
            "cargo test; echo done",
            "cargo build && cargo test",
            "cargo test > out.txt",
            "echo $(cargo test)",
            "(cargo test)",
            "cargo test &",
            "cargo test\necho",
            "FOO=1",
            "$CARGO test",
            "cd a b && cargo test",
        ] {
            assert!(parse(c).is_none(), "{c}");
        }
    }

    #[test]
    fn parses_pipelines() {
        let p = parse_pipeline("cargo test 2>&1").unwrap();
        assert!(p.merged && p.pipe.is_none());
        assert_eq!(p.left.rest, "cargo test");
        let p = parse_pipeline("cd a && cargo test 2>&1 | tail -20").unwrap();
        assert_eq!(p.left.prefix, "cd a && ");
        assert_eq!(p.left.rest, "cargo test");
        assert_eq!(
            p.pipe,
            Some(Pipe {
                kind: PipeKind::Slice,
                stage: "tail -20"
            })
        );
        let p = parse_pipeline("pytest |& grep -E 'FAIL|ERR'").unwrap();
        assert_eq!(p.pipe.unwrap().kind, PipeKind::Grep);
        let p = parse_pipeline("cargo test 2>&1 | head -n 5").unwrap();
        assert_eq!(p.pipe.unwrap().stage, "head -n 5");
        let p = parse_pipeline("cargo test | head -n 5").unwrap();
        assert!(!p.merged && p.pipe.is_some());
        for c in [
            "cargo test 2>&1 | tail -f",
            "cargo test 2>&1 | tail -20 | head",
            "cargo test 2>&1 | sort",
            "cargo test 2>/dev/null",
            "cargo test >out 2>&1",
            "cargo test || true",
            "cargo test 2>&1 | grep x > out",
            "cargo test 2>&1; echo",
            "cargo test 2>&1 && echo",
        ] {
            assert!(parse_pipeline(c).is_none(), "{c}");
        }
    }

    #[test]
    fn splits_chains() {
        let texts = |c: &str| -> Option<Vec<(String, String)>> {
            Some(
                split_chain(c)?
                    .into_iter()
                    .map(|p| (p.text.trim().to_string(), p.sep.to_string()))
                    .collect(),
            )
        };
        assert_eq!(
            texts("cd web && npm test && npm run build").unwrap(),
            vec![
                ("cd web".into(), "&&".into()),
                ("npm test".into(), "&&".into()),
                ("npm run build".into(), "".into())
            ]
        );
        assert_eq!(texts("cat a; ls b\ntail c").unwrap().len(), 3);
        assert_eq!(texts("echo 'a; b' \"c && d\" $(x; y)").unwrap().len(), 1);
        assert_eq!(texts("cargo test 2>&1 | tail -5 || true").unwrap().len(), 2);
        assert_eq!(texts("pytest |& grep x").unwrap().len(), 1);
        for c in [
            "sleep 1 &",
            "cat <<'EOF'\nx\nEOF",
            "ls # note",
            "echo 'x",
            "(a",
            "case x in a) b;; esac",
        ] {
            assert!(split_chain(c).is_none(), "{c}");
        }
    }

    #[test]
    fn quotes_paths() {
        assert_eq!(quote("/a b/hk"), "'/a b/hk'");
        assert_eq!(quote("it's"), r"'it'\''s'");
    }
}
