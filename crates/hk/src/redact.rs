//! Mask well-known secret shapes before a line reaches a log on disk.
//!
//! The Bash tool may print credentials (`curl -v` headers, `env`, a database
//! URL in a connection error). What Claude sees is the command's business;
//! what hk keeps on disk must not outlive it. No regex crate: each shape is a
//! small scanner, and every mask keeps the recognisable prefix so the log
//! still says *what* was there.

const MASK: &str = "***";

/// Prefixes of tokens issued by common providers. Masked when followed by at
/// least 12 token characters.
const TOKEN_PREFIXES: &[&str] = &[
    "ghp_",
    "gho_",
    "ghs_",
    "ghu_",
    "github_pat_",
    "glpat-",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "sk-ant-",
    "sk-proj-",
    "sk-",
    "ovk_",
    "npm_",
    "sqp_",
    "squ_",
    "sqa_",
    "AKIA",
    "ASIA",
    "AIza",
    "ya29.",
    "hf_",
];

/// Keys whose `key=value` / `key: value` / `"key": "value"` value is masked.
const SECRET_KEYS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "api-key",
    "access_key",
    "private_key",
    "client_secret",
    "authorization",
];

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '+' | '=')
}

/// A key block longer than this many lines is no key: stop masking.
const MAX_KEY_LINES: usize = 200;

/// Masks a text line by line, private key blocks included: only their first
/// and last lines say what they are, so the ones between need the state.
#[derive(Debug, Default)]
pub struct Masker {
    /// Lines seen since the `BEGIN` of an open private key block.
    in_key: Option<usize>,
}

impl Masker {
    pub fn line(&mut self, l: &str) -> String {
        let begins = l
            .rfind("-----BEGIN")
            .is_some_and(|i| l[i..].contains("PRIVATE KEY-----") && !l[i..].contains("-----END"));
        if let Some(n) = self.in_key {
            let ends = l.contains("-----END");
            self.in_key = (!ends && n < MAX_KEY_LINES).then_some(n + 1);
            if begins {
                self.in_key = Some(0);
            }
            return format!("[hk] {MASK} (private key material)");
        }
        if begins {
            self.in_key = Some(0);
        }
        line(l)
    }
}

/// Mask a whole text, keeping its line breaks.
pub fn text(s: &str) -> String {
    let mut m = Masker::default();
    s.split('\n')
        .map(|l| m.line(l))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Mask every secret shape found in `line`. For text of several lines use
/// [`text`] or [`Masker`].
pub fn line(line: &str) -> String {
    if line.contains("PRIVATE KEY-----") || line.contains("-----BEGIN") {
        return format!("[hk] {MASK} (private key material)");
    }
    let s = bearer(line);
    let s = url_credentials(&s);
    let s = prefixed_tokens(&s);
    let s = jwt(&s);
    let s = flag_values(&s);
    key_values(&s)
}

/// `Bearer abc...`, `Basic abc...`, `token abc...` after `Authorization:`.
fn bearer(s: &str) -> String {
    let mut out = s.to_string();
    for scheme in ["Bearer ", "bearer ", "Basic ", "basic "] {
        let mut from = 0;
        while let Some(pos) = out[from..].find(scheme) {
            let start = from + pos + scheme.len();
            let end = start
                + out[start..]
                    .find(|c: char| !is_token_char(c))
                    .unwrap_or(out.len() - start);
            if end - start >= 8 {
                out.replace_range(start..end, MASK);
                from = start + MASK.len();
            } else {
                from = end;
            }
        }
    }
    out
}

/// `scheme://user:password@host` -> `scheme://user:***@host`.
fn url_credentials(s: &str) -> String {
    let mut out = s.to_string();
    let mut from = 0;
    while let Some(pos) = out[from..].find("://") {
        let auth_start = from + pos + 3;
        let rest = &out[auth_start..];
        let stop = rest
            .find(|c: char| c == '/' || c.is_whitespace() || c == '"' || c == '\'')
            .unwrap_or(rest.len());
        let authority = &rest[..stop];
        match (authority.rfind('@'), authority.find(':')) {
            (Some(at), Some(colon)) if colon < at && at - colon > 1 => {
                let a = auth_start + colon + 1;
                let b = auth_start + at;
                out.replace_range(a..b, MASK);
                from = a + MASK.len();
            }
            _ => from = auth_start,
        }
    }
    out
}

fn prefixed_tokens(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let bytes = s.as_bytes();
    while i < s.len() {
        let at_boundary = i == 0 || !is_token_char(bytes[i - 1] as char);
        let hit = at_boundary
            .then(|| TOKEN_PREFIXES.iter().find(|p| s[i..].starts_with(*p)))
            .flatten();
        if let Some(p) = hit {
            let body_start = i + p.len();
            let body_len = s[body_start..]
                .find(|c: char| !is_token_char(c))
                .unwrap_or(s.len() - body_start);
            if body_len >= 12 {
                out.push_str(p);
                out.push_str(MASK);
                i = body_start + body_len;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// A JSON Web Token: `eyJ...` with two dots.
fn jwt(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find("eyJ") {
        let body = &rest[at..];
        let end = body
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '=')))
            .unwrap_or(body.len());
        let own = !rest[..at].ends_with(is_token_char) || rest[..at].ends_with('=');
        out.push_str(&rest[..at]);
        if own && end >= 20 && body[..end].matches('.').count() >= 2 {
            out.push_str("eyJ");
            out.push_str(MASK);
        } else {
            out.push_str(&body[..end]);
        }
        rest = &body[end..];
    }
    out.push_str(rest);
    out
}

/// `--password x`, `--api-key x`: an option whose name ends in a secret key
/// and whose value is the next word.
fn flag_values(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut mask_next = false;
    for word in s.split_inclusive(' ') {
        let bare = word.trim_end_matches(' ');
        let value = !bare.is_empty() && !bare.starts_with('-');
        if mask_next && value {
            out.push_str(MASK);
            out.push_str(&word[bare.len()..]);
            mask_next = false;
            continue;
        }
        if !bare.is_empty() {
            let name = bare.strip_prefix("--").unwrap_or("").to_ascii_lowercase();
            // `--token-file x` names a file, not a secret.
            mask_next = SECRET_KEYS.iter().any(|k| name.ends_with(k));
        }
        out.push_str(word);
    }
    out
}

/// `PASSWORD=x`, `api_key: x`, `"token": "x"` (case-insensitive key match).
fn key_values(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let mut out = s.to_string();
    // Work right to left so earlier byte offsets stay valid.
    let mut hits: Vec<(usize, usize)> = Vec::new();
    for key in SECRET_KEYS {
        let mut from = 0;
        while let Some(pos) = lower[from..].find(key) {
            let k_end = from + pos + key.len();
            from = k_end;
            // The key may be a suffix of a longer name (`DB_PASSWORD`), but
            // must end here: `[A-Za-z0-9_]*key` then quotes/space and = or :.
            let after = &s[k_end..];
            let skip_q = after.len() - after.trim_start_matches(['"', '\'']).len();
            let rest = &after[skip_q..];
            let rest_t = rest.trim_start();
            let Some(sep) = rest_t.chars().next().filter(|c| *c == '=' || *c == ':') else {
                continue;
            };
            let v_off = k_end + skip_q + (rest.len() - rest_t.len()) + sep.len_utf8();
            let value = &s[v_off..];
            let lead = value.len() - value.trim_start_matches([' ', '"', '\'']).len();
            let v_start = v_off + lead;
            let v_len = s[v_start..]
                .find(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == ',' || c == '&')
                .unwrap_or(s.len() - v_start);
            let v = &s[v_start..v_start + v_len];
            let scheme = matches!(
                v,
                "Bearer" | "bearer" | "Basic" | "basic" | "Token" | "token"
            );
            if v_len >= 4 && v != MASK && !scheme {
                hits.push((v_start, v_start + v_len));
            }
        }
    }
    hits.sort();
    // One value can hold another key and its value. They become one hit, since
    // masking the inner one would move the end of the outer one.
    let mut apart: Vec<(usize, usize)> = Vec::new();
    for (a, b) in hits {
        match apart.last_mut() {
            Some(last) if a < last.1 => last.1 = last.1.max(b),
            _ => apart.push((a, b)),
        }
    }
    for (a, b) in apart.into_iter().rev() {
        out.replace_range(a..b, MASK);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::line;

    #[test]
    fn masks_known_shapes() {
        assert_eq!(
            line("> Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.abc.def"),
            "> Authorization: Bearer ***"
        );
        assert_eq!(
            line("connect postgres://app:s3cr3t-pw@db:5432/x failed"),
            "connect postgres://app:***@db:5432/x failed"
        );
        assert_eq!(line("key ovk_abcdefghijklmnop end"), "key ovk_*** end");
        assert_eq!(line("AKIAIOSFODNN7EXAMPLE"), "AKIA***");
        assert_eq!(line("DB_PASSWORD=hunter2hunter2"), "DB_PASSWORD=***");
        assert_eq!(
            line(r#"{"api_key": "abcd1234efgh"}"#),
            r#"{"api_key": "***"}"#
        );
        assert!(line("-----BEGIN OPENSSH PRIVATE KEY-----").contains("private key"));
    }

    #[test]
    fn masks_private_key_blocks_whole() {
        let key =
            "a\n-----BEGIN RSA PRIVATE KEY-----\nMIIEabc\nxyz==\n-----END RSA PRIVATE KEY-----\nb";
        let got = super::text(key);
        assert!(!got.contains("MIIE") && !got.contains("xyz"), "{got}");
        assert!(got.starts_with("a\n") && got.ends_with("\nb"), "{got}");
        // A certificate is public, and an unfinished block ends some time.
        let cert = "-----BEGIN CERTIFICATE-----\nMIIDpublic\n-----END CERTIFICATE-----";
        assert!(super::text(cert).contains("MIIDpublic"));
        let open = format!("-----BEGIN PRIVATE KEY-----\n{}end", "x\n".repeat(300));
        assert!(super::text(&open).ends_with("end"));
        // The whole key in one JSON string.
        let one = r#"{"k":"-----BEGIN PRIVATE KEY-----\nabc\n-----END PRIVATE KEY-----"}"#;
        assert_eq!(
            super::text(&format!("{one}\nnext")).lines().last(),
            Some("next")
        );
    }

    #[test]
    fn masks_tokens_and_option_values() {
        assert_eq!(
            line("cookie eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2ln end"),
            "cookie eyJ*** end"
        );
        assert_eq!(
            line("login --user me --password hunter2 --api-key abc -v"),
            "login --user me --password *** --api-key *** -v"
        );
        for s in [
            "--token-file ./t.txt",
            "--password --stdin",
            "eyJust a word",
        ] {
            assert_eq!(line(s), s);
        }
    }

    #[test]
    fn masks_a_secret_inside_another_once() {
        for (given, wanted) in [
            (
                r#"config: {"token": "api_key:abcd1234"}"#,
                r#"config: {"token": "***"}"#,
            ),
            ("password=token=abcdefgh", "password=***"),
            (
                "password=token=abcdefgh and some text after it",
                "password=*** and some text after it",
            ),
            ("password=token=secret=abcdefgh end", "password=*** end"),
            ("ToKeN=passwd==/é", "ToKeN=***"),
            (
                "token=abcdefgh password=secret:12345678 end",
                "token=*** password=*** end",
            ),
        ] {
            assert_eq!(line(given), wanted);
        }
    }

    #[test]
    fn leaves_ordinary_text() {
        for s in [
            "test result: ok. 42 passed",
            "https://example.com/path",
            "task-runner: sk-8 done",
            "Tokens  12 passed",
            "",
        ] {
            assert_eq!(line(s), s);
        }
    }
}
