//! The parts of the platform API that obq uses: device sign-in and bundle uploads.
//!
//! Every error the API sends has a stable code and a message for people. obq prints the message
//! and, for a few codes, what to do next.

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::Result;

/// Where `obq login` keeps the session: the API address and the token.
#[derive(Serialize, Deserialize)]
pub struct Credentials {
    pub api: String,
    pub token: String,
}

pub fn credentials_path() -> Result<PathBuf> {
    Ok(crate::config_dir()?.join("credentials.json"))
}

impl Credentials {
    pub fn load() -> Result<Self> {
        let path = credentials_path()?;
        let text = fs::read_to_string(&path)
            .map_err(|_| "You're not signed in. Run `obq login` first.".to_owned())?;
        serde_json::from_str(&text)
            .map_err(|_| format!("{} is damaged. Run `obq login` again.", path.display()))
    }

    pub fn save(&self) -> Result<()> {
        let path = credentials_path()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        let _ = fs::remove_file(&path);
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        crate::write_private(&path, &format!("{text}\n"))
    }
}

/// The API's address, checked. HTTPS, or plain HTTP to this machine for a local platform.
pub fn base(api: &str) -> Result<String> {
    let api = api.trim().trim_end_matches('/');
    let local = ["http://localhost", "http://127.0.0.1", "http://[::1]"]
        .iter()
        .any(|p| api == *p || api.starts_with(&format!("{p}:")));
    if !api.starts_with("https://") && !local {
        return Err(format!(
            "{api} isn't an https address. obq only sends your session over https, or over \
             plain http to this computer."
        ));
    }
    Ok(api.to_owned())
}

#[derive(Deserialize)]
struct ErrorBody {
    error: ErrorDetail,
}

#[derive(Deserialize)]
struct ErrorDetail {
    code: String,
    message: String,
}

/// An API error: its code and message.
#[derive(Debug)]
pub struct ApiError {
    pub status: u16,
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.code.as_str() {
            "unauthenticated" => write!(
                f,
                "Your sign-in has expired or was revoked. Run `obq login` again."
            ),
            _ => write!(f, "{}", self.message),
        }
    }
}

pub struct Client {
    agent: ureq::Agent,
    base: String,
    token: Option<String>,
}

fn new_key() -> String {
    let mut bytes = [0u8; 16];
    // A key only has to be unlikely to repeat; without randomness, fall back to the clock.
    if getrandom::fill(&mut bytes).is_err() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        bytes = nanos.to_le_bytes();
    }
    crate::hex(&bytes)
}

impl Client {
    pub fn new(base: String, token: Option<String>) -> Self {
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_global(Some(Duration::from_secs(600)))
            .user_agent(concat!("obq/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Self { agent, base, token }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/v1{path}", self.base)
    }

    fn finish<T: DeserializeOwned>(
        &self,
        response: std::result::Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    ) -> std::result::Result<T, ApiErrorOr> {
        let mut response =
            response.map_err(|e| ApiErrorOr::Other(format!("can't reach {}: {e}", self.base)))?;
        let status = response.status().as_u16();
        let text = response.body_mut().read_to_string().map_err(|e| {
            ApiErrorOr::Other(format!("reading the answer from {}: {e}", self.base))
        })?;
        if (200..300).contains(&status) {
            let text = if text.is_empty() { "null" } else { &text };
            return serde_json::from_str(text).map_err(|e| {
                ApiErrorOr::Other(format!("unexpected answer from {}: {e}", self.base))
            });
        }
        match serde_json::from_str::<ErrorBody>(&text) {
            Ok(b) => Err(ApiErrorOr::Api(ApiError {
                status,
                code: b.error.code,
                message: b.error.message,
            })),
            Err(_) => Err(ApiErrorOr::Other(format!(
                "{} answered {status}",
                self.base
            ))),
        }
    }

    /// A JSON request. `idempotent` adds an `Idempotency-Key`, which the API wants on requests
    /// that change something (uploads go without one; they're identified by their contents).
    pub fn json<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<&serde_json::Value>,
        idempotent: bool,
    ) -> std::result::Result<T, ApiErrorOr> {
        let url = self.url(path);
        let mut builder = ureq::http::Request::builder().method(method).uri(&url);
        if let Some(token) = &self.token {
            builder = builder.header("authorization", format!("Bearer {token}"));
        }
        if idempotent {
            builder = builder.header("idempotency-key", new_key());
        }
        let bytes = match body {
            Some(b) => {
                builder = builder.header("content-type", "application/json");
                b.to_string().into_bytes()
            }
            None => vec![],
        };
        let request = builder
            .body(bytes)
            .map_err(|e| ApiErrorOr::Other(e.to_string()))?;
        self.finish(self.agent.run(request))
    }

    /// Uploads one file's bytes.
    pub fn put_blob(
        &self,
        bundle: &str,
        hash: &str,
        bytes: Vec<u8>,
    ) -> std::result::Result<(), ApiErrorOr> {
        let request = ureq::http::Request::builder()
            .method("PUT")
            .uri(self.url(&format!("/bundles/{bundle}/blobs/{hash}")))
            .header(
                "authorization",
                format!("Bearer {}", self.token.as_deref().unwrap_or("")),
            )
            .header("content-type", "application/octet-stream")
            .body(bytes)
            .map_err(|e| ApiErrorOr::Other(e.to_string()))?;
        self.finish::<serde_json::Value>(self.agent.run(request))
            .map(|_| ())
    }
}

/// An error from the API, or from getting to it.
#[derive(Debug)]
pub enum ApiErrorOr {
    Api(ApiError),
    Other(String),
}

impl ApiErrorOr {
    pub fn code(&self) -> Option<&str> {
        match self {
            ApiErrorOr::Api(e) => Some(&e.code),
            ApiErrorOr::Other(_) => None,
        }
    }
}

impl std::fmt::Display for ApiErrorOr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiErrorOr::Api(e) => e.fmt(f),
            ApiErrorOr::Other(e) => f.write_str(e),
        }
    }
}

impl From<ApiErrorOr> for String {
    fn from(e: ApiErrorOr) -> Self {
        e.to_string()
    }
}

#[derive(Deserialize)]
pub struct Codes {
    pub device_code: String,
    pub user_code: String,
    pub verification_url: String,
    pub interval: u64,
    pub expires_in: u64,
}

#[derive(Deserialize)]
pub struct SignedIn {
    pub token: String,
}

#[derive(Deserialize)]
pub struct Me {
    pub display_name: String,
}

#[derive(Deserialize)]
pub struct Upload {
    pub bundle_id: String,
    pub status: String,
    pub missing: Vec<MissingBlob>,
}

#[derive(Deserialize)]
pub struct MissingBlob {
    pub path: String,
    pub hash: String,
    pub size: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessions_only_go_over_https_or_to_this_computer() {
        assert_eq!(base("https://example.org/").unwrap(), "https://example.org");
        assert!(base("http://localhost:8443/").is_ok());
        assert!(base("http://127.0.0.1:8443").is_ok());
        assert!(base("http://example.org").is_err());
        assert!(base("http://localhost.example.org").is_err());
        assert!(base("ftp://example.org").is_err());
    }
}
