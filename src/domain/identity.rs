//! Observation identity derivation helpers.

use sha2::{Digest, Sha256};

/// Derives a deterministic, replay-safe 32-character hex `observation_id` from record components.
pub fn derive_observation_id(
    source_instance: &str,
    source_type: &str,
    kind: &str,
    snapshot_id: &str,
    identity_key: &str,
    content_key: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"1\0");
    hasher.update(source_instance.as_bytes());
    hasher.update(b"\0");
    hasher.update(source_type.as_bytes());
    hasher.update(b"\0");
    hasher.update(kind.as_bytes());
    hasher.update(b"\0");
    hasher.update(snapshot_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(identity_key.as_bytes());
    hasher.update(b"\0");
    hasher.update(content_key.as_bytes());

    let hash = hasher.finalize();
    let hex_str = hex::encode(hash);
    hex_str[..32].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_identity_derivation_deterministic() {
        let id1 = derive_observation_id("gw1", "vyos_dhcp", "lease", "01H", "192.168.1.1", "host1");
        let id2 = derive_observation_id("gw1", "vyos_dhcp", "lease", "01H", "192.168.1.1", "host1");
        assert_eq!(id1, id2);
        assert_eq!(id1.len(), 32);

        // Permuting fields should yield a different hash
        let id3 = derive_observation_id("gw2", "vyos_dhcp", "lease", "01H", "192.168.1.1", "host1");
        assert_ne!(id1, id3);
    }
}
