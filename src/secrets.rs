//! Login keyring (Secret Service) storage via `oo7`.

use crate::model::{Profile, Tool};
use anyhow::{Context, Result, anyhow};
use oo7::Keyring;
use std::collections::HashMap;

pub const APP_ATTR: &str = "keyshift";

fn attrs(kind: &str, id: &str) -> HashMap<String, String> {
    HashMap::from([
        ("application".into(), APP_ATTR.into()),
        ("kind".into(), kind.into()),
        ("id".into(), id.into()),
    ])
}

async fn keyring() -> Result<Keyring> {
    let kr = Keyring::new()
        .await
        .context("connecting to the login keyring")?;
    if kr.is_locked().await.unwrap_or(false) {
        kr.unlock().await.context("unlocking the login keyring")?;
    }
    Ok(kr)
}

async fn put(kind: &str, id: &str, label: &str, secret: &str) -> Result<()> {
    keyring()
        .await?
        .create_item(label, &attrs(kind, id), secret, true)
        .await
        .context("saving to the login keyring")
}

async fn get(kind: &str, id: &str) -> Result<Option<String>> {
    let kr = keyring().await?;
    let items = kr.search_items(&attrs(kind, id)).await?;
    let Some(item) = items.into_iter().next() else {
        return Ok(None);
    };
    if item.is_locked().await.unwrap_or(false) {
        item.unlock().await?;
    }
    let secret = item.secret().await?;
    let s =
        std::str::from_utf8(secret.as_bytes()).map_err(|_| anyhow!("secret is not valid UTF-8"))?;
    Ok(Some(s.to_owned()))
}

async fn delete(kind: &str, id: &str) -> Result<()> {
    keyring()
        .await?
        .delete(&attrs(kind, id))
        .await
        .context("removing from the login keyring")
}

pub async fn store_key(profile: &Profile, key: &str) -> Result<()> {
    let label = format!("Keyshift: {} – {}", profile.tool.name(), profile.name);
    put("api-key", &profile.id, &label, key.trim()).await
}

pub async fn load_key(profile_id: &str) -> Result<String> {
    get("api-key", profile_id)
        .await?
        .ok_or_else(|| anyhow!("API key is missing from the login keyring"))
}

pub async fn delete_key(profile_id: &str) -> Result<()> {
    delete("api-key", profile_id).await
}

/// Backup of a tool's subscription credentials, taken before switching away.
pub async fn store_backup(tool: Tool, contents: &str) -> Result<()> {
    let label = format!("Keyshift: {} subscription login (backup)", tool.name());
    put("login-backup", tool.id(), &label, contents).await
}

pub async fn load_backup(tool: Tool) -> Result<Option<String>> {
    get("login-backup", tool.id()).await
}

pub async fn delete_backup(tool: Tool) -> Result<()> {
    delete("login-backup", tool.id()).await
}

/// Admin key used only to read the organization's spend.
pub async fn store_admin_key(profile: &Profile, key: &str) -> Result<()> {
    let label = format!(
        "Keyshift: {} admin key for “{}” (billing)",
        profile.tool.name(),
        profile.name
    );
    put("admin-key", &profile.id, &label, key.trim()).await
}

pub async fn load_admin_key(profile_id: &str) -> Result<Option<String>> {
    get("admin-key", profile_id).await
}

pub async fn delete_admin_key(profile_id: &str) -> Result<()> {
    delete("admin-key", profile_id).await
}
