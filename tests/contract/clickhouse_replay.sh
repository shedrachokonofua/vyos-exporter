#!/usr/bin/env bash
# ClickHouse replay contract test: replay idempotency via deterministic observation_id.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
WORK_DIR="$(mktemp -d)"
OBS_DIR="$WORK_DIR/observations"
mkdir -p "$OBS_DIR"
cleanup() { docker rm -f vyos-clickhouse-contract 2>/dev/null || true; rm -rf "$WORK_DIR"; }
trap cleanup EXIT

echo "==> Building seal_demo"
cargo build --example seal_demo --features fixtures
echo "==> Running seal_demo"
cargo run --example seal_demo --features fixtures -- "$OBS_DIR"

echo "==> Starting ClickHouse"
docker run -d --name vyos-clickhouse-contract \
  -v "$OBS_DIR:/observations:ro" \
  -p 8123:8123 -p 9000:9000 \
  clickhouse/clickhouse-server:24.8
sleep 10

echo "==> Applying DDL"
clickhouse-client --host 127.0.0.1 --query "
CREATE TABLE network_observations
(
    timestamp       DateTime64(3),
    ingested_at     DateTime64(3) DEFAULT now64(3),
    schema_version  UInt32,
    observation_id  String,
    snapshot_id     String,
    source_instance String,
    source_type     LowCardinality(String),
    kind            LowCardinality(String),
    event           LowCardinality(Nullable(String)),
    ip_address      Nullable(String),
    mac_address     Nullable(String),
    hostname        Nullable(String),
    interface       LowCardinality(Nullable(String)),
    pool            LowCardinality(Nullable(String)),
    state           LowCardinality(Nullable(String)),
    valid_from      DateTime64(3),
    valid_until     Nullable(DateTime64(3)),
    confidence      LowCardinality(String),
    attributes      String
)
ENGINE = ReplacingMergeTree(ingested_at)
ORDER BY (source_type, observation_id);
"

echo "==> Inserting records TWICE (replay simulation)"
for i in 1 2; do
  for f in "$OBS_DIR"/*.ndjson; do
    grep -v '"kind":"snapshot_complete"' "$f" | \
      clickhouse-client --host 127.0.0.1 --date_time_input_format=best_effort --query \
        "INSERT INTO network_observations FORMAT JSONEachRow"
  done
done

echo "==> Asserting dedup via FINAL"
COUNT=$(clickhouse-client --host 127.0.0.1 --query \
  "SELECT count() FROM network_observations FINAL")
echo "  FINAL count: $COUNT"
[ "$COUNT" -gt 0 ] || { echo "FAIL: no rows after dedup"; exit 1; }

# Verify double-insert produced same count as single-insert
clickhouse-client --host 127.0.0.1 --query "TRUNCATE TABLE network_observations"
for f in "$OBS_DIR"/*.ndjson; do
  grep -v '"kind":"snapshot_complete"' "$f" | \
    clickhouse-client --host 127.0.0.1 --date_time_input_format=best_effort --query \
      "INSERT INTO network_observations FORMAT JSONEachRow"
done
SINGLE_COUNT=$(clickhouse-client --host 127.0.0.1 --query \
  "SELECT count() FROM network_observations FINAL")
echo "  single-insert FINAL count: $SINGLE_COUNT"
[ "$COUNT" -eq "$SINGLE_COUNT" ] || { echo "FAIL: replay did not dedupe ($COUNT vs $SINGLE_COUNT)"; exit 1; }
echo "ok: replay idempotent (observation_id dedup works)"
echo "clickhouse_replay contract test passed."
