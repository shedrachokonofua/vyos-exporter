#!/usr/bin/env bash
# ClickHouse replay contract test: replay idempotency via deterministic observation_id.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

WORK_DIR="$(mktemp -d)"
OBS_DIR="$WORK_DIR/observations"
mkdir -p "$OBS_DIR"
CONTAINER="vyos-clickhouse-contract-${CI_JOB_ID:-$$}"
IMAGE="clickhouse/clickhouse-server:24.8"

cleanup() {
  docker rm -f "$CONTAINER" >/dev/null 2>&1 || true
  rm -rf "$WORK_DIR"
}
trap cleanup EXIT

echo "==> Building seal_demo"
cargo build --example seal_demo --features fixtures
echo "==> Running seal_demo"
cargo run --example seal_demo --features fixtures -- "$OBS_DIR"

echo "==> Starting ClickHouse"
docker run -d --name "$CONTAINER" "$IMAGE" >/dev/null

echo "==> Waiting for ClickHouse"
ready=0
for _ in $(seq 1 60); do
  if docker exec "$CONTAINER" clickhouse-client --query "SELECT 1" 2>/dev/null | grep -qx "1"; then
    ready=1
    break
  fi
  sleep 1
done
if (( ready == 0 )); then
  docker logs "$CONTAINER" 2>&1 | tail -40
  echo "FAIL: ClickHouse did not become ready" >&2
  exit 1
fi

clickhouse() {
  docker exec "$CONTAINER" clickhouse-client "$@"
}

echo "==> Applying DDL"
clickhouse --query "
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

shopt -s nullglob
FILES=("$OBS_DIR"/*.ndjson)
if (( ${#FILES[@]} == 0 )); then
  echo "FAIL: seal_demo produced no NDJSON files" >&2
  exit 1
fi

insert_records() {
  for file in "${FILES[@]}"; do
    grep -v '"kind":"snapshot_complete"' "$file" | \
      docker exec -i "$CONTAINER" clickhouse-client \
        --date_time_input_format=best_effort \
        --query "INSERT INTO network_observations FORMAT JSONEachRow"
  done
}

echo "==> Inserting records TWICE (replay simulation)"
insert_records
insert_records

echo "==> Asserting dedup via FINAL"
COUNT="$(clickhouse --query \
  "SELECT count() FROM network_observations FINAL" | tr -d '[:space:]')"
echo "  FINAL count: $COUNT"
if ! [[ "$COUNT" =~ ^[0-9]+$ ]] || (( COUNT == 0 )); then
  echo "FAIL: no rows after dedup" >&2
  exit 1
fi

# Verify double-insert produced the same count as a single insert.
clickhouse --query "TRUNCATE TABLE network_observations"
insert_records
SINGLE_COUNT="$(clickhouse --query \
  "SELECT count() FROM network_observations FINAL" | tr -d '[:space:]')"
echo "  single-insert FINAL count: $SINGLE_COUNT"
if [[ "$COUNT" != "$SINGLE_COUNT" ]]; then
  echo "FAIL: replay did not dedupe ($COUNT vs $SINGLE_COUNT)" >&2
  exit 1
fi

echo "ok: replay idempotent (observation_id dedup works)"
echo "clickhouse_replay contract test passed."
