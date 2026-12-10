//! The few WebDAV requests a journal needs, over HTTP with Basic
//! authentication.

use std::time::Duration;

use chrono::{DateTime, Utc};
use journal_store::{JournalStoreError, Result};
use reqwest::header::{HeaderMap, HeaderValue, CONTENT_TYPE, ETAG, LAST_MODIFIED};
use reqwest::{Method, StatusCode};
use url::Url;

use crate::multistatus::{self, DavResource};

/// What a `GET` brought back.
#[derive(Clone, Debug)]
pub(crate) struct Fetched {
    /// The file's bytes.
    pub data: Vec<u8>,
    /// Its ETag, if the server sent one.
    pub etag: Option<String>,
    /// When it last changed, if the server said.
    pub modified: Option<DateTime<Utc>>,
}

/// A WebDAV client for one server account.
#[derive(Clone)]
pub(crate) struct WebDavClient {
    username: String,
    password: String,
    http: reqwest::Client,
}

impl std::fmt::Debug for WebDavClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the password.
        f.debug_struct("WebDavClient").field("username", &self.username).finish_non_exhaustive()
    }
}

/// The `PROPFIND` body asking for the properties a journal needs.
const PROPFIND_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<propfind xmlns="DAV:">
  <prop>
    <resourcetype/>
    <getetag/>
    <getlastmodified/>
    <getcontentlength/>
  </prop>
</propfind>"#;

impl WebDavClient {
    /// A client signing in as `username`.
    pub fn new(username: &str, password: &str) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(30))
            .read_timeout(Duration::from_secs(60))
            .build()
            .unwrap_or_default();
        Self { username: username.to_owned(), password: password.to_owned(), http }
    }

    fn request(&self, method: Method, url: &Url) -> reqwest::RequestBuilder {
        self.http
            .request(method, url.clone())
            .basic_auth(&self.username, Some(&self.password))
            .header("Cache-Control", "no-cache")
    }

    /// The resources in the folder at `url`, the folder itself included
    /// (`Depth: 1`).
    pub async fn list(&self, url: &Url) -> Result<Vec<DavResource>> {
        let method = Method::from_bytes(b"PROPFIND").expect("a valid method");
        let request = self
            .request(method, url)
            .header("Depth", "1")
            .header(CONTENT_TYPE, "application/xml; charset=utf-8")
            .body(PROPFIND_BODY);
        let response = send(request).await?;
        check(response.status(), url, &[207, 200])?;
        let body = response.bytes().await.map_err(translate)?;
        multistatus::parse(&body)
    }

    /// The bytes of the file at `url`.
    pub async fn get_data(&self, url: &Url) -> Result<Fetched> {
        let response = send(self.request(Method::GET, url)).await?;
        check(response.status(), url, &[200])?;
        let (etag, modified) = (etag(response.headers()), modified(response.headers()));
        let data = response.bytes().await.map_err(translate)?.to_vec();
        Ok(Fetched { data, etag, modified })
    }

    /// Writes `data` to `url`, returning the new ETag if the server sent
    /// one. `if_match` makes the write conditional on the file's current
    /// ETag; `if_none_match: Some("*")` on it not existing yet.
    pub async fn put_data(
        &self,
        data: &[u8],
        url: &Url,
        content_type: &str,
        if_match: Option<&str>,
        if_none_match: Option<&str>,
    ) -> Result<Option<String>> {
        let mut request = self.request(Method::PUT, url).header(CONTENT_TYPE, content_type).body(data.to_vec());
        if let Some(tag) = if_match {
            request = request.header("If-Match", format!("\"{tag}\""));
        }
        if let Some(tag) = if_none_match {
            request = request.header("If-None-Match", tag);
        }
        let response = send(request).await?;
        check(response.status(), url, &[200, 201, 204])?;
        Ok(etag(response.headers()))
    }

    /// Deletes the file or folder at `url`.
    pub async fn delete(&self, url: &Url) -> Result<()> {
        let response = send(self.request(Method::DELETE, url)).await?;
        check(response.status(), url, &[200, 202, 204])
    }

    /// Makes the folder at `url`; one that is already there (405) is fine.
    pub async fn make_collection(&self, url: &Url) -> Result<()> {
        let method = Method::from_bytes(b"MKCOL").expect("a valid method");
        let response = send(self.request(method, url)).await?;
        check(response.status(), url, &[200, 201, 405])
    }

    /// Whether something is at `url`.
    pub async fn exists(&self, url: &Url) -> Result<bool> {
        let response = send(self.request(Method::HEAD, url)).await?;
        match response.status().as_u16() {
            200 | 204 => Ok(true),
            404 => Ok(false),
            _ => check(response.status(), url, &[]).map(|_| false),
        }
    }
}

async fn send(request: reqwest::RequestBuilder) -> Result<reqwest::Response> {
    let response = request.send().await.map_err(|error| {
        tracing::debug!(%error, "WebDAV request failed");
        translate(error)
    })?;
    // Only the method, path and status: never headers (credentials).
    tracing::trace!(path = response.url().path(), status = response.status().as_u16(), "WebDAV response");
    Ok(response)
}

/// A transport error as a journal error: connection trouble is
/// `Unreachable` (so the backend falls back to its copy), a bad address is
/// configuration.
fn translate(error: reqwest::Error) -> JournalStoreError {
    if error.is_timeout() || error.is_connect() || error.is_request() || error.is_body() {
        return JournalStoreError::Unreachable { reason: error.to_string() };
    }
    if error.is_builder() {
        return JournalStoreError::invalid("Server URL", "is not a valid address");
    }
    JournalStoreError::StorageFailure(error.to_string())
}

/// An HTTP status as a journal error, unless it is one of `accepted`.
fn check(status: StatusCode, url: &Url, accepted: &[u16]) -> Result<()> {
    let code = status.as_u16();
    if accepted.contains(&code) {
        return Ok(());
    }
    let name = url.path_segments().and_then(|mut s| s.rfind(|c| !c.is_empty())).unwrap_or("The file");
    let name = journal_store::text::util::percent_decode_or_keep(name);
    Err(match code {
        401 | 403 => JournalStoreError::AuthenticationRequired {
            reason: "The server rejected your username or password.".to_owned(),
        },
        404 => JournalStoreError::LocationUnavailable { reason: format!("{name} is not on the server.") },
        409 => JournalStoreError::LocationUnavailable { reason: "The journal folder does not exist on the server.".to_owned() },
        412 => JournalStoreError::Conflict { expected: None, actual: None },
        423 => JournalStoreError::StorageFailure("The entry is locked by someone else.".to_owned()),
        507 => JournalStoreError::StorageFailure("The server is out of space.".to_owned()),
        500..=599 => JournalStoreError::Unreachable { reason: format!("The server reported an error ({code}).") },
        _ => JournalStoreError::StorageFailure(format!("The server refused the request ({code}).")),
    })
}

fn etag(headers: &HeaderMap) -> Option<String> {
    headers.get(ETAG).and_then(|v| HeaderValue::to_str(v).ok()).and_then(multistatus::normalised_etag)
}

fn modified(headers: &HeaderMap) -> Option<DateTime<Utc>> {
    headers.get(LAST_MODIFIED).and_then(|v| v.to_str().ok()).and_then(multistatus::parse_http_date)
}
