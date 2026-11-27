//! Runtime state shared by the app, the background check and the top bar:
//! last known usage, credit, and auto-switch bookkeeping.
//! Lives in `$XDG_STATE_HOME/keyshift/state.json`.

use crate::fsutil;
use crate::model::Tool;
use crate::usage::Usage;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::File;
use std::path::PathBuf;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreditStatus {
    /// Spend since the balance was entered (already net of the baseline).
    pub spent_cents: i64,
    pub fetched_at: i64,
    /// Provider data covers spend up to this time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_as_of: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Record of a switch Keyshift made on its own.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AutoSwitch {
    pub profile: String,
    pub at: i64,
    /// When the limit that triggered the switch resets.
    pub resume_at: Option<i64>,
    pub reason: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub usage: BTreeMap<Tool, Usage>,
    #[serde(default)]
    pub credit: BTreeMap<String, CreditStatus>,
    #[serde(default)]
    pub auto: BTreeMap<Tool, AutoSwitch>,
    /// Last live (network) usage fetch per tool, to stay polite.
    #[serde(default)]
    pub last_live: BTreeMap<Tool, i64>,
    /// Cached USD→EUR rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx: Option<crate::money::Fx>,
    /// Last time we warned about a broken rule, to avoid spamming.
    #[serde(default)]
    pub warned: BTreeMap<Tool, i64>,
}

fn dir() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| fsutil::home().join(".local/state"))
        .join("keyshift")
}

impl State {
    pub fn path() -> PathBuf {
        dir().join("state.json")
    }

    pub fn load() -> Self {
        fsutil::read_optional(&Self::path())
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    /// Read-modify-write under an exclusive lock (the timer and the app
    /// may run at the same time).
    pub fn update<R>(f: impl FnOnce(&mut State) -> R) -> Result<R> {
        std::fs::create_dir_all(dir())?;
        let lock = File::create(dir().join(".lock"))?;
        lock.lock()?;
        let mut state = Self::load();
        let out = f(&mut state);
        let mut json = serde_json::to_string_pretty(&state)?;
        json.push('\n');
        fsutil::write_atomic(&Self::path(), json.as_bytes(), 0o600)?;
        drop(lock);
        Ok(out)
    }
}
