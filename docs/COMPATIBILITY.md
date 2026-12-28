# WOOPSA Compatibility Matrix

Wire behaviour of the `woopsa` Rust crate compared against the two official
reference implementations, as verified by `woopsa-ctt` and manual probing
(2026-12-28).

Legend: ✅ conformant · ◑ deviation (interoperable, documented) · ❌ not
supported by that reference

## Transport & routing

| Behaviour | Rust (this crate) | C# reference | JS reference |
|---|---|---|---|
| `GET …/meta` (root, no trailing slash) | ✅ | ✅ | ❌ 404 |
| `GET …/meta/` (trailing slash) | ✅ (tolerated) | ✅ | ✅ (their canonical form) |
| Form-urlencoded POST (`write`, `invoke`) | ✅ | ✅ | ✅ |
| Write form field name | accepts `value` and `Value` | sends `Value`, accepts any case | sends `value` |
| Unroutable URL | 404 with JSON error envelope | 404 HTML page | not checked |
| `Cache-Control: no-cache, no-store` | ✅ | ✅ | not set |

The Rust client tries both root-meta URL forms (`/meta`, then `/meta/`) to
stay interoperable with all references.

## Verbs & envelopes

| Behaviour | Rust | C# | JS |
|---|---|---|---|
| Value envelope `{"Value":…,"Type":…[,"TimeStamp":…}` | ✅ | ✅ | ✅ |
| Null serializes as JSON `null` | ✅ (client also accepts `""`) | ◑ sends `""`, accepts `null` | not checked |
| `meta` always lists `Items`, `Properties`, `Methods` | ✅ | ✅ | not checked |
| Error description in the HTTP status text | ✅ (ASCII, ≤ 200 characters) | ✅ | ✅ |
| Date without time or seconds (ECMAScript 5.1) | ✅ | not checked | not checked |
| Number formatting | serde_json emits `25.0` for whole f64 | emits `25` | emits `25` |
| TimeStamp fractional digits | 6 (micros) | 7 (ticks) | variable |
| DateTime round-trip | ✅ both sides parse each other | ✅ | ✅ |
| 404 `WoopsaNotFoundException` for unknown paths | ✅ | ✅ | ✅ |
| 400 `WoopsaInvalidOperationException` — invalid writes/invokes | ✅ | ✅ | ✅ |
| Malformed value write (text into Real) | ✅ 400 `WoopsaInvalidOperationException` | ◑ 500 `WoopsaException` ("Cannot typecast") | ✅ 400 |

Number formatting and timestamp precision are byte-level deviations that both
sides parse without issue — structural comparisons in this crate therefore
compare numerically (see `examples/interop_check.rs`).

## MultiRequest extension

| Behaviour | Rust | C# | JS |
|---|---|---|---|
| Batched verbs with embedded results | ✅ | ✅ | ✅ |
| Embedded per-request error objects (HTTP stays 200) | ✅ | ✅ | ✅ |
| Void method → `"Result": null` | ✅ | ✅ | not checked |
| Echo of request `Id` | ✅ | ✅ | ❌ missing (result objects carry only `Result`) |

The CTT accepts a missing `Id` echo as a documented JS-reference deviation —
the spec's response schema includes `Id`, so the Rust implementation always
echoes it.

## SubscriptionService extension

| Behaviour | Rust | C# | JS |
|---|---|---|---|
| `CreateSubscriptionChannel` / `RegisterSubscription` / `UnregisterSubscription` | ✅ | ✅ | ✅ |
| Immediate initial-value notification on register | ✅ | ✅ | ✅ |
| Change notifications with monotonic `Id` | ✅ | ✅ | ✅ |
| Id range 1 … 1_000_000_000 | ✅ | ✅ | ✅ |
| Overflow → `WoopsaNotificationsLostException`, ack via `LastNotificationId=0` | ✅ | ✅ | ✅ |
| Unacknowledged notifications are delivered again | ✅ | ✅ | ✅ (by source; not observable, see stall below) |
| `PublishInterval` spaces notifications | ✅ | ✅ | ✅ (by source) |
| Non-finite interval (`NaN`, `inf`) | ✅ 400 `WoopsaInvalidOperationException` | ◑ 500 | ✅ 400 |
| `PropertyLink` to another server | ✅ 400, not supported | not checked | rejected |
| Channel idle sweeping (lifetime) | ✅ 20 min (configurable) | ✅ 20 min | ✅ interval cleanup |
| `WaitNotification` answers after ≤ 5 s when idle | ✅ | ✅ | ❌ **long-poll held open** (observed >20 s despite the 5 s timeout in source) |

The JS `WaitNotification` stall is a reference-implementation defect (its
timeout callback does not complete the HTTP response). The Rust client's
per-request timeout (`WoopsaClient::with_request_timeout`) guards against it;
the CTT classifies the resulting timeout as SKIP (server deviation),
not FAIL.

## Authentication

| Behaviour | Rust | C# | JS |
|---|---|---|---|
| HTTP Basic auth | ✅ (`AuthConfig`, 401 + `WWW-Authenticate`) | ✅ (`WWWAuthenticator`, 401 + `WWW-Authenticate`) | ✅ (`basic-auth` middleware) |
| HTTPS | ✅ (feature `tls`) | not built in | not built in |

The specification does not define authentication or transport security; the C#
reference is the yardstick. Both directions are checked with real data, see
[interop-reproduction.md](interop-reproduction.md): the C# client against the
Rust server with Basic and with Basic over HTTPS, the Rust client against the
C# server with Basic.

Character encoding of credentials: the C# server decodes them as ISO-8859-1.
This client sends UTF-8 (RFC 7617), so a C# server rejects names and passwords
with characters outside ASCII. The Rust server accepts both encodings.

## Conformance summary (woopsa-ctt, 2026-12-28)

| Server under test | Result |
|---|---|
| Rust `woopsa` server (weather_station example) | **18/18 PASS**; 20/20 with Basic, also over HTTPS |
| C# reference `WoopsaDemoServer` (net10.0) | **17 PASS** + 1 documented deviation (malformed-write class); 19 PASS + 1 with Basic |
| JS reference `simple-server.js` (node v24) | **14 PASS** (one with missing id echo) + 3 SKIP caused by the wait-poll stall |

`tests/conformance/spec_v1_2_1.rs` holds one module per chapter of the
specification; each test quotes the clause it proves.

Known limits: a `PropertyLink` with a server part is rejected even if it names
this server, because the server does not know its own public URL; the server
answers under any one-segment route prefix, not only `/woopsa`.

CI runs the CTT against the Rust server, open and with Basic over HTTPS (Linux job).
`tests/data_flow.rs` proves that payloads arrive unchanged in both directions,
including over connections that drop responses. The C# and JS
reference servers are exercised manually via the commands documented in
`docs/interop-reproduction.md` (their toolchains are outside this crate's
CI budget).
