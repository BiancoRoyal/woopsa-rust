# Reproducing the interoperability checks

```sh
interop/run.sh
```

builds everything, starts one server per row, exchanges real data and prints a
line per check; exit code 0 means that all passed. It takes about a minute and
needs cargo, the .NET 10 SDK, Node.js and curl. CI runs the same script.

| Part | What it is |
|---|---|
| `examples/weather_station.rs` | Rust server |
| `examples/interop_check.rs` | Rust client: all verbs, MultiRequest, subscriptions |
| `src/bin/ctt.rs` (`woopsa-ctt`) | compliance test tool for any WOOPSA server |
| `interop/csharp-client` | original C# `WoopsaClient`, compares every value sent and received |
| `interop/csharp-server` | original C# `WoopsaServer` |
| `interop/js-server` | original JavaScript `WoopsaServer` |

The originals come from their official packages, unmodified. One exception: the
C# client cannot be given a certificate to trust, so for HTTPS the program
replaces its private `HttpClient`; the protocol code stays original.

## Machines

```sh
interop/machinery.sh
```

compares the feature `machinery` with a real OPC UA server, see
[COMPATIBILITY.md](COMPATIBILITY.md#compared-with-opc-ua). It needs cargo with
the current stable Rust, the .NET 10 SDK and curl.

| Part | What it is |
|---|---|
| `examples/machinery_server.rs` | a press as WOOPSA server |
| `interop/opcua-machinery-server` | the same press as OPC UA server, made with the official .NET packages |
| `interop/opcua-bridge` | provides the machines of an OPC UA server as WOOPSA machines; `compare`, `restart` and `woodworking` are the checks |

The bridge uses neither encryption nor users for OPC UA, so it is for tests and
trusted networks only.

## Single parts

All Rust programs and the C# client read `WOOPSA_USER`, `WOOPSA_PASS` and, for
HTTPS, `WOOPSA_CA_FILE`.

```sh
cargo run --example weather_station --features server -- 8085
cargo run --bin woopsa-ctt --features client -- http://127.0.0.1:8085/woopsa
dotnet run --project interop/csharp-client -- http://127.0.0.1:8085/woopsa

dotnet run --project interop/csharp-server -- 8899
WOOPSA_URL=http://127.0.0.1:8899/woopsa cargo run --example interop_check --features server,client

(cd interop/js-server && npm install && node server.js 8898)
```

`woopsa-ctt` reports documented deviations of the reference servers as SKIP with
the reason. Any FAIL means that the server under test does not conform.

## Damaged requests

```sh
WOOPSA_SEED=77 WOOPSA_ROUNDS=20000 cargo test --all-features --test malformed_input
```

sends requests that are damaged at random: bytes of the whole request, form
fields, and parts of job orders and filters. The server has to answer each one
correctly or close the connection, and go on working. The same seed sends the
same requests.

## Soak test

```sh
WOOPSA_SOAK_SECONDS=3600 cargo test --release --all-features --test soak -- --nocapture
```

500 subscriptions, half of them over connections that break every 3 seconds and
half of them with TLS and a password, clients that disappear, attackers, calls,
and a machine that works, all at once. Every
value has to arrive exactly once, and memory, tasks and processor time must not
grow. CI runs it for a minute and judges memory and tasks; processor time is only
judged from 10 minutes on, because other programs disturb it.
