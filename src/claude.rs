//! Claude Code.
//!
//! Subscription = OAuth login in `~/.claude/.credentials.json` (left untouched).
//! API key     = `env.ANTHROPIC_API_KEY` (or `ANTHROPIC_AUTH_TOKEN`) in
//!               `~/.claude/settings.json`, optionally with `ANTHROPIC_BASE_URL`.
//! Env vars from settings.json override the subscription for every new
//! session, whether it's started from a terminal, an IDE or the Agent SDK.

use crate::fsutil;
use crate::model::{self, Mode, Profile, Store, Tool};
use crate::switcher::Status;
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

const API_KEY: &str = "ANTHROPIC_API_KEY";
const AUTH_TOKEN: &str = "ANTHROPIC_AUTH_TOKEN";
const BASE_URL: &str = "ANTHROPIC_BASE_URL";

fn config_dir() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| fsutil::home().join(".claude"))
}

fn settings_path() -> PathBuf {
    config_dir().join("settings.json")
}

fn credentials_path() -> PathBuf {
    config_dir().join(".credentials.json")
}

/// Global state file (`~/.claude.json`, or `$CLAUDE_CONFIG_DIR/.claude.json`).
fn global_state_path() -> PathBuf {
    match std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        Some(dir) => dir.join(".claude.json"),
        None => fsutil::home().join(".claude.json"),
    }
}

pub fn watch_paths() -> Vec<PathBuf> {
    vec![settings_path(), credentials_path()]
}

fn read_json(path: &Path) -> Result<Option<Map<String, Value>>> {
    let Some(text) = fsutil::read_optional(path)? else {
        return Ok(None);
    };
    if text.trim().is_empty() {
        return Ok(Some(Map::new()));
    }
    match serde_json::from_str::<Value>(&text)
        .with_context(|| format!("parsing {}", path.display()))?
    {
        Value::Object(m) => Ok(Some(m)),
        _ => bail!("{} is not a JSON object", path.display()),
    }
}

fn write_json(path: &Path, map: &Map<String, Value>) -> Result<()> {
    let mut text = serde_json::to_string_pretty(map)?;
    text.push('\n');
    fsutil::write_atomic(path, text.as_bytes(), 0o600)
}

fn env_str<'a>(settings: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    settings
        .get("env")?
        .get(key)?
        .as_str()
        .filter(|s| !s.trim().is_empty())
}

pub fn subscription_plan() -> Option<String> {
    let creds = read_json(&credentials_path()).ok()??;
    creds
        .get("claudeAiOauth")?
        .get("subscriptionType")?
        .as_str()
        .map(str::to_owned)
}

fn signed_in() -> bool {
    read_json(&credentials_path())
        .ok()
        .flatten()
        .and_then(|c| {
            c.get("claudeAiOauth")
                .map(|o| o.get("refreshToken").is_some() || o.get("accessToken").is_some())
        })
        .unwrap_or(false)
}

fn account_email() -> Option<String> {
    // ~/.claude.json is large-ish (hundreds of KB); only read when needed.
    let state = read_json(&global_state_path()).ok()??;
    state
        .get("oauthAccount")?
        .get("emailAddress")?
        .as_str()
        .map(str::to_owned)
}

pub fn status(store: &Store) -> Status {
    let installed = fsutil::find_program("claude").is_some() || config_dir().is_dir();
    let settings = read_json(&settings_path())
        .ok()
        .flatten()
        .unwrap_or_default();
    // Same precedence as Claude Code: AUTH_TOKEN, then API_KEY, then apiKeyHelper.
    let key = env_str(&settings, AUTH_TOKEN).or_else(|| env_str(&settings, API_KEY));
    let helper = settings
        .get("apiKeyHelper")
        .and_then(Value::as_str)
        .is_some_and(|h| !h.trim().is_empty());

    let mode = match key {
        Some(k) => match store.by_fingerprint(Tool::Claude, &model::fingerprint(k)) {
            Some(p) => Mode::Profile(p.id.clone()),
            None => Mode::External,
        },
        None if helper => Mode::External,
        None => {
            let signed = signed_in();
            Mode::Subscription {
                signed_in: signed,
                plan: signed.then(subscription_plan).flatten(),
            }
        }
    };
    let account = matches!(
        mode,
        Mode::Subscription {
            signed_in: true,
            ..
        }
    )
    .then(account_email)
    .flatten();
    Status {
        installed,
        mode,
        account,
    }
}

/// Remove every auth-related env var we may have set.
fn clear_auth(env: &mut Map<String, Value>, store: &Store) {
    env.remove(API_KEY);
    env.remove(AUTH_TOKEN);
    // Only drop a base URL that one of our profiles put there.
    let ours = env
        .get(BASE_URL)
        .and_then(Value::as_str)
        .is_some_and(|url| {
            store
                .for_tool(Tool::Claude)
                .any(|p| p.base_url.as_deref() == Some(url))
        });
    if ours {
        env.remove(BASE_URL);
    }
}

fn edit_env(f: impl FnOnce(&mut Map<String, Value>)) -> Result<()> {
    let path = settings_path();
    let mut settings = read_json(&path)?.unwrap_or_default();
    if settings
        .get("apiKeyHelper")
        .and_then(Value::as_str)
        .is_some_and(|h| !h.trim().is_empty())
    {
        bail!(
            "{} sets “apiKeyHelper”, which overrides any choice made here. Remove it to let Keyshift switch.",
            path.display()
        );
    }
    let before = settings.clone();
    // Edit `env` in place so it keeps its position in the file.
    if !matches!(settings.get("env"), Some(Value::Object(_))) {
        settings.insert("env".into(), Value::Object(Map::new()));
    }
    if let Some(Value::Object(env)) = settings.get_mut("env") {
        f(env);
    }
    if settings
        .get("env")
        .and_then(Value::as_object)
        .is_some_and(Map::is_empty)
        && !before.contains_key("env")
    {
        settings.remove("env");
    }
    if settings == before {
        return Ok(()); // nothing to do; don't poke running sessions
    }
    write_json(&path, &settings)
}

pub fn use_subscription(store: &Store) -> Result<()> {
    edit_env(|env| clear_auth(env, store))
}

pub fn use_key(store: &Store, profile: &Profile, key: &str) -> Result<()> {
    edit_env(|env| {
        clear_auth(env, store);
        if profile.bearer {
            env.insert(AUTH_TOKEN.into(), Value::String(key.to_owned()));
            // Gateways (e.g. OpenRouter) need an explicitly empty API key so a
            // key exported in the shell isn't sent along.
            env.insert(API_KEY.into(), Value::String(String::new()));
        } else {
            env.insert(API_KEY.into(), Value::String(key.to_owned()));
        }
        if let Some(url) = &profile.base_url {
            env.insert(BASE_URL.into(), Value::String(url.clone()));
        }
    })?;
    // The file now holds a secret: make sure only we can read it.
    let _ = std::fs::set_permissions(
        settings_path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    );
    if !profile.bearer {
        // Pre-approve the key so interactive sessions don't stop and ask
        // "Do you want to use this API key?". Best effort.
        let _ = approve_key(key);
    }
    Ok(())
}

/// Claude Code remembers custom-key decisions in `customApiKeyResponses`
/// in `~/.claude.json`, keyed by the trimmed key's last 20 characters.
/// Claude rewrites that file often and guards it with a `<file>.lock`
/// directory (proper-lockfile); we take the same lock.
fn approve_key(key: &str) -> Result<()> {
    let path = global_state_path();
    let _lock = DirLock::acquire(&PathBuf::from(format!("{}.lock", path.display())))?;
    let Some(mut state) = read_json(&path)? else {
        return Ok(());
    };
    let tail: String = {
        let key = key.trim();
        let n = key.chars().count();
        key.chars().skip(n.saturating_sub(20)).collect()
    };
    let responses = state
        .entry("customApiKeyResponses")
        .or_insert_with(|| serde_json::json!({ "approved": [], "rejected": [] }));
    let Value::Object(responses) = responses else {
        return Ok(());
    };

    let mut changed = false;
    if let Some(Value::Array(rejected)) = responses.get_mut("rejected") {
        let before = rejected.len();
        rejected.retain(|v| v.as_str() != Some(tail.as_str()));
        changed |= rejected.len() != before;
    }
    let approved = responses
        .entry("approved")
        .or_insert_with(|| Value::Array(vec![]));
    if let Value::Array(approved) = approved
        && !approved.iter().any(|v| v.as_str() == Some(tail.as_str())) {
            approved.push(Value::String(tail));
            changed = true;
        }
    if changed {
        write_json(&path, &state)?;
    }
    Ok(())
}

/// mkdir-based lock compatible with proper-lockfile (used by Claude Code).
struct DirLock(PathBuf);

impl DirLock {
    fn acquire(path: &PathBuf) -> Result<Self> {
        use std::time::{Duration, SystemTime};
        for _ in 0..30 {
            match std::fs::create_dir(path) {
                Ok(()) => return Ok(Self(path.clone())),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    // proper-lockfile treats locks older than 10 s as stale.
                    let stale = std::fs::metadata(path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| SystemTime::now().duration_since(t).ok())
                        .is_some_and(|age| age > Duration::from_secs(10));
                    if stale {
                        let _ = std::fs::remove_dir(path);
                        continue;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(e) => return Err(e).context("locking ~/.claude.json"),
            }
        }
        bail!("~/.claude.json is busy")
    }
}

impl Drop for DirLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}
