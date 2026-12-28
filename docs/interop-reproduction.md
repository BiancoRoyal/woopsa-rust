# Reproducing the interop results

The results in [`COMPATIBILITY.md`](COMPATIBILITY.md) were produced with the
`woopsa-ctt` compliance test tool against three servers. This document pins
the exact commands so the run can be repeated.

## Prerequisites

- Rust stable (MSRV 1.85) — for the Rust server and the CTT
- .NET SDK — for the C# reference server
- Node.js — for the JavaScript reference server

## 1. Rust server (this crate)

```sh
cargo run --example weather_station --features server 8085
```

## 2. C# reference server (DemoServer)

```sh
git clone --depth 1 https://github.com/woopsa-protocol/Woopsa.git woopsa-cs
cd woopsa-cs/Sources/DotNet/WoopsaDemoServer
```

Patches applied for the headless interop run (upstream PR candidates):

| Patch | Reason |
|---|---|
| `<TargetFramework>net10.0</TargetFramework>` | netcoreapp3.1 is EOL; no code changes required to build |
| `new WoopsaServer(root, 8899)` | fixed port for the harness |
| interactive `Console.ReadLine()` loop → sleep loop | headless environments crash on `ReadLine` at EOF |

```sh
dotnet run   # serves on http://127.0.0.1:8899/woopsa/
```

## 3. JavaScript reference server

```sh
git clone --depth 1 https://github.com/woopsa-protocol/Woopsa.git woopsa-cs
cd woopsa-cs/Sources/JavaScript/nodejs
npm install                 # express, body-parser, basic-auth (pinned 2015 versions)
# patch demos/simple-server.js: port 80 -> 8898
node demos/simple-server.js # serves on http://127.0.0.1:8898/woopsa/
```

Note: the demo fluctuates `Temperature` every 20 ms — useful for subscription
checks; it expects the trailing-slash meta URL (`/woopsa/meta/`).

## 4. Run the CTT

```sh
cargo run --bin woopsa-ctt --features client -- http://127.0.0.1:8085/woopsa  # Rust
cargo run --bin woopsa-ctt --features client -- http://127.0.0.1:8899/woopsa  # C#
cargo run --bin woopsa-ctt --features client -- http://127.0.0.1:8898/woopsa  # JS
```

Exit code `0` = all checks green. Documented reference deviations report as
SKIP, never as FAIL; any FAIL means non-conformance of the server under test.

## 5. Full Rust client ↔ C# server interop (beyond the CTT)

```sh
# with the C# server running on 8899:
cargo run --example interop_check --features server,client
```

Exercises meta/read/write/invoke, MultiRequest and the complete subscription
cycle including change notifications against the reference server.

## 6. C# client → Rust server

The CTT uses this crate's own client and therefore cannot notice when a foreign
client phrases its requests differently. This run sends real data with the
original `WoopsaClient` and compares it with what the Rust server holds:

```sh
cargo run --example weather_station --features server -- 8085 &
cd interop/csharp-client
dotnet run -p:WoopsaDll=<woopsa-cs>/Sources/DotNet/WoopsaDemoServer/bin/Debug/net10.0/Woopsa.dll \
  -- http://127.0.0.1:8085/woopsa
```

Expected last line: `C# CLIENT -> RUST SERVER: ALL OK`.

## 7. With authentication and HTTPS

`weather_station`, `woopsa-ctt`, `interop_check` and the C# client read the same
variables: `WOOPSA_USER`, `WOOPSA_PASS`, and `WOOPSA_CA_FILE` for HTTPS.

```sh
export WOOPSA_USER=operator WOOPSA_PASS=secret

# C# client and CTT -> Rust server over HTTPS (the server writes ca.pem)
export WOOPSA_CA_FILE=$PWD/ca.pem
cargo run --example weather_station --features tls -- 8443 &
cargo run --bin woopsa-ctt --features client -- https://127.0.0.1:8443/woopsa
(cd interop/csharp-client && dotnet run -p:WoopsaDll=<Woopsa.dll> -- https://127.0.0.1:8443/woopsa)
unset WOOPSA_CA_FILE

# Rust client -> C# server
(cd interop/csharp-server && dotnet run -p:WoopsaDll=<Woopsa.dll> -- 8897 operator secret) &
WOOPSA_URL=http://127.0.0.1:8897/woopsa \
  cargo run --example interop_check --features server,client
```

The original C# client cannot be given a certificate to trust. For HTTPS the
program replaces its private `HttpClient`; the protocol code stays original.
