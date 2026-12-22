# Design: OAuth sign-in for the remote `/mcp` endpoint

Status: implemented, for issue #2950. Targets the standing feature branch
(`release/3.8`).

## Why

Hosted MCP clients identify individual people only through OAuth. On Claude
Team and Enterprise an Owner adds a custom connector once for the whole
organization. A connector configured with a static header shares that one
credential with every member ("Don't use it to identify the user", per
Claude's connector authentication docs). Members cannot add a connector of
their own. So today a team that runs one ai-memory server cannot put its `/mcp`
in claude.ai (web, desktop, mobile) without every member acting as the owner
of a single `aim_` key, which breaks per-user isolation, the cross-project
profile and the audit trail.

The fix is an opt-in mode in which `ai-memory serve` is a minimal OAuth 2.1
authorization server for its own `/mcp` resource, following the MCP
authorization spec (revision 2026-07-28). Each member connects with their own
identity. The token they get resolves to their existing database user, so
everything downstream of authentication stays as it is.

## Goals

- A member of a Team/Enterprise organization connects claude.ai to `/mcp` and
  every call is attributed to, and isolated as, their own database user.
- Claude Code can use the same flow (CIMD client, loopback redirect).
- Two sign-in methods on the authorization page, either or both depending on
  what the server has configured:
  - username and password (the existing human login, `ai-memory user
    add-human`);
  - pasting one of the member's own `aim_` keys.
- Off by default. With it off, behavior is byte-for-byte what it is today.
- With it on, existing root bearers, `aim_` bearers, the trusted-proxy rung,
  hooks, `mcp-bridge` and every other machine route work exactly as today.

## Non-goals

- Dynamic Client Registration (RFC 7591). It is deprecated in the 2026-07-28
  spec, and an open `/register` endpoint needs abuse controls. A follow-up can
  add it if a client turns up that speaks only DCR.
- A screen or command to list and revoke individual OAuth connections.
  Revocation is by cascade (below). Listing and per-connection revocation can
  come in a second change.
- The RFC 7009 revocation endpoint and RFC 7662 introspection.
- OpenID Connect (ID tokens, `/.well-known/openid-configuration`, userinfo).
- Server-side OIDC login against an external IdP. The server's human login is
  password-only today. This change does not add another one.
- OAuth tokens for any route other than `/mcp` (hooks, `/handoff`,
  `/workstream/*`, `/identity`, `/admin/*`, `/web`, `/api/v1`).
- Confidential clients and client secrets.

## Anti-goals (a failure even if it works)

- An OAuth token that reaches root or admin capability. Every OAuth token is
  `AuthLevel::User`, even when the person who signed in is a root user.
  Self-service keys already work this way.
- Accepting the root bearer or the trusted-proxy bearer on the key sign-in
  form, or minting a token from them.
- The server fetching URLs that the operator did not allow (SSRF).
- Any change to the 401 response, the auth ladder or token handling for
  installs that do not enable the feature.
- A JavaScript toolchain, framework or bundler. The page is server-rendered.
- Storing any token, code or pasted key in plaintext.

## Constraints from the project

- Rust-only core. The authorization page is an askama template using the
  shared Fluent catalogs (en, es-AR, pt-BR), with no JavaScript needed for the
  flow. See `docs/localization.md`.
- Settings are read once by `Config::load()` and passed down (invariant 1).
- Every SQLite write goes through the writer actor, and related changes commit
  in one transaction (invariants 2 and 3).
- Auth decisions go through the existing ladder in
  `ai-memory-mcp/src/auth.rs`, not open-coded checks.
- `docs/security-boundaries.md` gets a new row, and each guard gets an
  adversarial test that fails when the guard is removed.
- A new config key is documented in `config.default.toml` and
  `docs/config-properties.md` in the same change. CHANGELOG entry under
  `## [Unreleased]` / `### Added`.
- No new dependency unless the workspace lacks the capability. `reqwest`,
  `sha2`, `base64`, `getrandom`, `subtle`, `askama`, `serde_urlencoded`
  (through axum `Form`) and `jiff` are already in the workspace.

## Approaches considered

### How the server trusts a client

1. **Client ID Metadata Documents (CIMD) with an operator allowlist of
   origins (chosen).** The client's `client_id` is an HTTPS URL. The server
   fetches the JSON document at that URL only when its origin is on the
   operator's list, and validates the redirect URI against it. This is what the
   2026-07-28 spec recommends ("New implementations should use Client ID
   Metadata Documents") and what claude.ai and Claude Code use by default. The
   allowlist bounds outbound fetches to hosts the operator chose. The list holds
   origins, not exact URLs: Anthropic documents one `client_id` for its hosted
   apps (`https://claude.ai/oauth/mcp-oauth-client-metadata`, redirect
   `https://claude.ai/api/mcp/auth_callback`) and another for Claude Code
   (`https://claude.ai/oauth/claude-code-client-metadata`, loopback redirects),
   and `https://claude.ai` admits both. Claude uses CIMD only when the server's
   metadata advertises `client_id_metadata_document_supported: true` and `none`
   in `token_endpoint_auth_methods_supported`.
2. CIMD plus DCR. It reaches more clients, but DCR is deprecated, and an open
   registration endpoint needs rate limiting, a storage cap and redirect
   allowlisting. That is more code to review for clients that do not exist
   yet.
3. Pre-registered clients only, in `config.toml`. This avoids the outbound
   fetch, but claude.ai then needs the Owner to pick "Your own OAuth client"
   and type a client ID, and Claude Code needs manual configuration too.

### Token format

1. **Opaque random tokens, stored as SHA-256 hashes (chosen).** Same shape as
   `ams_` web sessions: 256 bits from the OS CSPRNG, a reserved prefix, an
   unpeppered SHA-256 at rest. The `/mcp` lookup is one indexed query, like the
   `aim_` lookup that already runs on every request. Revocation is immediate.
2. Signed JWTs. They need key management and a new dependency, and revoking
   one before it expires takes a lookup anyway. The issue also asks that
   tokens be stored only as hashes.

### Pending authorization state

1. **Stateless form (chosen).** The GET of the authorization endpoint
   validates the request and renders the page with the OAuth parameters in
   hidden fields. The POST re-validates everything before checking
   credentials. It needs no table and no session cookie, and nothing can expire
   between the two steps.
2. A pending-request row keyed by an opaque id. It adds storage and cleanup and
   buys no security, because the POST must re-validate the client and the
   redirect anyway.

## Design

### Configuration

The switch follows the other opt-in HTTP surfaces (`--enable-self-service-keys`,
`--enable-session-management`, `--enable-management-ui`): a `serve` flag,
`--enable-oauth`, with the environment variable `AI_MEMORY_ENABLE_OAUTH`. Off
by default.

The settings live in their own `auth.oauth` group, a nested settings struct
inside `AuthSettings`, written as dotted keys inside `[auth]`:

```toml
[auth]
# The public URL clients use to reach this server, including any base path,
# with no trailing slash. https is required unless the host is loopback.
oauth.issuer = "https://memory.example.com"
# Origins whose client metadata documents may be fetched. https unless the
# host is loopback; scheme, host and optional port only, no path.
oauth.client_origins = ["https://claude.ai"]
```

Environment: `AI_MEMORY_AUTH__OAUTH__ISSUER` and
`AI_MEMORY_AUTH__OAUTH__CLIENT_ORIGINS` (one origin, a comma-separated list or
an array, as for the other origin lists such as `allowed_hosts`).

The template and the docs show only the dotted form, never an `[auth.oauth]`
table header. `ai-memory init` (and `ai-memory auth enable`) append bare keys
at the end of the file, so `[auth]` must stay the last section (`init.rs`
asserts it), and a table after it would capture those keys. The template's
`the_shipped_default_config_examples_keep_their_tables` test uncomments
one-line examples, so even a commented `# [auth.oauth]` header would fail it.
Dotted keys inside `[auth]` are equivalent TOML and avoid both.

The server cannot learn its public URL from requests: behind a TLS-terminating
proxy or a tunnel it sees `http://…:49374`, and `X-Forwarded-*` headers are
untrusted. So `oauth.issuer` is explicit. The protected resource is
`<issuer>/mcp`.

`serve --enable-oauth` refuses to start when any of these holds:

- the transport is not HTTP (as `--enable-self-service-keys` does);
- `oauth.issuer` is missing, is not an absolute URL, has a query, fragment or
  userinfo, or is `http` on a non-loopback host;
- the path of `oauth.issuer` differs from the configured base path (it would
  advertise endpoints the server does not serve). The base path is compared
  after normalization (`normalize_prefix`). If any segment holds a character
  outside the RFC 3986 unreserved set, or is `.` or `..`, the whole base path
  becomes empty and the server serves at the root. An issuer path with a `:`,
  `*` or brace in any segment, which axum cannot route, therefore fails this
  check, before any router is built;
- `allowed_hosts` is non-empty and does not admit the `oauth.issuer` host;
- `oauth.client_origins` is empty, or an entry has a path, query, fragment or
  userinfo, or is `http` on a non-loopback host. The list is required and has
  no default: the operator names the clients the server trusts;
- the server has no authority configured (no root bearer and no human
  password auth, so `AuthState::enabled()` is false). In that mode
  `require_bearer` admits every request as anonymous, `/mcp` never answers 401,
  and the OAuth flow could never start;
- neither sign-in method is available: human password auth is not configured
  and `[auth] token_pepper` is unset. The key method is offered only when
  `token_pepper` is configured.

Each refusal names the key and the fix. Without the flag the `oauth` keys are
ignored.

### Endpoints

All of these exist only with `--enable-oauth`. Without it they are 404, as
today.

| Method and path | Purpose |
| --- | --- |
| `GET /.well-known/oauth-protected-resource<issuer path>/mcp` | Protected Resource Metadata (RFC 9728). Also served at `/.well-known/oauth-protected-resource`. |
| `GET /.well-known/oauth-authorization-server<issuer path>` | Authorization Server Metadata (RFC 8414). |
| `GET <base>/oauth/authorize` | Validates the request, renders the sign-in and consent page. |
| `POST <base>/oauth/authorize` | Checks credentials, issues a code, redirects to the client. |
| `POST <base>/oauth/token` | `authorization_code` and `refresh_token` grants. |

The `.well-known` documents are mounted at the host root, outside the base-path
nest, because RFC 8414 and RFC 9728 insert the well-known segment before the
path. `/favicon.ico` is mounted there too, but after `apply_host_layer`, so it
sits outside the host guard; the `.well-known` routes get the host guard applied
to them separately.

Protected Resource Metadata:

```json
{
  "resource": "<issuer>/mcp",
  "authorization_servers": ["<issuer>"],
  "scopes_supported": ["mcp"],
  "bearer_methods_supported": ["header"],
  "resource_name": "ai-memory"
}
```

Authorization Server Metadata:

```json
{
  "issuer": "<issuer>",
  "authorization_endpoint": "<issuer>/oauth/authorize",
  "token_endpoint": "<issuer>/oauth/token",
  "response_types_supported": ["code"],
  "grant_types_supported": ["authorization_code", "refresh_token"],
  "code_challenge_methods_supported": ["S256"],
  "token_endpoint_auth_methods_supported": ["none"],
  "client_id_metadata_document_supported": true,
  "authorization_response_iss_parameter_supported": true,
  "scopes_supported": ["mcp"]
}
```

`offline_access` is not listed (the spec says servers SHOULD NOT). Refresh
tokens are always issued.

### The 401 challenge on `/mcp`

Without `--enable-oauth`: unchanged, `Bearer realm="ai-memory", error="invalid_token"`.

With `--enable-oauth`, on `/mcp` only:

- no credential: `Bearer realm="ai-memory", resource_metadata="<PRM URL>",
  scope="mcp"` (RFC 6750 §3.1: no error code when no credential was sent);
- a credential that does not authenticate: the same plus
  `error="invalid_token"`.

Claude requires the 401 to carry `resource_metadata` and ignores the header on
any other status. Other machine routes keep today's challenge.

### Client metadata documents

On the GET and again on the POST of the authorization endpoint:

1. `client_id` must parse as an absolute URL with a path, no fragment, no
   userinfo, and its origin must equal one of `oauth.client_origins`. Otherwise the
   server renders an error page. It never redirects, because the redirect URI
   is not yet trusted, and it never fetches.
2. Fetch with `reqwest`: GET, `Accept: application/json`, a 5 s total timeout,
   no redirects followed, a 64 KiB body cap, a 2xx status and a JSON content
   type. https only, except loopback origins (used by tests and local setups).
3. Validate: a JSON object; `client_id` equal to the fetched URL, string for
   string; `redirect_uris` a non-empty array of absolute `https` URIs on the
   `client_id`'s own origin, or loopback `http` URIs on any port (RFC 8252);
   `token_endpoint_auth_method` absent or `"none"`, or else
   `token_endpoint_auth_methods_supported` an array of strings that includes
   `"none"` (ChatGPT declares `private_key_jwt` and lists both; it picks the
   method both sides support, and this server only offers `none`); `grant_types`, when
   present, contains `authorization_code`; `response_types`, when present,
   contains `code`. `client_name` is optional display text, trimmed, control
   characters removed, at most 100 characters, and always HTML-escaped by the
   template.
4. Cache valid documents in memory by `client_id` for 10 minutes, and failed
   resolutions (unreachable or invalid) for 60 seconds, each cache at most 64
   entries with the oldest evicted.
5. Fetch at most 4 documents at once, across all clients. A request that
   finds no free slot within the 5 s fetch timeout fails as unreachable, and
   that refusal is not cached. The login limiter is not used here: counting
   bad client ids there would let anyone lock members out of sign-in.
6. Start at most 30 cache-miss fetches per caller and allow-listed origin in
   any 60 seconds, and at most 120 per origin across callers. The caller is
   the client address `peer_ip` derives for the login limiter, trusted
   proxies included. Every distinct path on an allowed origin is a new
   `client_id`, so without a budget an anonymous caller could keep the server
   fetching from that origin indefinitely; keyed per caller, one caller
   cannot spend everyone's. A request past either budget fails without a
   fetch (`Throttled`, shown as `invalid_client`) and is not cached. When the
   budget is spent, the engine asks the store whether the `client_id` backs a
   live grant (unrevoked, with an unused, unexpired refresh token); if it
   does, the document is fetched outside both budgets.

The operator trusts whole origins, so any URL on an allowed origin that serves
a valid document names a client. The same-origin rule in step 3 limits what
such a document can do: a code can only go back to that origin or to the
member's own machine. Both of Anthropic's documents pass it: claude.ai's
redirect is `https://claude.ai/api/mcp/auth_callback`, and Claude Code's are
loopback. The allowlist limits which hosts the server contacts. The fetch cap
and the failure cache limit how often an anonymous `GET` of the authorization
page can make it contact them.

Redirect URI matching is exact string comparison against the document, with one
exception from RFC 8252 §7.3: when the document lists a loopback URI
(`localhost`, `127.0.0.1`, `[::1]`) over `http`, a request URI with the same
scheme, host and path and any port matches. Claude Code depends on this.

### Authorization endpoint

GET parameters: `response_type=code`, `client_id`, `redirect_uri`,
`code_challenge`, `code_challenge_method=S256`, `state` (optional, echoed),
`scope` (optional), `resource` (optional).

Errors that make the redirect untrustworthy (unknown or invalid client, invalid
redirect URI) render an error page with status 400. Once the redirect URI is
validated, the remaining errors redirect back with `error`, the echoed `state`
and `iss`:

- `response_type` not `code` → `unsupported_response_type`;
- missing `code_challenge`, method absent or not `S256`, or a challenge that is
  not 43 characters of base64url → `invalid_request`;
- `scope` containing anything other than `mcp` → `invalid_scope` (empty or
  absent means `mcp`);
- `resource` present and not naming `<issuer>/mcp` → `invalid_target`
  (absent means the configured resource). Scheme and host compare without
  regard to case and a default port is ignored, because the MCP spec says
  servers SHOULD accept uppercase scheme and host components; the path
  compares exactly.

An empty `resource` or `scope` counts as absent, as RFC 6749 §3.1 says of an
empty parameter. The token endpoint applies the same `scope` and `resource`
rules (one shared function each in `oauth/config.rs`) and treats an empty
field the same way.

A valid request renders a page that shows:

- the host of the `client_id` (verified by the fetch, so it is what the reader
  should trust), the client name from its document as a secondary label (the
  client declares it about itself), and the host of the redirect URI (the
  spec requires the host to be shown);
- a warning when the redirect URI is loopback (for example, an app on this
  computer);
- what is being granted: access to this ai-memory server's MCP tools as the
  person who signs in;
- one form per available sign-in method: username and password when human
  auth is configured, and the `aim_` key when `token_pepper` is set. Each form
  carries the OAuth parameters in hidden fields and has one button, "Sign in
  and allow". A cancel link redirects with `error=access_denied`.

The page follows the management console's rules (`docs/management-ui.md`):
every response denies framing and uses `Cache-Control: private, no-store`. It
also sends `Referrer-Policy: same-origin`, so the 303 to the client and the
cancel link carry no `Referer` with the OAuth parameters in it. The policy
cannot be `no-referrer`: under it the Fetch standard ("append a request
`Origin` header") makes the browser send `Origin: null` on the form POST, and
the barrier below refuses that. The flow works without JavaScript; if the page
carries any inline enhancement, it gets the console's CSP hash treatment.
Passwords and keys never appear in URLs.

The POST is a plain form, and it gets the console's login-CSRF barrier: it
requires an HTTP(S) `Origin` with the same authority as the request, and when
`Sec-Fetch-Site` is present it must be `same-origin` or `none`. `same-site`,
`cross-site`, `Origin: null`, malformed and mismatched-origin requests are
refused before any credential is checked.

POST re-validates the whole request as above, then:

- `method=password`: the existing password check, with the same rules as
  `/auth/login`: login limiter keyed by peer IP (honoring
  `[auth] trusted_proxy_cidrs`), a dummy hash for unknown, disabled and
  passwordless users, `kdf saturated` → 429. A user who must change their
  password is refused with a message to change it in the web UI first.
- `method=api_key`: the pasted value must start with `aim_`, is hashed with the
  token pepper and must resolve through `find_active_user_by_token_hash`, the
  same lookup an `aim_` bearer gets on `/mcp`: a credential that is not revoked
  or expired. Like that lookup, it does not look at `users.disabled_at`, because
  disabling a user ends human login and leaves API keys valid
  (`set_user_disabled` in `users.rs`, `docs/users.md`). The root
  bearer, the trusted-proxy bearer and any other value fail with the same
  generic message. The same login limiter applies.

The authorization code is inserted in a writer transaction that re-checks the
credential just verified, the way `issue_web_session` re-checks the password
hash. For a password sign-in, the password hash is still current and the user
is not disabled and not required to change the password. For a key sign-in,
the key's hash is still current, and the key is not revoked or expired and
belongs to the user. A change that races the sign-in is refused as invalid
credentials.

Failures re-render the page with a generic, localized error and status 401
(429 when limited). Success issues an authorization code and answers 303 to
`redirect_uri?code=…&state=…&iss=<issuer>`. When the engine itself fails (a
store outage, for example), the page answers 502 on the POST as on the GET,
so a server fault does not look like the member's error.

No session cookie is set. Signing in here never logs the browser into `/web`.

### Codes, grants and tokens

- Authorization code: `amc_` + 43 base64url characters (256 bits). Valid
  for 2 minutes, single use. Stored as SHA-256 with the user, the sign-in
  method, the credential id (key method), `client_id`, the redirect URI, the
  code challenge, the resource and the scope.
- Grant: created when a code is exchanged. One row per connection. Holds the
  user, `client_id`, the client name at authorization time, the resource, the
  scope, the sign-in method and, for the key method, the `api_credentials.id`.
- Access token: `amo_` + 43 base64url characters, valid for 1 hour.
- Refresh token: `amr_` + 43 base64url characters, valid for 30 days from
  issue, rotated on every use (a fresh 30 days each time).

Token endpoint (`application/x-www-form-urlencoded`, JSON responses,
`Cache-Control: no-store`, errors per RFC 6749 §5.2). Before either grant
reaches the writer, the endpoint asks the reader pool whether the code or
refresh token is stored at all, used or not. One that is not gets
`invalid_grant` there, so an unknown value never costs a writer round trip:

- `grant_type=authorization_code` with `code`, `redirect_uri`, `client_id`,
  `code_verifier`, optional `resource`. The code must exist, be unexpired and
  unused, and match `client_id`, `redirect_uri` and `resource`, and
  `BASE64URL(SHA256(code_verifier))` must equal the challenge. The verifier
  must be 43 to 128 unreserved characters. In one writer transaction: mark the
  code used, create the grant, issue the first token pair. A second use of a
  code fails with `invalid_grant` and revokes the grant created from it.
- `grant_type=refresh_token` with `refresh_token`, `client_id`, optional
  `resource` and `scope`. The token must belong to a live grant with the same
  `client_id`. In one transaction: mark the presented refresh token used and
  issue a new pair. Every refresh token is single use (OAuth 2.1, and Claude's
  connector docs: the new token comes in the same response that invalidates
  the old one). Presenting one that was already used fails with
  `invalid_grant` and revokes the whole grant, as RFC 9700 recommends for
  detecting a stolen token. A refresh applies the same liveness rule as the
  access lookup above: when the credential the grant was signed in with is no
  longer live (a disabled user for a password grant; a revoked, expired or
  foreign key for a key grant), the refresh fails with `invalid_grant` and the
  grant is left as it is, not revoked. The cost is that a client which
  refreshes twice in parallel, or loses a refresh response, has to reconnect;
  the live test against claude.ai checks that this does not happen in
  practice.
- Anything else: `unsupported_grant_type`, `invalid_request`, `invalid_scope`
  or `invalid_target` as RFC 6749 and RFC 8707 define them.

When the writer issues a code or a token, it deletes the expired codes nobody
used and the expired tokens. A used code is kept even after it expires, so a
late replay still finds it and revokes the grant it produced. The same
transaction then deletes up to 256 grants that are revoked or have no token
left (their tokens go by `ON DELETE CASCADE`; a grant created in that
transaction is spared), and up to 256 used codes whose grant is gone, since a
replay of one has nothing left to revoke. There is no scheduler; the bounded
deletes keep the tables near the number of live connections.

### Accepting the token on `/mcp`

A new rung in `authenticate_token`, reached only with `--enable-oauth` and
when the presented bearer starts with `amo_`, and only through
`require_mcp_bearer`, the middleware layered on the `/mcp` service alone. The
rule is structural: `require_bearer` (every other machine route),
`authenticate_bearer` and `require_dual_auth` never accept an OAuth token,
whatever the request path, and they answer 401 to one. A check on the request
path would be fragile, because the path a middleware sees depends on how
routers are nested and on the base path. The lookup succeeds only when, in one
query:

- the access token exists and has not expired;
- its grant is not revoked, and its resource equals the configured resource
  (changing `oauth.issuer` invalidates every token, which is the audience check);
- for the password method, the user is not disabled (a disable also revokes
  these grants; the check covers a grant racing the disable);
- for the key method, the linked credential is not revoked and not expired.
  The user's disabled flag does not apply, exactly as for the `aim_` key
  itself, so the same key never works on `/mcp` directly and fails through
  OAuth.

On success the request carries the same extensions an `aim_` bearer gets today
(actor from the user row, `UserId`, `AuthorizedViewer`, `AuthLevel::User`), so
per-project access, owner filters, the active-project pointer, the profile and
the audit trail behave exactly as they do for that user's API key. Both rungs
insert them through one helper, `insert_db_user_identity`, so they cannot drift
apart. `last_used_at` on the grant is
touched best-effort, the way `touch_api_credential` is.

`/admin/*` stays root-only, and an OAuth token does not authenticate any route
but `/mcp`, so it is refused there.

### Revocation by cascade

A connection ends when its refresh token expires unused for 30 days, and
immediately in these cases, each in the same transaction as the change that
causes it:

| Event | Grants revoked |
| --- | --- |
| The `aim_` key used to sign in is revoked | grants signed in with that key |
| That key is rotated | grants signed in with that key |
| The user's password is changed or reset | the user's password grants |
| The user is disabled | the user's password grants |
| `oauth.issuer` changes | all grants, through the resource check |

Each cascade event also deletes that credential's pending (unused)
authorization codes in the same transaction, so a code issued just before a
password change or a key rotation cannot be exchanged afterwards.

Each sign-in method follows the credential it came from. A password grant
behaves like a web session: a password change, a reset or a disable ends it,
and re-enabling the user does not bring it back. A key grant behaves like its
`aim_` key: it survives a disable, and it ends when the key is revoked or
rotated. An operator who wants a disabled member fully cut off revokes the
member's keys, as `docs/users.md` already says for keys.

There is no user deletion command or route today. The foreign keys still
cascade (`ON DELETE CASCADE` on `user_id` and `api_credential_id`), so a row
removed by hand never leaves an orphan grant. That only keeps the tables
consistent, since nothing in the product deletes users.

The password-side hooks belong next to every existing
`web_sessions::revoke_user_sessions` call in `ai-memory-store/src/users.rs`, and
in `bootstrap_root`, which replaces an existing user's password (that function
does not revoke the user's web sessions). The key-side hooks are in
`revoke_api_credential` and `rotate_api_credential`.

### Storage

One migration (the next free `V<n>__oauth.sql` on the target branch) adds:

- `oauth_codes`: `code_hash` (32-byte primary key), `user_id`, `method`,
  `api_credential_id` (nullable), `client_id`, `redirect_uri`,
  `code_challenge`, `resource`, `scope`, `created_at`, `expires_at`,
  `used_at`, `grant_id` (set on exchange, used to revoke on reuse).
- `oauth_grants`: `id`, `user_id` (foreign key, `ON DELETE CASCADE`),
  `client_id`, `client_name`, `resource`, `scope`, `method` (`CHECK` in
  `password`, `api_key`), `api_credential_id` (nullable foreign key,
  `ON DELETE CASCADE`, required exactly when `method = 'api_key'`),
  `created_at`, `last_used_at`, `revoked_at`.
- `oauth_tokens`: `token_hash` (32-byte primary key), `grant_id` (foreign key,
  `ON DELETE CASCADE`), `kind` (`CHECK` in `access`, `refresh`),
  `created_at`, `expires_at`, `used_at` (refresh rotation), with indexes on
  `grant_id` and `expires_at`.

`oauth_codes` is indexed on `expires_at`, `user_id` and `api_credential_id`,
and `oauth_grants` on `user_id` and `api_credential_id`. The writer prunes
expired rows on every issue and each cascade deletes by user or key, so these
indexes keep those deletes off a full scan of every row ever issued.

Hashes are unpeppered SHA-256, like web sessions: the secrets are 256 bits from
the CSPRNG, so the pepper adds nothing, and password sign-in must work on a
server without a pepper.

### Token prefixes elsewhere

`amc_`, `amo_` and `amr_` join `aim_`, `ams_` and `amk_` everywhere the
project enumerates its own secret prefixes: the server sanitizer's
`ai_memory_key` rule (`ai-memory-core/src/sanitize.rs`), the client scrubber
(`companions/ai-memory-client/src/scrub.rs`) and the reserved human-password
checks in `ai-memory-core/src/user.rs`. A token pasted into a prompt or tool
output is then redacted before storage like the other ai-memory keys.

### Where the code goes

- `ai-memory-core`: the three prefix constants (`OAUTH_CODE_PREFIX`,
  `OAUTH_ACCESS_TOKEN_PREFIX`, `OAUTH_REFRESH_TOKEN_PREFIX` in `user.rs`), the
  sanitizer rule in `sanitize.rs`, and the Fluent strings (`web.ftl`,
  `cli-help.ftl`, `diagnostics.ftl`) in all three shipped
  languages. Nothing here does I/O.
- `ai-memory-store`: `oauth.rs` holds the lifetimes, PKCE verification and the
  insert, exchange, refresh, lookup and revoke functions;
  `migrations/V130__oauth.sql` creates the tables. The writer commands
  (`insert_oauth_code`, `exchange_oauth_code`, the refresh and touch commands)
  are in `writer.rs`, and `find_oauth_access_user` is in `reader.rs`. The
  cascade hooks sit in `users.rs` and `api_credentials.rs`.
- `ai-memory-mcp`: the `oauth` module (`oauth/mod.rs` for the shared state,
  `config.rs` for issuer, client-origin and redirect-URI rules, `clients.rs`
  for the document fetcher, validation and cache, `metadata.rs` for the
  `.well-known` documents, `token.rs` for the token endpoint, `authorize.rs`
  for the engine routes that check an authorization request and decide it).
  Credential checks reuse the login limiter, `dummy_login_failure` and
  `peer_ip` from `human_auth.rs`, and `ai_memory_store::password::verify_password`
  for the password. The `amo_` rung, `insert_db_user_identity` (shared with
  the `aim_` rung), `require_mcp_bearer` and the 401 challenge are in
  `auth.rs`.
- `ai-memory-web`: `oauth.rs` is the authorization page, built the way the
  management console is (`docs/management-ui.md`): askama templates in
  `templates/oauth/` with view models in `templates.rs`, and a plain POST form
  adapter. `engine.rs` is the shared in-process client and same-origin check;
  the page uses it to call the engine router, forwarding the request's headers
  and its transport peer address (`ConnectInfo`) so the login limiter sees the
  real peer. The page serves its
  own stylesheet the way the console does, so it works without `--enable-web`.
  It is not behind the `management-ui` Cargo feature: the OAuth routes are a
  runtime switch only, like self-service keys.
- `ai-memory-cli`: the flag in `cli.rs`; `OAuthConfigSettings` in `config.rs`;
  `resolve_oauth_settings` in `commands/serve.rs` for startup validation, with
  its refusals worded in `diagnostics.ftl`; `build_http_app` and
  `mount_host_guarded` in `serve.rs` for mounting (host root for
  `.well-known`, base path for the rest, host guard on all); the commented
  entries in `templates/config.default.toml`; and `docs/config-properties.md`.

## Upgrade path

- Existing data: untouched. The migration only adds empty tables.
- An existing install that upgrades: the feature is off, so no route, header or
  lookup changes. Nothing to migrate or repair.
- The prefix reservation applies with the flag off too, because it lives in
  code every install runs (see "Token prefixes elsewhere"). Captured text now
  has `amc_`, `amo_` or `amr_` plus 40 or more base64url characters redacted; a
  new or changed human password cannot start with one of those prefixes (a
  stored one still signs in); and a configured `[auth].recovery_token` that
  starts with one makes every command that loads the config refuse it, with a
  message naming the key (`validate_auth_settings` runs from `Config::load`).
  A real recovery token is random text, so this is unlikely to happen.
- A half-migrated state does not exist: there is no data to split.
- Consumers of a changed default: none, because no default changes. With the
  feature on, `/mcp`'s 401 header gains parameters. The thin CLI clients, the
  hook spool drain and `mcp-bridge` send a bearer and never meet that 401 in
  normal operation. A test proves the root, `aim_` and proxy bearers still
  authenticate `/mcp` and `/hook` with `--enable-oauth`.

## Tests

Adversarial, each with a legitimate control. They fail when their guard is
removed, and they are recorded in a new `docs/security-boundaries.md` row.

- Client trust: a `client_id` outside `oauth.client_origins` is refused with
  no outbound request (the test server counts hits); a document whose
  `client_id` differs from its URL is refused; a document listing an `https`
  redirect off its own origin is refused (controls: the Claude Code shape
  through a fetch; the `https` same-origin shape of claude.ai is proven by the
  unit test of the rule, since the test server has no TLS); a redirect URI not
  in the document is refused without redirecting; a loopback URI with another
  port is accepted only when the document lists that loopback host and path.
- Fetch volume: many concurrent resolutions of distinct ids never hold more
  than 4 fetches open; a failing id is not fetched again within 60 seconds
  (control: it is after); a request that never gets a fetch slot fails without
  a fetch.
- PKCE and codes: a wrong verifier, a missing challenge, `plain`, an expired
  code, a code for another `client_id`, `redirect_uri` or `resource` all fail;
  replaying a code fails and revokes the grant it produced.
- Refresh: a used refresh token fails and revokes the grant, so the token
  issued alongside it stops working too (control: the newest token refreshes);
  a refresh by another `client_id` fails.
- Audience: an access token works on `/mcp` and gets 401 on `/hook`,
  `/handoff`, `/messages` and `/identity`, nested under a base path or not;
  changing `oauth.issuer` voids it.
- Capability: a root user who signs in with a password gets a User-level token,
  a route behind `require_dual_auth` refuses it and project access follows
  grants (a restricted project is refused to the token until its user has a
  grant); the root bearer and the proxy bearer pasted in the key form are
  refused.
- Invariant #16 through a token: an access token and an `aim_` key of the same
  user carry identical identity; a handoff one member begins with a token is
  not claimable by another member's token (control: the owner's token claims
  it); two members' tokens each resolve their own active project.
- `resource`: an uppercase scheme and host are accepted on the authorization
  endpoint and the token endpoint; another host is refused.
- Token endpoint: an unknown code or refresh token is refused without a writer
  command (an engine reading from a store that lacks the secret and writing to
  one that holds it still answers `invalid_grant`).
- Cascade: revoking or rotating the key ends key grants and not password
  grants; a password change, a reset, a disable and `bootstrap_root` over an
  existing user end password grants and not key grants; a key grant keeps
  working while its user is disabled, exactly like the key itself (control:
  the same key on `/mcp` directly). The issuance re-check refuses a key that
  expired after the page checked it.
- Sign-in: wrong password, unknown user, disabled user and passwordless user
  give the same response; must-change-password is refused; the limiter
  answers 429.
- Login-CSRF: a POST with a cross-site `Sec-Fetch-Site`, a foreign, missing,
  `null` or malformed `Origin` is refused before any credential is checked (the
  engine is never called, so the limiter does not count it); a same-origin
  control signs in. The page's `Referrer-Policy` is exactly `same-origin`.
- Without the flag: `.well-known` and `/oauth/*` are 404, an `amo_` bearer is
  401, and the 401 header is exactly today's.
- Bearers unchanged: root and `aim_` bearers and the proxy rung still
  authenticate `/mcp` with the feature on.
- Startup validation: one case per refusal listed under Configuration.
- Sanitizer and client scrubber: the three new prefixes are redacted, and
  `amo_`-style identifiers shorter than the key length stay intact.
- Localization: the page renders in every shipped language, and the catalog
  completeness checks pass.
- Assembled server: one end-to-end test runs the whole flow through the router
  `build_http_app` builds under a base path. It also shows that a hostile
  `state` returns intact, and that `/auth/login` and the page share one login
  budget per peer.

## Documentation

- A new guide, `docs/oauth.md`: enabling it, Claude Team/Enterprise (the Owner
  adds the connector with `<issuer>/mcp`; members connect and sign in), Claude
  Code, the two sign-in methods, revocation, and what it does not do.
- `docs/config-properties.md` (the `oauth.issuer` and `oauth.client_origins`
  rows under `[auth]`) and commented entries inside `[auth]` in
  `crates/ai-memory-cli/templates/config.default.toml`.
- The `--enable-oauth` help text in `cli-help.ftl` for every shipped language
  (the CLI help drift test compares the catalog with clap).
- `docs/users.md` (the resolution rungs gain "2b — OAuth user", valid on `/mcp`
  only), `SECURITY.md`,
  `docs/sso.md` ("What this is not" changes), `docs/ARCHITECTURE.md` and
  `docs/mcp-install.md` (pointer to the guide).
- `CHANGELOG.md` under `## [Unreleased]` / `### Added`, with `(#2950)`.

## Left to the plan

- The exact module and type names, the migration number, and the engine
  route shapes the page delegates to.
- The writer command and reader query shapes, following the existing
  `api_credentials` and `web_sessions` code.
- The Fluent message ids and the page's layout within the existing design
  system.
