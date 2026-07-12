//! Domain representation of observation records.

use chrono::{DateTime, Utc};
use std::sync::Arc;

/// Structured representation of an individual observation event.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ObservationRecord {
    pub timestamp: DateTime<Utc>,  // when observed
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
    pub valid_from: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<DateTime<Utc>>,
    pub confidence: String, // "authoritative"|"strong"|"supporting"|"weak"
    pub attributes: serde_json::Map<String, serde_json::Value>, // bounded source-specific fields
}
