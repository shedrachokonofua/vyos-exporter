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

impl CollectorCtx {
    /// Persists a collector's baseline state, surfacing any write failure via a
    /// warning log and the `vyos_exporter_state_store_failures` metric instead of
    /// silently discarding it. A lost baseline corrupts the next cycle's
    /// transition derivation, so the failure must be observable.
    pub fn store_state<T: serde::Serialize>(
        &self,
        collector: &'static str,
        state: &crate::outputs::state_store::PrevState<T>,
    ) {
        if let Err(e) = self.state.store(collector, state) {
            tracing::warn!("collector {collector}: failed to persist state: {e}");
            self.self_metrics
                .state_store_failures
                .get_or_create(&crate::outputs::prometheus::CollectorLabels { collector })
                .inc();
        }
    }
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;
    use crate::outputs::prometheus::{CollectorLabels, render};
    use crate::outputs::state_store::PrevState;
    use crate::sources::fixtures::FixtureRunner;
    use prometheus_client::registry::Registry;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn test_store_state_failure_increments_metric() {
        // Point the state store at a path whose parent is a regular file, so
        // create_dir_all (and thus store) fails. The failure must surface as the
        // state_store_failures metric, not be silently swallowed.
        let tmp = tempfile::tempdir().unwrap();
        let blocker = tmp.path().join("not-a-dir");
        std::fs::write(&blocker, b"x").unwrap();
        let broken_state_dir = blocker.join("state");

        let mut registry = Registry::default();
        let self_metrics = SelfMetrics::new(&mut registry);
        let ctx = CollectorCtx {
            runner: Arc::new(FixtureRunner::new(
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures"),
            )),
            clock: Arc::new(FakeClock::new(chrono::Utc::now())),
            observations: None,
            state: Arc::new(StateStore::new(broken_state_dir)),
            self_metrics: self_metrics.clone(),
            instance: Arc::from("test"),
        };

        let state = PrevState {
            snapshot_id: "s".to_string(),
            completed_at: chrono::Utc::now(),
            status: crate::domain::snapshot::SnapshotStatus::Complete,
            data: 0u8,
        };
        ctx.store_state("dhcp", &state);

        // Metric registered and incremented for this collector.
        let hint = AtomicUsize::new(0);
        let out = render(&registry, &hint);
        assert!(
            out.contains("vyos_exporter_state_store_failures"),
            "metric absent:\n{out}"
        );
        let count = self_metrics
            .state_store_failures
            .get_or_create(&CollectorLabels { collector: "dhcp" })
            .get();
        assert_eq!(count, 1, "expected one recorded state-store failure");
    }
}
