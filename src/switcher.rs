//! Tool-agnostic front: read status, switch modes, manage profiles.

use crate::model::{self, Mode, Profile, Store, Tool};
use crate::{claude, codex, secrets};
use anyhow::{Result, bail};

#[derive(Debug, Clone)]
pub struct Status {
    pub installed: bool,
    pub mode: Mode,
    /// Signed-in account (email) for the subscription, if known.
    pub account: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Subscription,
    Profile(String),
}

impl Target {
    pub fn parse(store: &Store, tool: Tool, s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "subscription" | "sub" | "login" | "oauth" | "plan" => Ok(Target::Subscription),
            _ => match store.find(tool, s) {
                Some(p) => Ok(Target::Profile(p.id.clone())),
                None => bail!("no {} key named “{s}”", tool.name()),
            },
        }
    }
}

pub fn status(tool: Tool, store: &Store) -> Status {
    match tool {
        Tool::Claude => claude::status(store),
        Tool::Codex => codex::status(store),
    }
}

/// Switch `tool` to `target`. Returns a short human message.
pub async fn activate(tool: Tool, target: &Target, store: &Store) -> Result<String> {
    match target {
        Target::Subscription => {
            match tool {
                Tool::Claude => claude::use_subscription(store)?,
                Tool::Codex => codex::use_subscription(store).await?,
            }
            Ok(format!("{} now uses your subscription", tool.name()))
        }
        Target::Profile(id) => {
            let Some(profile) = store.get(id).filter(|p| p.tool == tool) else {
                bail!("unknown key profile");
            };
            let key = secrets::load_key(id).await?;
            if model::fingerprint(&key) != profile.fingerprint {
                bail!(
                    "stored key for “{}” does not match its fingerprint",
                    profile.name
                );
            }
            match tool {
                Tool::Claude => claude::use_key(store, profile, &key)?,
                Tool::Codex => codex::use_key(store, profile, &key).await?,
            }
            Ok(format!("{} now uses “{}”", tool.name(), profile.name))
        }
    }
}

/// Create or update a profile. `key` is `None` when editing without
/// replacing the secret. Re-applies the profile if it is active.
pub async fn save_profile(mut profile: Profile, key: Option<&str>) -> Result<Profile> {
    let mut store = Store::load()?;
    let was_active = status(profile.tool, &store).mode.profile_id() == Some(profile.id.as_str());

    if let Some(key) = key {
        let key = key.trim();
        if key.is_empty() {
            bail!("the API key is empty");
        }
        let fp = model::fingerprint(key);
        if let Some(other) = store
            .by_fingerprint(profile.tool, &fp)
            .filter(|o| o.id != profile.id)
        {
            bail!("this key is already saved as “{}”", other.name);
        }
        profile.fingerprint = fp;
        profile.last4 = model::last4(key);
        secrets::store_key(&profile, key).await?;
    } else if store.get(&profile.id).is_none() {
        bail!("an API key is required");
    }

    let previous = store.get(&profile.id).cloned();
    store.upsert(profile.clone());
    store.save()?;
    if was_active {
        // Re-apply. Include the old version so its base URL counts as ours
        // and gets cleared if it changed.
        let mut view = store.clone();
        if let Some(mut old) = previous {
            old.id.push_str("~old");
            view.profiles.push(old);
        }
        activate(profile.tool, &Target::Profile(profile.id.clone()), &view).await?;
    }
    Ok(profile)
}

/// Delete a profile. If it is active, the tool falls back to its subscription.
pub async fn delete_profile(id: &str) -> Result<()> {
    let mut store = Store::load()?;
    let Some(profile) = store.get(id).cloned() else {
        return Ok(());
    };
    if status(profile.tool, &store).mode.profile_id() == Some(id) {
        activate(profile.tool, &Target::Subscription, &store).await?;
    }
    store.remove(id);
    store.save()?;
    // A stale secret is harmless; don't fail the delete over it.
    let _ = secrets::delete_key(id).await;
    let _ = secrets::delete_admin_key(id).await;
    let _ = crate::state::State::update(|s| {
        s.credit.remove(id);
    });
    Ok(())
}

/// Machine-readable status for the GNOME Shell extension and scripts.
pub fn status_json(store: &Store) -> serde_json::Value {
    use serde_json::json;
    let state = crate::state::State::load();
    let tools: Vec<_> = Tool::ALL
        .iter()
        .map(|&tool| {
            let st = status(tool, store);
            let (mode, active, signed_in) = match &st.mode {
                Mode::Subscription { signed_in, .. } => ("subscription", None, *signed_in),
                Mode::Profile(id) => ("profile", Some(id.clone()), false),
                Mode::External => ("external", None, false),
            };
            let plan = match tool {
                Tool::Claude => claude::subscription_plan(),
                Tool::Codex => codex::subscription_plan(),
            };
            let profiles: Vec<_> = store
                .for_tool(tool)
                .map(|p| {
                    let left = credit_left(p, &state);
                    json!({
                        "id": p.id,
                        "name": p.name,
                        "masked": p.masked(),
                        "base_url": p.base_url,
                        "credit_left": left.map(|c| crate::money::show_with(c, store, &state)),
                        "credit": credit_json(p, store, &state),
                    })
                })
                .collect();
            let t = crate::timeutil::now();
            let window = |w: &Option<crate::usage::Window>| {
                w.as_ref().map(|w| {
                    json!({
                        "pct": w.effective(t).round(),
                        "resets_at": w.resets_at.filter(|r| *r > t),
                    })
                })
            };
            let usage = state.usage.get(&tool).map(|u| {
                let hit = u.active_hit(t);
                json!({
                    "session": window(&u.session),
                    "weekly": window(&u.weekly),
                    "limit_reached": hit.is_some(),
                    "limit_resets_at": hit.map(|h| h.resets_at),
                    "measured_at": u.measured_at,
                })
            });
            let auto = state.auto.get(&tool).map(|a| json!({ "profile": a.profile, "resume_at": a.resume_at }));
            json!({
                "tool": tool.id(),
                "name": tool.name(),
                "installed": st.installed,
                "mode": mode,
                "active": active,
                "signed_in": signed_in,
                "plan": plan,
                "profiles": profiles,
                "usage": usage,
                "auto": auto,
                "rules_enabled": store.rules(tool).enabled,
            })
        })
        .collect();
    json!({ "version": 2, "now": crate::timeutil::now(), "tools": tools })
}

pub fn plan_label(plan: &str) -> String {
    match plan {
        "max" => "Max".into(),
        "pro" => "Pro".into(),
        "team" => "Team".into(),
        "enterprise" => "Enterprise".into(),
        "plus" => "Plus".into(),
        "business" => "Business".into(),
        "edu" => "Edu".into(),
        other => {
            let mut c = other.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect())
                .unwrap_or_default()
        }
    }
}

/// Credit details for the top bar: formatted amounts, fraction left, burn
/// rate and estimated runway.
fn credit_json(p: &Profile, store: &Store, state: &crate::state::State) -> serde_json::Value {
    use crate::money::show_with;
    use serde_json::json;
    let Some(c) = p.credit else { return serde_json::Value::Null };
    let cs = state.credit.get(&p.id);
    let spent = cs.map(|s| s.spent_cents).unwrap_or(0);
    let left = c.balance_cents - spent;
    let until = cs.and_then(|s| s.data_as_of).unwrap_or_else(crate::timeutil::now);
    let elapsed = (until - c.as_of).max(0);
    // Only estimate a rate once there's a few hours of data.
    let per_day = (elapsed >= 6 * 3600 && spent > 0).then(|| spent as f64 * 86400.0 / elapsed as f64);
    json!({
        "left": show_with(left, store, state),
        "balance": show_with(c.balance_cents, store, state),
        "spent": show_with(spent, store, state),
        "fraction": if c.balance_cents > 0 { (left as f64 / c.balance_cents as f64).clamp(0.0, 1.0) } else { 0.0 },
        "since": c.as_of,
        "data_as_of": cs.and_then(|s| s.data_as_of),
        "checked": cs.is_some(),
        "error": cs.and_then(|s| s.error.clone()),
        "per_day": per_day.map(|r| show_with(r.round() as i64, store, state)),
        "runway_days": per_day.filter(|r| *r > 0.0).map(|r| (left.max(0) as f64 / r).floor()),
    })
}

/// Dollars (cents) left on a key with credit tracking, from cached state.
pub fn credit_left(p: &Profile, state: &crate::state::State) -> Option<i64> {
    let c = p.credit?;
    let cs = state.credit.get(&p.id)?;
    Some(c.balance_cents - cs.spent_cents)
}

/// Change credit tracking for a saved profile.
/// - `balance_cents = Some(..)`: (re)start tracking from now.
/// - `admin_key = Some(..)` only: replace the admin key, keep the anchor.
pub async fn set_credit(
    profile_id: &str,
    admin_key: Option<String>,
    balance_cents: Option<i64>,
) -> Result<()> {
    use crate::billing;
    let store = Store::load()?;
    let Some(profile) = store.get(profile_id).cloned() else {
        bail!("unknown key profile")
    };
    if admin_key.is_none() && balance_cents.is_none() {
        return Ok(());
    }
    let admin = match &admin_key {
        Some(a) => a.trim().to_owned(),
        None => secrets::load_admin_key(profile_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("enter an admin key to track credit"))?,
    };
    let tool = profile.tool;
    let credit = match (balance_cents, profile.credit) {
        (Some(b), _) => {
            let a = admin.clone();
            billing::blocking(move || billing::start_tracking(tool, &a, b)).await?
        }
        (None, Some(existing)) => {
            // Just validate the new admin key.
            let a = admin.clone();
            billing::blocking(move || billing::spend_since(tool, &a, existing.as_of)).await?;
            existing
        }
        (None, None) => bail!("enter your current balance to track credit"),
    };
    if admin_key.is_some() {
        secrets::store_admin_key(&profile, &admin).await?;
    }
    let mut store = Store::load()?;
    let mut updated = profile.clone();
    updated.credit = Some(credit);
    store.upsert(updated);
    store.save()?;
    let _ = crate::state::State::update(|s| {
        s.credit.remove(profile_id);
    });
    crate::auto::refresh_credit(&store, true).await;
    Ok(())
}

pub async fn stop_credit(profile_id: &str) -> Result<()> {
    let mut store = Store::load()?;
    if let Some(mut p) = store.get(profile_id).cloned() {
        p.credit = None;
        store.upsert(p);
        store.save()?;
    }
    let _ = crate::state::State::update(|s| {
        s.credit.remove(profile_id);
    });
    let _ = secrets::delete_admin_key(profile_id).await;
    Ok(())
}
