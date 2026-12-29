# TODO

Completed with v0.2.0:

## Core implementation
- [x] Value types (all ten, spec v1.2.1)
- [x] Value (checked/unchecked constructors, typed accessors, timestamps)
- [x] Path (parsing, normalization, resolution)
- [x] Link (`{server-url}#{path}` encode/decode)
- [x] Error types + HTTP/JSON mapping (404/400/500)
- [x] Object model (single `WoopsaNode` trait + dynamic `WoopsaObject` tree)
- [x] Method, Method-Argument-Info (as `MethodMeta`/`ArgumentInfo`)
- [x] Property (as `PropertyMeta`, getter/setter closures)
- [x] Meta/Value/error JSON envelopes (wire-compatible with C# reference)

## Web communication
- [x] HTTP server (axum, feature `server`): meta/read/write/invoke
- [x] HTTP client (reqwest, feature `client`): async, typed verbs

## Extensions
- [x] MultiRequest (root method, embedded results/errors)
- [x] SubscriptionService (channels, monitor/publish intervals, initial-value
      notification, overflow handling, channel lifetime)

## Tests
- [x] Unit tests (core types, envelopes, resolver, subscriptions)
- [x] HTTP integration tests (all verbs + extensions over real HTTP)
- [x] Client↔server round-trip tests
- [x] CI: fmt + strict clippy + tests on Linux/macOS/Windows + MSRV 1.85

## 1.2.1

- [x] Specification conformance: a test for every normative clause, the matrix
      in `docs/COMPATIBILITY.md`, `woopsa-ctt`, runs against the C# and
      JavaScript originals in CI
- [x] HTTP Basic authentication, TLS, client timeouts and reconnect
- [x] Feature `machinery`: ISA-95 job orders and responses, process values,
      energy and results as in OPC UA for Machinery, with two examples
- [x] Comparison with a real OPC UA server through a bridge
      (`interop/machinery.sh`)
- [x] Review of the public API, see `CHANGELOG.md`
- [x] Damaged requests (`tests/malformed_input.rs`)
- [x] Soak test: memory, tasks and CPU must not grow; a short version in CI
- [x] Hostile clients, servers and gateways, stopping, broken sensors
      (`tests/resilience.rs`)
- [x] Ten job orders of different structure, also through a real OPC UA server
      (`examples/woodworking`)
- [ ] Release

## 1.3 and later

- [ ] `woopsa-derive` proc-macro
- [ ] Blocking client, subscribe-callback API
- [ ] `tracing`, benchmarks
- [ ] Automated release process (publish on tag)
