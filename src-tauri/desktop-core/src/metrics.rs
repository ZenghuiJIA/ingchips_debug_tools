use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use sysinfo::{Pid, ProcessesToUpdate, System};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemMetrics {
    pub app_rss_mb: f64,
    pub daemon_rss_mb: f64,
    pub worker_rss_mb: f64,
    pub related_process_count: usize,
    pub total_rss_mb: f64,
    pub memory_budget_mb: f64,
    pub is_under_budget: bool,
    pub os_name: String,
    pub target_arch: String,
}

struct TrackedState {
    last_topology_scan: Option<Instant>,
    last_daemon_pid: Option<u32>,
    pids: Vec<Pid>,
}

pub struct MetricsCollector {
    sys: Mutex<System>,
    tracked: Mutex<TrackedState>,
}

impl Default for MetricsCollector {
    fn default() -> Self {
        Self::new()
    }
}

impl MetricsCollector {
    pub fn new() -> Self {
        Self {
            sys: Mutex::new(System::new()),
            tracked: Mutex::new(TrackedState {
                last_topology_scan: None,
                last_daemon_pid: None,
                pids: Vec::new(),
            }),
        }
    }

    pub fn collect(&self, daemon_pid: Option<u32>) -> SystemMetrics {
        let current_pid = Pid::from_u32(std::process::id());
        let mut sys = self.sys.lock().unwrap();
        let mut tracked = self.tracked.lock().unwrap();

        let needs_refresh = tracked
            .last_topology_scan
            .map_or(true, |t| t.elapsed() >= Duration::from_secs(15))
            || tracked.last_daemon_pid != daemon_pid
            || tracked.pids.is_empty();

        if needs_refresh {
            sys.refresh_processes(ProcessesToUpdate::All, true);
            let mut pids = vec![current_pid];
            if let Some(d_pid) = daemon_pid {
                pids.push(Pid::from_u32(d_pid));
            }
            tracked.pids = pids;
            tracked.last_daemon_pid = daemon_pid;
            tracked.last_topology_scan = Some(Instant::now());
        } else {
            sys.refresh_processes(ProcessesToUpdate::Some(&tracked.pids), true);
        }

        let app_mem = sys.process(current_pid).map(|p| p.memory()).unwrap_or(0);
        let daemon_mem = daemon_pid
            .and_then(|p| sys.process(Pid::from_u32(p)).map(|proc| proc.memory()))
            .unwrap_or(0);

        let app_rss_mb = (app_mem as f64) / (1024.0 * 1024.0);
        let daemon_rss_mb = (daemon_mem as f64) / (1024.0 * 1024.0);
        let total_rss_mb = app_rss_mb + daemon_rss_mb;

        SystemMetrics {
            app_rss_mb: (app_rss_mb * 10.0).round() / 10.0,
            daemon_rss_mb: (daemon_rss_mb * 10.0).round() / 10.0,
            worker_rss_mb: 0.0,
            related_process_count: tracked.pids.len(),
            total_rss_mb: (total_rss_mb * 10.0).round() / 10.0,
            memory_budget_mb: 100.0,
            is_under_budget: total_rss_mb < 100.0,
            os_name: std::env::consts::OS.to_string(),
            target_arch: std::env::consts::ARCH.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_positive_rss() {
        let collector = MetricsCollector::new();
        let m = collector.collect(None);
        assert!(m.app_rss_mb > 0.0);
        assert!(m.total_rss_mb >= m.app_rss_mb);
    }
}
