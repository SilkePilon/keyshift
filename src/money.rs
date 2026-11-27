//! Display currency (USD or EUR) and the USD→EUR rate.
//!
//! Provider billing is always in USD; EUR is a display conversion using the
//! European Central Bank reference rate (via frankfurter.dev, falling back
//! to the ECB's own daily feed). The rate is cached for 6 hours.

use crate::http;
use crate::model::Store;
use crate::state::State;
use crate::timeutil::now;
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Currency {
    #[default]
    Usd,
    Eur,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fx {
    /// 1 USD in EUR.
    pub usd_to_eur: f64,
    /// Date of the ECB reference rate (YYYY-MM-DD).
    pub date: String,
    pub fetched_at: i64,
}

pub const FX_INTERVAL: i64 = 6 * 3600;

pub fn fetch_fx() -> Result<Fx> {
    frankfurter().or_else(|e| ecb().with_context(|| format!("{e:#}")))
}

fn frankfurter() -> Result<Fx> {
    let v = http::get_ok("https://api.frankfurter.dev/v1/latest?base=USD&symbols=EUR", &[])?;
    let rate = v.pointer("/rates/EUR").and_then(|r| r.as_f64()).ok_or_else(|| anyhow!("no EUR rate"))?;
    let date = v.get("date").and_then(|d| d.as_str()).unwrap_or_default().to_owned();
    valid(rate)?;
    Ok(Fx { usd_to_eur: rate, date, fetched_at: now() })
}

/// ECB publishes EUR-based rates: `currency='USD' rate='1.0957'`.
fn ecb() -> Result<Fx> {
    let mut resp = ureq::get("https://www.ecb.europa.eu/stats/eurofxref/eurofxref-daily.xml")
        .call()
        .context("contacting www.ecb.europa.eu")?;
    let xml = resp.body_mut().read_to_string()?;
    let attr = |key: &str, after: &str| -> Option<String> {
        let start = xml.find(after)? + after.len();
        let rest = &xml[start..];
        let i = rest.find(key)? + key.len();
        let quote = rest[i..].chars().next()?;
        let val = &rest[i + 1..];
        Some(val[..val.find(quote)?].to_owned())
    };
    let eur_per_usd = attr("rate=", "currency='USD'")
        .or_else(|| attr("rate=", "currency=\"USD\""))
        .and_then(|r| r.parse::<f64>().ok())
        .ok_or_else(|| anyhow!("no USD rate in the ECB feed"))?;
    let rate = 1.0 / eur_per_usd;
    valid(rate)?;
    let date = attr("time=", "<Cube").unwrap_or_default();
    Ok(Fx { usd_to_eur: rate, date, fetched_at: now() })
}

fn valid(rate: f64) -> Result<()> {
    // Guard against nonsense; USD/EUR has stayed far inside this band.
    if rate.is_finite() && (0.3..3.0).contains(&rate) {
        Ok(())
    } else {
        Err(anyhow!("implausible exchange rate {rate}"))
    }
}

fn group(int: i64, sep: char) -> String {
    let digits = int.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(sep);
        }
        out.push(c);
    }
    out
}

pub fn format_usd(cents: i64) -> String {
    let sign = if cents < 0 { "−" } else { "" };
    let c = cents.abs();
    format!("{sign}${}.{:02}", group(c / 100, ','), c % 100)
}

pub fn format_eur(cents: i64) -> String {
    let sign = if cents < 0 { "−" } else { "" };
    let c = cents.abs();
    format!("{sign}€{},{:02}", group(c / 100, '.'), c % 100)
}

/// Format a USD amount in the chosen display currency. Falls back to USD
/// while no exchange rate is known.
pub fn show(cents_usd: i64, currency: Currency, fx: Option<&Fx>) -> String {
    match (currency, fx) {
        (Currency::Eur, Some(fx)) => format_eur((cents_usd as f64 * fx.usd_to_eur).round() as i64),
        _ => format_usd(cents_usd),
    }
}

/// Convenience: format using the saved preference and cached rate.
pub fn show_with(cents_usd: i64, store: &Store, state: &State) -> String {
    show(cents_usd, store.currency, state.fx.as_ref())
}

/// Refresh the cached rate if euros are on and it's stale (or `force`).
pub async fn refresh_fx(store: &Store, force: bool) {
    if store.currency != Currency::Eur {
        return;
    }
    let fresh = State::load().fx.is_some_and(|f| now() - f.fetched_at < FX_INTERVAL);
    if fresh && !force {
        return;
    }
    if let Ok(fx) = crate::billing::blocking(fetch_fx).await {
        let _ = State::update(|s| s.fx = Some(fx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formats() {
        assert_eq!(format_usd(123456), "$1,234.56");
        assert_eq!(format_eur(4217), "€42,17");
        assert_eq!(format_eur(123456789), "€1.234.567,89");
        let fx = Fx { usd_to_eur: 0.9, date: String::new(), fetched_at: 0 };
        assert_eq!(show(1000, Currency::Eur, Some(&fx)), "€9,00");
        assert_eq!(show(1000, Currency::Eur, None), "$10.00");
        assert_eq!(show(1000, Currency::Usd, Some(&fx)), "$10.00");
    }
}

#[cfg(test)]
mod network_tests {
    /// `cargo test -- --ignored` (needs network)
    #[test]
    #[ignore]
    fn both_sources() {
        let a = super::frankfurter().unwrap();
        let b = super::ecb().unwrap();
        assert!((a.usd_to_eur - b.usd_to_eur).abs() < 0.02, "{a:?} {b:?}");
    }
}
