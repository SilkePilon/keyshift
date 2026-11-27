//! Remaining API credit via the providers' admin cost APIs.
//!
//! Neither Anthropic nor OpenAI lets a normal API key read its balance, so
//! the user enters the balance once and we subtract the organization's
//! spend since then, read with an admin key:
//! - Anthropic: Usage & Cost Analytics API, `GET /v1/organizations/analytics/cost`
//!   (amounts in cents as decimal strings, hour/minute resolution, data
//!   typically about an hour behind). The legacy `cost_report` only has whole
//!   days and never includes the current one, so it can't track a balance
//!   entered today.
//! - OpenAI: `GET /v1/organization/costs` (daily buckets, `amount.value` in
//!   dollars). Because those are whole UTC days, we query from the start of
//!   the day the balance was entered and subtract that day's earlier spend
//!   (`baseline_cents`).

use crate::http;
use crate::model::{Credit, Profile, Tool};
use crate::secrets;
use crate::timeutil::{self, now};
use anyhow::{Result, anyhow, bail};
use serde_json::Value;

/// Organization spend and how current the provider's data is.
#[derive(Debug, Clone, Copy, Default)]
pub struct Spend {
    pub cents: i64,
    /// Provider data is complete up to this time (Unix), when known.
    pub data_as_of: Option<i64>,
}

/// Org spend in cents since `from` (Unix) until now.
pub fn spend_since(tool: Tool, admin_key: &str, from: i64) -> Result<Spend> {
    if now() - from > 364 * 86400 {
        bail!("the balance was entered almost a year ago; enter it again");
    }
    match tool {
        Tool::Claude => anthropic_spend(admin_key, from),
        Tool::Codex => openai_spend(admin_key, timeutil::utc_day_start(from)),
    }
}

const ANTHROPIC_COST: &str = "https://api.anthropic.com/v1/organizations/analytics/cost";

/// One analytics query, all pages. Returns (cents, data_refreshed_at).
fn anthropic_cost(admin_key: &str, start: i64, end: i64, minutes: bool) -> Result<(f64, Option<i64>)> {
    let mut page: Option<String> = None;
    let mut total = 0.0;
    let mut refreshed = None;
    for _ in 0..50 {
        let mut url = format!(
            "{ANTHROPIC_COST}?starting_at={}&ending_at={}&limit=1000",
            timeutil::format_rfc3339(start),
            timeutil::format_rfc3339(end)
        );
        if minutes {
            url.push_str("&time_bucket_width=1m");
        }
        if let Some(p) = &page {
            url.push_str("&page=");
            url.push_str(p);
        }
        let json = http::get_ok(
            &url,
            &[
                ("x-api-key", admin_key),
                ("anthropic-version", "2023-06-01"),
                ("anthropic-beta", "analytics-usage-cost-2026-08-24"),
            ],
        )?;
        total += analytics_page_cents(&json);
        refreshed = json
            .get("data_refreshed_at")
            .and_then(Value::as_str)
            .and_then(timeutil::parse_rfc3339)
            .or(refreshed);
        if json.get("has_more").and_then(Value::as_bool) != Some(true) {
            break;
        }
        page = json.get("next_page").and_then(Value::as_str).map(str::to_owned);
        if page.is_none() {
            break;
        }
    }
    Ok((total, refreshed))
}

/// Exact spend since `from`: the first partial hour in minute buckets, the
/// rest as whole hours in ≤31-day requests (the API's limits).
fn anthropic_spend(admin_key: &str, from: i64) -> Result<Spend> {
    let t = now();
    let minute_start = from - from.rem_euclid(60);
    let next_hour = from - from.rem_euclid(3600) + 3600;
    let this_hour = t - t.rem_euclid(3600);
    let mut total = 0.0;
    let mut refreshed = None;

    let head_end = next_hour.min(t - t.rem_euclid(60));
    if head_end > minute_start {
        let (c, r) = anthropic_cost(admin_key, minute_start, head_end, true)?;
        total += c;
        refreshed = r;
    }
    let mut s = next_hour;
    while s < this_hour {
        let e = (s + 31 * 86400).min(this_hour);
        let (c, r) = anthropic_cost(admin_key, s, e, false)?;
        total += c;
        refreshed = r.or(refreshed);
        s = e;
    }
    if refreshed.is_none() && head_end <= minute_start {
        // Nothing to query yet (balance entered this minute): just validate the key.
        let (_, r) = anthropic_cost(admin_key, this_hour - 3600, this_hour, false)?;
        refreshed = r;
    }
    Ok(Spend { cents: total.round() as i64, data_as_of: refreshed })
}

fn openai_spend(admin_key: &str, from_day: i64) -> Result<Spend> {
    let auth = format!("Bearer {admin_key}");
    let mut page: Option<String> = None;
    let mut dollars = 0.0f64;
    for _ in 0..24 {
        let mut url = format!(
            "https://api.openai.com/v1/organization/costs?start_time={from_day}&bucket_width=1d&limit=180"
        );
        if let Some(p) = &page {
            url.push_str("&page=");
            url.push_str(p);
        }
        let json = http::get_ok(&url, &[("Authorization", &auth)])?;
        dollars += openai_page_dollars(&json);
        if json.get("has_more").and_then(Value::as_bool) != Some(true) {
            break;
        }
        page = json
            .get("next_page")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if page.is_none() {
            break;
        }
    }
    Ok(Spend { cents: (dollars * 100.0).round() as i64, data_as_of: None })
}

fn results(json: &Value) -> impl Iterator<Item = &Value> {
    json.get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|b| {
            b.get("results")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        })
}

/// Anthropic analytics: rows with `cost.amount`, a decimal string in cents
/// ("41280.000000" = $412.80).
fn analytics_page_cents(json: &Value) -> f64 {
    json.get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|r| match r.pointer("/cost/amount") {
            Some(Value::String(s)) => s.parse::<f64>().unwrap_or(0.0),
            Some(v) => v.as_f64().unwrap_or(0.0),
            None => 0.0,
        })
        .sum()
}

/// OpenAI: `amount.value` is in dollars.
fn openai_page_dollars(json: &Value) -> f64 {
    results(json)
        .filter_map(|r| r.pointer("/amount/value").and_then(Value::as_f64))
        .sum()
}

/// Set up tracking: validates the admin key and, for OpenAI's day-sized
/// buckets, records today's baseline.
pub fn start_tracking(tool: Tool, admin_key: &str, balance_cents: i64) -> Result<Credit> {
    let t = now();
    let baseline_cents = match tool {
        Tool::Claude => {
            spend_since(tool, admin_key, t)?; // validates the key
            0
        }
        Tool::Codex => spend_since(tool, admin_key, t)?.cents,
    };
    Ok(Credit {
        balance_cents,
        as_of: t,
        baseline_cents,
    })
}

/// Spend since the balance was entered (net of the baseline).
pub async fn fetch_spent(profile: &Profile) -> Result<Spend> {
    let credit = profile
        .credit
        .ok_or_else(|| anyhow!("credit tracking is off"))?;
    let admin = secrets::load_admin_key(&profile.id)
        .await?
        .ok_or_else(|| anyhow!("admin key is missing from the keyring"))?;
    let tool = profile.tool;
    let spent = blocking(move || spend_since(tool, &admin, credit.as_of)).await?;
    Ok(Spend { cents: (spent.cents - credit.baseline_cents).max(0), data_as_of: spent.data_as_of })
}

/// Run blocking network code off the current thread, from any executor.
pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = tx.send_blocking(f());
    });
    rx.recv().await.expect("worker thread panicked")
}

/// Parse "$42.17", "42", "1,234.5" into cents.
pub fn parse_dollars(s: &str) -> Option<i64> {
    let clean: String = s
        .trim()
        .trim_start_matches('$')
        .chars()
        .filter(|c| *c != ',' && *c != ' ')
        .collect();
    if clean.is_empty() {
        return None;
    }
    let v: f64 = clean.parse().ok()?;
    (v.is_finite() && (0.0..1e9).contains(&v)).then(|| (v * 100.0).round() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn money() {
        assert_eq!(parse_dollars("$42.17"), Some(4217));
        assert_eq!(parse_dollars("1,000"), Some(100000));
        assert_eq!(parse_dollars("abc"), None);
    }

    #[test]
    fn cost_pages() {
        let a: Value = serde_json::from_str(
            r#"{"data":[{"starting_at":"x","cost":{"currency":"USD","amount":"50.431200","requests":8}},{"cost":{"amount":"100.0"}}],"has_more":false,"data_refreshed_at":"2026-11-27T16:33:05Z"}"#,
        )
        .unwrap();
        assert!((analytics_page_cents(&a) - 150.4312).abs() < 1e-9);
        let o: Value = serde_json::from_str(
            r#"{"object":"page","data":[{"object":"bucket","results":[{"amount":{"value":0.06,"currency":"usd"}},{"amount":{"value":1.5}}]}],"has_more":false}"#,
        )
        .unwrap();
        assert!((openai_page_dollars(&o) - 1.56).abs() < 1e-9);
    }
}
