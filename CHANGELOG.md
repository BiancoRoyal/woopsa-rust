# Changelog

## 1.2.2 (2026-12-30)

Still implements the WOOPSA specification 1.2.1; the public API is unchanged.

### Fixed

- `WoopsaClient` names the character encoding of what it sends. The C# server
  took the text for ISO-8859-1 and stored `Tür` as `TÃ¼r`.

## 1.2.1 (2026-12-29)

Implements the WOOPSA specification 1.2.1 completely.

### New

- HTTP Basic authentication for server and client, HTTPS (feature `tls`)
- Subscriptions of the client survive interrupted connections and restarts of
  the server; possible gaps are reported
- Feature `machinery`: jobs, process values, energy and results as in OPC UA for
  Machinery, for server and client
- `serve_http` closes stalled connections; limits for channels, subscriptions,
  memory, and the size of responses
- `WoopsaClient::without_proxy`
- `ServerLimits` for connections, times and the size of requests, with
  `serve_http_with` and `serve_tls_with`; `SubscriptionConfig::min_interval`;
  `JobManagement::with_max_size`. `docs/LIMITS.md` suggests values and says why.

### Changed for users of 0.3

- `jiff::Timestamp` replaces the types of `chrono`
- `SubscriptionConfig` can only be created with `default()`, its fields are set
  afterwards. New settings will then not break your code.
- `serve` returns `std::io::Result<()>`
- A server that is stopped by dropping its future closes its connections. It
  used to execute the commands of clients that were still connected.
- Commands of a client that has given up are not begun any more, nor is the rest
  of its `MultiRequest`. Wait for the answer before closing the connection.
- Subscribers receive `Null` when a property cannot be read any more. They used
  to hear nothing.
- Pages of the server itself need `allow_origins` or authentication to write if
  the server is reached by a public name
- Values for `JsonData` must be valid JSON; other text is refused
- `JsonData` properties are limited to 100 levels when written, 120 when read
- `WoopsaError::http_status` returns `u16`, also without the feature `server`
- `match` on `WoopsaErrorType` needs a `_` arm
- No longer public, because only the server needs them: the module `meta`, the
  modules in `server` (use `server::SubscriptionConfig` and so on),
  `server::resolve`, `Resolved`, `make_resolver`, `build_subscription_service`,
  `link::encode` (use `WoopsaLink::to_text`), `path::path_depth`,
  `WoopsaObject::property_meta_by_name` and `method_meta_by_name` (use
  `WoopsaNode::property_meta` and `method_meta`)
