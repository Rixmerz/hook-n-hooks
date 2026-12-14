//! Semantic ranking for `hk find` and the prompt suggestions, through a local
//! Ollama embedding model.
//!
//! Word overlap matches "chart" but not "gráfico", and fires on most prompts
//! when used as a gate. Measured on 59 prompts labelled with the skill they
//! needed and 60 that needed none (held-out half of them):
//!
//! - word overlap: right skill in the top 3 for 40%; as a gate it fired on
//!   65% of the prompts that needed no skill.
//! - `granite-embedding:278m`: top 3 for 67%; with the z gate below it fired
//!   on 10% of those prompts and showed the right skill for 27% of the rest.
//!
//! The gate: a skill whose description is generic ("helps with code") is
//! close to every prompt, so a raw similarity says little. Each entry's
//! similarity is compared with its own spread over the user's recent prompts
//! that used no skill (a z-score), and a suggestion needs a z above what
//! about 3% of those prompts reach.
//!
//! The index (entry vectors plus that per-entry baseline) is cached and
//! rebuilt when the catalog changes or after a day. Without Ollama every
//! function here returns None and callers fall back to word overlap.

use crate::find::Entry;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::Duration;

pub const DEFAULT_MODEL: &str = "granite-embedding:278m";
/// Ollama's address: `OLLAMA_HOST` (as Ollama itself reads it), else its default.
fn host() -> String {
    std::env::var("OLLAMA_HOST")
        .ok()
        .map(|h| {
            h.trim_start_matches("http://")
                .trim_end_matches('/')
                .to_string()
        })
        .filter(|h| h.contains(':'))
        .unwrap_or_else(|| "127.0.0.1:11434".to_string())
}

/// The embedding model: `HK_EMBED_MODEL`, else [`DEFAULT_MODEL`].
pub fn model() -> String {
    std::env::var("HK_EMBED_MODEL").unwrap_or_else(|_| DEFAULT_MODEL.to_string())
}
const MAX_AGE_SECS: u64 = 24 * 3600;

/// POST `/api/embed` to the local Ollama; None if it is not running, the
/// model is missing, or it takes longer than `timeout`.
pub fn embed(model: &str, texts: &[String], timeout: Duration) -> Option<Vec<Vec<f32>>> {
    let body = serde_json::json!({ "model": model, "input": texts }).to_string();
    let host = host();
    let addr = std::net::ToSocketAddrs::to_socket_addrs(&host)
        .ok()?
        .next()?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(200)).ok()?;
    s.set_read_timeout(Some(timeout)).ok()?;
    s.set_write_timeout(Some(timeout)).ok()?;
    write!(
        s,
        "POST /api/embed HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .ok()?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).ok()?;
    let text = String::from_utf8_lossy(&raw);
    let (head, rest) = text.split_once("\r\n\r\n")?;
    if !head.starts_with("HTTP/1.1 200") {
        return None;
    }
    let json = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        dechunk(rest)?
    } else {
        rest.to_string()
    };
    let v: serde_json::Value = serde_json::from_str(&json).ok()?;
    serde_json::from_value(v.get("embeddings")?.clone()).ok()
}

fn dechunk(mut s: &str) -> Option<String> {
    let mut out = String::new();
    loop {
        let (size, rest) = s.split_once("\r\n")?;
        let n = usize::from_str_radix(size.trim(), 16).ok()?;
        if n == 0 {
            return Some(out);
        }
        out.push_str(rest.get(..n)?);
        s = rest.get(n + 2..)?;
    }
}

fn cos(a: &[f32], b: &[f32]) -> f32 {
    let (mut d, mut na, mut nb) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        d += x * y;
        na += x * x;
        nb += y * y;
    }
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        d / (na.sqrt() * nb.sqrt())
    }
}

fn doc(e: &Entry) -> String {
    format!("{}: {}", e.name, e.description)
}

/// A cheap fingerprint of the catalog, so the index is rebuilt when a skill
/// is added or a description changes.
fn fingerprint(model: &str, entries: &[Entry]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    model.hash(&mut h);
    for e in entries {
        doc(e).hash(&mut h);
    }
    h.finish()
}

#[derive(Serialize, Deserialize)]
pub struct Index {
    model: String,
    fingerprint: u64,
    built: u64,
    names: Vec<String>,
    vectors: Vec<Vec<f32>>,
    /// Mean and spread of each entry's similarity to prompts that used no
    /// skill, and the z a suggestion must exceed.
    mean: Vec<f32>,
    sd: Vec<f32>,
    threshold: f32,
}

fn index_file() -> PathBuf {
    crate::paths::data_dir().join("skill-index.json")
}

/// Recent prompts of the user (4+ words) after which no skill was called:
/// what "a prompt that needs no skill" looks like for this person.
pub fn plain_prompts(limit: usize) -> Vec<String> {
    let root = crate::prune_sources::claude_dir().join("projects");
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(|d| crate::usage::newest_sessions(&d.path(), 5))
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    let mut out = Vec::new();
    for (_, f) in files {
        let Ok(text) = std::fs::read_to_string(&f) else {
            continue;
        };
        let mut pending: Option<String> = None;
        for line in text.lines() {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            let msg = &v["message"];
            match v["type"].as_str() {
                Some("user") => {
                    if let Some(t) = msg["content"].as_str() {
                        out.extend(pending.take());
                        let t = t.trim();
                        if !t.starts_with('<') && t.split_whitespace().count() >= 4 {
                            pending = Some(t.chars().take(600).collect());
                        }
                    }
                }
                Some("assistant") => {
                    let used_skill = msg["content"].as_array().is_some_and(|c| {
                        c.iter()
                            .any(|b| b["type"] == "tool_use" && b["name"] == "Skill")
                    });
                    if used_skill {
                        pending = None;
                    }
                }
                _ => {}
            }
        }
        out.extend(pending);
        if out.len() >= limit {
            break;
        }
    }
    out.sort();
    out.dedup();
    out.truncate(limit);
    out
}

fn build(model: &str, entries: &[Entry], fp: u64) -> Option<Index> {
    let docs: Vec<String> = entries.iter().map(doc).collect();
    let vectors = embed(model, &docs, Duration::from_secs(120))?;
    let plain = plain_prompts(80);
    let n = entries.len();
    let (mut mean, mut sd) = (vec![0.0; n], vec![1.0; n]);
    let mut threshold = f32::INFINITY;
    if plain.len() >= 20 {
        let pv = embed(model, &plain, Duration::from_secs(120))?;
        let sims: Vec<Vec<f32>> = pv
            .iter()
            .map(|p| vectors.iter().map(|d| cos(p, d)).collect())
            .collect();
        for i in 0..n {
            let col: Vec<f32> = sims.iter().map(|s| s[i]).collect();
            let m = col.iter().sum::<f32>() / col.len() as f32;
            let var = col.iter().map(|x| (x - m).powi(2)).sum::<f32>() / col.len() as f32;
            mean[i] = m;
            sd[i] = var.sqrt().max(1e-4);
        }
        let mut best: Vec<f32> = sims
            .iter()
            .map(|s| {
                s.iter()
                    .enumerate()
                    .map(|(i, x)| (x - mean[i]) / sd[i])
                    .fold(f32::MIN, f32::max)
            })
            .collect();
        best.sort_by(|a, b| b.total_cmp(a));
        // About 3% of plain prompts pass.
        threshold = best[(best.len() / 33).min(best.len() - 1)];
    }
    Some(Index {
        model: model.to_string(),
        fingerprint: fp,
        built: crate::paths::now(),
        names: entries.iter().map(|e| e.name.clone()).collect(),
        vectors,
        mean,
        sd,
        threshold,
    })
}

/// The cached index for `entries`, rebuilt when stale; None without Ollama.
/// The saved index, if any, and whether it is still current for `entries`.
pub fn saved(model: &str, entries: &[Entry]) -> Option<(Index, bool)> {
    let fp = fingerprint(model, entries);
    let idx = std::fs::read(index_file())
        .ok()
        .and_then(|b| serde_json::from_slice::<Index>(&b).ok())
        .filter(|i| i.model == model)?;
    let fresh =
        idx.fingerprint == fp && crate::paths::now().saturating_sub(idx.built) < MAX_AGE_SECS;
    Some((idx, fresh))
}

pub fn index(model: &str, entries: &[Entry]) -> Option<Index> {
    if let Some((idx, true)) = saved(model, entries) {
        return Some(idx);
    }
    let fp = fingerprint(model, entries);
    let file = index_file();
    let idx = build(model, entries, fp)?;
    let _ = crate::paths::create_private_dir(&crate::paths::data_dir());
    if let Ok(bytes) = serde_json::to_vec(&idx) {
        let _ = std::fs::write(&file, bytes);
    }
    Some(idx)
}

/// One query against the index: (entry position, cosine, z), best cosine first.
pub fn rank(idx: &Index, query: &str) -> Option<Vec<(usize, f32, f32)>> {
    let q = embed(&idx.model, &[query.to_string()], Duration::from_secs(3))?;
    let q = q.first()?;
    let mut out: Vec<(usize, f32, f32)> = idx
        .vectors
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let c = cos(q, v);
            (i, c, (c - idx.mean[i]) / idx.sd[i])
        })
        .collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1));
    Some(out)
}

impl Index {
    pub fn name(&self, i: usize) -> &str {
        &self.names[i]
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
    pub fn threshold(&self) -> f32 {
        self.threshold
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dechunks_http_bodies() {
        assert_eq!(
            dechunk("3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n").unwrap(),
            "abcde"
        );
    }

    #[test]
    fn cosine_of_parallel_and_orthogonal_vectors() {
        assert!((cos(&[1.0, 2.0], &[2.0, 4.0]) - 1.0).abs() < 1e-6);
        assert_eq!(cos(&[1.0, 0.0], &[0.0, 1.0]), 0.0);
        assert_eq!(cos(&[0.0, 0.0], &[1.0, 1.0]), 0.0);
    }
}
