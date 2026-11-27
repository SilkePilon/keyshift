//! Tiny blocking HTTP helper (ureq + rustls). Call from worker threads.

use anyhow::{Context, Result, bail};
use std::sync::OnceLock;
use std::time::Duration;

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(15)))
            .http_status_as_error(false)
            .user_agent(concat!("keyshift/", env!("CARGO_PKG_VERSION")))
            .build()
            .into()
    })
}

/// GET `url` with `headers`; returns (status, parsed JSON body).
pub fn get_json(url: &str, headers: &[(&str, &str)]) -> Result<(u16, serde_json::Value)> {
    let mut req = agent().get(url);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let mut resp = req
        .call()
        .with_context(|| format!("contacting {}", host(url)))?;
    let status = resp.status().as_u16();
    let body = resp.body_mut().read_to_string().unwrap_or_default();
    let json = serde_json::from_str(&body).unwrap_or(serde_json::Value::Null);
    Ok((status, json))
}

/// Like [`get_json`] but turns non-2xx into a readable error.
pub fn get_ok(url: &str, headers: &[(&str, &str)]) -> Result<serde_json::Value> {
    let (status, json) = get_json(url, headers)?;
    if !(200..300).contains(&status) {
        let msg = json
            .pointer("/error/message")
            .or_else(|| json.get("message"))
            .and_then(|m| m.as_str())
            .unwrap_or("request failed");
        match status {
            401 | 403 => bail!("{} rejected the key ({status}): {msg}", host(url)),
            _ => bail!("{} returned {status}: {msg}", host(url)),
        }
    }
    Ok(json)
}

fn host(url: &str) -> &str {
    url.split_once("://")
        .map(|(_, r)| r)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or(url)
}
