//! OpenAI Codex CLI.
//!
//! Subscription = ChatGPT login tokens in `$CODEX_HOME/auth.json`.
//! API key     = `auth.json` holding only `OPENAI_API_KEY` (what
//!               `codex login --with-api-key` writes).
//! Before switching to a key, the ChatGPT `auth.json` is backed up to the
//! login keyring and restored when switching back.

use crate::fsutil;
use crate::model::{self, Mode, Profile, Store, Tool};
use crate::secrets;
use crate::switcher::Status;
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

fn home_dir() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| fsutil::home().join(".codex"))
}

fn auth_path() -> PathBuf {
    home_dir().join("auth.json")
}

fn config_path() -> PathBuf {
    home_dir().join("config.toml")
}

pub fn watch_paths() -> Vec<PathBuf> {
    vec![auth_path(), config_path()]
}

fn read_auth() -> Result<Option<Map<String, Value>>> {
    let path = auth_path();
    let Some(text) = fsutil::read_optional(&path)? else {
        return Ok(None);
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    match serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))? {
        Value::Object(m) => Ok(Some(m)),
        _ => bail!("{} is not a JSON object", path.display()),
    }
}

fn write_auth_text(text: &str) -> Result<()> {
    fsutil::write_atomic(&auth_path(), text.as_bytes(), 0o600)
}

fn api_key(auth: &Map<String, Value>) -> Option<&str> {
    auth.get("OPENAI_API_KEY")?
        .as_str()
        .filter(|s| !s.trim().is_empty())
}

fn has_tokens(auth: &Map<String, Value>) -> bool {
    auth.get("tokens").is_some_and(|t| t.is_object())
}

#[derive(Debug, PartialEq)]
enum AuthKind {
    ApiKey,
    Chatgpt,
    /// Personal access tokens, agent identities, Bedrock, …
    Other,
}

/// Mirror of codex's `AuthDotJson::resolved_mode()`: an explicit
/// `auth_mode` wins; otherwise a stored key means API-key mode.
fn auth_kind(auth: &Map<String, Value>) -> AuthKind {
    match auth.get("auth_mode").and_then(Value::as_str) {
        Some("apikey") => AuthKind::ApiKey,
        Some("chatgpt") => AuthKind::Chatgpt,
        Some(_) => AuthKind::Other,
        None if auth
            .get("personal_access_token")
            .is_some_and(|v| !v.is_null()) =>
        {
            AuthKind::Other
        }
        None if api_key(auth).is_some() => AuthKind::ApiKey,
        None => AuthKind::Chatgpt,
    }
}

#[cfg(test)]
fn uses_api_key(auth: &Map<String, Value>) -> bool {
    auth_kind(auth) == AuthKind::ApiKey
}

/// Keyshift edits `auth.json`; refuse if codex keeps credentials elsewhere.
fn ensure_file_store() -> Result<()> {
    let Some(text) = fsutil::read_optional(&config_path())? else {
        return Ok(());
    };
    let doc: toml_edit::DocumentMut = text.parse().context("parsing codex config.toml")?;
    match doc
        .get("cli_auth_credentials_store")
        .and_then(|v| v.as_str())
    {
        Some("keyring") => bail!(
            "Codex stores its login in the system keyring (cli_auth_credentials_store = \"keyring\"). \
             Set it to \"file\" in {} to switch with Keyshift.",
            config_path().display()
        ),
        Some("auto") if !auth_path().exists() => bail!(
            "Codex keeps its login in the system keyring (cli_auth_credentials_store = \"auto\"). \
             Set it to \"file\" and sign in again to switch with Keyshift."
        ),
        _ => Ok(()),
    }
}

/// Decode the `id_token` JWT payload (no verification: display only).
fn id_claims(auth: &Map<String, Value>) -> Option<Value> {
    let jwt = auth.get("tokens")?.get("id_token")?.as_str()?;
    let payload = jwt.split('.').nth(1)?;
    let bytes = base64url_decode(payload)?;
    serde_json::from_slice(&bytes).ok()
}

fn plan_from_claims(claims: &Value) -> Option<String> {
    claims
        .get("https://api.openai.com/auth")?
        .get("chatgpt_plan_type")?
        .as_str()
        .map(str::to_owned)
}

pub fn subscription_plan() -> Option<String> {
    let auth = read_auth().ok()??;
    plan_from_claims(&id_claims(&auth)?)
}

pub fn status(store: &Store) -> Status {
    let installed = fsutil::find_program("codex").is_some();
    let auth = read_auth().ok().flatten().unwrap_or_default();

    let (mode, account) = match auth_kind(&auth) {
        AuthKind::ApiKey => {
            let key = api_key(&auth).unwrap_or_default();
            let mode = match store.by_fingerprint(Tool::Codex, &model::fingerprint(key)) {
                Some(p) => Mode::Profile(p.id.clone()),
                None => Mode::External,
            };
            (mode, None)
        }
        AuthKind::Other => (Mode::External, None),
        AuthKind::Chatgpt => {
            let signed_in = has_tokens(&auth);
            let claims = id_claims(&auth);
            let plan = claims.as_ref().and_then(plan_from_claims);
            let email = claims
                .as_ref()
                .and_then(|c| c.get("email")?.as_str().map(str::to_owned));
            (Mode::Subscription { signed_in, plan }, email)
        }
    };
    Status {
        installed,
        mode,
        account,
    }
}

pub async fn use_key(store: &Store, profile: &Profile, key: &str) -> Result<()> {
    ensure_file_store()?;
    // Keep the ChatGPT login safe before we overwrite it. Snapshot it now,
    // not earlier: codex rotates refresh tokens.
    if let Some(text) = fsutil::read_optional(&auth_path())? {
        let parsed: Option<Map<String, Value>> = serde_json::from_str(&text).ok();
        if parsed.as_ref().is_some_and(has_tokens) {
            secrets::store_backup(Tool::Codex, &text).await?;
        }
    }

    let auth = json!({
        "auth_mode": "apikey",
        "OPENAI_API_KEY": key,
    });
    write_auth_text(&format!("{}\n", serde_json::to_string_pretty(&auth)?))?;
    set_base_url(store, profile.base_url.as_deref())
}

pub async fn use_subscription(store: &Store) -> Result<()> {
    ensure_file_store()?;
    // Never send ChatGPT tokens to a gateway we configured.
    set_base_url(store, None)?;
    let current = read_auth()?.unwrap_or_default();
    if auth_kind(&current) == AuthKind::Chatgpt {
        return Ok(()); // already on the ChatGPT login (or signed out)
    }
    let backup = secrets::load_backup(Tool::Codex).await?;
    let valid = backup
        .as_deref()
        .and_then(|b| serde_json::from_str::<Map<String, Value>>(b).ok())
        .is_some_and(|m| {
            has_tokens(&m)
                && m.get("tokens")
                    .and_then(|t| t.get("refresh_token"))
                    .is_some()
        });
    match backup {
        Some(backup) if valid => {
            write_auth_text(&backup)?;
            // The restored file is now the live copy; a second copy would go
            // stale as soon as codex rotates its refresh token.
            let _ = secrets::delete_backup(Tool::Codex).await;
            Ok(())
        }
        _ => {
            // Nothing to restore: drop the key so codex asks to sign in.
            std::fs::remove_file(auth_path()).ok();
            Ok(())
        }
    }
}

/// Point codex at a custom endpoint via top-level `openai_base_url` in
/// config.toml. Only removes a value that one of our profiles set.
fn set_base_url(store: &Store, url: Option<&str>) -> Result<()> {
    const KEY: &str = "openai_base_url";
    let path = config_path();
    let text = fsutil::read_optional(&path)?.unwrap_or_default();
    let mut doc: toml_edit::DocumentMut = text
        .parse()
        .with_context(|| format!("parsing {}", path.display()))?;

    let current = doc.get(KEY).and_then(|v| v.as_str()).map(str::to_owned);
    match url {
        Some(u) => {
            if current.as_deref() == Some(u) {
                return Ok(());
            }
            doc[KEY] = toml_edit::value(u);
        }
        None => {
            let ours = current.as_deref().is_some_and(|c| {
                store
                    .for_tool(Tool::Codex)
                    .any(|p| p.base_url.as_deref() == Some(c))
            });
            if !ours {
                return Ok(());
            }
            doc.remove(KEY);
        }
    }
    fsutil::write_atomic(&path, doc.to_string().as_bytes(), 0o600)
}

fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        } as u32)
    }
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let (mut buf, mut bits) = (0u32, 0u32);
    for &c in input.as_bytes().iter().filter(|&&c| c != b'=') {
        buf = (buf << 6) | val(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b64() {
        assert_eq!(base64url_decode("aGVsbG8").unwrap(), b"hello");
        assert_eq!(base64url_decode("eyJhIjoxfQ").unwrap(), br#"{"a":1}"#);
    }

    #[test]
    fn mode_detection() {
        let m = |v: Value| v.as_object().unwrap().clone();
        assert!(uses_api_key(&m(json!({"OPENAI_API_KEY": "sk-x"}))));
        assert!(!uses_api_key(&m(
            json!({"OPENAI_API_KEY": null, "tokens": {}})
        )));
        // codex: no auth_mode + stored key => API key mode, even with tokens
        assert!(uses_api_key(&m(
            json!({"OPENAI_API_KEY": "sk-x", "tokens": {}})
        )));
        assert!(!uses_api_key(&m(
            json!({"auth_mode": "chatgpt", "OPENAI_API_KEY": "sk-x", "tokens": {}})
        )));
        assert!(uses_api_key(&m(
            json!({"auth_mode": "apikey", "OPENAI_API_KEY": "sk-x", "tokens": {}})
        )));
        assert_eq!(
            auth_kind(&m(json!({"auth_mode": "agentIdentity"}))),
            AuthKind::Other
        );
    }
}
