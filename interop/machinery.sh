#!/usr/bin/env bash
# Operates the Rust example machine and an OPC UA machine, made with the
# official .NET packages, in the same way and compares all answers.
# Needs cargo, dotnet 10 and curl. Exit code 0: everything passed.
set -euo pipefail
cd "$(dirname "$0")/.."

work=$(mktemp -d)
servers=()
stop_servers() {
  for server in "${servers[@]}"; do kill "$server" 2>/dev/null || true; done
  wait
}
trap stop_servers EXIT

echo "Building …"
cargo build --quiet --all-features --example machinery_server
cargo test --quiet --manifest-path interop/opcua-bridge/Cargo.toml
cargo build --quiet --manifest-path interop/opcua-bridge/Cargo.toml --bins
dotnet build interop/opcua-machinery-server -v q --nologo -m:2 -nodeReuse:false -p:UseSharedCompilation=false

rust=${CARGO_TARGET_DIR:-target}/debug/examples/machinery_server
bridge=${CARGO_TARGET_DIR:-interop/opcua-bridge/target}/debug
opcua=(dotnet interop/opcua-machinery-server/bin/Debug/net10.0/opcua-machinery-server.dll)

# start <name> <command …>: runs a server until this script ends
start() {
  local name=$1
  shift
  "$@" >"$work/$name.log" 2>&1 &
  servers+=($!)
}
wait_for() {
  curl --silent --output /dev/null --retry 60 --retry-delay 1 --retry-connrefused "http://127.0.0.1:$1/" ||
    { cat "$work"/*.log; exit 1; }
}

compare() {
  start rust env WOOPSA_LISTEN=127.0.0.1:18131 "$rust"
  start opcua "${opcua[@]}" 18132 "$work/pki" "$work/orders.jsonl"
  start bridge "$bridge/opcua-bridge" opc.tcp://127.0.0.1:18132/machine 127.0.0.1:18133
  wait_for 18131
  wait_for 18133
  "$bridge/compare" http://127.0.0.1:18131/woopsa http://127.0.0.1:18133/woopsa "$work/orders.jsonl"
}
restart() {
  start bridge2 "$bridge/opcua-bridge" opc.tcp://127.0.0.1:18134/machine 127.0.0.1:18135
  "$bridge/restart" http://127.0.0.1:18135/woopsa "${opcua[@]}" 18134 "$work/pki2"
}

# Both at the same time; they do not depend on each other. Each is a process of
# its own, which has to stop the servers that it starts.
running=()
for part in compare restart; do
  (trap stop_servers EXIT; servers=(); "$part") >"$work/$part.txt" 2>&1 &
  running+=($!)
done
failed=0
for index in 0 1; do
  wait "${running[$index]}" || failed=1
done
for part in compare restart; do
  echo "== $part"
  cat "$work/$part.txt"
done
if [ "$failed" = 1 ]; then
  tail -n 20 "$work"/*.log
fi
exit "$failed"
