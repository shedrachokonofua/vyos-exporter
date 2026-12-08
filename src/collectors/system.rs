//! System collector — memory, load, uptime, and configured filesystem usage.
//!
//! Metrics only. Filesystems are enumerated from configuration (no
//! auto-detection); each configured mount path is queried via the per-call
//! `statvfs` op. Follows the cached-snapshot render pattern (see `conntrack.rs`).

use async_trait::async_trait;
use std::sync::Arc;
use std::time::Duration;

use prometheus_client::collector::Collector as PromCollector;
use prometheus_client::encoding::{DescriptorEncoder, EncodeLabelSet, EncodeMetric};
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;

use super::{Collector, CollectorCtx, CollectorError, CycleReport, ObservationPolicy};
use crate::domain::snapshot::SnapshotMeta;
use crate::outputs::prometheus::CachedSnapshot;
use crate::sources::operations;

/// Label for memory state.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct MemLabel {
    state: &'static str,
}

/// Label for load-average window.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct LoadLabel {
    window: &'static str,
}

/// Label for filesystem usage.
#[derive(Clone, Hash, PartialEq, Eq, EncodeLabelSet, Debug)]
struct FsLabel {
    filesystem: String,
    state: &'static str,
}

/// Parsed system snapshot rendered on scrape.
#[derive(Debug, Clone, Default)]
struct SystemData {
    /// (state, bytes) for total|available|free|buffers|cached
    memory: Vec<(&'static str, u64)>,
    /// (window, value) for 1m|5m|15m
    load: Vec<(&'static str, f64)>,
    uptime_seconds: Option<f64>,
    /// (mount, state, bytes) for size|free|available
    filesystems: Vec<(String, &'static str, u64)>,
}

/// System collector with configured filesystem list and cached snapshot.
pub struct SystemCollector {
    cache: Arc<CachedSnapshot<SystemData>>,
    filesystems: Vec<String>,
    interval: Duration,
    timeout: Duration,
}

impl SystemCollector {
    /// Creates a new collector over the configured filesystem mount paths.
    pub fn new(
        interval: Duration,
        timeout: Duration,
        filesystems: Vec<String>,
    ) -> (Self, SystemRender) {
        let cache = Arc::new(CachedSnapshot::new());
        (
            Self {
                cache: cache.clone(),
                filesystems,
                interval,
                timeout,
            },
            SystemRender {
                cache,
                max_age: interval * 3,
            },
        )
    }
}

/// Scrape-time renderer registered as a Prometheus collector.
#[derive(Debug)]
pub struct SystemRender {
    cache: Arc<CachedSnapshot<SystemData>>,
    max_age: Duration,
}

impl PromCollector for SystemRender {
    fn encode(&self, mut encoder: DescriptorEncoder) -> Result<(), std::fmt::Error> {
        let Some(snap) = self.cache.load_fresh(self.max_age) else {
            return Ok(());
        };
        let data = &snap.1;

        if !data.memory.is_empty() {
            let fam = Family::<MemLabel, Gauge>::default();
            for (state, bytes) in &data.memory {
                fam.get_or_create(&MemLabel { state }).set(*bytes as i64);
            }
            let m = encoder.encode_descriptor(
                "vyos_memory_bytes",
                "System memory by state in bytes",
                None,
                fam.metric_type(),
            )?;
            fam.encode(m)?;
        }

        if !data.load.is_empty() {
            let fam = Family::<LoadLabel, Gauge<f64, std::sync::atomic::AtomicU64>>::default();
            for (window, val) in &data.load {
                fam.get_or_create(&LoadLabel { window }).set(*val);
            }
            let m = encoder.encode_descriptor(
                "vyos_load_average",
                "System load average by window",
                None,
                fam.metric_type(),
            )?;
            fam.encode(m)?;
        }

        if let Some(uptime) = data.uptime_seconds {
            let g = Gauge::<f64, std::sync::atomic::AtomicU64>::default();
            g.set(uptime);
            let m = encoder.encode_descriptor(
                "vyos_uptime_seconds",
                "System uptime in seconds",
                None,
                g.metric_type(),
            )?;
            g.encode(m)?;
        }

        if !data.filesystems.is_empty() {
            let fam = Family::<FsLabel, Gauge>::default();
            for (mount, state, bytes) in &data.filesystems {
                fam.get_or_create(&FsLabel {
                    filesystem: mount.clone(),
                    state,
                })
                .set(*bytes as i64);
            }
            let m = encoder.encode_descriptor(
                "vyos_filesystem_bytes",
                "Configured filesystem capacity by state in bytes",
                None,
                fam.metric_type(),
            )?;
            fam.encode(m)?;
        }

        Ok(())
    }
}

fn parse_meminfo(bytes: &[u8], out: &mut Vec<(&'static str, u64)>) -> Result<(), CollectorError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|e| CollectorError::Parse(format!("meminfo non-utf8: {e}")))?;
    // key -> state label
    let wanted: [(&str, &'static str); 5] = [
        ("MemTotal", "total"),
        ("MemAvailable", "available"),
        ("MemFree", "free"),
        ("Buffers", "buffers"),
        ("Cached", "cached"),
    ];
    for line in text.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        for (wkey, state) in &wanted {
            if key == *wkey {
                // value is in kB: "  312044 kB"
                let kb = rest
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse::<u64>().ok())
                    .ok_or_else(|| CollectorError::Parse(format!("meminfo bad value for {key}")))?;
                out.push((state, kb.saturating_mul(1024)));
            }
        }
    }
    if out.is_empty() {
        return Err(CollectorError::Parse(
            "meminfo contained none of the expected keys".to_string(),
        ));
    }
    Ok(())
}

fn parse_loadavg(bytes: &[u8], out: &mut Vec<(&'static str, f64)>) -> Result<(), CollectorError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|e| CollectorError::Parse(format!("loadavg non-utf8: {e}")))?;
    let mut fields = text.split_whitespace();
    for window in ["1m", "5m", "15m"] {
        let v = fields
            .next()
            .and_then(|s| s.parse::<f64>().ok())
            .ok_or_else(|| CollectorError::Parse(format!("loadavg missing {window} field")))?;
        out.push((window, v));
    }
    Ok(())
}

fn parse_uptime(bytes: &[u8]) -> Result<f64, CollectorError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|e| CollectorError::Parse(format!("uptime non-utf8: {e}")))?;
    text.split_whitespace()
        .next()
        .and_then(|s| s.parse::<f64>().ok())
        .ok_or_else(|| CollectorError::Parse("uptime missing first field".to_string()))
}

/// statvfs JSON fields we consume.
#[derive(serde::Deserialize)]
struct Statvfs {
    f_frsize: u64,
    f_blocks: u64,
    f_bfree: u64,
    f_bavail: u64,
}

fn parse_statvfs(
    bytes: &[u8],
    mount: &str,
    out: &mut Vec<(String, &'static str, u64)>,
) -> Result<(), CollectorError> {
    let s: Statvfs = serde_json::from_slice(bytes)
        .map_err(|e| CollectorError::Parse(format!("statvfs JSON for {mount}: {e}")))?;
    out.push((
        mount.to_string(),
        "size",
        s.f_frsize.saturating_mul(s.f_blocks),
    ));
    out.push((
        mount.to_string(),
        "free",
        s.f_frsize.saturating_mul(s.f_bfree),
    ));
    out.push((
        mount.to_string(),
        "available",
        s.f_frsize.saturating_mul(s.f_bavail),
    ));
    Ok(())
}

#[async_trait]
impl Collector for SystemCollector {
    fn name(&self) -> &'static str {
        "system"
    }

    fn interval(&self) -> Duration {
        self.interval
    }

    fn timeout(&self) -> Duration {
        self.timeout
    }

    fn source_type(&self) -> Option<&'static str> {
        None
    }

    fn observation_policy(&self) -> ObservationPolicy {
        ObservationPolicy::MetricsOnly
    }

    async fn run_cycle(
        &self,
        ctx: &CollectorCtx,
        _meta: &SnapshotMeta,
    ) -> Result<CycleReport, CollectorError> {
        let mut data = SystemData::default();

        let mem = ctx
            .runner
            .run(&operations::PROC_MEMINFO, self.timeout())
            .await?;
        parse_meminfo(&mem.bytes, &mut data.memory)?;

        let load = ctx
            .runner
            .run(&operations::PROC_LOADAVG, self.timeout())
            .await?;
        parse_loadavg(&load.bytes, &mut data.load)?;

        let up = ctx
            .runner
            .run(&operations::PROC_UPTIME, self.timeout())
            .await?;
        data.uptime_seconds = Some(parse_uptime(&up.bytes)?);

        // Configured filesystems only (no auto-detection). A single filesystem
        // that fails to stat is skipped rather than failing the whole cycle.
        for mount in &self.filesystems {
            let args = [mount.clone()];
            match ctx
                .runner
                .run_with_args(&operations::STATVFS, &args, self.timeout())
                .await
            {
                Ok(payload) => parse_statvfs(&payload.bytes, mount, &mut data.filesystems)?,
                Err(e) => {
                    tracing::debug!("statvfs failed for {mount}: {e}");
                }
            }
        }

        self.cache.store(data);
        Ok(CycleReport { records_emitted: 0 })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;
    use crate::outputs::prometheus::{SelfMetrics, render};
    use crate::outputs::state_store::StateStore;
    use crate::sources::fixtures::FixtureRunner;
    use prometheus_client::registry::Registry;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use ulid::Ulid;

    fn fixtures_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
    }

    fn make_ctx(runner: Arc<FixtureRunner>) -> (CollectorCtx, Registry) {
        let mut registry = Registry::default();
        let self_metrics = SelfMetrics::new(&mut registry);
        let ctx = CollectorCtx {
            runner,
            clock: Arc::new(FakeClock::new(chrono::Utc::now())),
            observations: None,
            state: Arc::new(StateStore::new(PathBuf::from(
                "/tmp/vyos-test-state-system",
            ))),
            self_metrics,
            instance: Arc::from("test-gw"),
        };
        (ctx, registry)
    }

    fn meta() -> SnapshotMeta {
        SnapshotMeta {
            snapshot_id: Ulid::generate(),
            collector: "system",
            source_type: "",
            source_instance: Arc::from("test-gw"),
            started_at: chrono::Utc::now(),
            submitted: Arc::new(AtomicBool::new(false)),
            status: crate::domain::snapshot::SnapshotStatus::Complete,
            error_class: None,
        }
    }

    #[tokio::test]
    async fn test_system_cycle_and_render() {
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        // Provide statvfs payload for the configured mount.
        runner.with_payload(
            "statvfs",
            br#"{"f_bsize":4096,"f_frsize":4096,"f_blocks":1000000,"f_bfree":400000,"f_bavail":350000,"f_files":0,"f_ffree":0,"f_favail":0}"#.to_vec(),
        );
        let (ctx, mut registry) = make_ctx(runner);
        let (collector, render_col) = SystemCollector::new(
            Duration::from_secs(30),
            Duration::from_secs(5),
            vec!["/config".to_string()],
        );
        registry.register_collector(Box::new(render_col));

        let hint = AtomicUsize::new(0);
        assert!(!render(&registry, &hint).contains("vyos_memory_bytes"));

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        let out = render(&registry, &hint);
        // MemTotal 4030128 kB * 1024 = 4126851072
        assert!(out.contains("vyos_memory_bytes{state=\"total\"} 4126851072"));
        assert!(out.contains("vyos_load_average{window=\"1m\"} 0.42"));
        assert!(out.contains("vyos_uptime_seconds 123456.78"));
        // size = 4096 * 1000000 = 4096000000
        assert!(
            out.contains("vyos_filesystem_bytes{filesystem=\"/config\",state=\"size\"} 4096000000")
        );
        assert!(out.contains(
            "vyos_filesystem_bytes{filesystem=\"/config\",state=\"available\"} 1433600000"
        ));
    }

    #[tokio::test]
    async fn test_system_malformed_meminfo_is_parse_error() {
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        runner.with_payload("proc_meminfo", b"garbage without keys\n".to_vec());
        let (ctx, _registry) = make_ctx(runner);
        let (collector, _render) =
            SystemCollector::new(Duration::from_secs(30), Duration::from_secs(5), vec![]);

        let err = collector.run_cycle(&ctx, &meta()).await.unwrap_err();
        assert!(matches!(err, CollectorError::Parse(_)));
    }

    #[tokio::test]
    async fn test_system_no_filesystems_configured() {
        let runner = Arc::new(FixtureRunner::new(fixtures_dir()));
        let (ctx, mut registry) = make_ctx(runner);
        let (collector, render_col) =
            SystemCollector::new(Duration::from_secs(30), Duration::from_secs(5), vec![]);
        registry.register_collector(Box::new(render_col));

        collector.run_cycle(&ctx, &meta()).await.unwrap();
        let hint = AtomicUsize::new(0);
        let out = render(&registry, &hint);
        assert!(out.contains("vyos_memory_bytes"));
        assert!(!out.contains("vyos_filesystem_bytes"));
    }
}
