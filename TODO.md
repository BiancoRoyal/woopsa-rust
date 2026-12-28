# TODO

Completed with v0.2.0 (single crate `woopsa`, branch `feature/woopsa-v0.2`):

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

## Open — roadmap to v1.2.x (spec-parity releases)

See [docs/ROADMAP-v1.2.x.md](docs/ROADMAP-v1.2.x.md) for the full plan.

- [ ] v0.3: spec-conformance suite + CTT (compliance test tool) + interop
      harness against C#/JS reference servers; negative TimeSpan, JS interval
      defaults
- [ ] v0.4: HTTP Basic Auth (C# `WWWAuthenticator` model), TLS, client
      timeouts/reconnect
- [ ] v0.5: `woopsa-derive` proc-macro, blocking client, subscribe-callback API
- [ ] v1.0: production hardening (soak tests, tracing, benchmarks, stable API)
- [ ] v1.2.0: formal compatibility matrix (`docs/COMPATIBILITY.md`)
- [ ] automated release process (publish on tag)
