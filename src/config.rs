//! Configuration parsing and validation

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub server: ServerConfig,
    pub router: RouterConfig,
    #[serde(default)]
    pub sources: SourcesConfig,
    #[serde(default)]
    pub observations: ObservationsConfig,
    #[serde(default)]
    pub collectors: CollectorsConfig,
}

impl Config {
    /// Post-process config after deserialization to derive defaults.
    /// Collector timeouts default to min(interval, 30s) when not explicitly set.
    pub fn post_process(&mut self) {
        let max_timeout = Duration::from_secs(30);

        // DHCP
        if self.collectors.dhcp.timeout == Duration::ZERO {
            self.collectors.dhcp.timeout = self.collectors.dhcp.interval.min(max_timeout);
        }

        // Neighbors
        if self.collectors.neighbors.timeout == Duration::ZERO {
            self.collectors.neighbors.timeout = self.collectors.neighbors.interval.min(max_timeout);
        }

        // Firewall
        if self.collectors.firewall.timeout == Duration::ZERO {
            self.collectors.firewall.timeout = self.collectors.firewall.interval.min(max_timeout);
        }

        // NAT
        if self.collectors.nat.timeout == Duration::ZERO {
            self.collectors.nat.timeout = self.collectors.nat.interval.min(max_timeout);
        }

        // Conntrack
        if self.collectors.conntrack.timeout == Duration::ZERO {
            self.collectors.conntrack.timeout = self.collectors.conntrack.interval.min(max_timeout);
        }

        // Connectivity
        if self.collectors.connectivity.timeout == Duration::ZERO {
            self.collectors.connectivity.timeout =
                self.collectors.connectivity.interval.min(max_timeout);
        }

        // Services
        if self.collectors.services.timeout == Duration::ZERO {
            self.collectors.services.timeout = self.collectors.services.interval.min(max_timeout);
        }

        // Time (NTP)
        if self.collectors.time.timeout == Duration::ZERO {
            self.collectors.time.timeout = self.collectors.time.interval.min(max_timeout);
        }

        // System
        if self.collectors.system.timeout == Duration::ZERO {
            self.collectors.system.timeout = self.collectors.system.interval.min(max_timeout);
        }

        // DNS
        if self.collectors.dns.timeout == Duration::ZERO {
            self.collectors.dns.timeout = self.collectors.dns.interval.min(max_timeout);
        }

        // Suricata
        if self.collectors.suricata.timeout == Duration::ZERO {
            self.collectors.suricata.timeout = self.collectors.suricata.interval.min(max_timeout);
        }

        // Router Info
        if self.collectors.router_info.timeout == Duration::ZERO {
            self.collectors.router_info.timeout =
                self.collectors.router_info.interval.min(max_timeout);
        }

        // LLDP
        if self.collectors.lldp.timeout == Duration::ZERO {
            self.collectors.lldp.timeout = self.collectors.lldp.interval.min(max_timeout);
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    #[serde(default = "default_shutdown_timeout", with = "awhile::serde")]
    pub shutdown_timeout: Duration,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            listen: default_listen(),
            shutdown_timeout: default_shutdown_timeout(),
        }
    }
}

fn default_listen() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 9342)
}

fn default_shutdown_timeout() -> Duration {
    Duration::from_secs(15)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouterConfig {
    pub instance: String,
    #[serde(default = "default_command_timeout", with = "awhile::serde")]
    pub command_timeout: Duration,
    #[serde(default = "default_max_concurrent_operations")]
    pub max_concurrent_operations: usize,
    pub state_directory: PathBuf,
}

fn default_command_timeout() -> Duration {
    Duration::from_secs(15)
}

fn default_max_concurrent_operations() -> usize {
    2
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourcesConfig {
    #[serde(default = "default_sudo_path")]
    pub sudo_path: PathBuf,
}

impl Default for SourcesConfig {
    fn default() -> Self {
        Self {
            sudo_path: default_sudo_path(),
        }
    }
}

fn default_sudo_path() -> PathBuf {
    PathBuf::from("/usr/bin/sudo")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservationsConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub directory: PathBuf,
    #[serde(default = "default_staging_suffix")]
    pub staging_suffix: String,
    #[serde(default = "default_sealed_suffix")]
    pub sealed_suffix: String,
    #[serde(default = "default_max_records_per_file")]
    pub max_records_per_file: usize,
    #[serde(default = "default_max_open_duration", with = "awhile::serde")]
    pub max_open_duration: Duration,
    #[serde(default = "default_emergency_max_age", with = "awhile::serde")]
    pub emergency_max_age: Duration,
    #[serde(default = "default_emergency_max_bytes")]
    pub emergency_max_bytes: u64,
}

impl Default for ObservationsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            directory: PathBuf::new(),
            staging_suffix: default_staging_suffix(),
            sealed_suffix: default_sealed_suffix(),
            max_records_per_file: default_max_records_per_file(),
            max_open_duration: default_max_open_duration(),
            emergency_max_age: default_emergency_max_age(),
            emergency_max_bytes: default_emergency_max_bytes(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_staging_suffix() -> String {
    ".tmp".to_string()
}

fn default_sealed_suffix() -> String {
    ".ndjson".to_string()
}

fn default_max_records_per_file() -> usize {
    5000
}

fn default_max_open_duration() -> Duration {
    Duration::from_secs(30)
}

fn default_emergency_max_age() -> Duration {
    Duration::from_secs(7 * 24 * 60 * 60)
}

fn default_emergency_max_bytes() -> u64 {
    256 * 1024 * 1024
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollectorsConfig {
    #[serde(default)]
    pub dhcp: DhcpCollectorConfig,
    #[serde(default)]
    pub neighbors: NeighborsCollectorConfig,
    #[serde(default)]
    pub firewall: FirewallCollectorConfig,
    #[serde(default)]
    pub nat: NatCollectorConfig,
    #[serde(default)]
    pub conntrack: ConntrackCollectorConfig,
    #[serde(default)]
    pub connectivity: ConnectivityCollectorConfig,
    #[serde(default)]
    pub services: ServicesCollectorConfig,
    #[serde(default)]
    pub time: TimeCollectorConfig,
    #[serde(default)]
    pub system: SystemCollectorConfig,
    #[serde(default)]
    pub dns: DnsCollectorConfig,
    #[serde(default)]
    pub suricata: SuricataCollectorConfig,
    #[serde(default)]
    pub router_info: RouterInfoCollectorConfig,
    #[serde(default)]
    pub lldp: LldpCollectorConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DhcpCollectorConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_dhcp_interval", with = "awhile::serde")]
    pub interval: Duration,
    #[serde(default, with = "awhile::serde")]
    pub timeout: Duration,
}

impl Default for DhcpCollectorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: default_dhcp_interval(),
            timeout: Duration::ZERO,
        }
    }
}

fn default_dhcp_interval() -> Duration {
    Duration::from_secs(300)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NeighborsCollectorConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_neighbors_interval", with = "awhile::serde")]
    pub interval: Duration,
    #[serde(default, with = "awhile::serde")]
    pub timeout: Duration,
}

impl Default for NeighborsCollectorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: default_neighbors_interval(),
            timeout: Duration::ZERO,
        }
    }
}

fn default_neighbors_interval() -> Duration {
    Duration::from_secs(60)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FirewallCollectorConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_firewall_interval", with = "awhile::serde")]
    pub interval: Duration,
    #[serde(default, with = "awhile::serde")]
    pub timeout: Duration,
}

impl Default for FirewallCollectorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: default_firewall_interval(),
            timeout: Duration::ZERO,
        }
    }
}

fn default_firewall_interval() -> Duration {
    Duration::from_secs(30)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NatCollectorConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_nat_interval", with = "awhile::serde")]
    pub interval: Duration,
    #[serde(default, with = "awhile::serde")]
    pub timeout: Duration,
}

impl Default for NatCollectorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: default_nat_interval(),
            timeout: Duration::ZERO,
        }
    }
}

fn default_nat_interval() -> Duration {
    Duration::from_secs(30)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConntrackCollectorConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_conntrack_interval", with = "awhile::serde")]
    pub interval: Duration,
    #[serde(default, with = "awhile::serde")]
    pub timeout: Duration,
}

impl Default for ConntrackCollectorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: default_conntrack_interval(),
            timeout: Duration::ZERO,
        }
    }
}

fn default_conntrack_interval() -> Duration {
    Duration::from_secs(30)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectivityCollectorConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_connectivity_interval", with = "awhile::serde")]
    pub interval: Duration,
    #[serde(default, with = "awhile::serde")]
    pub timeout: Duration,
    pub wan_interfaces: Vec<String>,
}

impl Default for ConnectivityCollectorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: default_connectivity_interval(),
            timeout: Duration::ZERO,
            wan_interfaces: Vec::new(),
        }
    }
}

fn default_connectivity_interval() -> Duration {
    Duration::from_secs(30)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServicesCollectorConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_services_interval", with = "awhile::serde")]
    pub interval: Duration,
    #[serde(default, with = "awhile::serde")]
    pub timeout: Duration,
    pub services: Vec<String>,
    #[serde(default)]
    pub optional_services: Vec<String>,
}

impl Default for ServicesCollectorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: default_services_interval(),
            timeout: Duration::ZERO,
            services: Vec::new(),
            optional_services: Vec::new(),
        }
    }
}

fn default_services_interval() -> Duration {
    Duration::from_secs(30)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimeCollectorConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_time_interval", with = "awhile::serde")]
    pub interval: Duration,
    #[serde(default, with = "awhile::serde")]
    pub timeout: Duration,
}

impl Default for TimeCollectorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: default_time_interval(),
            timeout: Duration::ZERO,
        }
    }
}

fn default_time_interval() -> Duration {
    Duration::from_secs(30)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SystemCollectorConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_system_interval", with = "awhile::serde")]
    pub interval: Duration,
    #[serde(default, with = "awhile::serde")]
    pub timeout: Duration,
    #[serde(default = "default_persistent_filesystems")]
    pub persistent_filesystems: Vec<String>,
}

impl Default for SystemCollectorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: default_system_interval(),
            timeout: Duration::ZERO,
            persistent_filesystems: default_persistent_filesystems(),
        }
    }
}

fn default_system_interval() -> Duration {
    Duration::from_secs(30)
}

fn default_persistent_filesystems() -> Vec<String> {
    vec!["/".to_string()]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DnsCollectorConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_dns_interval", with = "awhile::serde")]
    pub interval: Duration,
    #[serde(default, with = "awhile::serde")]
    pub timeout: Duration,
}

impl Default for DnsCollectorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: default_dns_interval(),
            timeout: Duration::ZERO,
        }
    }
}

fn default_dns_interval() -> Duration {
    Duration::from_secs(60)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuricataCollectorConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_suricata_interval", with = "awhile::serde")]
    pub interval: Duration,
    #[serde(default, with = "awhile::serde")]
    pub timeout: Duration,
    pub interface: String,
}

impl Default for SuricataCollectorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: default_suricata_interval(),
            timeout: Duration::ZERO,
            interface: String::new(),
        }
    }
}

fn default_suricata_interval() -> Duration {
    Duration::from_secs(30)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouterInfoCollectorConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_router_info_interval", with = "awhile::serde")]
    pub interval: Duration,
    #[serde(default, with = "awhile::serde")]
    pub timeout: Duration,
}

impl Default for RouterInfoCollectorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: default_router_info_interval(),
            timeout: Duration::ZERO,
        }
    }
}

fn default_router_info_interval() -> Duration {
    Duration::from_secs(300)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LldpCollectorConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_lldp_interval", with = "awhile::serde")]
    pub interval: Duration,
    #[serde(default, with = "awhile::serde")]
    pub timeout: Duration,
}

impl Default for LldpCollectorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interval: default_lldp_interval(),
            timeout: Duration::ZERO,
        }
    }
}

fn default_lldp_interval() -> Duration {
    Duration::from_secs(300)
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("Failed to read config file: {0}")]
    Io(#[from] std::io::Error),
    #[error("Failed to parse config: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("Configuration validation failed:\n{0}")]
    Validation(String),
}

impl ConfigError {
    pub fn class(&self) -> crate::error::ErrorClass {
        match self {
            Self::Io(err) => match err.kind() {
                std::io::ErrorKind::NotFound => crate::error::ErrorClass::SourceUnavailable,
                std::io::ErrorKind::PermissionDenied => crate::error::ErrorClass::Permission,
                _ => crate::error::ErrorClass::Io,
            },
            Self::Parse(_) => crate::error::ErrorClass::Parse,
            Self::Validation(_) => crate::error::ErrorClass::Internal,
        }
    }
}

pub fn load_config(path: &std::path::Path) -> Result<Config, ConfigError> {
    let contents = std::fs::read_to_string(path)?;
    let mut config: Config = toml::from_str(&contents)?;
    config.post_process();
    validate_config(&config)?;
    Ok(config)
}

/// Returns true if `ip` is a globally-routable (public) unicast address, i.e.
/// NOT loopback, private, link-local, or unique-local. Used to keep the metrics
/// listener off the WAN. Uses only stable std APIs.
fn is_global_unicast(ip: &std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            !(v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_documentation()
                // Carrier-grade NAT 100.64.0.0/10 (RFC 6598) — treat as internal.
                || (v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64))
        }
        std::net::IpAddr::V6(v6) => {
            // Unique-local fc00::/7 and link-local fe80::/10 are internal;
            // is_unique_local()/is_unicast_link_local() are unstable, so match
            // the prefixes directly.
            let seg0 = v6.segments()[0];
            !(v6.is_loopback()
                || v6.is_unspecified()
                || (seg0 & 0xfe00) == 0xfc00
                || (seg0 & 0xffc0) == 0xfe80)
        }
    }
}

pub fn validate_config(config: &Config) -> Result<(), ConfigError> {
    let mut errors = Vec::new();

    // Validate router.instance - must be ASCII alphanumeric with _.-
    if config.router.instance.is_empty() {
        errors.push("router.instance must not be empty".to_string());
    } else if !config
        .router
        .instance
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
    {
        errors.push("router.instance must contain only [A-Za-z0-9_.-]".to_string());
    }

    // Validate router.max_concurrent_operations
    if !(1..=8).contains(&config.router.max_concurrent_operations) {
        errors.push(format!(
            "router.max_concurrent_operations must be 1..=8, got {}",
            config.router.max_concurrent_operations
        ));
    }

    // Validate server.listen — the exporter must never be reachable from the
    // WAN. Reject the unspecified address (0.0.0.0/::) and any globally-routable
    // (public) address; only loopback or private/internal ranges are allowed.
    let listen_ip = config.server.listen.ip();
    if listen_ip.is_unspecified() {
        errors.push(
            "server.listen must be loopback or a specific internal address, not 0.0.0.0 or ::"
                .to_string(),
        );
    } else if is_global_unicast(&listen_ip) {
        errors.push(format!(
            "server.listen must be a loopback or private/internal address, not the \
             globally-routable {listen_ip} (the exporter must not be exposed on the WAN)"
        ));
    }

    // Validate observations - directory required when enabled
    if config.observations.enabled && config.observations.directory.as_os_str().is_empty() {
        errors.push("observations.directory is required when enabled".to_string());
    }

    // Validate suffixes
    if !config.observations.staging_suffix.starts_with('.') {
        errors.push("observations.staging_suffix must start with '.'".to_string());
    }
    if !config.observations.sealed_suffix.starts_with('.') {
        errors.push("observations.sealed_suffix must start with '.'".to_string());
    }
    let staging = &config.observations.staging_suffix;
    let sealed = &config.observations.sealed_suffix;
    // Suffix classification must be unambiguous: equal suffixes, or one being a
    // suffix of the other, would let a sealed file be quarantined as staging (or
    // vice versa) on the next startup. `ends_with` covers equality in both
    // directions, so a single symmetric check suffices.
    if staging.ends_with(sealed.as_str()) || sealed.ends_with(staging.as_str()) {
        errors.push(
            "observations.staging_suffix and sealed_suffix must not be suffixes of one another"
                .to_string(),
        );
    }

    // Validate max_records_per_file
    if !(1..=1_000_000).contains(&config.observations.max_records_per_file) {
        errors.push(format!(
            "observations.max_records_per_file must be 1..=1_000_000, got {}",
            config.observations.max_records_per_file
        ));
    }

    // Validate emergency_max_bytes
    if config.observations.emergency_max_bytes < 1024 * 1024 {
        errors.push(format!(
            "observations.emergency_max_bytes must be >= 1 MiB, got {}",
            config.observations.emergency_max_bytes
        ));
    }

    // Validate connectivity
    if config.collectors.connectivity.enabled
        && config.collectors.connectivity.wan_interfaces.is_empty()
    {
        errors.push("collectors.connectivity.wan_interfaces is required when enabled".to_string());
    }

    // Validate services
    if config.collectors.services.enabled && config.collectors.services.services.is_empty() {
        errors.push("collectors.services.services is required when enabled".to_string());
    }

    // Validate services and optional_services are disjoint
    let services_set: HashSet<_> = config.collectors.services.services.iter().collect();
    let optional_set: HashSet<_> = config
        .collectors
        .services
        .optional_services
        .iter()
        .collect();
    let overlap: Vec<_> = services_set.intersection(&optional_set).collect();
    if !overlap.is_empty() {
        errors.push(format!(
            "collectors.services.services and optional_services must be disjoint, found overlap: {overlap:?}"
        ));
    }

    // Validate suricata
    if config.collectors.suricata.enabled && config.collectors.suricata.interface.is_empty() {
        errors.push("collectors.suricata.interface is required when enabled".to_string());
    }

    // Validate intervals and timeouts
    let collectors_to_check: Vec<(&str, Duration, Duration)> = vec![
        (
            "dhcp",
            config.collectors.dhcp.interval,
            config.collectors.dhcp.timeout,
        ),
        (
            "neighbors",
            config.collectors.neighbors.interval,
            config.collectors.neighbors.timeout,
        ),
        (
            "firewall",
            config.collectors.firewall.interval,
            config.collectors.firewall.timeout,
        ),
        (
            "nat",
            config.collectors.nat.interval,
            config.collectors.nat.timeout,
        ),
        (
            "conntrack",
            config.collectors.conntrack.interval,
            config.collectors.conntrack.timeout,
        ),
        (
            "connectivity",
            config.collectors.connectivity.interval,
            config.collectors.connectivity.timeout,
        ),
        (
            "services",
            config.collectors.services.interval,
            config.collectors.services.timeout,
        ),
        (
            "time",
            config.collectors.time.interval,
            config.collectors.time.timeout,
        ),
        (
            "system",
            config.collectors.system.interval,
            config.collectors.system.timeout,
        ),
        (
            "dns",
            config.collectors.dns.interval,
            config.collectors.dns.timeout,
        ),
        (
            "suricata",
            config.collectors.suricata.interval,
            config.collectors.suricata.timeout,
        ),
        (
            "router_info",
            config.collectors.router_info.interval,
            config.collectors.router_info.timeout,
        ),
        (
            "lldp",
            config.collectors.lldp.interval,
            config.collectors.lldp.timeout,
        ),
    ];

    for (name, interval, timeout) in collectors_to_check {
        if interval < Duration::from_secs(1) {
            errors.push(format!("collectors.{name}.interval must be >= 1s"));
        }
        if interval > Duration::from_secs(86400) {
            errors.push(format!("collectors.{name}.interval must be <= 24h"));
        }
        if timeout > interval {
            errors.push(format!("collectors.{name}.timeout must be <= interval"));
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(ConfigError::Validation(errors.join("\n")))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    // A valid baseline config that satisfies all required fields.
    const VALID_CONFIG: &str = r#"
[router]
instance = "gateway-1"
state_directory = "/var/lib/vyos-exporter"

[observations]
directory = "/config/vyos-exporter/observations"

[collectors.services]
services = ["vyos-firewall.service"]

[collectors.connectivity]
wan_interfaces = ["eth0"]

[collectors.suricata]
interface = "eth0"
"#;

    #[test]
    fn durations_preserve_human_time_grammar() {
        for (text, expected) in [
            ("0", Duration::ZERO),
            ("1h 30m", Duration::from_secs(5_400)),
            ("1 000ms", Duration::from_secs(1)),
            ("2weeks", Duration::from_secs(1_209_600)),
            ("0.5d", Duration::from_secs(43_200)),
        ] {
            let raw = format!("{VALID_CONFIG}\n[server]\nshutdown_timeout = \"{text}\"\n");
            let config: Config = toml::from_str(&raw).unwrap();
            assert_eq!(config.server.shutdown_timeout, expected, "{text}");
        }
        for text in ["-1s", "0.0001h", "18446744073709551616s"] {
            let raw = format!("{VALID_CONFIG}\n[server]\nshutdown_timeout = \"{text}\"\n");
            assert!(toml::from_str::<Config>(&raw).is_err(), "{text}");
        }
    }

    #[test]
    fn test_valid_minimal_config() {
        let mut config: Config = toml::from_str(VALID_CONFIG).unwrap();
        config.post_process();
        validate_config(&config).unwrap();
    }

    #[test]
    fn test_invalid_instance_empty() {
        let mut raw = VALID_CONFIG.to_string();
        raw = raw.replace("gateway-1", "");
        let mut config: Config = toml::from_str(&raw).unwrap();
        config.post_process();
        let result = validate_config(&config);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("instance must not be empty")
        );
    }

    #[test]
    fn test_invalid_instance_charset() {
        let mut raw = VALID_CONFIG.to_string();
        raw = raw.replace("gateway-1", "gateway 1");
        let mut config: Config = toml::from_str(&raw).unwrap();
        config.post_process();
        let result = validate_config(&config);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("must contain only")
        );
    }

    #[test]
    fn test_invalid_instance_unicode() {
        let mut raw = VALID_CONFIG.to_string();
        raw = raw.replace("gateway-1", "gäteway");
        let mut config: Config = toml::from_str(&raw).unwrap();
        config.post_process();
        let result = validate_config(&config);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("must contain only")
        );
    }

    #[test]
    fn test_invalid_listen_unspecified() {
        let config_str = format!("[server]\nlisten = \"0.0.0.0:9342\"\n{VALID_CONFIG}");
        let mut config: Config = toml::from_str(&config_str).unwrap();
        config.post_process();
        let result = validate_config(&config);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("loopback or a specific")
        );
    }

    #[test]
    fn test_invalid_listen_public_ip() {
        // A globally-routable address must be rejected: the exporter must not be
        // exposed on the WAN.
        let config_str = format!("[server]\nlisten = \"8.8.8.8:9342\"\n{VALID_CONFIG}");
        let mut config: Config = toml::from_str(&config_str).unwrap();
        config.post_process();
        let err = validate_config(&config).unwrap_err().to_string();
        assert!(err.contains("globally-routable"), "got: {err}");
    }

    #[test]
    fn test_valid_listen_private_ip() {
        // A private/internal address is allowed.
        let config_str = format!("[server]\nlisten = \"10.0.0.5:9342\"\n{VALID_CONFIG}");
        let mut config: Config = toml::from_str(&config_str).unwrap();
        config.post_process();
        validate_config(&config).unwrap();
    }

    #[test]
    fn test_invalid_suffixes_same() {
        let config_str = r#"
[router]
instance = "gateway-1"
state_directory = "/var/lib/vyos-exporter"

[observations]
directory = "/config/vyos-exporter/observations"
staging_suffix = ".tmp"
sealed_suffix = ".tmp"

[collectors.services]
services = ["vyos-firewall.service"]

[collectors.connectivity]
wan_interfaces = ["eth0"]

[collectors.suricata]
interface = "eth0"
"#;
        let mut config: Config = toml::from_str(config_str).unwrap();
        config.post_process();
        let result = validate_config(&config);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("must not be suffixes of one another")
        );
    }

    #[test]
    fn test_invalid_suffixes_overlapping() {
        let config_str = r#"
[router]
instance = "gateway-1"
state_directory = "/var/lib/vyos-exporter"

[observations]
directory = "/config/vyos-exporter/observations"
staging_suffix = ".tmp"
sealed_suffix = ".stage.tmp"

[collectors.services]
services = ["vyos-firewall.service"]

[collectors.connectivity]
wan_interfaces = ["eth0"]

[collectors.suricata]
interface = "eth0"
"#;
        let mut config: Config = toml::from_str(config_str).unwrap();
        config.post_process();
        let result = validate_config(&config);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("must not be suffixes of one another")
        );
    }

    #[test]
    fn test_invalid_connectivity_no_interfaces() {
        let config_str = r#"
[router]
instance = "gateway-1"
state_directory = "/var/lib/vyos-exporter"

[observations]
directory = "/config/vyos-exporter/observations"

[collectors.connectivity]
enabled = true
wan_interfaces = []

[collectors.services]
services = ["vyos-firewall.service"]

[collectors.suricata]
interface = "eth0"
"#;
        let mut config: Config = toml::from_str(config_str).unwrap();
        config.post_process();
        let result = validate_config(&config);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("wan_interfaces is required")
        );
    }

    #[test]
    fn test_invalid_services_empty() {
        let config_str = r#"
[router]
instance = "gateway-1"
state_directory = "/var/lib/vyos-exporter"

[observations]
directory = "/config/vyos-exporter/observations"

[collectors.services]
services = []

[collectors.connectivity]
wan_interfaces = ["eth0"]

[collectors.suricata]
interface = "eth0"
"#;
        let mut config: Config = toml::from_str(config_str).unwrap();
        config.post_process();
        let result = validate_config(&config);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("services is required")
        );
    }

    #[test]
    fn test_invalid_services_overlap() {
        let config_str = r#"
[router]
instance = "gateway-1"
state_directory = "/var/lib/vyos-exporter"

[observations]
directory = "/config/vyos-exporter/observations"

[collectors.services]
services = ["vyos-firewall.service"]
optional_services = ["vyos-firewall.service"]

[collectors.connectivity]
wan_interfaces = ["eth0"]

[collectors.suricata]
interface = "eth0"
"#;
        let mut config: Config = toml::from_str(config_str).unwrap();
        config.post_process();
        let result = validate_config(&config);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("must be disjoint"));
    }

    #[test]
    fn test_invalid_suricata_no_interface() {
        let config_str = r#"
[router]
instance = "gateway-1"
state_directory = "/var/lib/vyos-exporter"

[observations]
directory = "/config/vyos-exporter/observations"

[collectors.suricata]
enabled = true
interface = ""

[collectors.services]
services = ["vyos-firewall.service"]

[collectors.connectivity]
wan_interfaces = ["eth0"]
"#;
        let mut config: Config = toml::from_str(config_str).unwrap();
        config.post_process();
        let result = validate_config(&config);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("interface is required")
        );
    }

    #[test]
    fn test_invalid_interval_too_short() {
        let config_str = r#"
[router]
instance = "gateway-1"
state_directory = "/var/lib/vyos-exporter"

[observations]
directory = "/config/vyos-exporter/observations"

[collectors.dhcp]
interval = "500ms"
timeout = "500ms"

[collectors.services]
services = ["vyos-firewall.service"]

[collectors.connectivity]
wan_interfaces = ["eth0"]

[collectors.suricata]
interface = "eth0"
"#;
        let mut config: Config = toml::from_str(config_str).unwrap();
        config.post_process();
        let result = validate_config(&config);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("interval must be >= 1s")
        );
    }

    #[test]
    fn test_invalid_timeout_greater_than_interval() {
        let config_str = r#"
[router]
instance = "gateway-1"
state_directory = "/var/lib/vyos-exporter"

[observations]
directory = "/config/vyos-exporter/observations"

[collectors.dhcp]
interval = "10s"
timeout = "30s"

[collectors.services]
services = ["vyos-firewall.service"]

[collectors.connectivity]
wan_interfaces = ["eth0"]

[collectors.suricata]
interface = "eth0"
"#;
        let mut config: Config = toml::from_str(config_str).unwrap();
        config.post_process();
        let result = validate_config(&config);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("timeout must be <= interval")
        );
    }

    #[test]
    fn test_unknown_field_rejected() {
        let config_str = r#"
[router]
instance = "gateway-1"
state_directory = "/var/lib/vyos-exporter"
unknown_field = "value"

[observations]
directory = "/config/vyos-exporter/observations"
"#;
        let result: Result<Config, _> = toml::from_str(config_str);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("unknown field"));
    }

    #[test]
    fn test_timeout_derives_from_interval() {
        let config_str = r#"
[router]
instance = "gateway-1"
state_directory = "/var/lib/vyos-exporter"

[observations]
directory = "/config/vyos-exporter/observations"

[collectors.dhcp]
interval = "10s"

[collectors.services]
services = ["vyos-firewall.service"]

[collectors.connectivity]
wan_interfaces = ["eth0"]

[collectors.suricata]
interface = "eth0"
"#;
        let mut config: Config = toml::from_str(config_str).unwrap();
        config.post_process();
        // Timeout should be min(10s, 30s) = 10s
        assert_eq!(config.collectors.dhcp.timeout, Duration::from_secs(10));
        validate_config(&config).unwrap();
    }

    #[test]
    fn test_observations_disabled_allows_empty_directory() {
        let config_str = r#"
[router]
instance = "gateway-1"
state_directory = "/var/lib/vyos-exporter"

[observations]
enabled = false

[collectors.services]
services = ["vyos-firewall.service"]

[collectors.connectivity]
wan_interfaces = ["eth0"]

[collectors.suricata]
interface = "eth0"
"#;
        let mut config: Config = toml::from_str(config_str).unwrap();
        config.post_process();
        validate_config(&config).unwrap();
    }
}
