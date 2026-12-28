#!/usr/bin/env bash
# Exchanges real data with the original C# and JavaScript implementations, in
# both directions, with and without authentication and HTTPS.
# Needs cargo, dotnet 10, node and curl. Exit code 0: everything passed.
set -euo pipefail
cd "$(dirname "$0")/.."

work=$(mktemp -d)
servers=()
stop_servers() {
  for server in "${servers[@]}"; do kill "$server" 2>/dev/null || true; done
}
trap stop_servers EXIT

echo "Building …"
cargo build --quiet --all-features --bins --examples
for project in csharp-client csharp-server; do
  dotnet build "interop/$project" -v q --nologo -m:2 -nodeReuse:false -p:UseSharedCompilation=false
done
npm install --prefix interop/js-server --no-package-lock --no-audit --no-fund --silent

bin=target/debug
csharp_client=interop/csharp-client/bin/Debug/net10.0/csharp-client.dll
csharp_server=interop/csharp-server/bin/Debug/net10.0/csharp-server.dll
user=operator
password='secret 1%'
ca="$work/ca.pem"
secured=(env "WOOPSA_USER=$user" "WOOPSA_PASS=$password")
encrypted=("${secured[@]}" "WOOPSA_CA_FILE=$ca")

# start <port> <command …>: runs a server and waits until it accepts connections
start() {
  local port=$1
  shift
  "$@" >"$work/server-$port.log" 2>&1 &
  servers+=($!)
  curl --silent --output /dev/null --insecure --retry 60 --retry-delay 1 --retry-connrefused \
    "http://127.0.0.1:$port/" || [ $? -ne 7 ] || { cat "$work/server-$port.log"; exit 1; }
}

start 18101 "$bin/examples/weather_station" 18101
start 18102 "${secured[@]}" "$bin/examples/weather_station" 18102
start 18103 "${encrypted[@]}" "$bin/examples/weather_station" 18103
start 18111 dotnet "$csharp_server" 18111
start 18112 dotnet "$csharp_server" 18112 "$user" "$password"
start 18121 node interop/js-server/server.js 18121
start 18122 node interop/js-server/server.js 18122 "$user" "$password"

# check <name> <command …>: one result line, on failure the whole output
check() {
  local name=$1 log
  shift
  log=$(mktemp "$work/check.XXXXXX")
  if "$@" >"$log" 2>&1; then
    echo "ok    $name: $(grep -E 'passed:|ALL OK|ALL INTEROP' "$log" | tail -1)"
    grep SKIP "$log" || true
  else
    echo "FAIL  $name"
    cat "$log"
    touch "$work/failed"
  fi
}

rust() {
  check "C# client -> Rust" dotnet "$csharp_client" http://127.0.0.1:18101/woopsa
  check "CTT -> Rust" "$bin/woopsa-ctt" http://127.0.0.1:18101/woopsa
}
rust_basic() {
  check "C# client -> Rust, Basic" "${secured[@]}" dotnet "$csharp_client" http://127.0.0.1:18102/woopsa
  check "CTT -> Rust, Basic" "${secured[@]}" "$bin/woopsa-ctt" http://127.0.0.1:18102/woopsa
}
rust_https() {
  check "C# client -> Rust, Basic + HTTPS" "${encrypted[@]}" dotnet "$csharp_client" https://127.0.0.1:18103/woopsa
  check "CTT -> Rust, Basic + HTTPS" "${encrypted[@]}" "$bin/woopsa-ctt" https://127.0.0.1:18103/woopsa
}
csharp() {
  check "Rust client -> C#" env WOOPSA_URL=http://127.0.0.1:18111/woopsa "$bin/examples/interop_check"
  check "CTT -> C#" "$bin/woopsa-ctt" http://127.0.0.1:18111/woopsa
}
csharp_basic() {
  check "Rust client -> C#, Basic" "${secured[@]}" WOOPSA_URL=http://127.0.0.1:18112/woopsa "$bin/examples/interop_check"
  check "CTT -> C#, Basic" "${secured[@]}" "$bin/woopsa-ctt" http://127.0.0.1:18112/woopsa
}
javascript() {
  check "CTT -> JavaScript" "$bin/woopsa-ctt" http://127.0.0.1:18121/woopsa
}
javascript_basic() {
  check "CTT -> JavaScript, Basic" "${secured[@]}" "$bin/woopsa-ctt" http://127.0.0.1:18122/woopsa
}

# One group per server; the servers do not depend on each other.
groups=(rust rust_basic rust_https csharp csharp_basic javascript javascript_basic)
running=()
for group in "${groups[@]}"; do
  "$group" >"$work/$group.txt" 2>&1 &
  running+=($!)
done
wait "${running[@]}"
for group in "${groups[@]}"; do cat "$work/$group.txt"; done
[ ! -e "$work/failed" ]
