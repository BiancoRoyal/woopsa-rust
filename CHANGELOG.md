# Changelog

## 1.2.1 (not released yet)

Implements the WOOPSA specification 1.2.1 completely.

### New

- HTTP Basic authentication for server and client, HTTPS (feature `tls`)
- Subscriptions of the client survive interrupted connections and restarts of
  the server; possible gaps are reported
- Feature `machinery`: jobs, process values, energy and results as in OPC UA for
  Machinery, for server and client
- `serve_http` closes stalled connections; limits for channels, subscriptions,
  memory, and the size of responses

### Changed for users of 0.3

- `jiff::Timestamp` replaces the types of `chrono`
- `SubscriptionConfig` can only be created with `default()`, its fields are set
  afterwards. New settings will then not break your code.
- `serve` returns `std::io::Result<()>`
- `WoopsaError::http_status` returns `u16`, also without the feature `server`
- `match` on `WoopsaErrorType` needs a `_` arm
- No longer public, because only the server needs them: the module `meta`, the
  modules in `server` (use `server::SubscriptionConfig` and so on),
  `server::resolve`, `Resolved`, `make_resolver`, `build_subscription_service`,
  `link::encode` (use `WoopsaLink::to_text`), `path::path_depth`,
  `WoopsaObject::property_meta_by_name` and `method_meta_by_name` (use
  `WoopsaNode::property_meta` and `method_meta`)
