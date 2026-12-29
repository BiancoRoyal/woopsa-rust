# Contributing to woopsa-rust

Thanks for considering a contribution! This crate implements the WOOPSA
specification (v1.2.x) in Rust. **The specification decides.** The C# and
JavaScript implementations are partners to test against: data must flow to and
from them, but their internals and their deviations are no model for this crate.

## Getting started

```sh
git clone https://github.com/BiancoRoyal/woopsa-rust.git
cd woopsa-rust
cargo test --all-features    # should be green before you start
```

Feature flags you will encounter:

| Feature | Contents |
|---|---|
| `server` | axum server, MultiRequest, SubscriptionService |
| `client` | reqwest async client |
| `tls`    | HTTPS serving (rustls), self-signed cert helper |
| `machinery` | machines as in OPC UA for Machinery |
| *(none)* | protocol core: types, values, paths, links, JSON envelopes |

## Workflow

1. Branch from `master` (`feature/<topic>` or `fix/<topic>`).
2. Keep commits small and follow Conventional Commits
   (`feat:`, `fix:`, `docs:`, `test:`, `chore:`, …), imperative mood.
3. Open a pull request against `master`. CI must be green before merge.

## Quality gates (must pass locally before you push)

```sh
cargo fmt --check
cargo clippy --all-features --all-targets -- -D warnings
cargo test                    # default features
cargo test --all-features     # everything, incl. integration tests
```

CI additionally runs the matrix on ubuntu/macos/windows and an MSRV check
(see `rust-version` in `Cargo.toml`).

## Dependencies

Use the current stable release of packages that are maintained and widely used
in the community, with as few features as needed. They must build with the
`rust-version` in `Cargo.toml`. CI rejects packages with known vulnerabilities
and unmaintained ones (`cargo audit`).

## Public API

From 1.2.1 on, code that compiles with one 1.x release has to compile with the
next. Structs and enums that may grow are `#[non_exhaustive]`; those that the
specification fixes are not. Modules are public only if users need them.

## Wire-compatibility checklist

Any change touching the protocol surface must answer these:

- Which clause of the specification asks for it, and which test proves it?
  Add both to the matrix in `docs/COMPATIBILITY.md`.
- Do the C# and JavaScript implementations still understand it?
  `interop/run.sh` exchanges real data with both.
- Do values arrive unchanged? Compare what was sent with what was received,
  including reals with 17 digits.
- Are the results recorded in `docs/COMPATIBILITY.md` still accurate?
  Re-run the CTT against the Rust server and, where possible, the reference
  servers (see `docs/interop-reproduction.md`).
- New behaviour that references diverge on? Document it in
  `docs/COMPATIBILITY.md` — the CTT must classify deviations as SKIP with a
  reason, never silently.

## Running the compliance test tool

```sh
cargo run --example weather_station --features server -- 8085 &
cargo run --bin woopsa-ctt --features client -- http://127.0.0.1:8085/woopsa
```

Against a protected server, set `WOOPSA_USER`, `WOOPSA_PASS` and, for a private
CA or self-signed certificate, `WOOPSA_CA_FILE`.

Exit code `0` = conformant. Extend the CTT when you add protocol behaviour
(it is the executable form of the specification).

## Semantic versioning

- `0.x` — development line; breaking changes allowed between minor versions
- `1.x` — spec-parity line (see `docs/ROADMAP-v1.2.x.md`); semver applies
  strictly from `1.0.0`
- The crate version expresses specification coverage, not just API churn —
  discuss version bumps in the PR if unsure.

## Reporting issues

Use the issue tracker; include the WOOPSA server/client involved, the wire
payload if possible, and the output of `woopsa-ctt` against your server.

## License

By contributing you agree that your contributions are licensed under
MPL-2.0 (see [LICENSE](LICENSE)).
