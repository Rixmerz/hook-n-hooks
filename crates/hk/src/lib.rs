//! hk: token-saving hooks for Claude Code.
//!
//! See `docs/ARCHITECTURE.md` for how the pieces fit together.

pub mod affected;
pub mod base;
pub mod check;
pub mod compact;
pub mod config;
pub mod context;
pub mod coverage;
pub mod disk;
pub mod disk_clean;
pub mod doctor;
pub mod drift;
pub mod filters;
pub mod find;
pub mod format;
pub mod history;
pub mod hook;
pub mod learn;
pub mod logcmd;
pub mod mcp;
pub mod memory;
pub mod park;
pub mod paths;
pub mod permissions;
pub mod proc;
pub mod prune;
pub mod prune_hint;
pub mod prune_sources;
pub mod redact;
pub mod repomap;
pub mod requests;
pub mod rules;
pub mod run;
pub mod scripts;
pub mod semantic;
pub mod session;
pub mod shell;
pub mod stack;
pub mod stats;
pub mod text;
pub mod tmpguard;
pub mod trust;
pub mod usage;
pub mod verify;
pub mod why;
