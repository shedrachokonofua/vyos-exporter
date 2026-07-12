# OTel filelog reference contract

> **Reference config owned by Aether.** The exporter writes sealed NDJSON files;
> the OTel Collector consumes them. This document is the contract between the
> two. Aether deploys and maintains this configuration; the repo ships it as a
> reference for verification (contract tests) and documentation.

## Receiver: `filelog/vyos_observations`

```yaml
receivers:
  filelog/vyos_observations:
    include:
      - /var/lib/vyos-exporter/observations/*.ndjson
    exclude:
      - /var/lib/vyos-exporter/observations/quarantine/*
      - /var/lib/vyos-exporter/observations/*.tmp
    storage: file_storage/vyos_observation_cursor
    start_at: beginning
    delete_after_read: true
    retry_on_failure:
      enabled: true
      max_elapsed_time: 0  # retry indefinitely
    # Feature gate required for delete_after_read on all platforms.
    # Set via command line: --feature-gates=+filelog.allowFileDeletion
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
    # The exporter caps encoded records at 256 KiB (including the trailing
    # newline), so entries are never split across filelog reads. The
    # max_log_size below provides headroom.
    max_log_size: 1MiB
```

## Storage extension: `file_storage/vyos_observation_cursor`

```yaml
extensions:
  file_storage/vyos_observation_cursor:
    directory: /var/lib/vyos-exporter/otel-storage
    timeout: 1s
    compaction:
      on_start: true
      on_rebound: true
```

## Pipeline

```yaml
service:
  extensions: [file_storage/vyos_observation_cursor]
  pipelines:
    logs/vyos_observations:
      receivers: [filelog/vyos_observations]
      exporters: [otlphttp/aether]
      # No processors — the exporter pre-formats records.
  telemetry:
    logs:
      level: info
```

## Exporter: `otlphttp/aether`

```yaml
exporters:
  otlphttp/aether:
    endpoint: http://aether-collector:4318
    sending_queue:
      enabled: true
      storage: file_storage/vyos_observation_cursor
    retry_on_failure:
      enabled: true
      max_elapsed_time: 0  # retry indefinitely
```

## Central Collector routing snippet

On the central (Aether) collector, the receiving pipeline routes
`log.source=vyos_observations` to the ClickHouse exporter:

```yaml
processors:
  batch/vyos_observations:
    send_batch_size: 10000
    send_batch_max_size: 20000
    timeout: 5s

  filter/vyos_observations:
    logs:
      log_record:
        - 'attributes["log.source"] != "vyos_observations"'

service:
  pipelines:
    logs/vyos_ingest:
      receivers: [otlphttp/vyos_exporters]
      processors: [filter/vyos_observations, batch/vyos_observations]
      exporters: [clickhouse/network_observations]
```

## Scope narrowing (deliberate)

Receiver *refusal*-retry and persistent-queue recovery through the central
Collector chain require the full Aether deployment and remain deployment-time
The repo's contract tests (planned in `tests/contract/otel_filelog.sh`, see
the implementation plan) will cover parsing, offset persistence, restart,
and delete-after-read — the repo-owned halves of REQ §18.3.