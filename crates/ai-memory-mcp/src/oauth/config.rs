//! Configuration types and URL rules for the OAuth engine.
//!
//! Everything here is pure: no I/O, no config loading. Startup validation in
//! the CLI and the request handlers consume these parsers so both agree on
//! what a valid issuer, client origin and redirect URI look like.

use std::str::FromStr;

use http::Uri;

/// Why an OAuth configuration value or URL was refused.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum OAuthConfigError {
    /// The value is not an absolute http(s) URL with a host.
    #[error("`{0}` is not an absolute http or https URL")]
    NotAbsolute(String),
    /// The URL carries a query string or fragment.
    #[error("`{0}` must not have a query or fragment")]
    QueryOrFragment(String),
    /// The URL authority carries userinfo (`user@host`).
    #[error("`{0}` must not contain userinfo")]
    UserInfo(String),
    /// Plain http is only accepted for loopback hosts.
    #[error("`{0}` must use https unless the host is loopback")]
    InsecureScheme(String),
    /// A client origin must not carry a path.
    #[error("`{0}` must be an origin only (scheme, host and optional port), without a path")]
    PathNotAllowed(String),
}

/// Whether `host` is a loopback name (`localhost`, `127.0.0.1`, `[::1]`).
#[must_use]
pub(crate) fn is_loopback_host(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

/// Pieces of an absolute http(s) URL, with the default port dropped.
struct Parts {
    scheme: String,
    host: String,
    port: Option<u16>,
    path_and_query: String,
    has_query: bool,
}

impl Parts {
    fn origin(&self) -> String {
        match self.port {
            Some(p) => format!("{}://{}:{p}", self.scheme, self.host),
            None => format!("{}://{}", self.scheme, self.host),
        }
    }
}

fn split(raw: &str) -> Result<Parts, OAuthConfigError> {
    let err = || OAuthConfigError::NotAbsolute(raw.to_owned());
    // `http::Uri` tolerates a fragment, so `#` is checked explicitly.
    if raw.contains('#') {
        return Err(OAuthConfigError::QueryOrFragment(raw.to_owned()));
    }
    let uri = Uri::from_str(raw).map_err(|_| err())?;
    let scheme = uri.scheme_str().ok_or_else(err)?;
    if scheme != "http" && scheme != "https" {
        return Err(err());
    }
    let authority = uri.authority().ok_or_else(err)?;
    if authority.as_str().contains('@') {
        return Err(OAuthConfigError::UserInfo(raw.to_owned()));
    }
    let raw_host = uri.host().ok_or_else(err)?;
    // `http::Uri` does not check that the authority is exactly `host[:port]`
    // (junk after `]`, empty host, non-numeric or overflowing port all pass),
    // so the shape is verified here: the whole authority must be the host,
    // optionally followed by `:` and ASCII digits that fit in a u16.
    if raw_host.is_empty() {
        return Err(err());
    }
    let rest = authority.as_str().strip_prefix(raw_host).ok_or_else(err)?;
    let port = match rest.strip_prefix(':') {
        None if rest.is_empty() => None,
        Some(digits) if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => {
            Some(digits.parse::<u16>().map_err(|_| err())?)
        }
        _ => return Err(err()),
    };
    let host = raw_host.to_ascii_lowercase();
    // The default port is dropped so `https://x:443` and `https://x` match.
    let port = port.filter(|p| !matches!((scheme, p), ("https", 443) | ("http", 80)));
    Ok(Parts {
        scheme: scheme.to_owned(),
        host,
        port,
        path_and_query: uri
            .path_and_query()
            .map_or_else(|| "/".to_owned(), |pq| pq.as_str().to_owned()),
        has_query: uri.query().is_some() || raw.contains('?'),
    })
}

fn require_secure(parts: &Parts, raw: &str) -> Result<(), OAuthConfigError> {
    if parts.scheme == "http" && !is_loopback_host(&parts.host) {
        return Err(OAuthConfigError::InsecureScheme(raw.to_owned()));
    }
    Ok(())
}

/// Whether `raw` is a well-formed absolute redirect URI: `https`, or `http`
/// on a loopback host; non-empty host, no userinfo, no fragment.
///
/// [`redirect_uri_matches`] accepts byte-equal strings without parsing them,
/// so whoever registers a redirect URI must pass it through here first.
#[must_use]
pub(crate) fn is_valid_redirect_uri(raw: &str) -> bool {
    split(raw).is_ok_and(|parts| require_secure(&parts, raw).is_ok())
}

/// Whether a client whose metadata document lives on `client_origin` may
/// register `raw`: an `https` URI on that same origin, or a loopback `http`
/// URI (RFC 8252 section 7.3, native apps), whatever the client's origin.
///
/// The operator trusts whole origins, so any document an allowed origin
/// serves names a client. Keeping its redirect URIs on that origin means a
/// document planted there still cannot send a member's code to another host.
#[must_use]
pub(crate) fn redirect_uri_belongs_to(client_origin: &str, raw: &str) -> bool {
    split(raw).is_ok_and(|parts| {
        if parts.scheme == "http" {
            is_loopback_host(&parts.host)
        } else {
            parts.origin() == client_origin
        }
    })
}

/// Origin of a client metadata document URL, or `None` when `raw` is not an
/// absolute http(s) URL with a non-root path (the query does not count as a
/// path: `https://host?/x` and `https://host/?x` both have path `/`).
#[must_use]
pub(crate) fn client_id_origin(raw: &str) -> Option<String> {
    let parts = split(raw).ok()?;
    let path = parts.path_and_query.split('?').next().unwrap_or("/");
    // `Uri` may render a query-only target as `?x` with no leading slash.
    (!path.is_empty() && path != "/").then(|| parts.origin())
}

/// Lowercased host of an absolute http(s) URL, without the port; an IPv6
/// literal keeps its brackets, as [`is_loopback_host`] expects.
#[must_use]
pub(crate) fn host_of(url: &str) -> Option<String> {
    split(url).ok().map(|p| p.host)
}

/// `scheme://host[:port]` of an absolute http(s) URL, default port dropped.
#[cfg(test)]
fn origin_of(url: &str) -> Option<String> {
    split(url).ok().map(|p| p.origin())
}

/// The public URL clients use to reach this server, including any base path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issuer {
    full: String,
    origin: String,
    host: String,
    /// No trailing slash; empty at the root.
    path: String,
}

impl Issuer {
    /// Parses and validates an issuer, stripping exactly one trailing slash.
    ///
    /// # Errors
    /// Returns [`OAuthConfigError`] for relative URLs, query/fragment,
    /// userinfo, or `http` on a non-loopback host.
    pub fn parse(raw: &str) -> Result<Self, OAuthConfigError> {
        let trimmed = raw.strip_suffix('/').unwrap_or(raw);
        let parts = split(trimmed)?;
        if parts.has_query {
            return Err(OAuthConfigError::QueryOrFragment(raw.to_owned()));
        }
        require_secure(&parts, raw)?;
        // `Uri` reports "/" for a bare origin; a second trailing slash would
        // otherwise leave a path that cannot be joined to `/mcp`.
        let path = if parts.path_and_query == "/" {
            String::new()
        } else {
            parts.path_and_query.clone()
        };
        if path.ends_with('/') {
            return Err(OAuthConfigError::NotAbsolute(raw.to_owned()));
        }
        let origin = parts.origin();
        let full = format!("{origin}{path}");
        Ok(Self {
            full,
            origin,
            host: parts.host,
            path,
        })
    }

    /// The issuer as a string, without trailing slash.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.full
    }

    /// `scheme://host[:port]`.
    #[must_use]
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Host without port.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Base path (`/memory`) or empty at the root.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The protected resource, `<issuer>/mcp`.
    #[must_use]
    pub fn resource(&self) -> String {
        format!("{}/mcp", self.full)
    }

    /// URL of the protected resource metadata document (RFC 9728).
    #[must_use]
    pub fn resource_metadata_url(&self) -> String {
        format!("{}{}", self.origin, self.protected_resource_metadata_path())
    }

    /// Path serving the protected resource metadata (RFC 9728 insertion).
    #[must_use]
    pub fn protected_resource_metadata_path(&self) -> String {
        format!("/.well-known/oauth-protected-resource{}/mcp", self.path)
    }

    /// Path serving the authorization server metadata (RFC 8414 insertion).
    #[must_use]
    pub fn authorization_server_metadata_path(&self) -> String {
        format!("/.well-known/oauth-authorization-server{}", self.path)
    }
}

/// An origin whose client metadata documents may be fetched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientOrigin(String);

impl ClientOrigin {
    /// Parses scheme, host and optional port only.
    ///
    /// # Errors
    /// Returns [`OAuthConfigError`] for a path, query, userinfo, or `http` on
    /// a non-loopback host.
    pub fn parse(raw: &str) -> Result<Self, OAuthConfigError> {
        let parts = split(raw)?;
        if parts.has_query {
            return Err(OAuthConfigError::QueryOrFragment(raw.to_owned()));
        }
        if parts.path_and_query != "/" || raw.ends_with("//") {
            return Err(OAuthConfigError::PathNotAllowed(raw.to_owned()));
        }
        require_secure(&parts, raw)?;
        Ok(Self(parts.origin()))
    }

    /// The normalized origin.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The only scope this server grants.
pub(crate) const SCOPE: &str = "mcp";

/// Whether a requested `scope` is one this server grants: absent, empty, or
/// only `mcp` (RFC 6749 section 3.3, a space-separated list).
#[must_use]
pub(crate) fn scope_is_supported(scope: Option<&str>) -> bool {
    scope.is_none_or(|s| s.split_whitespace().all(|part| part == SCOPE))
}

/// Whether a requested `resource` (RFC 8707) names this server's protected
/// resource. Absent or empty means the configured one (RFC 6749 section 3.1:
/// an empty parameter is an omitted one). Otherwise scheme and host compare
/// case-insensitively and a default port is ignored, as MCP 2026-07-28 asks
/// ("servers SHOULD accept uppercase scheme and host components"); the path
/// still compares exactly.
#[must_use]
pub(crate) fn resource_is_ours(issuer: &Issuer, resource: Option<&str>) -> bool {
    match resource.filter(|r| !r.is_empty()) {
        None => true,
        Some(raw) => split(raw).is_ok_and(|parts| {
            format!("{}{}", parts.origin(), parts.path_and_query) == issuer.resource()
        }),
    }
}

/// Validated OAuth settings handed to the engine.
#[derive(Debug, Clone)]
pub struct OAuthSettings {
    /// Public URL of this server.
    pub issuer: Issuer,
    /// Origins trusted to host client metadata documents.
    pub client_origins: Vec<ClientOrigin>,
}

/// Whether a requested redirect URI satisfies a registered one.
///
/// Exact match, except that a registered loopback `http` URI accepts any port
/// (RFC 8252 section 7.3), whether or not the registered one names a port,
/// since native clients bind an ephemeral port. The host must stay the same: `localhost` and `127.0.0.1`
/// are not interchangeable.
#[must_use]
pub(crate) fn redirect_uri_matches(registered: &str, requested: &str) -> bool {
    if registered == requested {
        return true;
    }
    let (Ok(reg), Ok(req)) = (split(registered), split(requested)) else {
        return false;
    };
    reg.scheme == "http"
        && is_loopback_host(&reg.host)
        && req.scheme == "http"
        && req.host == reg.host
        && req.path_and_query == reg.path_and_query
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issuer_accepts_https_and_loopback_http_and_strips_one_trailing_slash() {
        assert_eq!(
            Issuer::parse("https://m.example/").unwrap().as_str(),
            "https://m.example"
        );
        let i = Issuer::parse("https://m.example/memory/").unwrap();
        assert_eq!(i.as_str(), "https://m.example/memory");
        assert_eq!(i.path(), "/memory");
        assert_eq!(i.origin(), "https://m.example");
        assert_eq!(i.host(), "m.example");
        let l = Issuer::parse("http://127.0.0.1:49374").unwrap();
        assert_eq!(l.as_str(), "http://127.0.0.1:49374");
        assert_eq!(l.host(), "127.0.0.1");
        assert_eq!(
            Issuer::parse("https://m.example:443").unwrap().as_str(),
            "https://m.example"
        );
    }

    #[test]
    fn issuer_refuses_query_fragment_userinfo_relative_and_remote_http() {
        for bad in [
            "https://m.example?x=1",
            "https://m.example/#a",
            "https://u@m.example",
            "/memory",
            "http://m.example",
            "ftp://m.example",
        ] {
            assert!(Issuer::parse(bad).is_err(), "{bad} should be refused");
        }
    }

    #[test]
    fn issuer_derives_resource_and_metadata_urls() {
        let i = Issuer::parse("https://m.example/memory").unwrap();
        assert_eq!(i.resource(), "https://m.example/memory/mcp");
        assert_eq!(
            i.resource_metadata_url(),
            "https://m.example/.well-known/oauth-protected-resource/memory/mcp"
        );
        assert_eq!(
            i.protected_resource_metadata_path(),
            "/.well-known/oauth-protected-resource/memory/mcp"
        );
        assert_eq!(
            i.authorization_server_metadata_path(),
            "/.well-known/oauth-authorization-server/memory"
        );
        let root = Issuer::parse("https://m.example").unwrap();
        assert_eq!(
            root.authorization_server_metadata_path(),
            "/.well-known/oauth-authorization-server"
        );
    }

    #[test]
    fn client_origin_parses_scheme_host_port_only() {
        assert_eq!(
            ClientOrigin::parse("https://claude.ai").unwrap().as_str(),
            "https://claude.ai"
        );
        assert_eq!(
            ClientOrigin::parse("http://127.0.0.1:8123")
                .unwrap()
                .as_str(),
            "http://127.0.0.1:8123"
        );
        for bad in [
            "https://claude.ai/oauth",
            "https://claude.ai?x",
            "http://claude.ai",
            "https://u@claude.ai",
        ] {
            assert!(ClientOrigin::parse(bad).is_err(), "{bad} should be refused");
        }
    }

    #[test]
    fn redirect_uri_matches_exactly_or_loopback_any_port() {
        let cb = "https://claude.ai/api/mcp/auth_callback";
        assert!(redirect_uri_matches(cb, cb));
        assert!(!redirect_uri_matches(cb, &format!("{cb}?x=1")));
        assert!(redirect_uri_matches(
            "http://localhost/callback",
            "http://localhost:3118/callback"
        ));
        assert!(redirect_uri_matches(
            "http://127.0.0.1/callback",
            "http://127.0.0.1:5555/callback"
        ));
        assert!(!redirect_uri_matches(
            "http://127.0.0.1/callback",
            "http://localhost:5555/callback"
        ));
        assert!(!redirect_uri_matches(
            "http://localhost/callback",
            "https://localhost:1/callback"
        ));
        assert!(!redirect_uri_matches(
            "http://localhost/callback",
            "http://localhost:1/other"
        ));
        assert!(!redirect_uri_matches(
            "https://claude.ai/cb",
            "https://claude.ai:8443/cb"
        ));
    }

    #[test]
    fn client_id_origin_requires_a_real_path() {
        assert_eq!(
            client_id_origin("https://a.example:443/c.json").as_deref(),
            Some("https://a.example")
        );
        for bad in [
            "https://a.example",
            "https://a.example/",
            "https://a.example?/x",
            "https://a.example/?x",
            "https://a.example/c.json#x",
            "https://u@a.example/c.json",
            "/c.json",
        ] {
            assert_eq!(client_id_origin(bad), None, "{bad}");
        }
    }

    #[test]
    fn origin_of_and_loopback_helpers() {
        assert_eq!(
            origin_of("https://a.example:443/x?y").as_deref(),
            Some("https://a.example")
        );
        assert_eq!(
            origin_of("http://[::1]:8080/x").as_deref(),
            Some("http://[::1]:8080")
        );
        assert_eq!(origin_of("/x"), None);
        assert!(is_loopback_host("[::1]") && !is_loopback_host("::1x"));
    }

    #[test]
    fn redirect_uri_loopback_with_registered_port_accepts_any_port() {
        assert!(redirect_uri_matches(
            "http://localhost:8080/cb",
            "http://localhost:9999/cb"
        ));
        assert!(redirect_uri_matches(
            "http://[::1]/cb",
            "http://[::1]:4321/cb"
        ));
        assert!(redirect_uri_matches(
            "http://[::1]:80/cb",
            "http://[::1]:4321/cb"
        ));
        // Guards still bound the exception.
        assert!(!redirect_uri_matches(
            "http://localhost:8080/cb",
            "http://localhost:9999/other"
        ));
        assert!(!redirect_uri_matches(
            "http://localhost:8080/cb",
            "https://localhost:9999/cb"
        ));
        assert!(!redirect_uri_matches(
            "http://localhost:8080/cb",
            "http://127.0.0.1:9999/cb"
        ));
    }

    /// Adversarial rows for the loopback exception (T4c/T4d): the port is
    /// free, nothing else is.
    #[test]
    fn the_loopback_exception_frees_the_port_and_nothing_else() {
        for (registered, requested, matches) in [
            // `[::1]` with any port, including one the registered URI names.
            ("http://[::1]/cb", "http://[::1]:8080/cb", true),
            ("http://[::1]/cb", "http://[::1]:65535/cb", true),
            ("http://[::1]:80/cb", "http://[::1]:8080/cb", true),
            // Hosts compare case-insensitively, as RFC 3986 says.
            ("http://localhost/cb", "http://LOCALHOST:5555/cb", true),
            // Userinfo never parses.
            (
                "http://localhost/cb",
                "http://user@localhost:5555/cb",
                false,
            ),
            (
                "http://localhost/cb",
                "http://localhost:5555@evil.example/cb",
                false,
            ),
            // A trailing dot names another host.
            ("http://localhost/cb", "http://localhost.:5555/cb", false),
            // Another loopback address is still another host.
            ("http://127.0.0.1/cb", "http://127.0.0.2:5555/cb", false),
            // A fragment never parses.
            ("http://localhost/cb", "http://localhost:5555/cb#x", false),
            // A bare IPv6 literal is not `[::1]`.
            ("http://[::1]/cb", "http://::1:5555/cb", false),
            ("http://[::1]/cb", "http://::1/cb", false),
            // The exception is loopback http only: an https URI with another
            // port or an uppercase host is simply another string.
            ("https://claude.ai/cb", "https://CLAUDE.AI/cb", false),
            ("https://localhost/cb", "https://localhost:5555/cb", false),
        ] {
            assert_eq!(
                redirect_uri_matches(registered, requested),
                matches,
                "{registered} vs {requested}"
            );
        }
    }

    /// A client's redirect URIs stay on its own origin (Ruling R19), except
    /// loopback http for native apps.
    #[test]
    fn redirect_uris_belong_to_the_client_origin_or_loopback() {
        let claude = "https://claude.ai";
        // The claude.ai document's shape.
        assert!(redirect_uri_belongs_to(
            claude,
            "https://claude.ai/api/mcp/auth_callback"
        ));
        assert!(redirect_uri_belongs_to(
            claude,
            "https://claude.ai:443/api/mcp/auth_callback"
        ));
        // The Claude Code document's shape.
        assert!(redirect_uri_belongs_to(claude, "http://localhost/callback"));
        assert!(redirect_uri_belongs_to(claude, "http://127.0.0.1/callback"));
        assert!(redirect_uri_belongs_to(
            claude,
            "http://[::1]:8080/callback"
        ));
        for bad in [
            "https://evil.example/cb",
            "https://claude.ai.evil.example/cb",
            "https://claude.ai:8443/cb",
            "https://sub.claude.ai/cb",
            "http://claude.ai/cb",
            "https://localhost/cb",
            "https://u@claude.ai/cb",
            "not a url",
        ] {
            assert!(!redirect_uri_belongs_to(claude, bad), "{bad}");
        }
    }

    #[test]
    fn the_resource_compares_scheme_and_host_case_insensitively() {
        let issuer = Issuer::parse("https://m.example/memory").unwrap();
        for ours in [
            None,
            Some(""),
            Some("https://m.example/memory/mcp"),
            Some("HTTPS://M.EXAMPLE/memory/mcp"),
            Some("https://M.Example:443/memory/mcp"),
        ] {
            assert!(resource_is_ours(&issuer, ours), "{ours:?}");
        }
        for other in [
            "https://other.example/memory/mcp",
            "https://m.example:8443/memory/mcp",
            "http://m.example/memory/mcp",
            "https://m.example/MEMORY/mcp",
            "https://m.example/memory/mcp/",
            "https://m.example/memory/mcp?x=1",
            "https://m.example/memory/mcp#x",
            "https://u@m.example/memory/mcp",
            "/memory/mcp",
        ] {
            assert!(!resource_is_ours(&issuer, Some(other)), "{other}");
        }
    }

    #[test]
    fn only_the_mcp_scope_is_supported() {
        for ok in [None, Some(""), Some("mcp"), Some("mcp mcp"), Some(" mcp ")] {
            assert!(scope_is_supported(ok), "{ok:?}");
        }
        for bad in ["admin", "mcp admin", "MCP", "offline_access"] {
            assert!(!scope_is_supported(Some(bad)), "{bad}");
        }
    }

    #[test]
    fn malformed_authorities_are_refused() {
        // Control: well-formed values still work.
        assert_eq!(
            origin_of("http://[::1]:8080/x").as_deref(),
            Some("http://[::1]:8080")
        );
        assert!(Issuer::parse("http://[::1]:8080").is_ok());
        assert!(ClientOrigin::parse("https://claude.ai:8443").is_ok());
        assert!(redirect_uri_matches(
            "http://[::1]/cb",
            "http://[::1]:5555/cb"
        ));
        // Junk after `]`.
        assert!(!redirect_uri_matches(
            "http://[::1]/cb",
            "http://[::1]evil.example:5555/cb"
        ));
        assert_eq!(origin_of("http://[::1]evil.example/x"), None);
        assert!(Issuer::parse("http://[::1]junk:8080").is_err());
        // Empty host.
        assert!(Issuer::parse("https://:8443").is_err());
        assert!(ClientOrigin::parse("https://:443").is_err());
        // Non-numeric, overflowing, signed or empty ports.
        assert_eq!(origin_of("https://claude.ai:99999/x"), None);
        assert!(ClientOrigin::parse("https://claude.ai:abc").is_err());
        assert!(ClientOrigin::parse("https://claude.ai:+443").is_err());
        assert!(ClientOrigin::parse("https://claude.ai:").is_err());
    }
}
