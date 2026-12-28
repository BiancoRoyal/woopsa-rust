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

- [x] v0.3: spec-conformance suite + CTT (compliance test tool) + interop
      harness against C#/JS reference servers; negative TimeSpan, JS interval
      defaults
- [x] 1.2.1: HTTP Basic Auth (C# `WWWAuthenticator` model), TLS, client
      timeouts/reconnect
- [ ] before 1.2.1: decide on `chrono` (reported as unmaintained,
      RUSTSEC-2026-0543); its `DateTime<Utc>` is part of the public API, so a
      replacement such as `jiff` is a breaking change
- [ ] v0.5: `woopsa-derive` proc-macro, blocking client, subscribe-callback API
- [ ] v1.0: production hardening (soak tests, tracing, benchmarks, stable API)
- [ ] v1.2.0: formal compatibility matrix (`docs/COMPATIBILITY.md`)
- [ ] automated release process (publish on tag)
- [ ] example `isa95_job_order`: receive an ISA-95 JobOrder and return the
      matching JobOrderResponse as JSON (`JsonData` methods/properties),
      structured like the ISA-95 job types used by OPC UA for Machinery
  - goal: a data model compatible with the OPC UA Machinery specs, covering
    Jobs (job management), Energy, Result (result transfer) and ProcessValues
  - check field names and state values against the published specs/NodeSets
  - prove it with real data: send a job order, follow its state through a
    subscription, receive the response, compare content on both sides
