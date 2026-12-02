//! A tiny HTTP abstraction for the server backends, so every API call can be tested against
//! scripted responses without a network. The real implementation is blocking `ureq`.

use anyhow::{Context as _, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Delete,
}

#[derive(Clone, PartialEq, Eq, Default)]
pub enum Body {
    #[default]
    None,
    Json(String),
}

/// One request.
#[derive(Clone, PartialEq, Eq)]
pub struct Request {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Body,
}

impl Request {
    pub fn get(url: impl Into<String>) -> Self {
        Self::new(Method::Get, url)
    }

    pub fn delete(url: impl Into<String>) -> Self {
        Self::new(Method::Delete, url)
    }

    pub fn post_json(url: impl Into<String>, json: &serde_json::Value) -> Self {
        let mut r = Self::new(Method::Post, url);
        r.body = Body::Json(json.to_string());
        r
    }

    /// POST without a body.
    pub fn post(url: impl Into<String>) -> Self {
        Self::new(Method::Post, url)
    }

    fn new(method: Method, url: impl Into<String>) -> Self {
        Self {
            method,
            url: url.into(),
            headers: Vec::new(),
            body: Body::None,
        }
    }

    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_string(), value.into()));
        self
    }

    pub fn header_value(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn json_body(&self) -> Option<serde_json::Value> {
        match &self.body {
            Body::Json(s) => serde_json::from_str(s).ok(),
            Body::None => None,
        }
    }

    /// Value of a query parameter of the URL (percent-decoded).
    pub fn query(&self, name: &str) -> Option<String> {
        query_param(&self.url, name)
    }

    /// URL path without scheme, host and query.
    pub fn path(&self) -> String {
        let rest = self.url.split("://").nth(1).unwrap_or(&self.url);
        let after_host = rest.find('/').map(|i| &rest[i..]).unwrap_or("/");
        after_host
            .split(['?', '#'])
            .next()
            .unwrap_or("/")
            .to_string()
    }
}

/// Requests carry tokens (URLs, headers, bodies): never print them.
impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:?} {} (query, headers and body redacted)",
            self.method,
            crate::net::redact(&self.url)
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Response {
    pub status: u16,
    pub body: String,
}

impl Response {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn json<T: serde::de::DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_str(&self.body).context("the server sent a reply that is not valid JSON")
    }
}

/// Anything that can perform a [`Request`]. Network failures are `Err`; any HTTP status is `Ok`.
pub trait Http: Send + Sync {
    fn send(&self, req: &Request) -> Result<Response>;
}

/// Percent-encode one URL query value.
pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    out.push(v);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn query_param(url: &str, name: &str) -> Option<String> {
    let q = url.split_once('?')?.1;
    let q = q.split('#').next().unwrap_or("");
    q.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (decode(k) == name).then(|| decode(v))
    })
}

/// Build `base + path + ?k=v&...`.
pub fn url_with(base: &str, path: &str, params: &[(String, String)]) -> String {
    let mut url = format!("{}{}", base.trim_end_matches('/'), path);
    for (i, (k, v)) in params.iter().enumerate() {
        url.push(if i == 0 { '?' } else { '&' });
        url.push_str(&encode(k));
        url.push('=');
        url.push_str(&encode(v));
    }
    url
}

/// The real thing: blocking `ureq`, rustls, statuses are not errors.
#[derive(Default)]
pub struct UreqHttp;

impl Http for UreqHttp {
    fn send(&self, req: &Request) -> Result<Response> {
        let shown = crate::net::redact(&req.url);
        let agent = crate::net::agent(&req.url);
        let mut resp = match (req.method, &req.body) {
            (Method::Get, _) => {
                let mut b = agent.get(&req.url);
                for (k, v) in &req.headers {
                    b = b.header(k, v);
                }
                b.call()
            }
            (Method::Delete, _) => {
                let mut b = agent.delete(&req.url);
                for (k, v) in &req.headers {
                    b = b.header(k, v);
                }
                b.call()
            }
            (Method::Post, Body::Json(s)) => {
                let mut b = agent
                    .post(&req.url)
                    .header("Content-Type", "application/json");
                for (k, v) in &req.headers {
                    b = b.header(k, v);
                }
                b.send(s.as_str())
            }
            (Method::Post, Body::None) => {
                let mut b = agent.post(&req.url);
                for (k, v) in &req.headers {
                    b = b.header(k, v);
                }
                b.send_empty()
            }
        }
        .map_err(|e| anyhow::anyhow!("could not reach {shown}: {}", friendly(&e)))?;
        let status = resp.status().as_u16();
        let body = resp
            .body_mut()
            .with_config()
            .limit(crate::net::MAX_BODY)
            .read_to_string()
            .with_context(|| format!("read the reply of {shown}"))?;
        Ok(Response { status, body })
    }
}

/// A short, human explanation for a transport error.
fn friendly(e: &ureq::Error) -> String {
    let s = e.to_string();
    let l = s.to_ascii_lowercase();
    if l.contains("certificate") || l.contains("unknownissuer") || l.contains("invalid peer") {
        format!("{s} (self-signed certificate? enable \"trust this certificate\" for the server)")
    } else {
        s
    }
}

#[cfg(test)]
pub mod mock {
    //! Scripted responses for tests: each call pops the next one, every request is recorded.

    use std::collections::VecDeque;
    use std::sync::Mutex;

    use anyhow::{Result, anyhow};

    use super::{Http, Request, Response};

    #[derive(Default)]
    pub struct MockHttp {
        replies: Mutex<VecDeque<Result<Response, String>>>,
        requests: Mutex<Vec<Request>>,
    }

    impl MockHttp {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn reply(&self, status: u16, body: &str) -> &Self {
            self.replies.lock().unwrap().push_back(Ok(Response {
                status,
                body: body.to_string(),
            }));
            self
        }

        pub fn network_error(&self) -> &Self {
            self.replies
                .lock()
                .unwrap()
                .push_back(Err("connection refused".into()));
            self
        }

        pub fn requests(&self) -> Vec<Request> {
            self.requests.lock().unwrap().clone()
        }

        pub fn last(&self) -> Request {
            self.requests().pop().expect("no request recorded")
        }

        pub fn remaining(&self) -> usize {
            self.replies.lock().unwrap().len()
        }
    }

    impl Http for MockHttp {
        fn send(&self, req: &Request) -> Result<Response> {
            self.requests.lock().unwrap().push(req.clone());
            match self.replies.lock().unwrap().pop_front() {
                Some(Ok(r)) => Ok(r),
                Some(Err(e)) => Err(anyhow!(e)),
                None => Err(anyhow!("mock: unexpected request {req:?}")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_decode_round_trip() {
        assert_eq!(encode("a b&c=ü"), "a%20b%26c%3D%C3%BC");
        assert_eq!(decode("a%20b%26c%3D%C3%BC"), "a b&c=ü");
        assert_eq!(decode("100%"), "100%");
        assert_eq!(decode("x+y"), "x y");
    }

    #[test]
    fn query_params_are_found() {
        let u = "https://h/rest/ping?u=bob&t=ab%20c&s=1";
        assert_eq!(query_param(u, "t").as_deref(), Some("ab c"));
        assert_eq!(query_param(u, "x"), None);
        assert_eq!(Request::get(u).path(), "/rest/ping");
    }

    #[test]
    fn url_building() {
        let u = url_with("https://h/", "/rest/ping", &[("a".into(), "b c".into())]);
        assert_eq!(u, "https://h/rest/ping?a=b%20c");
    }

    #[test]
    fn debug_never_shows_secrets() {
        let r = Request::get("https://h/rest/ping?t=secret").header("Authorization", "secret");
        let s = format!("{r:?}");
        assert!(!s.contains("secret"), "{s}");
    }
}
