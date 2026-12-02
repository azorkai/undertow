//! Shared networking: HTTP agents, a small worker pool, URL redaction.
//!
//! Everything in undertow is blocking I/O on a handful of background threads. There is no
//! async runtime on purpose: it keeps the binary small and the idle thread count low.
//!
//! Self-hosted servers often sit behind self-signed certificates. A host can be marked as
//! "trusted without verification" per server in the settings; the choice is global per host so
//! API calls, cover art and audio streams all behave the same.

use std::collections::HashSet;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context as _, Result};

pub const USER_AGENT: &str = concat!("undertow/", env!("CARGO_PKG_VERSION"));

/// Upper bound for any single HTTP body we read into memory (images, JSON).
pub const MAX_BODY: u64 = 32 * 1024 * 1024;

fn insecure_hosts() -> &'static Mutex<HashSet<String>> {
    static HOSTS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    HOSTS.get_or_init(Default::default)
}

/// Host (with port) of an http(s) URL, lower-case.
pub fn host_of(url: &str) -> String {
    let rest = url.split("://").nth(1).unwrap_or(url);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or("");
    authority.to_ascii_lowercase()
}

/// Skip certificate verification for every request to the host of `url`.
pub fn trust_host(url: &str, trust: bool) {
    let host = host_of(url);
    if let Ok(mut set) = insecure_hosts().lock() {
        if trust {
            set.insert(host);
        } else {
            set.remove(&host);
        }
    }
}

fn is_untrusted_ok(url: &str) -> bool {
    insecure_hosts()
        .lock()
        .map(|s| s.contains(&host_of(url)))
        .unwrap_or(false)
}

fn tls(insecure: bool) -> Option<ureq::tls::TlsConfig> {
    insecure.then(|| {
        ureq::tls::TlsConfig::builder()
            .disable_verification(true)
            .build()
    })
}

fn api_agent(insecure: bool) -> ureq::Agent {
    let mut b = ureq::Agent::config_builder()
        .user_agent(USER_AGENT)
        .timeout_global(Some(Duration::from_secs(20)))
        .http_status_as_error(false);
    if let Some(t) = tls(insecure) {
        b = b.tls_config(t);
    }
    b.build().into()
}

/// Agent for API calls and images: 20 s timeout, HTTP statuses are not errors.
pub fn agent(url: &str) -> &'static ureq::Agent {
    static SECURE: OnceLock<ureq::Agent> = OnceLock::new();
    static INSECURE: OnceLock<ureq::Agent> = OnceLock::new();
    if is_untrusted_ok(url) {
        INSECURE.get_or_init(|| api_agent(true))
    } else {
        SECURE.get_or_init(|| api_agent(false))
    }
}

fn audio_agent(insecure: bool) -> ureq::Agent {
    let mut b = ureq::Agent::config_builder()
        .user_agent(USER_AGENT)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_recv_body(Some(Duration::from_secs(60)))
        .http_status_as_error(false);
    if let Some(t) = tls(insecure) {
        b = b.tls_config(t);
    }
    b.build().into()
}

/// Agent for audio streams: no global timeout (a stream stays open for minutes).
pub fn stream_agent(url: &str) -> &'static ureq::Agent {
    static SECURE: OnceLock<ureq::Agent> = OnceLock::new();
    static INSECURE: OnceLock<ureq::Agent> = OnceLock::new();
    if is_untrusted_ok(url) {
        INSECURE.get_or_init(|| audio_agent(true))
    } else {
        SECURE.get_or_init(|| audio_agent(false))
    }
}

/// The URL without its query string and fragment: tokens travel in queries, never log them.
pub fn redact(url: &str) -> String {
    url.split(['?', '#']).next().unwrap_or("").to_string()
}

/// GET returning the body bytes. Non-2xx statuses are errors.
pub fn get_bytes(url: &str) -> Result<Vec<u8>> {
    let mut resp = agent(url)
        .get(url)
        .call()
        .with_context(|| format!("GET {}", redact(url)))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        anyhow::bail!("GET {} returned HTTP {status}", redact(url));
    }
    resp.body_mut()
        .with_config()
        .limit(MAX_BODY)
        .read_to_vec()
        .with_context(|| format!("read body of {}", redact(url)))
}

type Job = Box<dyn FnOnce() + Send + 'static>;

/// A tiny fixed-size thread pool for background fetches (covers, API calls).
struct Pool {
    tx: Mutex<Sender<Job>>,
}

fn pool() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        for i in 0..6 {
            let rx = rx.clone();
            std::thread::Builder::new()
                .name(format!("undertow-net-{i}"))
                .stack_size(512 * 1024)
                .spawn(move || {
                    loop {
                        let job = {
                            let Ok(guard) = rx.lock() else { return };
                            match guard.recv() {
                                Ok(job) => job,
                                Err(_) => return,
                            }
                        };
                        job();
                    }
                })
                .expect("spawn net worker");
        }
        Pool { tx: Mutex::new(tx) }
    })
}

/// Run `f` on the shared background pool.
pub fn spawn(f: impl FnOnce() + Send + 'static) {
    if let Ok(tx) = pool().tx.lock() {
        let _ = tx.send(Box::new(f));
    }
}

/// A value being computed on the pool. Poll it from the UI thread each frame.
pub struct Task<T> {
    rx: Receiver<T>,
}

/// Start `f` on the pool and get a handle to poll for its result.
pub fn run<T: Send + 'static>(
    ctx: &egui::Context,
    f: impl FnOnce() -> T + Send + 'static,
) -> Task<T> {
    let (tx, rx) = channel();
    let ctx = ctx.clone();
    spawn(move || {
        let _ = tx.send(f());
        ctx.request_repaint();
    });
    Task { rx }
}

impl<T> Task<T> {
    /// `Some` once, when the result has arrived.
    pub fn poll(&self) -> Option<T> {
        self.rx.try_recv().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_strips_tokens() {
        assert_eq!(
            redact("https://x.org/rest/stream?id=1&t=abc&s=def"),
            "https://x.org/rest/stream"
        );
    }

    #[test]
    fn host_parsing() {
        assert_eq!(
            host_of("https://User@Music.Local:4533/rest/x?a=b"),
            "music.local:4533"
        );
        assert_eq!(host_of("http://10.0.0.5/"), "10.0.0.5");
    }

    #[test]
    fn trust_is_per_host() {
        trust_host("https://selfsigned.test:8096/x", true);
        assert!(is_untrusted_ok("https://selfsigned.test:8096/other"));
        assert!(!is_untrusted_ok("https://selfsigned.test/other"));
        trust_host("https://selfsigned.test:8096/x", false);
        assert!(!is_untrusted_ok("https://selfsigned.test:8096/other"));
    }
}
