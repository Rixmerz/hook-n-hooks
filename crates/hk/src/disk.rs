//! Disk guard: notice when the home file system is nearly full, and list the
//! caches that rebuild themselves (`hk disk`).
//!
//! Caches are found by the Cache Directory Tagging spec: a folder holding a
//! `CACHEDIR.TAG` file that starts with the standard signature (Cargo's
//! `target`, uv, pip and many others write one), plus a few well-known
//! package caches that do not tag themselves. Nothing here deletes anything;
//! [`crate::disk_clean`] does.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::tmpguard::{human, usage};

/// Usage share at or above which SessionStart mentions the disk.
pub const WARN_PERCENT: u64 = 90;
/// The signature a `CACHEDIR.TAG` file starts with.
const SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";
/// Deepest folder level searched under the home directory.
const MAX_DEPTH: usize = 8;

/// One cache folder and its size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cache {
    pub path: PathBuf,
    pub bytes: u64,
}

/// Whether `dir` holds a valid `CACHEDIR.TAG`.
pub fn is_tagged(dir: &Path) -> bool {
    let Ok(mut f) = fs::File::open(dir.join("CACHEDIR.TAG")) else {
        return false;
    };
    let mut head = [0u8; SIGNATURE.len()];
    f.read_exact(&mut head).is_ok() && head == SIGNATURE
}

/// Package caches that do not always tag themselves, relative to home or
/// absolute. Only the ones that exist are reported.
fn known(home: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = [
        ".cache/uv",
        ".cache/pip",
        ".cache/pnpm",
        ".npm/_cacache",
        ".local/share/pnpm/store",
        ".cargo/registry/cache",
        ".gradle/caches",
        ".cache/go-build",
        ".cache/yarn",
        ".cache/ms-playwright",
    ]
    .iter()
    .map(|r| home.join(r))
    .collect();
    v.push(PathBuf::from("/var/cache/pacman/pkg"));
    v
}

/// Every tagged cache under `root`, down to [`MAX_DEPTH`], without following
/// symlinks and without entering a tagged folder. Stops at `deadline`.
pub fn find_tagged(root: &Path, deadline: Instant) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if Instant::now() > deadline {
            break;
        }
        if is_tagged(&dir) {
            out.push(dir);
            continue;
        }
        if depth >= MAX_DEPTH {
            continue;
        }
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push((e.path(), depth + 1));
            }
        }
    }
    out
}

/// Total size of the files under `dir`, without following symlinks.
pub fn size(dir: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(md) = fs::symlink_metadata(e.path()) else {
                continue;
            };
            if md.is_dir() {
                stack.push(e.path());
            } else if md.is_file() {
                total += md.len();
            }
        }
    }
    total
}

/// Drop paths nested inside another listed path; keep the outer one.
pub fn outermost(mut paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths.sort();
    paths.dedup();
    let mut out: Vec<PathBuf> = Vec::new();
    for p in paths {
        if !out.iter().any(|o| p.starts_with(o)) {
            out.push(p);
        }
    }
    out
}

/// The caches under `home` (tagged or well known), largest first.
pub fn caches(home: &Path, budget: Duration) -> Vec<Cache> {
    let mut paths = find_tagged(home, Instant::now() + budget);
    paths.extend(known(home).into_iter().filter(|p| p.is_dir()));
    let mut v: Vec<Cache> = outermost(paths)
        .into_iter()
        .map(|path| Cache {
            bytes: size(&path),
            path,
        })
        .filter(|c| c.bytes > 0)
        .collect();
    v.sort_by_key(|c| std::cmp::Reverse(c.bytes));
    v
}

pub(crate) fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// SessionStart: a one-line notice when the home file system is
/// [`WARN_PERCENT`] full or more. Cheap: one `df`, no folder walk.
pub fn session_note() -> Option<String> {
    let home = home()?;
    let u = usage(&home)?;
    (u.percent() >= WARN_PERCENT).then(|| {
        format!(
            "hk disk guard: the file system holding {} is {}% full ({} free). `hk disk` lists the caches that rebuild themselves, largest first; it deletes nothing. Tell the user in one line; delete nothing without asking.",
            home.display(),
            u.percent(),
            human(u.avail)
        )
    })
}

/// `hk disk`: usage plus the cache list.
pub fn report(limit: usize) -> String {
    let Some(home) = home() else {
        return "HOME is not set".to_string();
    };
    let mut out = String::new();
    if let Some(u) = usage(&home) {
        out.push_str(&format!(
            "{}: {}% full, {} free of {}\n",
            home.display(),
            u.percent(),
            human(u.avail),
            human(u.total)
        ));
    }
    let list = caches(&home, Duration::from_secs(60));
    if list.is_empty() {
        out.push_str("no caches found\n");
        return out;
    }
    let total: u64 = list.iter().map(|c| c.bytes).sum();
    out.push_str(&format!(
        "caches that rebuild themselves ({} in all; deleting one costs a re-download or rebuild):\n",
        human(total)
    ));
    for c in list.iter().take(limit) {
        out.push_str(&format!("  {:>10}  {}\n", human(c.bytes), c.path.display()));
    }
    if list.len() > limit {
        out.push_str(&format!("  ... and {} smaller\n", list.len() - limit));
    }
    out.push_str("Prefer the owner's command (`cargo clean`, `uv cache clean`, `paccache -rk1`) to deleting by hand.\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hk-disk-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn finds_tagged_caches_only() {
        let root = tmp("tag");
        fs::create_dir_all(root.join("proj/target/debug")).unwrap();
        fs::write(
            root.join("proj/target/CACHEDIR.TAG"),
            [SIGNATURE, b"\n"].concat(),
        )
        .unwrap();
        fs::write(root.join("proj/target/debug/bin"), "12345").unwrap();
        fs::create_dir_all(root.join("fake")).unwrap();
        fs::write(root.join("fake/CACHEDIR.TAG"), "not a tag").unwrap();
        let found = find_tagged(&root, Instant::now() + Duration::from_secs(10));
        assert_eq!(found, vec![root.join("proj/target")]);
        assert_eq!(
            size(&root.join("proj/target")),
            5 + SIGNATURE.len() as u64 + 1
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn keeps_outer_paths() {
        let v = outermost(vec![
            PathBuf::from("/h/.cache/uv/sub"),
            PathBuf::from("/h/.cache/uv"),
            PathBuf::from("/h/p/target"),
        ]);
        assert_eq!(
            v,
            vec![PathBuf::from("/h/.cache/uv"), PathBuf::from("/h/p/target")]
        );
    }
}
