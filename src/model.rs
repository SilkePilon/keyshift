//! Profiles (named API keys) and their on-disk index.
//!
//! Only metadata lives here; the secret itself is in the login keyring.
//! A short SHA-256 fingerprint lets us recognise which key is active
//! without unlocking the keyring.

use crate::fsutil;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tool {
    Claude,
    Codex,
}

impl Tool {
    pub const ALL: [Tool; 2] = [Tool::Claude, Tool::Codex];

    pub fn id(self) -> &'static str {
        match self {
            Tool::Claude => "claude",
            Tool::Codex => "codex",
        }
    }

    pub fn from_id(s: &str) -> Option<Self> {
        match s {
            "claude" => Some(Tool::Claude),
            "codex" => Some(Tool::Codex),
            _ => None,
        }
    }

    /// Monochrome brand logo (symbolic icon bundled in our resources).
    pub fn icon_name(self) -> &'static str {
        match self {
            Tool::Claude => "keyshift-claude-symbolic",
            Tool::Codex => "keyshift-codex-symbolic",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Tool::Claude => "Claude Code",
            Tool::Codex => "Codex",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Profile {
    pub id: String,
    pub tool: Tool,
    pub name: String,
    /// Optional custom endpoint (proxy, gateway, OpenRouter, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Claude only: send as `ANTHROPIC_AUTH_TOKEN` (Bearer) instead of `ANTHROPIC_API_KEY`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bearer: bool,
    /// First 16 hex chars of SHA-256(key).
    pub fingerprint: String,
    /// Last 4 characters of the key, for display.
    pub last4: String,
    /// Remaining-credit tracking (admin key lives in the keyring).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credit: Option<Credit>,
}

/// "Dollars left" = balance the user typed in − spend since then.
/// Spend comes from the provider's admin cost API, which reports whole
/// UTC days; `baseline_cents` is what that day had already cost when the
/// balance was entered, so it isn't subtracted twice.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct Credit {
    pub balance_cents: i64,
    /// Unix time the balance was entered.
    pub as_of: i64,
    pub baseline_cents: i64,
}

/// Per-tool auto-switch rules.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Rules {
    #[serde(default)]
    pub enabled: bool,
    /// Switch when the 5-hour session window reaches this percentage.
    #[serde(default = "default_pct")]
    pub session_pct: u8,
    /// Switch when the weekly window reaches this percentage.
    #[serde(default = "default_pct")]
    pub weekly_pct: u8,
    /// Profile id to switch to.
    #[serde(default)]
    pub fallback: Option<String>,
    /// Go back to the subscription once the limit resets.
    #[serde(default = "default_true")]
    pub switch_back: bool,
}

fn default_pct() -> u8 {
    95
}
fn default_true() -> bool {
    true
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            enabled: false,
            session_pct: 95,
            weekly_pct: 95,
            fallback: None,
            switch_back: true,
        }
    }
}

impl Profile {
    pub fn masked(&self) -> String {
        format!("••••{}", self.last4)
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Store {
    #[serde(default)]
    pub profiles: Vec<Profile>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rules: BTreeMap<Tool, Rules>,
    /// Display currency for credit amounts.
    #[serde(default)]
    pub currency: crate::money::Currency,
}

pub fn fingerprint(key: &str) -> String {
    let digest = Sha256::digest(key.trim().as_bytes());
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

pub fn last4(key: &str) -> String {
    let k = key.trim();
    let n = k.chars().count();
    k.chars().skip(n.saturating_sub(4)).collect()
}

pub fn new_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut h = Sha256::new();
    h.update(nanos.to_le_bytes());
    h.update(std::process::id().to_le_bytes());
    h.finalize()
        .iter()
        .take(5)
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl Store {
    pub fn path() -> PathBuf {
        fsutil::config_dir().join("keyshift").join("profiles.json")
    }

    pub fn load() -> Result<Self> {
        match fsutil::read_optional(&Self::path())? {
            Some(s) if !s.trim().is_empty() => {
                serde_json::from_str(&s).context("parsing keyshift profiles.json")
            }
            _ => Ok(Self::default()),
        }
    }

    pub fn save(&self) -> Result<()> {
        let mut json = serde_json::to_string_pretty(self)?;
        json.push('\n');
        fsutil::write_atomic(&Self::path(), json.as_bytes(), 0o600)
    }

    pub fn for_tool(&self, tool: Tool) -> impl Iterator<Item = &Profile> {
        self.profiles.iter().filter(move |p| p.tool == tool)
    }

    pub fn get(&self, id: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    /// Find a profile by id or (case-insensitive) name.
    pub fn find(&self, tool: Tool, needle: &str) -> Option<&Profile> {
        self.for_tool(tool).find(|p| p.id == needle).or_else(|| {
            self.for_tool(tool)
                .find(|p| p.name.eq_ignore_ascii_case(needle))
        })
    }

    pub fn by_fingerprint(&self, tool: Tool, fp: &str) -> Option<&Profile> {
        self.for_tool(tool).find(|p| p.fingerprint == fp)
    }

    pub fn upsert(&mut self, profile: Profile) {
        match self.profiles.iter_mut().find(|p| p.id == profile.id) {
            Some(slot) => *slot = profile,
            None => self.profiles.push(profile),
        }
    }

    pub fn rules(&self, tool: Tool) -> Rules {
        self.rules.get(&tool).cloned().unwrap_or_default()
    }

    pub fn remove(&mut self, id: &str) -> Option<Profile> {
        let idx = self.profiles.iter().position(|p| p.id == id)?;
        Some(self.profiles.remove(idx))
    }
}

/// What a tool is currently configured to use.
#[derive(Debug, Clone, PartialEq)]
pub enum Mode {
    /// Subscription login (Claude Pro/Max, ChatGPT plan).
    Subscription {
        signed_in: bool,
        plan: Option<String>,
    },
    /// One of our profiles.
    Profile(String),
    /// An API key we don't manage (set by hand or another tool).
    External,
}

impl Mode {
    pub fn profile_id(&self) -> Option<&str> {
        match self {
            Mode::Profile(id) => Some(id),
            _ => None,
        }
    }
}
