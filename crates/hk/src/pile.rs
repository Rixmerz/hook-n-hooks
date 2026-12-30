//! Work that piles up without a commit.
//!
//! A long task can go on for hours with everything uncommitted: nobody can
//! review it or undo one part, and the parts that are finished wait for the
//! slowest one. A PostToolUse hook tells the agent, once per commit and again
//! after a compaction. Whether it may commit is up to the user's rules.

use serde_json::Value;
use std::path::Path;
use std::time::Duration;

/// Files changed and hours without a commit from which the agent is told.
const FILES: usize = 20;
const HOURS: u64 = 2;
/// Asking git takes a while in a large repository, so it is not done on
/// every call.
const EVERY: Duration = Duration::from_secs(10 * 60);
const TOLD: &str = "pile";
const CHECKED: &str = "pile-checked";

/// PostToolUse: the note, when this session's work has waited long enough.
pub fn advice(input: &Value, session: &str, cwd: &Path) -> Option<String> {
    if input.get("agent_id").is_some_and(|a| !a.is_null()) {
        return None;
    }
    let checked = crate::session::file(session, CHECKED);
    let last = checked.metadata().and_then(|m| m.modified()).ok();
    if last.is_some_and(|t| t.elapsed().is_ok_and(|e| e < EVERY)) {
        return None;
    }
    crate::session::write(&checked, "");
    let root = crate::paths::project_root(cwd);
    let pile = crate::base::pile(&root, session, crate::paths::now())?;
    let told = crate::session::file(session, TOLD);
    if std::fs::read_to_string(&told).is_ok_and(|h| h == pile.head) {
        return None;
    }
    let note = note(pile.files, pile.age)?;
    crate::session::write(&told, &pile.head);
    Some(note)
}

fn note(files: usize, age: u64) -> Option<String> {
    let hours = age / 3_600;
    (files >= FILES && hours >= HOURS).then(|| {
        format!(
            "[hk] {files} files of this session have gone {hours} h without a commit. If the user's \
             rules let you commit, commit now each part that is finished and passes its checks; if \
             they do not, tell the user. The finished parts should not wait for the slowest one."
        )
    })
}

/// After a compaction the note is gone from the context.
pub fn forget(session: &str) {
    let _ = std::fs::remove_file(crate::session::file(session, TOLD));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_lot_of_old_work_is_worth_a_note() {
        let old = HOURS * 3_600;
        assert!(note(FILES, old).is_some_and(|n| n.contains("20 files") && n.contains("2 h")));
        assert_eq!(note(FILES - 1, old), None);
        assert_eq!(note(FILES, old - 1), None);
    }
}
