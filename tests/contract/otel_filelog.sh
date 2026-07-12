#!/usr/bin/env bash
# OTel filelog contract test: parsing, offset persistence, restart, delete-after-read.
set -euo pipefail
shopt -s nullglob

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

WORK_DIR="$(mktemp -d)"
FIRST_OBS_DIR="$WORK_DIR/first-observations"
SECOND_OBS_DIR="$WORK_DIR/second-observations"
mkdir -p "$FIRST_OBS_DIR" "$SECOND_OBS_DIR" "$WORK_DIR/output"

RUN_ID="vyos-otel-contract-${CI_JOB_ID:-$$}"
OBS_VOLUME="${RUN_ID}-observations"
OTEL_CONFIG_VOLUME="${RUN_ID}-config"
OTEL_STORAGE_VOLUME="${RUN_ID}-storage"
OTEL_OUTPUT_VOLUME="${RUN_ID}-output"
OTEL_CONTAINER="$RUN_ID"
OTEL_RESTART_CONTAINER="${RUN_ID}-restart"
SEED_CONTAINER="${RUN_ID}-seed"
OTEL_IMAGE="otel/opentelemetry-collector-contrib:0.111.0"
UTILITY_IMAGE="busybox:1.36"

cleanup() {
  docker rm -f "$OTEL_CONTAINER" "$OTEL_RESTART_CONTAINER" "$SEED_CONTAINER" \
    >/dev/null 2>&1 || true
  docker volume rm "$OBS_VOLUME" "$OTEL_CONFIG_VOLUME" "$OTEL_STORAGE_VOLUME" "$OTEL_OUTPUT_VOLUME" \
    >/dev/null 2>&1 || true
  rm -rf "$WORK_DIR"
}
trap cleanup EXIT

cat > "$WORK_DIR/otel-config.yaml" <<'CFG'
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

echo "==> Building seal_demo"
cargo build --example seal_demo --features fixtures
echo "==> Running seal_demo for the first snapshot"
cargo run --example seal_demo --features fixtures -- "$FIRST_OBS_DIR"
sleep 1
echo "==> Running seal_demo for the second snapshot"
cargo run --example seal_demo --features fixtures -- "$SECOND_OBS_DIR"

echo "==> Creating Docker volumes"
docker volume create "$OBS_VOLUME" >/dev/null
docker volume create "$OTEL_CONFIG_VOLUME" >/dev/null
docker volume create "$OTEL_STORAGE_VOLUME" >/dev/null
docker volume create "$OTEL_OUTPUT_VOLUME" >/dev/null

seed_observations() {
  local source_dir="$1"
  local file

  docker create --name "$SEED_CONTAINER" \
    --mount "type=volume,src=$OBS_VOLUME,dst=/observations" \
    --mount "type=volume,src=$OTEL_CONFIG_VOLUME,dst=/config" \
    --mount "type=volume,src=$OTEL_STORAGE_VOLUME,dst=/otel-storage" \
    --mount "type=volume,src=$OTEL_OUTPUT_VOLUME,dst=/output" \
    "$UTILITY_IMAGE" sh -c 'sleep 300' >/dev/null
  docker start "$SEED_CONTAINER" >/dev/null
  for file in "$source_dir"/*.ndjson; do
    docker cp "$file" "$SEED_CONTAINER:/observations/"
  done
  docker cp "$WORK_DIR/otel-config.yaml" "$SEED_CONTAINER:/config/otel-config.yaml"
  docker exec "$SEED_CONTAINER" chown -R 10001:10001 \
    /observations /config /otel-storage /output
  docker rm -f "$SEED_CONTAINER" >/dev/null
}

first_observation_id() {
  local source_dir="$1"
  local file

  for file in "$source_dir"/*.ndjson; do
    sed -n 's/.*"observation_id":"\([^"]*\)".*/\1/p' "$file" | head -1
    return 0
  done
  return 1
}

count_matches() {
  local needle="$1"
  local file="$2"

  { grep -oF "$needle" "$file" || true; } | wc -l | tr -d '[:space:]'
}

create_collector() {
  local container="$1"

  docker create --name "$container" \
    --mount "type=volume,src=$OBS_VOLUME,dst=/observations" \
    --mount "type=volume,src=$OTEL_CONFIG_VOLUME,dst=/config,readonly" \
    --mount "type=volume,src=$OTEL_STORAGE_VOLUME,dst=/otel-storage" \
    --mount "type=volume,src=$OTEL_OUTPUT_VOLUME,dst=/output" \
    "$OTEL_IMAGE" \
    --config=/config/otel-config.yaml \
    --feature-gates=+filelog.allowFileDeletion >/dev/null
}

wait_for_running() {
  local container="$1"

  for _ in $(seq 1 60); do
    local state
    state="$(docker inspect -f '{{.State.Status}}' "$container" 2>/dev/null || true)"
    if [[ "$state" == "running" ]]; then
      return 0
    fi
    if [[ "$state" == "exited" || "$state" == "dead" ]]; then
      docker logs "$container" 2>&1 | tail -30
      echo "FAIL: OTel Collector exited before becoming ready" >&2
      return 1
    fi
    sleep 1
  done

  docker logs "$container" 2>&1 | tail -30
  echo "FAIL: OTel Collector did not become ready" >&2
  return 1
}

copy_output() {
  local container="$1"
  local output="$2"

  docker cp "$container:/output/otel-output.jsonl" "$output" 2>/dev/null
}

wait_for_output_and_deletion() {
  local container="$1"
  local output="$2"

  for _ in $(seq 1 60); do
    copy_output "$container" "$output" || true
    local sealed
    sealed="$(docker run --rm --volumes-from "$container" "$UTILITY_IMAGE" \
      sh -c 'find /observations -type f -name "*.ndjson" | wc -l' | tr -d '[:space:]')"
    if [[ -s "$output" && "$sealed" == "0" ]]; then
      return 0
    fi
    sleep 1
  done

  docker logs "$container" 2>&1 | tail -30
  echo "FAIL: OTel Collector did not consume the observations" >&2
  return 1
}

echo "==> Seeding the first observation"
seed_observations "$FIRST_OBS_DIR"
echo "==> Starting OTel Collector"
create_collector "$OTEL_CONTAINER"
docker start "$OTEL_CONTAINER" >/dev/null
wait_for_running "$OTEL_CONTAINER"
wait_for_output_and_deletion "$OTEL_CONTAINER" "$WORK_DIR/output/otel-output.jsonl"

FIRST_OBSERVATION_ID="$(first_observation_id "$FIRST_OBS_DIR")"
SECOND_OBSERVATION_ID="$(first_observation_id "$SECOND_OBS_DIR")"
if [[ -z "$FIRST_OBSERVATION_ID" || -z "$SECOND_OBSERVATION_ID" ]]; then
  echo "FAIL: could not extract observation IDs from sealed files" >&2
  exit 1
fi
FIRST_MATCHES="$(count_matches "$FIRST_OBSERVATION_ID" \
  "$WORK_DIR/output/otel-output.jsonl")"
SECOND_MATCHES="$(count_matches "$SECOND_OBSERVATION_ID" \
  "$WORK_DIR/output/otel-output.jsonl")"
if [[ "$FIRST_MATCHES" == "0" || "$SECOND_MATCHES" != "0" ]]; then
  echo "FAIL: first snapshot delivery/replay mismatch ($FIRST_MATCHES/$SECOND_MATCHES)" >&2
  exit 1
fi
echo "ok: first snapshot consumed exactly once"
grep -q '"key":"log.source"' "$WORK_DIR/output/otel-output.jsonl" \
  && grep -q '"stringValue":"vyos_observations"' "$WORK_DIR/output/otel-output.jsonl" \
  || { echo "FAIL: log.source missing"; exit 1; }
echo "ok: log.source present"
echo "ok: delete_after_read works"

# Add a new file after the first collector has stopped, then restart with the
# same observation and storage volumes. The persisted cursor must not re-emit
# the first file and must consume the new one exactly once.
docker stop "$OTEL_CONTAINER" >/dev/null
docker rm "$OTEL_CONTAINER" >/dev/null
echo "==> Seeding the second observation after shutdown"
seed_observations "$SECOND_OBS_DIR"
create_collector "$OTEL_RESTART_CONTAINER"
docker start "$OTEL_RESTART_CONTAINER" >/dev/null
wait_for_running "$OTEL_RESTART_CONTAINER"
wait_for_output_and_deletion \
  "$OTEL_RESTART_CONTAINER" "$WORK_DIR/output/otel-output-after-restart.jsonl"
FIRST_MATCHES="$(count_matches "$FIRST_OBSERVATION_ID" \
  "$WORK_DIR/output/otel-output-after-restart.jsonl")"
SECOND_MATCHES="$(count_matches "$SECOND_OBSERVATION_ID" \
  "$WORK_DIR/output/otel-output-after-restart.jsonl")"
if [[ "$FIRST_MATCHES" != "0" || "$SECOND_MATCHES" == "0" ]]; then
  echo "FAIL: restart delivery/replay mismatch ($FIRST_MATCHES/$SECOND_MATCHES)" >&2
  exit 1
fi
echo "ok: offset persisted across restart"
echo "otel_filelog contract test passed."
