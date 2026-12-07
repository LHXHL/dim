# Google AI Ultra plan provider

The local Dim CLI can sign in a user's own Google AI Ultra plan with a
Dim-owned Google Desktop app client and send coding turns through Gemini's
per-user quota Interactions endpoint. The provider ID is `google-ai-ultra`, and
the visible name is Google AI Ultra. Plan traffic stays separate from paid
Gemini API-key requests.

## Build boundary

Release, preview and nightly builds use the `DIM_RELEASE_BUILD` marker and omit
the Google plan provider and its management methods, even if the runner has
Google client inputs. Public enablement awaits a verified grant for Dim’s
desktop client and a successful live plan turn. In a source build, supplying
both `GOOGLE_CLIENT_ID` and `GOOGLE_CLIENT_SEC` enables local development;
omitting both leaves the provider disabled, and supplying only one fails the
build. Both values are recoverable from an enabled development binary. User
tokens and the DPoP private key stay in the selected Dim home's protected
credential store.

## Owner and interfaces

The App Server's managed account owner holds the Google authorization attempt
and the local credential. It registers `account.google` through the process
[`managementMethods` entry](management-methods.md), and Provider uses its
existing managed catalog and credential resolution. Aimux uses the stateless
Gemini Interactions language model with the user's plan bearer; the catalog and
RPC replies carry data, and credential leases stay inside model resolution.

| Operation | Request | Reply |
| --- | --- | --- |
| `account.google.status` | Empty | Safe account snapshot |
| `account.google.login.browser.begin` | `redirectUri` | Attempt ID, authorization URL and expiration |
| `account.google.login.browser.complete` | Attempt ID and callback URL | Safe account snapshot |
| `account.google.login.status` | Attempt ID | Login state |
| `account.google.login.cancel` | Attempt ID | Empty |
| `account.google.logout` | Empty | `AccountSnapshot` with `credentialEpoch` and `generation`; a signed-out snapshot omits `account` |

There is no `account.google.usage`. Google's plan route does not provide the
usage report the ChatGPT account exposes, so the provider view omits the `usage`
action for this account and clients must not call it. The `account` action list
in [Provider management](provider-management.md#31-read-models) follows the
operations an account namespace actually registers.

Sign-in uses a loopback `127.0.0.1` callback, PKCE and an OIDC nonce. Token
exchange and refresh use the Dim desktop client and a DPoP-bound refresh
credential. The account owner checks the per-user quota scope before saving
tokens. A missing quota scope, a rejected client or an ineligible account fails
with a fixed public diagnostic and stores no usable credential.

Logout removes the credentials Dim stores; it does not revoke the Google grant
or refresh token at Google. The reply is therefore the signed-out account
snapshot, not a server-side revocation confirmation. The CLI prints that the
local credentials were removed and tells the user to remove Dim from their
Google Account connections. This deliberately differs from `account.chatgpt`,
whose logout reply reports whether OpenAI confirmed server-side revocation.

## Model access and failure

Every turn uses the plan Interactions route with the account's bearer,
`store: false`, local function tools and signed thoughts. The connection carries
no API key, billing or project header. HTTP 401 renews the same plan credential
once and retries the same plan route; a rejection after that renewal is terminal
and clears the local account. A 403 or other authorization failure returns its
clear provider error without renewing credentials. The plan account never
falls back to a paid API-key connection or another provider.

## Verification

Offline synthetic fixtures cover browser authorization, model selection, a tool
call with its returned result, renewal after 401, terminal rejection, 403
without renewal, and that every request stays on the plan route without an API
key. Google's approval of the Dim desktop client, a real account's consent and a
live plan request remain external acceptance steps.
