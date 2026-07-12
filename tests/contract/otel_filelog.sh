#!/usr/bin/env bash
# OTel filelog contract test: parsing, offset persistence, restart, delete-after-read.
set -euo pipefail
shopt -s nullglob

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

WORK_DIR="$(mktemp -d)"
FIRST_OBS_DIR="$WORK_DIR/first-observations"
SECOND_OBS_DIR="$WORK_DIR/second-observations"
OBS_DIR="$WORK_DIR/observations"
OTEL_STORAGE_DIR="$WORK_DIR/otel-storage"
OUTPUT_DIR="$WORK_DIR/output"
OTEL_CONFIG="$WORK_DIR/otel-config.yaml"
OTEL_LOG="$WORK_DIR/otel.log"
OTEL_OUTPUT_FILE="$OUTPUT_DIR/otel-output.jsonl"
OTEL_PID=""
OTELCOL_BIN="$(printenv OTELCOL_BIN 2>/dev/null || true)"
if [[ -z "$OTELCOL_BIN" ]]; then
  OTELCOL_BIN="otelcol-contrib"
fi

mkdir -p "$FIRST_OBS_DIR" "$SECOND_OBS_DIR" "$OBS_DIR" \
  "$OTEL_STORAGE_DIR" "$OUTPUT_DIR"

cleanup() {
  if [[ -n "$OTEL_PID" ]] && kill -0 "$OTEL_PID" 2>/dev/null; then
    kill "$OTEL_PID" 2>/dev/null || true
  fi
  if [[ -n "$OTEL_PID" ]]; then
    wait "$OTEL_PID" 2>/dev/null || true
  fi
  rm -rf "$WORK_DIR"
}
trap cleanup EXIT

if ! command -v "$OTELCOL_BIN" >/dev/null 2>&1; then
  echo "FAIL: $OTELCOL_BIN is not installed" >&2
  exit 1
fi

cat > "$OTEL_CONFIG" <<CFG
receivers:
  filelog/vyos_observations:
    include:
      - "$OBS_DIR/*.ndjson"
    exclude:
      - "$OBS_DIR/quarantine/*"
      - "$OBS_DIR/*.tmp"
    storage: file_storage/vyos_observation_cursor
    start_at: beginning
    delete_after_read: true
    retry_on_failure:
      enabled: true
      max_elapsed_time: 0
    operators:
      - type: json_parser
        parse_from: body
        parse_to: attributes
        timestamp:
          parse_from: attributes.timestamp
          layout: '%Y-%m-%dT%H:%M:%S.%LZ'
      - type: add
        field: attributes["log.source"]
        value: vyos_observations
    max_log_size: 1MiB
extensions:
  file_storage/vyos_observation_cursor:
    directory: "$OTEL_STORAGE_DIR"
    timeout: 1s
exporters:
  file/contract:
    path: "$OTEL_OUTPUT_FILE"
service:
  extensions: [file_storage/vyos_observation_cursor]
  pipelines:
    logs/vyos_observations:
      receivers: [filelog/vyos_observations]
      exporters: [file/contract]
CFG

echo "==> Building seal_demo"
cargo build --example seal_demo --features fixtures
echo "==> Running seal_demo for the first snapshot"
cargo run --example seal_demo --features fixtures -- "$FIRST_OBS_DIR"
sleep 1
echo "==> Running seal_demo for the second snapshot"
cargo run --example seal_demo --features fixtures -- "$SECOND_OBS_DIR"

copy_observations() {
  local source_dir="$1"
  local file
  local found=0

  for file in "$source_dir"/*.ndjson; do
    if [[ -f "$file" ]]; then
      cp "$file" "$OBS_DIR/"
      found=1
    fi
  done
  if (( found == 0 )); then
    echo "FAIL: $source_dir contains no NDJSON files" >&2
    return 1
  fi
}

first_observation_id() {
  local source_dir="$1"
  local file

  for file in "$source_dir"/*.ndjson; do
    if [[ -f "$file" ]]; then
      awk -F'"observation_id":"' \
        'NF > 1 { sub(/".*/, "", $2); print $2; exit }' "$file"
      return 0
    fi
  done
  return 1
}

count_matches() {
  local needle="$1"
  local file="$2"

  { grep -oF "$needle" "$file" || true; } |
    wc -l |
    tr -d '[:space:]'
}

start_collector() {
  "$OTELCOL_BIN" \
    --config="$OTEL_CONFIG" \
    --feature-gates=+filelog.allowFileDeletion \
    >"$OTEL_LOG" 2>&1 &
  OTEL_PID=$!

  for _ in $(seq 1 10); do
    if ! kill -0 "$OTEL_PID" 2>/dev/null; then
      wait "$OTEL_PID" 2>/dev/null || true
      tail -50 "$OTEL_LOG" >&2 || true
      echo "FAIL: OTel Collector exited during startup" >&2
      return 1
    fi
    if grep -q "Everything is ready" "$OTEL_LOG" 2>/dev/null; then
      return 0
    fi
    sleep 1
  done

  if ! kill -0 "$OTEL_PID" 2>/dev/null; then
    tail -50 "$OTEL_LOG" >&2 || true
    echo "FAIL: OTel Collector did not become ready" >&2
    return 1
  fi
}

stop_collector() {
  if [[ -z "$OTEL_PID" ]]; then
    return 0
  fi

  if kill -0 "$OTEL_PID" 2>/dev/null; then
    kill "$OTEL_PID" 2>/dev/null || true
    for _ in $(seq 1 10); do
      if ! kill -0 "$OTEL_PID" 2>/dev/null; then
        break
      fi
      sleep 1
    done
    if kill -0 "$OTEL_PID" 2>/dev/null; then
      kill -9 "$OTEL_PID" 2>/dev/null || true
    fi
  fi
  wait "$OTEL_PID" 2>/dev/null || true
  OTEL_PID=""
}

wait_for_output_and_deletion() {
  local output="$1"
  local pending

  for _ in $(seq 1 60); do
    if ! kill -0 "$OTEL_PID" 2>/dev/null; then
      tail -50 "$OTEL_LOG" >&2 || true
      echo "FAIL: OTel Collector exited before consuming observations" >&2
      return 1
    fi
    pending="$(find "$OBS_DIR" -maxdepth 1 -type f -name '*.ndjson' |
      wc -l | tr -d '[:space:]')"
    if [[ -s "$output" && "$pending" == "0" ]]; then
      return 0
    fi
    sleep 1
  done

  tail -50 "$OTEL_LOG" >&2 || true
  echo "FAIL: OTel Collector did not consume and delete the observations" >&2
  return 1
}

echo "==> Seeding the first observation"
copy_observations "$FIRST_OBS_DIR"
echo "==> Starting OTel Collector"
start_collector
wait_for_output_and_deletion "$OTEL_OUTPUT_FILE"

FIRST_OBSERVATION_ID="$(first_observation_id "$FIRST_OBS_DIR")"
SECOND_OBSERVATION_ID="$(first_observation_id "$SECOND_OBS_DIR")"
if [[ -z "$FIRST_OBSERVATION_ID" || -z "$SECOND_OBSERVATION_ID" ]]; then
  echo "FAIL: could not extract observation IDs from sealed files" >&2
  exit 1
fi
FIRST_MATCHES="$(count_matches "$FIRST_OBSERVATION_ID" "$OTEL_OUTPUT_FILE")"
SECOND_MATCHES="$(count_matches "$SECOND_OBSERVATION_ID" "$OTEL_OUTPUT_FILE")"
if [[ "$FIRST_MATCHES" == "0" || "$SECOND_MATCHES" != "0" ]]; then
  echo "FAIL: first snapshot delivery/replay mismatch ($FIRST_MATCHES/$SECOND_MATCHES)" >&2
  exit 1
fi
echo "ok: first snapshot consumed exactly once"
if ! grep -q '"key":"log.source"' "$OTEL_OUTPUT_FILE" ||
  ! grep -q '"stringValue":"vyos_observations"' "$OTEL_OUTPUT_FILE"; then
  echo "FAIL: log.source missing" >&2
  exit 1
fi
echo "ok: log.source present"
echo "ok: delete_after_read works"

# Add a new file after the first collector has stopped, then restart with the
# same observation and storage directories. The persisted cursor must not
# re-emit the first file and must consume the new one exactly once.
stop_collector
rm -f "$OTEL_OUTPUT_FILE"
echo "==> Seeding the second observation after shutdown"
copy_observations "$SECOND_OBS_DIR"
echo "==> Restarting OTel Collector"
start_collector
wait_for_output_and_deletion "$OTEL_OUTPUT_FILE"

FIRST_MATCHES="$(count_matches "$FIRST_OBSERVATION_ID" "$OTEL_OUTPUT_FILE")"
SECOND_MATCHES="$(count_matches "$SECOND_OBSERVATION_ID" "$OTEL_OUTPUT_FILE")"
if [[ "$FIRST_MATCHES" != "0" || "$SECOND_MATCHES" == "0" ]]; then
  echo "FAIL: restart delivery/replay mismatch ($FIRST_MATCHES/$SECOND_MATCHES)" >&2
  exit 1
fi
echo "ok: offset persisted across restart"
echo "otel_filelog contract test passed."
