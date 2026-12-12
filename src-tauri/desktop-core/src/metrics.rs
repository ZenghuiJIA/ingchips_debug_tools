use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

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

pub struct MetricsCollector {
    sys: Mutex<System>,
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
        }
    }

    pub fn collect(&self, daemon_pid: Option<u32>) -> SystemMetrics {
        let current_pid = Pid::from_u32(std::process::id());
        let mut pids = Vec::with_capacity(2);
        pids.push(current_pid);
        if let Some(d_pid) = daemon_pid {
            pids.push(Pid::from_u32(d_pid));
        }

        let mut sys = self.sys.lock().unwrap();
        // Targeted memory-only refresh: never scans all OS processes (saves 5-12MB RSS & 30ms stalls)
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            true,
            ProcessRefreshKind::nothing().with_memory(),
        );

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
            related_process_count: pids.len(),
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
