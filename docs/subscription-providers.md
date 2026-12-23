# Codex and Antigravity subscription accounts

The Rust gateway supports OAuth credentials for `codex` and
`antigravity`, acquired either by pasting existing tokens or through the
built-in browser sign-in flow below. This is independent of OpenAI API-key
billing and Google Gemini API keys. Device-code login and npm SQLite
migration are not implemented.

## Terms and account risk

These adapters impersonate vendor clients (`originator: codex_cli_rs` and
`user-agent: antigravity/cli/...` or `antigravity/ide/...`) and use personal
subscriptions as API capacity. This is likely contrary to OpenAI's and Google's
terms and may result in access restrictions or account suspension. This project
is not endorsed by either vendor. Operators must review the current terms and
obtain authorization; a paid subscription does not imply permission for this use.
For supported automation, use the vendors' official API products instead.

## OAuth client registration

No OAuth client IDs or client secrets are bundled, encoded, or supplied as
fallbacks. Configure the process environment before starting the server:

| Provider | Required environment variables |
| --- | --- |
| Codex | `CODEX_OAUTH_CLIENT_ID` |
| Antigravity | `ANTIGRAVITY_OAUTH_CLIENT_ID`, `ANTIGRAVITY_OAUTH_CLIENT_SECRET` |

Startup fails with the missing variable names when an enabled subscription
account lacks its provider's client configuration. API-key-only deployments do
not require these variables. Accounts added later fail clearly at first OAuth
use if their provider was not configured. Per-connection
`oauth.providerSpecificData.clientId`/`clientSecret` metadata also satisfies
the requirement, field by field. Never commit the environment values or
print them in logs.

For Google, create a project and configure consent and an OAuth client in the
[Google Auth Platform](https://console.cloud.google.com/auth/clients), following
[Google's OAuth documentation](https://developers.google.com/identity/protocols/oauth2).
For Codex, obtain an OAuth client authorized by OpenAI for the subscription
backend; consult [OpenAI's developer documentation](https://developers.openai.com/)
and the provider if that registration is not available to your organization.
This gateway cannot register those clients or promise that self-service clients
are eligible for either vendor's private subscription backend. Do not copy
another application's client credentials. Existing refresh tokens must have been
issued to the same configured OAuth client; changing the client does not migrate
tokens and may require a new authorized sign-in outside this gateway.

## Account storage and management

Accounts live in `$OMNIROUTE_DATA_DIR/provider-connections.json` (default
`~/.omniroute-rust`), never in the npm gateway's `~/.omniroute` directory.
The existing authenticated `/v1/provider-connections` create/update APIs accept:

- `access_token` / `accessToken`
- `refresh_token` / `refreshToken`
- `id_token` / `idToken`
- `expires_at` / `expiresAt`: absolute Unix epoch **milliseconds**
- `project_id` / `projectId`: Antigravity Cloud Code project
- `provider_specific_data` / `providerSpecificData`: optional provider metadata
  (`workspaceId` for Codex, `projectId` for Antigravity)

The Providers account form also accepts existing tokens, expiry and project or
workspace ID. Management list
responses expose token presence and expiry, not token contents. The connection
store is plaintext (like its existing API keys); Unix writes use mode 0600.
On Windows protect the data directory with a user-only ACL, and do not put it in
a shared/synced directory. Never commit credentials or put tokens in shell history.

A model not present in the seed catalog can be explicitly listed on a connection.
Subscription providers do not expose the standard API-key `/v1/models` route.
Discovery uses Codex's authenticated catalog and Antigravity's native
`fetchAvailableModels` endpoint; discovery failures preserve the saved catalog.

## Browser sign-in

Sign-in is the standard authorization-code flow with PKCE (S256) and a
loopback redirect, using your own registered OAuth client (above) — no
client credentials are bundled, and sign-in cannot make a client eligible
for a vendor backend that rejects it. Register this exact redirect URI in
your OAuth client (Google desktop clients accept any loopback port; web
clients need the exact URI):

```
http://127.0.0.1:20129/v1/oauth/callback
```

(use your gateway port if it differs). The flow, for an existing connection:

1. `POST /v1/oauth/start` `{"connectionId": "<id>"}` (management auth)
   returns `{authorizeUrl, redirectUri, expiresAt}`. Open `authorizeUrl`
   in your browser and approve. Codex defaults to scope
   `openid profile email offline_access`; Antigravity requests Google
   offline access with a consent prompt so a refresh token is issued.
   Per-connection `oauth.providerSpecificData` may override `scope`,
   `audience`, `authorizeUrl`, `tokenUrl`, `redirectUri` (https or
   loopback only) and extra `authorizeParams`.
2. The provider redirects to the loopback callback; the gateway exchanges
   the code (through the account's egress, like refresh), stores the
   tokens, and answers a static "Signed in" page. `state` is single-use
   and expires after 10 minutes; pending flows are memory-only.
3. `GET /v1/oauth/status?connectionId=<id>` reports `pending` plus token
   presence for polling. If the browser cannot reach the gateway's
   loopback (gateway on another host), paste the code instead:
   `POST /v1/oauth/complete` `{"connectionId": "<id>", "code": "<code>"}`.

The same flow serves generic OAuth connections: set
`oauth.providerSpecificData.authorizeUrl`, `tokenUrl` and `clientId`
(plus `clientSecret`/`scope` as the provider requires) on the connection,
then start sign-in. Reconnecting an account whose refresh failed is the
same start call on the existing connection.

## Refresh and execution

- Refresh happens before dispatch if expiry is within 60 seconds or access token
  is absent. A 401 triggers one refresh/retry. No endless refresh loop.
- Concurrent refreshes are serialized **per account**, with a fresh store read
  after locking. Rotated refresh tokens are persisted before use.
- Codex refresh intentionally omits `scope` to avoid re-scoping sibling token
  families. Failed token endpoint bodies are not exposed in errors or logs.
- Do not run npm and Rust gateways against the same Codex refresh token at the
  same time: locks are local to one process; rotation may invalidate the other's
  copy. Stop npm before a real migration test.
- Codex sends Responses requests to the ChatGPT subscription backend, always
  streaming with `store:false`; workspace binding uses `chatgpt-account-id`.
- Antigravity wraps native Gemini requests in a Cloud Code envelope, including
  Claude-branded models. An absent project ID is discovered with
  `loadCodeAssist` and persisted when assigned. The gateway does not fabricate
  project IDs or automatically create a Google Cloud project; accounts requiring
  a manual project return 422 with instructions.
- Incoming Chat Completions, Responses and Claude requests reuse the existing
  translators. SSE stays incremental; non-stream clients receive folded JSON.
- Auth/quota failures try eligible sibling accounts before the next Combo target.
- Optional per-account `proxy_url` applies to refresh and generation alike.

Client version headers may be overridden with `CODEX_CLIENT_VERSION` and
`ANTIGRAVITY_CLIENT_VERSION`. Antigravity metadata `clientProfile: "cli"` selects
the Go CLI profile instead of IDE (`ANTIGRAVITY_CLI_VERSION` overrides its version).
`tokenUrl` is trusted account metadata for local tests/custom deployments; never
accept untrusted account configuration. It does not bypass required OAuth client
configuration.

This is not complete feature parity with npm OmniRoute: native Codex WebSocket /
app-server transports, automatic version discovery, provider quota dashboards,
device-code login and every npm-specific routing strategy are outside this change.

## Combos

Existing Rust Combo management, nesting and strategies remain in use. For
example, an `omniroute.toml` combo can route across the two subscription providers:

```toml
[[combos]]
name = "subscription-coding"
strategy = "priority"
providers = ["codex/gpt-5.4", "antigravity/gemini-3-flash"]
```

Send `model: "subscription-coding"` to `/v1/chat/completions`, or create the
same ordered targets in Combo Studio. This does not require another combo engine.

## Windows 11 build and isolated test run

Build prerequisites for the existing fingerprint-sensitive BoringSSL transport:
Rust MSVC toolchain, Visual Studio C++ build tools + Windows SDK, CMake, NASM on
PATH and libclang (`LIBCLANG_PATH` pointing to the directory containing
`libclang.dll`). Do not replace the OpenCode transport just to bypass build tools.

```powershell
cargo test -j 1 -- --test-threads=1
cargo build -j 1 --release --bin omniroute
$env:OMNIROUTE_DATA_DIR = Join-Path $env:TEMP 'omniroute-rust-trial'
.\target\release\omniroute.exe serve --port 20129
```

Open `http://127.0.0.1:20129/dashboard`. Use Ctrl+C to stop a foreground trial.
The CLI also supports Windows process checks and `stop`. If `HOME` is not set,
the default data directory resolves under `USERPROFILE`.

Tests in `tests/oauth_providers.rs` use local mocks and synthetic credentials;
no real provider keys, npm database access or live OAuth refresh is required.
