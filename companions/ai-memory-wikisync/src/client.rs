//! Read-only `/api/v1` client.
//!
//! Only the documented frontend endpoints are used: incremental `recent`
//! paging for the page listing (falling back to `pages` when `recent` returns
//! its legacy limited array) and single-page reads with `ETag` / `If-None-Match`
//! revalidation. No MCP, no admin routes, no writes. The bearer token is
//! only ever attached as a request header — it never reaches an error
//! message, a URL, or the state file.

use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use reqwest::StatusCode;
use serde::Deserialize;
use url::Url;

pub const DEFAULT_SERVER_URL: &str = "http://127.0.0.1:49374";

/// Whether sending the bearer to `server_url` would put it on the wire in the
/// clear.
///
/// `http` to loopback stays on this machine and is a normal single-host setup.
/// Anything else carries the token in plaintext, which `SECURITY.md` tells
/// operators to avoid behind a TLS reverse proxy. This companion warns rather
/// than refuses, matching the relay (#2324): an operator may have a trusted
/// network path, and the token may be one they minted for it.
pub fn cleartext_bearer_risk(server_url: &str) -> bool {
    let Ok(url) = Url::parse(server_url) else {
        return false;
    };
    if url.scheme() != "http" {
        return false;
    }
    match url.host() {
        Some(url::Host::Domain(domain)) => {
            let lower = domain.to_ascii_lowercase();
            !(lower == "localhost"
                || lower
                    .strip_suffix(".localhost")
                    .is_some_and(|label| !label.is_empty()))
        }
        Some(url::Host::Ipv4(ip)) => !ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => !std::net::IpAddr::V6(ip).to_canonical().is_loopback(),
        None => false,
    }
}

/// Listing anchor: everything strictly after the epoch. `updated_since` is
/// exclusive, so no page is missed.
const EPOCH: &str = "1970-01-01T00:00:00Z";
const RECENT_LIMIT: usize = 100;
/// Bound on cursor rounds so a hostile server cannot loop the client.
const MAX_LIST_ROUNDS: usize = 1_000;
/// Bound on any `/api/v1` response body buffered by the client. Twice
/// [`crate::MAX_BODY_BYTES`] leaves room for JSON framing around an 8 MiB page
/// while refusing an unbounded listing or page response before exhausting memory.
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// One row of the pages listing (`PageSummary` in `docs/frontend-api.md`).
#[derive(Debug, Clone, Deserialize)]
pub struct PageSummary {
    pub path: String,
    pub title: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub tier: String,
    #[serde(default)]
    pub updated_at: String,
}

/// The canonical single-page projection. Only the fields this tool
/// transports, or checks before an import, are decoded; everything else the
/// server returns is ignored rather than stored, and nothing is forged
/// locally.
#[derive(Debug, Clone, Deserialize)]
pub struct ApiPage {
    /// Latest version id, the token a conditional MCP write or delete
    /// passes back. Servers older than 3.0 do not send it.
    #[serde(default)]
    pub id: Option<String>,
    pub path: String,
    pub body_markdown: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub tier: String,
    #[serde(default)]
    pub pinned: bool,
    /// The page's parsed frontmatter: `tags` live here, and so does any
    /// metadata an import would clear.
    #[serde(default)]
    pub frontmatter: serde_json::Value,
}

/// Result of one page read: the body on `200`, or `None` on `304 Not
/// Modified` when the supplied `If-None-Match` still matches.
#[derive(Debug)]
pub struct PageRead {
    pub page: Option<ApiPage>,
    pub etag: Option<String>,
}

pub struct ApiClient {
    http: reqwest::Client,
    base: Url,
    token: Option<String>,
}

#[derive(Deserialize)]
struct RecentIncremental {
    pages: Vec<PageSummary>,
    next_cursor: Option<String>,
}

impl ApiClient {
    pub fn new(server_url: &str, token: Option<String>) -> Result<Self> {
        let (client, warning) = Self::build_with_warning(server_url, token)?;
        if let Some(warning) = warning {
            eprintln!("{warning}");
        }
        Ok(client)
    }

    fn build_with_warning(
        server_url: &str,
        token: Option<String>,
    ) -> Result<(Self, Option<String>)> {
        let mut base =
            Url::parse(server_url).map_err(|e| anyhow!("invalid --server {server_url:?}: {e}"))?;
        if !matches!(base.scheme(), "http" | "https") {
            bail!("server URL must be http or https, got {:?}", base.scheme());
        }
        if !base.username().is_empty() || base.password().is_some() {
            bail!(
                "server URL must not embed credentials; pass the token via --token \
                 or AI_MEMORY_AUTH_TOKEN instead"
            );
        }
        if base.path() != "/" && !base.path().is_empty() {
            bail!(
                "server URL must be an origin (scheme://host[:port]); base-path \
                 deployments are not supported by this companion"
            );
        }
        if base.query().is_some() || base.fragment().is_some() {
            bail!("server URL must not carry a query or fragment");
        }
        base.set_path("");
        let token = token.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
        // Never follow a redirect: a proxy or SSO portal answering 3xx would
        // otherwise receive the bearer token's request at another origin, or
        // hand back a login page as the listing (the server's thin-client
        // policy, #1932).
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context_build()?;
        let target = base.as_str().trim_end_matches('/');
        let warning = (token.is_some() && cleartext_bearer_risk(target)).then(|| {
            // The token can be the root bearer. Plain http off loopback
            // publishes it to anything on the path; say so once.
            format!(
                "ai-memory-wikisync: warning: sending the bearer token over plain http to {target}; use https or a loopback address"
            )
        });
        Ok((Self { http, base, token }, warning))
    }

    fn api_url(
        &self,
        workspace: &str,
        project: &str,
        tail: &[&str],
        query: &[(&str, String)],
    ) -> Result<Url> {
        let mut url = self.base.clone();
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| anyhow!("server URL cannot serve as a base"))?;
            segments
                .push("api")
                .push("v1")
                .push("workspaces")
                .push(workspace)
                .push("projects")
                .push(project);
            for segment in tail {
                segments.push(segment);
            }
        }
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in query {
                pairs.append_pair(key, value);
            }
        }
        Ok(url)
    }

    async fn send(
        &self,
        url: &Url,
        if_none_match: Option<&str>,
        not_found_hint: &str,
    ) -> Result<reqwest::Response> {
        let mut request = self
            .http
            .get(url.clone())
            .header(reqwest::header::ACCEPT, "application/json");
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        if let Some(etag) = if_none_match {
            request = request.header(reqwest::header::IF_NONE_MATCH, etag);
        }
        let response = request
            .send()
            .await
            .map_err(|e| anyhow!("request to {} failed: {e}", url.as_str()))?;
        check_status(response, url, not_found_hint).await
    }

    /// List the project's latest pages via incremental `recent` paging from
    /// the epoch. Incremental results already exclude superseded and expired
    /// pages, which is exactly the latest-only projection an export wants.
    /// A server without incremental support answers a limited bare array;
    /// use its full `pages` listing instead of treating recent pages as all pages.
    pub async fn list_pages(&self, workspace: &str, project: &str) -> Result<Vec<PageSummary>> {
        let mut all: Vec<PageSummary> = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_LIST_ROUNDS {
            let mut query = vec![
                ("updated_since", EPOCH.to_string()),
                ("limit", RECENT_LIMIT.to_string()),
            ];
            if let Some(value) = &cursor {
                query.push(("cursor", value.clone()));
            }
            let url = self.api_url(workspace, project, &["recent"], &query)?;
            let response = self.send(&url, None, "check --workspace/--project").await?;
            let bytes = read_capped_bytes(response, &url).await?;
            let first = bytes
                .iter()
                .find(|byte| !byte.is_ascii_whitespace())
                .copied()
                .unwrap_or(b'{');
            if first == b'[' {
                // Legacy `recent` clamps `limit` to 100 and has no cursor.
                // Its array cannot establish that any other page is absent.
                let url = self.api_url(workspace, project, &["pages"], &[])?;
                let response = self.send(&url, None, "check --workspace/--project").await?;
                let bytes = read_capped_bytes(response, &url).await?;
                let pages: Vec<PageSummary> = serde_json::from_slice(&bytes).map_err(|e| {
                    anyhow!(
                        "legacy page listing from {} is malformed: {e}",
                        url.as_str()
                    )
                })?;
                return Ok(pages);
            }
            let page: RecentIncremental = serde_json::from_slice(&bytes)
                .map_err(|e| anyhow!("page listing from {} is malformed: {e}", url.as_str()))?;
            all.extend(page.pages);
            match page.next_cursor {
                Some(next) => {
                    if Some(&next) == cursor.as_ref() {
                        bail!(
                            "server repeated the same listing cursor; aborting to avoid \
                             an infinite loop"
                        );
                    }
                    cursor = Some(next);
                }
                None => return Ok(all),
            }
        }
        bail!("page listing did not finish within {MAX_LIST_ROUNDS} cursor rounds; aborting");
    }

    /// Read one full page, revalidating a stored ETag with `If-None-Match`.
    /// An API `404` here means the listing and the read raced (the page was
    /// deleted or expired mid-run), which fails loudly instead of silently
    /// skipping.
    pub async fn read_page(
        &self,
        workspace: &str,
        project: &str,
        path: &str,
        if_none_match: Option<&str>,
    ) -> Result<PageRead> {
        // Each path segment stays its own path component so the wiki path's
        // '/' separators are preserved in the request URL.
        let tail: Vec<&str> = path.split('/').collect();
        let url = self.build_page_url(workspace, project, &tail)?;
        let response = self
            .send(
                &url,
                if_none_match,
                &format!("page {path:?} was not found (deleted or expired mid-run?)"),
            )
            .await?;
        let etag = response
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        if response.status() == StatusCode::NOT_MODIFIED {
            // Only a 304 confirms the request's validator. Reusing it on a
            // new body could hide a later restore of the original page.
            let etag = etag.or_else(|| if_none_match.map(str::to_owned));
            return Ok(PageRead { page: None, etag });
        }
        let bytes = read_capped_bytes(response, &url).await?;
        let page: ApiPage = serde_json::from_slice(&bytes).map_err(|e| {
            anyhow!(
                "page read from {} returned malformed JSON: {e}",
                url.as_str()
            )
        })?;
        if page.path != path {
            bail!(
                "server answered a read of {path:?} with page {:?}; refusing the mismatch",
                page.path
            );
        }
        Ok(PageRead {
            page: Some(page),
            etag,
        })
    }

    fn build_page_url(&self, workspace: &str, project: &str, tail: &[&str]) -> Result<Url> {
        let mut url = self.base.clone();
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| anyhow!("server URL cannot serve as a base"))?;
            segments
                .push("api")
                .push("v1")
                .push("workspaces")
                .push(workspace)
                .push("projects")
                .push(project)
                .push("pages");
            for segment in tail {
                segments.push(segment);
            }
        }
        Ok(url)
    }
}

async fn check_status(
    response: reqwest::Response,
    url: &Url,
    not_found_hint: &str,
) -> Result<reqwest::Response> {
    match response.status() {
        StatusCode::OK | StatusCode::NOT_MODIFIED => Ok(response),
        StatusCode::UNAUTHORIZED => bail!(
            "GET {} returned 401 Unauthorized — the server requires a bearer token \
             (pass --token or set AI_MEMORY_AUTH_TOKEN)",
            url.as_str()
        ),
        StatusCode::FORBIDDEN => bail!(
            "GET {} returned 403 Forbidden — the token was rejected, the caller lacks \
             access to this scope, or the server's host allowlist refused the request",
            url.as_str()
        ),
        StatusCode::NOT_FOUND => {
            // With /api/v1 disabled, even an existing project gets a bare 404.
            // Only the API's JSON error warrants a scope or page hint.
            let api_error = read_capped_bytes(response, url)
                .await
                .ok()
                .and_then(|body| serde_json::from_slice::<serde_json::Value>(&body).ok())
                .is_some_and(|body| body["error"].is_string());
            let hint = if api_error {
                not_found_hint
            } else {
                "check --server and ensure `ai-memory serve` exposes /api/v1 \
                 with --enable-api or --enable-web"
            };
            bail!("GET {} returned 404 Not Found — {hint}", url.as_str())
        }
        status if status.is_redirection() => bail!(
            "GET {} returned {status}, a redirect wikisync does not follow — point \
             --server at the ai-memory server itself, not a proxy or login portal",
            url.as_str()
        ),
        status => bail!("GET {} returned unexpected status {status}", url.as_str()),
    }
}

/// Small helper so the client builder error reads like the others.
trait ContextBuild {
    fn context_build(self) -> Result<reqwest::Client>;
}

impl ContextBuild for Result<reqwest::Client, reqwest::Error> {
    fn context_build(self) -> Result<reqwest::Client> {
        self.map_err(|e| anyhow!("cannot build HTTP client: {e}"))
    }
}

async fn read_capped_bytes(mut response: reqwest::Response, url: &Url) -> Result<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|len| len > MAX_RESPONSE_BYTES as u64)
    {
        bail!(
            "response from {} exceeds {MAX_RESPONSE_BYTES} bytes",
            url.as_str()
        );
    }
    let mut body: Vec<u8> = Vec::new();
    loop {
        let chunk = response
            .chunk()
            .await
            .map_err(|e| anyhow!("reading {} failed: {e}", url.as_str()))?;
        let Some(chunk) = chunk else { break };
        if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            bail!(
                "response from {} exceeds {MAX_RESPONSE_BYTES} bytes",
                url.as_str()
            );
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::{ApiClient, cleartext_bearer_risk};

    #[test]
    fn cleartext_bearer_risk_flags_only_off_loopback_http() {
        for risky in [
            "http://memory.internal:49374",
            "http://localhost.evil.test:49374",
            "http://10.0.0.5:49374",
            "http://192.168.1.20/memory",
            "http://[2001:db8::1]:49374",
            "http://[::ffff:10.0.0.5]:49374",
        ] {
            assert!(
                cleartext_bearer_risk(risky),
                "{risky} sends the bearer in the clear"
            );
        }
        for safe in [
            "https://memory.example.com",
            "https://10.0.0.5",
            "http://127.0.0.1:49374",
            "http://localhost:49374",
            "http://sub.localhost:49374",
            "http://a.b.LOCALHOST:49374",
            "http://[::1]:49374",
            "http://[::ffff:127.0.0.1]:49374",
        ] {
            assert!(
                !cleartext_bearer_risk(safe),
                "{safe} stays encrypted or on this machine"
            );
        }
    }

    #[test]
    fn api_client_trims_empty_tokens_without_warning_and_warns_only_for_off_loopback_bearer() {
        for blank in [None, Some(String::new()), Some("  \t\n ".into())] {
            let (client, warning) =
                ApiClient::build_with_warning("http://10.0.0.5:49374", blank).unwrap();
            assert!(client.token.is_none());
            assert_eq!(warning, None);
        }

        let (client, warning) =
            ApiClient::build_with_warning("http://10.0.0.5:49374", Some("  tok  ".into())).unwrap();
        assert_eq!(client.token.as_deref(), Some("tok"));
        let warning = warning.expect("off-loopback plain http with token must warn");
        assert!(warning.contains("http://10.0.0.5:49374;"), "{warning}");

        for loopback in [
            "http://sub.localhost:49374",
            "http://[::ffff:127.0.0.1]:49374",
        ] {
            let (_, warning) = ApiClient::build_with_warning(loopback, Some("tok".into())).unwrap();
            assert_eq!(warning, None, "{loopback}");
        }
    }

    #[tokio::test]
    async fn api_client_refuses_oversized_response_bodies() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        use tokio::net::TcpListener;

        const HUGE: usize = super::MAX_RESPONSE_BYTES + 64 * 1024;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            // (1) Content-Length over 16 MiB on list_pages.
            let (mut s1, _) = listener.accept().await.unwrap();
            let mut scratch = [0_u8; 4096];
            let _ = s1.read(&mut scratch).await;
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {HUGE}\r\nconnection: close\r\n\r\n"
            );
            let _ = s1.write_all(head.as_bytes()).await;
            let _ = s1.shutdown().await;

            // (2) Chunked stream over 16 MiB on read_page.
            let (mut s2, _) = listener.accept().await.unwrap();
            let _ = s2.read(&mut scratch).await;
            if s2
                .write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n",
                )
                .await
                .is_ok()
            {
                let chunk = [b'x'; 64 * 1024];
                let prefix = format!("{:x}\r\n", chunk.len());
                let mut sent = 0;
                while sent < HUGE {
                    if s2.write_all(prefix.as_bytes()).await.is_err()
                        || s2.write_all(&chunk).await.is_err()
                        || s2.write_all(b"\r\n").await.is_err()
                    {
                        break;
                    }
                    sent += chunk.len();
                }
            }
            let _ = s2.shutdown().await;

            // (3) Control: under-cap read_page succeeds.
            let (mut s3, _) = listener.accept().await.unwrap();
            let _ = s3.read(&mut scratch).await;
            let body = r#"{"id":"v1","path":"notes/a.md","body_markdown":"hello"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s3.write_all(resp.as_bytes()).await;
            let _ = s3.shutdown().await;
        });

        let client = ApiClient::new(&format!("http://{addr}"), None).unwrap();
        let err = client.list_pages("w", "p").await.unwrap_err();
        assert!(err.to_string().contains("exceeds"), "{err}");

        let err = client
            .read_page("w", "p", "notes/a.md", None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("exceeds"), "{err}");

        let ok = client
            .read_page("w", "p", "notes/a.md", None)
            .await
            .unwrap();
        assert_eq!(ok.page.unwrap().body_markdown, "hello");
        server.await.unwrap();
    }
}
