//! Collector framework.

use async_trait::async_trait;
use std::sync::Arc;
use std::time::Duration;

use crate::clock::Clock;
use crate::domain::snapshot::SnapshotMeta;
use crate::error::ErrorClass;
use crate::outputs::observations::DeliveryHandle;
use crate::outputs::prometheus::SelfMetrics;
use crate::outputs::state_store::StateStore;
use crate::sources::SourceRunner;

pub mod connectivity;
pub mod conntrack;
pub mod dhcp;
pub mod dns;
pub mod firewall;
pub mod lldp;
pub mod nat;
pub mod neighbors;
pub mod ntp;
pub mod router_info;
pub mod services;
pub mod suricata;
pub mod system;

// Re-export collector types for main.rs construction.
pub use connectivity::ConnectivityCollector;
pub use conntrack::ConntrackCollector;
pub use dhcp::DhcpCollector;
pub use dns::DnsCollector;
pub use firewall::FirewallCollector;
pub use lldp::LldpCollector;
pub use nat::NatCollector;
pub use neighbors::NeighborsCollector;
pub use ntp::NtpCollector;
pub use router_info::RouterInfoCollector;
pub use services::ServicesCollector;
pub use suricata::SuricataCollector;
pub use system::SystemCollector;

/// Builds every enabled collector from config, registering each render
/// collector into `registry`. Shared by `main.rs` and the e2e harness so both
/// exercise the identical config-driven, `enabled`-gated wiring.
pub fn build_collectors(
    config: &crate::config::Config,
    registry: &mut prometheus_client::registry::Registry,
) -> Vec<Arc<dyn Collector>> {
    let mut collectors: Vec<Arc<dyn Collector>> = Vec::new();

    macro_rules! register {
        ($cfg:expr, $ctor:ident $(, $arg:expr)*) => {{
            let c = &$cfg;
            if c.enabled {
                let (col, r) = $ctor::new(c.interval, c.timeout $(, $arg)*);
                registry.register_collector(Box::new(r));
                collectors.push(Arc::new(col));
            }
        }};
    }

    register!(config.collectors.conntrack, ConntrackCollector);
    register!(config.collectors.nat, NatCollector);
    register!(
        config.collectors.system,
        SystemCollector,
        config.collectors.system.persistent_filesystems.clone()
    );
    register!(config.collectors.dns, DnsCollector);
    register!(config.collectors.router_info, RouterInfoCollector);
    register!(config.collectors.neighbors, NeighborsCollector);
    register!(config.collectors.firewall, FirewallCollector);
    register!(
        config.collectors.services,
        ServicesCollector,
        config.collectors.services.services.clone(),
        config.collectors.services.optional_services.clone()
    );
    register!(
        config.collectors.suricata,
        SuricataCollector,
        vec![config.collectors.suricata.interface.clone()]
    );
    register!(config.collectors.time, NtpCollector);
    register!(config.collectors.lldp, LldpCollector);
    register!(config.collectors.dhcp, DhcpCollector);
    register!(
        config.collectors.connectivity,
        ConnectivityCollector,
        config.collectors.connectivity.wan_interfaces.clone()
    );

    collectors
}

/// Shared context passed to every collector cycle.
#[derive(Clone)]
pub struct CollectorCtx {
    pub runner: Arc<dyn SourceRunner>,
    pub clock: Arc<dyn Clock>,
    pub observations: Option<DeliveryHandle>,
    pub state: Arc<StateStore>,
    pub self_metrics: SelfMetrics,
    pub instance: Arc<str>,
}

/// Defines when observation records are emitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObservationPolicy {
    /// Write observations every cycle regardless of state change.
    EveryCycle,
    /// Write observations only when changes are detected.
    OnEvents,
    /// Metrics only (never emit observation files).
    MetricsOnly,
}

/// Report returned by a successful collector cycle run.
#[derive(Debug, Clone)]
pub struct CycleReport {
    pub records_emitted: usize,
}

/// Errors occurring during collector execution.
#[derive(Debug, thiserror::Error)]
pub enum CollectorError {
    #[error("Source execution failed: {0}")]
    Source(#[from] crate::sources::SourceError),
    #[error("Parsing / validation failed: {0}")]
    Parse(String),
    #[error("Write to observation pipeline failed: {0}")]
    Write(#[from] crate::outputs::observations::WriteError),
    #[error("Version unsupported: {0}")]
    VersionUnsupported(String),
    #[error("Internal error: {0}")]
    Internal(String),
}

impl CollectorError {
    /// Maps the collector error to the bounded ErrorClass vocabulary.
    pub fn class(&self) -> ErrorClass {
        match self {
            Self::Source(err) => err.class(),
            Self::Parse(_) => ErrorClass::Parse,
            Self::Write(_) => ErrorClass::Io,
            Self::VersionUnsupported(_) => ErrorClass::VersionUnsupported,
            Self::Internal(_) => ErrorClass::Internal,
        }
    }
}

/// Trait implemented by all metric and event collectors.
#[async_trait]
pub trait Collector: Send + Sync + 'static {
    /// Returns the unique collector name.
    fn name(&self) -> &'static str;
    /// Returns the collection interval.
    fn interval(&self) -> Duration;
    /// Returns the execution timeout limit.
    fn timeout(&self) -> Duration;
    /// Returns the observation source type identifier, if any.
    fn source_type(&self) -> Option<&'static str>;
    /// Returns the observation output policy.
    fn observation_policy(&self) -> ObservationPolicy;
    /// Executes a single collection and parsing cycle.
    async fn run_cycle(
        &self,
        ctx: &CollectorCtx,
        meta: &SnapshotMeta,
    ) -> Result<CycleReport, CollectorError>;
}
