//! Domain representation of observation records.

use chrono::{DateTime, Utc};
use std::sync::Arc;

/// Structured representation of an individual observation event.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ObservationRecord {
    #[serde(serialize_with = "ser_millis")]
    pub timestamp: DateTime<Utc>, // when observed (RFC3339, millisecond precision)
    pub schema_version: u32,       // constant 1
    pub observation_id: String,    // 32 lowercase hex chars, deterministic
    pub snapshot_id: String,       // ULID of the producing snapshot
    pub source_instance: Arc<str>, // config router.instance
    pub source_type: &'static str, // "vyos_dhcp" | "vyos_neighbor" | etc.
    pub kind: &'static str,        // "lease" | "neighbor" | "topology" | "address_change" | "event"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<&'static str>, // REQ §10.1 vocabulary, for kind="event"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ip_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mac_address: Option<String>, // normalized lowercase aa:bb:cc:dd:ee:ff
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network_segment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(serialize_with = "ser_millis")]
    pub valid_from: DateTime<Utc>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "ser_millis_opt"
    )]
    pub valid_until: Option<DateTime<Utc>>,
    pub confidence: String, // "authoritative"|"strong"|"supporting"|"weak"
    pub attributes: serde_json::Map<String, serde_json::Value>, // bounded source-specific fields
}

/// Serializes a timestamp as RFC3339 with fixed millisecond precision, so every
/// record has uniform granularity. OpenTelemetry / ClickHouse ingest expects
/// millisecond resolution; chrono's default emits variable sub-second digits
/// (seconds when zero, nanos when present), which is inconsistent across records.
fn ser_millis<S>(ts: &DateTime<Utc>, s: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    s.serialize_str(&ts.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

/// `ser_millis` for the optional `valid_until`. Only called when `Some` (the
/// field is skipped when `None`).
fn ser_millis_opt<S>(ts: &Option<DateTime<Utc>>, s: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    match ts {
        Some(t) => ser_millis(t, s),
        None => s.serialize_none(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn record_with(ts: DateTime<Utc>) -> ObservationRecord {
        ObservationRecord {
            timestamp: ts,
            schema_version: 1,
            observation_id: "a".repeat(32),
            snapshot_id: "01ARZ".to_string(),
            source_instance: Arc::from("gw"),
            source_type: "vyos_dhcp",
            kind: "lease",
            event: None,
            ip_address: None,
            mac_address: None,
            hostname: None,
            interface: None,
            network_segment: None,
            pool: None,
            state: None,
            valid_from: ts,
            valid_until: Some(ts),
            confidence: "authoritative".to_string(),
            attributes: serde_json::Map::new(),
        }
    }

    /// A fully-populated record locking the entire v1 schema shape (every field
    /// present) for the golden byte-compare test.
    fn golden_record() -> ObservationRecord {
        let ts = Utc.timestamp_opt(1_752_278_483, 456_000_000).unwrap();
        let mut attributes = serde_json::Map::new();
        attributes.insert("lease_seconds".to_string(), serde_json::json!(43200));
        attributes.insert("origin".to_string(), serde_json::json!("dynamic"));
        ObservationRecord {
            timestamp: ts,
            schema_version: 1,
            observation_id: "0123456789abcdef0123456789abcdef".to_string(),
            snapshot_id: "01ARZ3NDEKTSV4RRFFQ69G5FAV".to_string(),
            source_instance: Arc::from("gateway-1"),
            source_type: "vyos_dhcp",
            kind: "lease",
            event: Some("dhcp_lease_started"),
            ip_address: Some("192.168.1.100".to_string()),
            mac_address: Some("aa:bb:cc:dd:ee:01".to_string()),
            hostname: Some("laptop-1".to_string()),
            interface: Some("eth1".to_string()),
            network_segment: Some("LAN".to_string()),
            pool: Some("LAN".to_string()),
            state: Some("active".to_string()),
            valid_from: ts,
            valid_until: Some(Utc.timestamp_opt(1_752_321_683, 456_000_000).unwrap()),
            confidence: "authoritative".to_string(),
            attributes,
        }
    }

    #[test]
    fn test_record_v1_matches_golden_schema() {
        // REQ §18.4 schema-compatibility gate: byte-compare the serialized record
        // against the committed golden. A field rename/reorder/type change breaks
        // this, forcing a deliberate golden bump (and a schema_version bump) so
        // downstream ClickHouse/OTel consumers never silently drift.
        let golden = include_str!("../../tests/fixtures/schema/record_v1.json");
        let actual = serde_json::to_string_pretty(&golden_record()).unwrap();
        assert_eq!(
            actual,
            golden.trim_end(),
            "serialized record drifted from tests/fixtures/schema/record_v1.json; \
             if intentional, bump schema_version and regenerate the golden"
        );
    }

    #[test]
    fn test_timestamps_serialize_with_millisecond_precision() {
        // A timestamp with nanosecond precision and one with zero sub-seconds
        // must both render exactly 3 fractional digits.
        let nanos = Utc.timestamp_opt(1_752_278_483, 456_789_123).unwrap();
        let json = serde_json::to_string(&record_with(nanos)).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["timestamp"], "2025-07-12T00:01:23.456Z");
        assert_eq!(v["valid_from"], "2025-07-12T00:01:23.456Z");
        assert_eq!(v["valid_until"], "2025-07-12T00:01:23.456Z");

        let whole = Utc.timestamp_opt(1_752_278_483, 0).unwrap();
        let json = serde_json::to_string(&record_with(whole)).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["timestamp"], "2025-07-12T00:01:23.000Z");
    }
}
