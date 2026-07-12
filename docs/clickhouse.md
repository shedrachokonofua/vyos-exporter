# ClickHouse reference model

> **Reference DDL owned by Aether.** The repo ships this as the contract for
> how sealed NDJSON records are ingested and queried. Aether owns production
> DDL execution and schema migration.

## Logical tables (REQ §10.3)

### `network_observations` — all observation records

```sql
CREATE TABLE network_observations
(
    timestamp       DateTime64(3),  -- maps to NDJSON "timestamp" field
    ingested_at     DateTime64(3) DEFAULT now64(3),
    schema_version  UInt32,
    observation_id  String,
    snapshot_id     String,
    source_instance String,
    source_type     LowCardinality(String),
    kind            LowCardinality(String),
    event           LowCardinality(Nullable(String)),
    ip_address      Nullable(String),  -- IPv4 or IPv6; not typed (see note)
    mac_address     Nullable(String),
    hostname        Nullable(String),
    interface       LowCardinality(Nullable(String)),
    network_segment LowCardinality(Nullable(String)),
    pool            LowCardinality(Nullable(String)),
    state           LowCardinality(Nullable(String)),
    valid_from      DateTime64(3),
    valid_until     Nullable(DateTime64(3)),
    confidence      LowCardinality(String),
    attributes      String  -- JSON-encoded; query via JSONExtract functions
)
ENGINE = ReplacingMergeTree(ingested_at)
ORDER BY (source_type, observation_id);

> **Note on `ip_address`**: `String` is used instead of `IPv4`/`IPv6` because
> the exporter emits both IPv4 and IPv6 addresses (neighbors, connectivity).
> For typed queries, cast at read time: `toIPv4(ip_address)` /
> `toIPv6(ip_address)`.

> **Note on ingest**: NDJSON records carry a `timestamp` field (not
> `observed_at`). The DDL column is named `timestamp` to match. Observation
> records have no `collector` field (it appears only in control records). Use
> `input_format_skip_unknown_fields = 1` if routing both record types through
> the same INSERT.
```

> `ReplacingMergeTree` deduplicates by the ORDER BY key (`source_type, observation_id`)
> at merge time. Every query MUST use `FINAL` to see deduplicated results before
> merge.

### `network_snapshots` — control records

```sql
CREATE TABLE network_snapshots
(
    timestamp       DateTime64(3),
    schema_version  UInt32,
    ingested_at     DateTime64(3) DEFAULT now64(3),
    snapshot_id     String,
    source_instance String,
    source_type     LowCardinality(String),
    collector       LowCardinality(String),
    kind            LowCardinality(String),  -- always "snapshot_complete"
    started_at      DateTime64(3),
    completed_at    DateTime64(3),
    status          LowCardinality(String),
    record_count    UInt32,
    error_class     LowCardinality(Nullable(String)),
    source_revision Nullable(String),
    observation_id  String
)
ENGINE = ReplacingMergeTree(ingested_at)
ORDER BY (snapshot_id);
```

## Ingest

```bash
clickhouse-client --query \
  "INSERT INTO network_observations FORMAT JSONEachRow" \
  < /var/lib/vyos-exporter/observations/*.ndjson
```

Filter out the `snapshot_complete` control line before inserting into
`network_observations`; route it to `network_snapshots` instead. The exporter's
seal format guarantees the control record is the last line of each file.

## Replay idempotency

`observation_id` is deterministic (sha256 of identity+content fields). Inserting
the same sealed file twice produces identical `(source_type, observation_id)`
pairs, which `ReplacingMergeTree` deduplicates. Query with `FINAL`:

```sql
SELECT count() FROM network_observations FINAL;
```

## As-of query (point-in-time lookup)

Find the authoritative observation for a given IP at a specific time `T`,
applying the confidence precedence (REQ §11.1):

```sql
SELECT
    ip_address,
    mac_address,
    hostname,
    pool,
    state,
    valid_from,
    valid_until,
    confidence
FROM network_observations FINAL
WHERE ip_address = '192.168.1.100'
  AND valid_from <= toDateTime64('2026-07-10 12:00:00.000', 3)
  AND (valid_until IS NULL OR valid_until >= toDateTime64('2026-07-10 12:00:00.000', 3))
  AND kind != 'event'
ORDER BY
    multiIf(
        confidence = 'authoritative', 1,
        confidence = 'strong', 2,
        confidence = 'supporting', 3,
        confidence = 'weak', 4,
        5
    ),
    timestamp DESC
LIMIT 1;
```

The `multiIf` encodes the §11.1 precedence: authoritative > strong > supporting
> weak. Within the same confidence tier, the most recently observed record wins
(`timestamp DESC`).