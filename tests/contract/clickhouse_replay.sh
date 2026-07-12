#!/usr/bin/env bash
# ClickHouse replay contract test: replay idempotency via deterministic observation_id.
set -euo pipefail
shopt -s nullglob

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

WORK_DIR="$(mktemp -d)"
OBS_DIR="$WORK_DIR/observations"
CLICKHOUSE_URL="$(printenv CLICKHOUSE_URL 2>/dev/null || true)"
if [[ -z "$CLICKHOUSE_URL" ]]; then
  CLICKHOUSE_URL="http://clickhouse:8123"
fi
CLICKHOUSE_USER="$(printenv CLICKHOUSE_USER 2>/dev/null || true)"
if [[ -z "$CLICKHOUSE_USER" ]]; then
  CLICKHOUSE_USER="default"
fi
CLICKHOUSE_PASSWORD="$(printenv CLICKHOUSE_PASSWORD 2>/dev/null || true)"
if [[ -z "$CLICKHOUSE_PASSWORD" ]]; then
  CLICKHOUSE_PASSWORD="vyos-contract"
fi
mkdir -p "$OBS_DIR"

cleanup() {
  rm -rf "$WORK_DIR"
}
trap cleanup EXIT

# All ClickHouse traffic goes through this helper. curl's --fail throws the
# response body away, so on failure we instead capture body + status code and
# print ClickHouse's exception text to stderr. That keeps errors visible in the
# job log even when a caller captures stdout via $(...), which otherwise
# swallows the body and leaves only a bare "curl: (22)".
clickhouse_http() {
  local response status body

  if ! response="$(curl --silent --show-error \
    --user "$CLICKHOUSE_USER:$CLICKHOUSE_PASSWORD" \
    --write-out '\n%{http_code}' \
    "$@")"; then
    echo "ClickHouse request failed at transport level: curl $*" >&2
    return 1
  fi

  status="${response##*$'\n'}"
  body="${response%$'\n'*}"
  if [[ "$status" != 2* ]]; then
    echo "ClickHouse returned HTTP $status for: curl $*" >&2
    printf '%s\n' "$body" >&2
    return 1
  fi

  printf '%s' "$body"
}

clickhouse_query() {
  local query="$1"

  clickhouse_http --get \
    --data-urlencode "query=$query" \
    "$CLICKHOUSE_URL/"
}

clickhouse_request() {
  clickhouse_http "$@"
}

clickhouse_mutation() {
  local query="$1"

  printf '%s' "$query" |
    clickhouse_request --data-binary @- "$CLICKHOUSE_URL/"
}

echo "==> Building seal_demo"
cargo build --example seal_demo --features fixtures
echo "==> Running seal_demo"
cargo run --example seal_demo --features fixtures -- "$OBS_DIR"

echo "==> Waiting for ClickHouse at $CLICKHOUSE_URL"
ready=0
for _ in $(seq 1 60); do
  result="$(clickhouse_query 'SELECT 1' 2>/dev/null || true)"
  if [[ "$(printf '%s' "$result" | tr -d '[:space:]')" == "1" ]]; then
    ready=1
    break
  fi
  sleep 1
done
if (( ready == 0 )); then
  echo "FAIL: ClickHouse did not become ready" >&2
  exit 1
fi

echo "==> Applying DDL"
clickhouse_request \
  --data-binary @- \
  "$CLICKHOUSE_URL/" <<'SQL'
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
    network_segment LowCardinality(Nullable(String)),
    pool            LowCardinality(Nullable(String)),
    state           LowCardinality(Nullable(String)),
    valid_from      DateTime64(3),
    valid_until     Nullable(DateTime64(3)),
    confidence      LowCardinality(String),
    attributes      String
)
ENGINE = ReplacingMergeTree(ingested_at)
ORDER BY (source_type, observation_id);
SQL

found=0
for file in "$OBS_DIR"/*.ndjson; do
  if [[ -f "$file" ]]; then
    found=1
    break
  fi
done
if (( found == 0 )); then
  echo "FAIL: seal_demo produced no NDJSON files" >&2
  exit 1
fi

insert_records() {
  local file
  local filtered

  for file in "$OBS_DIR"/*.ndjson; do
    if [[ ! -f "$file" ]]; then
      continue
    fi
    filtered="$WORK_DIR/$(basename "$file").records"
    grep -v '"kind":"snapshot_complete"' "$file" >"$filtered" || true
    if [[ -s "$filtered" ]]; then
      clickhouse_request \
        --data-binary "@$filtered" \
        "$CLICKHOUSE_URL/?query=INSERT%20INTO%20network_observations%20FORMAT%20JSONEachRow&date_time_input_format=best_effort"
    fi
  done
}

final_count() {
  local rows

  # FINAL still exercises ReplacingMergeTree deduplication. Count the streamed
  # keys here instead of making constrained CI run an AggregatingTransform.
  rows="$(clickhouse_query \
    'SELECT observation_id FROM network_observations FINAL SETTINGS max_threads = 1, max_final_threads = 1 FORMAT TSV')"
  if [[ -z "$rows" ]]; then
    printf '0'
  else
    printf '%s\n' "$rows" | wc -l | tr -d '[:space:]'
  fi
}

echo "==> Inserting records TWICE (replay simulation)"
insert_records
insert_records

echo "==> Asserting dedup via FINAL"
COUNT="$(final_count)"
echo "  FINAL count: $COUNT"
if ! [[ "$COUNT" =~ ^[0-9]+$ ]] || (( COUNT == 0 )); then
  echo "FAIL: no rows after dedup" >&2
  exit 1
fi

# Verify double-insert produced the same count as a single insert.
clickhouse_mutation 'TRUNCATE TABLE network_observations' >/dev/null
insert_records
SINGLE_COUNT="$(final_count)"
echo "  single-insert FINAL count: $SINGLE_COUNT"
if [[ "$COUNT" != "$SINGLE_COUNT" ]]; then
  echo "FAIL: replay did not dedupe ($COUNT vs $SINGLE_COUNT)" >&2
  exit 1
fi

echo "ok: replay idempotent (observation_id dedup works)"
echo "clickhouse_replay contract test passed."
