# OAuth sign-in for `/mcp`

`ai-memory serve --enable-oauth` lets hosted MCP clients such as claude.ai
connect to the remote `/mcp` endpoint by signing in as a person. It is off by
default. With it off, nothing in this guide exists: the routes answer 404, the
`/mcp` 401 is the one you get today, and an OAuth token is just an unknown
bearer.

## What it does and why

On Claude Team and Enterprise, an Owner adds a custom connector once for the
whole organization, and members cannot add one of their own. A connector
configured with a static header shares one credential among every member, so
all of them would act as the owner of a single `aim_` key. That breaks
per-user isolation, the cross-project profile and the audit trail.

With OAuth on, `ai-memory serve` acts as a small authorization server for its
own `/mcp` resource. Each member signs in once, and the token they receive
resolves to their existing database user. Everything after authentication
works as it does for that user's `aim_` key: project access, owner filters,
the profile and the audit log.

Every OAuth token is `User` level, even when the person who signed in is a root
user. It is valid only on `/mcp`.

## Turn it on

Start the server with the flag (or `AI_MEMORY_ENABLE_OAUTH=true`) over HTTP:

```bash
ai-memory serve --transport http --enable-oauth
```

Then set the two keys in `[auth]`, written as dotted keys, never under an
`[auth.oauth]` header (`ai-memory init` appends bare keys at the end of the
file, and a table after `[auth]` would capture them):

```toml
[auth]
oauth.issuer = "https://memory.example.com"
oauth.client_origins = ["https://claude.ai"]
```

`oauth.issuer` is the public URL clients use to reach the server, with any base
path and no trailing slash. The server cannot work it out from requests,
because behind a proxy or tunnel it sees an internal address. The protected
resource is `<issuer>/mcp`. `oauth.client_origins` lists the origins whose
client metadata documents the server may fetch. It has no default, and
`https://claude.ai` admits both the hosted apps and Claude Code. Both keys are
listed in [config-properties.md](config-properties.md#authoauth).

> **Warning: an origin in `oauth.client_origins` is trusted as a whole.** The
> server accepts any JSON document served under that origin as a client, so
> anyone who can publish a file there can register a client of their own. On a
> shared host or a user-content domain (a GitHub Pages or `raw` content host, a
> storage bucket, a site where users upload files) that is every user of the
> host. Such a client still has to send its codes back to that same origin or
> to the member's own machine, but a member who signs in to it hands it their
> memory. List only origins that you or the client's vendor control, such as
> `https://claude.ai`.

`serve --enable-oauth` refuses to start, naming the key to fix, when:

- the transport is not HTTP;
- no authority is configured (no root bearer and no human password login), so
  `/mcp` would never answer the 401 that starts a sign-in;
- neither sign-in method is available (see below);
- `oauth.issuer` is missing, is not an absolute URL, has a query, fragment or
  userinfo, or uses `http` on a host that is not loopback;
- the path of `oauth.issuer` differs from the server's base path. The server
  serves a base path only when every segment uses unreserved URL characters
  (letters, digits, `-`, `.`, `_`, `~`) and none is `.` or `..`. Otherwise it
  serves at the root, so an issuer path with a `:`, `*` or brace in any segment
  fails this check;
- `allowed_hosts` is set and does not admit the issuer host;
- `oauth.client_origins` is empty, or an entry has a path, query, fragment or
  userinfo, or uses `http` on a host that is not loopback.

Changing `oauth.issuer` later invalidates every token, because the token's
audience is `<issuer>/mcp`.

## Claude Team and Enterprise

An Owner adds the connector once for the organization:

1. In the organization's connector settings, add a custom connector with the URL
   `<issuer>/mcp`, for example `https://memory.example.com/mcp`.
2. Choose the "Claude's OAuth client" option.

Each member then opens the connector and connects. Claude sends them to the
sign-in page of your server, and they sign in as themselves. The client then
renews its tokens with the refresh token.

## Claude Code

```bash
claude mcp add --transport http ai-memory https://memory.example.com/mcp
```

Claude Code discovers the sign-in from the 401 on `/mcp`, opens the browser and
receives the code on a loopback address. The server accepts any port on a
loopback redirect that the client's metadata document lists.

## Compatible clients

Any MCP client that follows the MCP authorization spec and identifies itself
with a Client ID Metadata Document can sign in once its origin is in
`oauth.client_origins`. Two conditions apply to its document:

- its `https` redirect URIs sit on the document's own origin (loopback `http`
  redirects are fine on any port);
- it either declares no `token_endpoint_auth_method`, declares `none`, or lists
  `none` in `token_endpoint_auth_methods_supported`.

| Client | `client_origins` entry | Status |
| --- | --- | --- |
| claude.ai, Claude Desktop, Claude Code | `https://claude.ai` | Tested end to end |
| ChatGPT | `https://chatgpt.com` | Its published document passes the server's validation. Not tested live. |
| VS Code | `https://vscode.dev` | Its published document passes the server's validation. Not tested live. |

ChatGPT calls the server from OpenAI's network, so the server must be
reachable from the addresses listed in
[OpenAI's IP address guide](https://developers.openai.com/api/docs/guides/ip-addresses).
ChatGPT's document prefers `private_key_jwt` and also lists `none`. It signs in
with `none` and PKCE, because that is the only method this server offers.

A client that supports only Dynamic Client Registration, or no OAuth at all,
cannot use this sign-in. It keeps working with the member's own `aim_` key sent
as a bearer header, as before.

## Sign-in methods

The page offers a form for each method the server has configured.

| Method | What the server needs | What the member types |
|---|---|---|
| Username and password | Human password login, with the member created by `ai-memory user add-human` | Their username and password |
| `aim_` key | `[auth] token_pepper` configured | One of their own `aim_` keys |

The key form accepts only a user's own `aim_` key. The root bearer, the proxy
bearer and any other value fail with the same generic message as a wrong key.
A member who must still change their temporary password is refused and has to
change it in the web UI first. Wrong password, unknown user, disabled user and
a user with no password all give the same answer.

Both forms share the login rate limiter with `/auth/login`. A successful
sign-in sets no cookie and never logs the browser into `/web`.

The page names the host that served the client's metadata, the client's
declared name, and the host the browser returns to, and it warns when that
host is a loopback address. A cancel link returns `error=access_denied` to the
client. The POST is a plain form with a login-CSRF barrier: it needs a
same-origin `Origin`, and a `Sec-Fetch-Site` of `same-origin` or `none` when
the header is present. Other requests, `Origin: null` included, are refused
before any credential is checked. The page sends `Referrer-Policy:
same-origin`: the browser then keeps the real `Origin` on the page's own POST
and sends no `Referer` when it leaves for the client.

## Tokens

- The authorization code lasts 2 minutes and works once.
- The access token lasts 1 hour.
- The refresh token lasts 30 days and is single use. Each refresh returns a new
  pair and renews the 30 days.

Presenting a refresh token a second time, or redeeming a code a second time,
revokes the grant it belongs to. A client that refreshes twice in parallel, or
loses a refresh response, has to reconnect. Codes, access tokens and refresh
tokens are stored only as SHA-256 hashes.

The server fetches a client's metadata document only for a `client_id` under an
origin in `oauth.client_origins`. A valid document is cached per `client_id` for
10 minutes (at most 64 entries), so the sign-in POST normally reuses what the
page fetched. The fetch has a 5 second timeout, follows no redirects, reads
at most 64 KiB and goes straight to the origin: it ignores `HTTP_PROXY`,
`HTTPS_PROXY` and `ALL_PROXY`, so the server needs direct outbound HTTPS to
each listed origin.

Listing an origin trusts every document it serves, so a document may only name
`https` redirect URIs on its own origin, plus loopback `http` URIs for apps on
the member's machine. Both of Anthropic's documents fit that rule. A document
that sends codes anywhere else is refused.

The page is reachable without signing in, and each view with a new `client_id`
can start a fetch. The server therefore fetches at most 4 documents at a time.
Each caller, identified by client address the way the `/auth/login` limiter
identifies it (`trusted_proxy_cidrs` included), may start at most 30 fetches per
allow-listed origin in any 60 seconds, and all callers together at most 120 per
origin. Past either budget a new `client_id` is refused without a request until
the window moves on. Cached clients keep working, and a `client_id` that backs
a live connection (an unrevoked grant with a usable refresh token) is fetched
outside both budgets, so strangers spending them cannot stop connected members
from signing in again. A request that
waits longer than the 5 second timeout for a free slot fails, and a failed
resolution is remembered for 60 seconds (at most 64 entries), so the same bad
`client_id` is not fetched again within that minute.

Each time the server issues a code or a token, it deletes the expired codes
nobody used and the expired tokens. In the same transaction it deletes up to
256 grants that are revoked or have no token left, and up to 256 used codes
whose grant is gone. A used code stays as long as its grant, so a late replay
still revokes the connection it produced. The tables therefore hold the live
connections and little else.

## Revocation

A connection ends when its refresh token expires unused, and immediately in
these cases, each in the same transaction as the change that causes it:

| Event | Grants revoked |
|---|---|
| The `aim_` key used to sign in is revoked | Grants signed in with that key |
| That key is rotated | Grants signed in with that key |
| The user's password is changed or reset | The user's password grants |
| The user is disabled | The user's password grants |
| `oauth.issuer` changes | All grants, through the audience check |

Each cascade event also deletes that credential's pending authorization codes,
so a code issued just before a password change or key rotation cannot be
exchanged afterwards. The server issues a code in a transaction that re-checks
the credential it just verified, so a change that races the sign-in is refused
as invalid credentials. A refresh whose sign-in credential is no longer live is
refused without revoking the grant.

Each grant follows the credential it came from. A password grant behaves like a
web session: re-enabling the user does not bring it back. A key grant behaves
like its `aim_` key, so it survives disabling the user and ends only when the
key is revoked, rotated or expired. To cut off a disabled member completely,
revoke their keys, as [users.md](users.md) already says for keys.

## Network requirements

- The server must be reachable from Anthropic's cloud for hosted clients, over
  HTTPS. TLS stays at your reverse proxy ([https-via-proxy.md](https-via-proxy.md)).
- Forward the two well-known paths too. They live at the host root, outside the
  base path, because the standards place the well-known segment before the
  issuer path. Without a base path they are
  `/.well-known/oauth-protected-resource/mcp` (also served as
  `/.well-known/oauth-protected-resource`) and
  `/.well-known/oauth-authorization-server`. Under a base path they are
  `/.well-known/oauth-protected-resource<base>/mcp` and
  `/.well-known/oauth-authorization-server<base>`.
- The reverse proxy must pass the browser's `Host` header through unchanged
  (in nginx, `proxy_set_header Host $host;`; the default `proxy_pass` sends
  the upstream address instead). The sign-in form compares the browser's
  `Origin` with `Host`, and the Host guard checks `Host` against
  `allowed_hosts`. A rewritten `Host` gets every sign-in refused, and with an
  empty `allowed_hosts` nothing else shows why.
- The login limiter counts failed attempts per IP address, 10 in 60 seconds.
  Behind a proxy or tunnel such as cloudflared or nginx, every request arrives
  with the proxy's address unless `[auth] trusted_proxy_cidrs` covers it. Set
  that key to the proxy's address so the limiter sees each member's IP from
  `X-Forwarded-For`. Without it, 10 wrong attempts from anyone block sign-in for
  everyone for 60 seconds.

## Upgrading

The migration only adds empty tables, and with the flag off no route, header or
lookup changes. Three things change even with the flag off, because the OAuth
prefixes are reserved everywhere ai-memory recognizes its own secrets: captured
text has `amc_`, `amo_` and `amr_` followed by 40 or more base64url characters
redacted like the other ai-memory keys; a new or changed human password cannot
start with one of those prefixes (an existing one still signs in); and a
configured `[auth].recovery_token` that starts with one makes every command
that loads the config refuse it, naming the key.

With the flag on, everything that worked before keeps working: the root bearer,
`aim_` keys, the trusted-proxy rung, hooks, the CLI, the spool drain and
`mcp-bridge`. The only
visible difference is the 401 on `/mcp`: it gains the `resource_metadata` and
`scope` parameters a client needs to find the sign-in, and a bearer that was
presented and refused also gets `error="invalid_token"`. Other machine routes
keep their current challenge.

## What it does not do

- No Dynamic Client Registration (RFC 7591). Clients are identified by a
  Client ID Metadata Document.
- No confidential clients or client secrets.
- No screen or command to list or revoke a single connection. Revocation is by
  cascade.
- No token revocation endpoint (RFC 7009), introspection (RFC 7662) or OpenID
  Connect.
- No sign-in against an external identity provider. The server's human login is
  still password only.
- No OAuth token on any route but `/mcp`. Hooks, `/handoff`, `/workstream/*`,
  `/identity`, `/admin/*`, `/web` and `/api/v1` refuse one, and a token never
  reaches root or admin capability.

The design and its trade-offs are in [design-oauth-mcp.md](design-oauth-mcp.md).
The guard-by-guard test map is row 49 of
[security-boundaries.md](security-boundaries.md).
