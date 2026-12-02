//! Tiny blocking HTTP layer shared by the Dexcom and Nightscout clients (Schannel TLS on Windows, rustls with
//! the system trust store on Linux; never follows redirects).

use std::sync::OnceLock;
use std::time::Duration;
use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

#[derive(Default)]
pub struct HttpResult {
    pub success: bool,
    pub network_failed: bool,
    pub status: u16,
    pub body: String,
}

#[cfg(windows)]
const TLS_PROVIDER: TlsProvider = TlsProvider::NativeTls;
#[cfg(unix)]
const TLS_PROVIDER: TlsProvider = TlsProvider::Rustls;

fn agent() -> &'static Agent {
    static AGENT: OnceLock<Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(15)))
            // Never forward credentials to wherever a redirect points; 3xx is reported to the caller.
            .max_redirects(0)
            .max_redirects_will_error(false)
            .http_status_as_error(false)
            .tls_config(
                TlsConfig::builder().provider(TLS_PROVIDER).root_certs(RootCerts::PlatformVerifier).build(),
            )
            .build()
            .into()
    })
}

fn finish(r: Result<ureq::http::Response<ureq::Body>, ureq::Error>, read_body: bool) -> HttpResult {
    let mut out = HttpResult::default();
    match r {
        Ok(mut resp) => {
            out.status = resp.status().as_u16();
            out.success = resp.status().is_success();
            if read_body || !out.success {
                match resp.body_mut().with_config().limit(8 * 1024 * 1024).read_to_string() {
                    Ok(b) => out.body = b,
                    Err(e) => {
                        out.network_failed = true;
                        out.success = false;
                        crate::log_line(&format!("[HTTP body error] {e}"));
                    }
                }
            }
        }
        Err(e) => {
            out.network_failed = true;
            crate::log_line(&format!("[HTTP error] {e}"));
        }
    }
    out
}

pub fn post_json(url: &str, body: &str, user_agent: &str) -> HttpResult {
    let r = agent()
        .post(url)
        .header("User-Agent", user_agent)
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .send(body);
    finish(r, true)
}

pub fn get(url: &str, user_agent: &str, headers: &[(&str, &str)]) -> HttpResult {
    let mut req = agent().get(url).header("User-Agent", user_agent);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    finish(req.call(), true)
}
