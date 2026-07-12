#!/usr/bin/env bash
# OTel filelog contract test: parsing, offset persistence, restart, delete-after-read.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
WORK_DIR="$(mktemp -d)"
OBS_DIR="$WORK_DIR/observations"
OTEL_STORAGE="$WORK_DIR/otel-storage"
mkdir -p "$OBS_DIR" "$OTEL_STORAGE" "$WORK_DIR/output"
cleanup() { docker rm -f vyos-otel-contract vyos-otel-restart 2>/dev/null || true; rm -rf "$WORK_DIR"; }
trap cleanup EXIT
CONTRACT_DIR="$ROOT/tests/contract"

echo "==> Building seal_demo"
cargo build --example seal_demo --features fixtures
echo "==> Running seal_demo twice (two snapshots for restart test)"
cargo run --example seal_demo --features fixtures -- "$OBS_DIR"
sleep 1
cargo run --example seal_demo --features fixtures -- "$OBS_DIR"

cat > "$CONTRACT_DIR/otel-config.yaml" <<'CFG'
receivers:
  filelog/vyos_observations:
    include: [/observations/*.ndjson]
    exclude: [/observations/quarantine/*, /observations/*.tmp]
    storage: file_storage/vyos_observation_cursor
    start_at: beginning
    delete_after_read: true
    retry_on_failure: {enabled: true, max_elapsed_time: 0}
    operators:
      - type: json_parser
        parse_from: body
        parse_to: attributes
        timestamp: {parse_from: attributes.timestamp, layout: '%Y-%m-%dT%H:%M:%S.%LZ'}
      - type: add
        field: attributes["log.source"]
        value: vyos_observations
    max_log_size: 1MiB
extensions:
  file_storage/vyos_observation_cursor:
    directory: /otel-storage
    timeout: 1s
exporters:
  file/contract:
    path: /output/otel-output.jsonl
service:
  extensions: [file_storage/vyos_observation_cursor]
  pipelines:
    logs/vyos_observations:
      receivers: [filelog/vyos_observations]
      exporters: [file/contract]
CFG

docker run -d --name vyos-otel-contract \
  -v "$CONTRACT_DIR/otel-config.yaml:/etc/otelcol/config.yaml:ro" \
  -v "$OBS_DIR:/observations" \
  -v "$OTEL_STORAGE:/otel-storage" \
  -v "$WORK_DIR/output:/output" \
  otel/opentelemetry-collector-contrib:0.111.0 \
  --config=/etc/otelcol/config.yaml --feature-gates=+filelog.allowFileDeletion

sleep 10
test -f "$WORK_DIR/output/otel-output.jsonl" || { echo "FAIL: no output"; docker logs vyos-otel-contract 2>&1|tail -30; exit 1; }
RECORD_COUNT=$(wc -l < "$WORK_DIR/output/otel-output.jsonl")
[ "$RECORD_COUNT" -gt 0 ] || { echo "FAIL: no records"; exit 1; }
echo "ok: $RECORD_COUNT records consumed"
grep -q '"key":"log.source"' "$WORK_DIR/output/otel-output.jsonl" && grep -q '"stringValue":"vyos_observations"' "$WORK_DIR/output/otel-output.jsonl" || { echo "FAIL: log.source missing"; exit 1; }
echo "ok: log.source present"
SEALED=$(find "$OBS_DIR" -name "*.ndjson" | wc -l)
[ "$SEALED" -eq 0 ] || { echo "FAIL: sealed files not deleted"; exit 1; }
echo "ok: delete_after_read works"

# Restart test
docker stop vyos-otel-contract 2>/dev/null||true; docker rm vyos-otel-contract 2>/dev/null||true
BEFORE=$(wc -l < "$WORK_DIR/output/otel-output.jsonl")
docker run -d --name vyos-otel-restart \
  -v "$CONTRACT_DIR/otel-config.yaml:/etc/otelcol/config.yaml:ro" \
  -v "$OBS_DIR:/observations" \
  -v "$OTEL_STORAGE:/otel-storage" \
  -v "$WORK_DIR/output:/output" \
  otel/opentelemetry-collector-contrib:0.111.0 \
  --config=/etc/otelcol/config.yaml --feature-gates=+filelog.allowFileDeletion
sleep 10
AFTER=$(wc -l < "$WORK_DIR/output/otel-output.jsonl")
[ "$AFTER" -eq "$BEFORE" ] || { echo "FAIL: re-emitted after restart ($BEFORE -> $AFTER)"; exit 1; }
echo "ok: offset persisted across restart"
echo "otel_filelog contract test passed."