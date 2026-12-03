//! Tiny blocking HTTP helper (ureq + rustls). Call from worker threads.
//!
//! TLS uses rustls with the aws-lc-rs crypto provider. With the
//! `prefer-post-quantum` feature its first key-exchange group is the hybrid
//! X25519MLKEM768, so API keys sent to api.anthropic.com / api.openai.com are
//! protected against "harvest now, decrypt later". Servers without ML-KEM
//! support still negotiate plain X25519.

use anyhow::{Context, Result, bail};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use ureq::tls::{TlsConfig, TlsProvider};

/// The rustls crypto provider for every outgoing connection.
fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(15)))
            .http_status_as_error(false)
            .user_agent(concat!("keyshift/", env!("CARGO_PKG_VERSION")))
            .tls_config(
                TlsConfig::builder()
                    .provider(TlsProvider::Rustls)
                    .unversioned_rustls_crypto_provider(crypto_provider())
                    .build(),
            )
            .build()
            .into()
    })
}

/// GET `url`; returns the body as text, or an error for non-2xx.
pub fn get_text(url: &str) -> Result<String> {
    let mut resp = agent()
        .get(url)
        .call()
        .with_context(|| format!("contacting {}", host(url)))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        bail!("{} returned {status}", host(url));
    }
    Ok(resp.body_mut().read_to_string()?)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_hybrid_post_quantum_key_exchange() {
        let provider = crypto_provider();
        let first = provider.kx_groups.first().expect("provider has kx groups");
        assert_eq!(first.name(), rustls::NamedGroup::X25519MLKEM768);
    }

    /// Cloudflare's trace endpoint reports the negotiated key exchange.
    /// Run with `cargo test -- --ignored`.
    #[test]
    #[ignore = "needs network"]
    fn live_handshake_negotiates_x25519mlkem768() {
        let body = get_text("https://www.cloudflare.com/cdn-cgi/trace").expect("trace");
        assert!(body.lines().any(|l| l == "kex=X25519MLKEM768"), "{body}");
    }
}
