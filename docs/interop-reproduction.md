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
