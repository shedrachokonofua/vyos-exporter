#!/usr/bin/env bash
# RSS + scrape-latency smoke (REQ §16 / Performance standards). Linux only:
# reads VmRSS from /proc/<pid>/status of the running RELEASE binary — an in-test
# read of a debug test binary would measure the wrong thing.
#
#   RSS budget:      VmRSS < 30 MiB after 60 s with all collectors at 1 s.
#   Scrape latency:  mean wall time of 100 /metrics scrapes < 10 ms.
set -euo pipefail

if [[ "$(uname -s)" != "Linux" ]]; then
  echo "rss_smoke: Linux-only (needs /proc); skipping on $(uname -s)" >&2
  exit 0
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

RSS_LIMIT_KIB=$((30 * 1024))
WORK_DIR="$(mktemp -d)"
PORT=19342
PID=""
cleanup() {
  [[ -n "$PID" ]] && kill "$PID" 2>/dev/null || true
  rm -rf "$WORK_DIR"
}
trap cleanup EXIT

echo "==> Building release binary (fixtures)"
cargo build --release --features fixtures --bin vyos-exporter

cat > "$WORK_DIR/config.toml" <<CFG
[router]
instance = "rss-smoke"
state_directory = "$WORK_DIR/state"

[server]
listen = "127.0.0.1:$PORT"

[observations]
directory = "$WORK_DIR/observations"

[collectors.dhcp]
interval = "1s"
[collectors.connectivity]
interval = "1s"
wan_interfaces = ["eth0"]
[collectors.services]
interval = "1s"
services = ["vyos-firewall.service"]
[collectors.suricata]
interval = "1s"
interface = "eth0"
CFG

echo "==> Starting exporter with FixtureRunner"
VYOS_EXPORTER_FIXTURES_DIR="$ROOT/tests/fixtures" \
  ./target/release/vyos-exporter --config "$WORK_DIR/config.toml" &
PID=$!

# Wait for readiness.
for _ in $(seq 1 50); do
  if curl -fsS "http://127.0.0.1:$PORT/readyz" >/dev/null 2>&1; then break; fi
  sleep 0.2
done

echo "==> Soaking 60 s"
sleep 60

if ! kill -0 "$PID" 2>/dev/null; then
  echo "FAIL: exporter exited during soak" >&2
  exit 1
fi

VM_RSS_KIB="$(awk '/^VmRSS:/ {print $2}' "/proc/$PID/status")"
echo "VmRSS = ${VM_RSS_KIB} KiB (limit ${RSS_LIMIT_KIB} KiB)"
if (( VM_RSS_KIB >= RSS_LIMIT_KIB )); then
  echo "FAIL: VmRSS ${VM_RSS_KIB} KiB exceeds ${RSS_LIMIT_KIB} KiB" >&2
  exit 1
fi

echo "==> Measuring scrape latency (100 requests)"
START="$(date +%s%N)"
for _ in $(seq 1 100); do
  curl -fsS "http://127.0.0.1:$PORT/metrics" >/dev/null
done
END="$(date +%s%N)"
MEAN_MS=$(( (END - START) / 100 / 1000000 ))
echo "mean scrape wall time = ${MEAN_MS} ms (limit 10 ms)"
if (( MEAN_MS >= 10 )); then
  echo "FAIL: mean scrape ${MEAN_MS} ms exceeds 10 ms" >&2
  exit 1
fi

echo "rss_smoke passed."
