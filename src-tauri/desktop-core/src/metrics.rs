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
        let mut sys = self.sys.lock().unwrap_or_else(|e| e.into_inner());
        // Include child processes (e.g. PyInstaller --onefile unpacked Python worker) when daemon is running.
        let mut related_count = 1usize;
        let app_mem: u64;
        let mut daemon_mem: u64 = 0;
        let mut worker_mem: u64 = 0;

        if let Some(d_pid) = daemon_pid {
            let d_pid_t = Pid::from_u32(d_pid);
            sys.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::nothing().with_memory(),
            );
            app_mem = sys.process(current_pid).map(|p| p.memory()).unwrap_or(0);
            if let Some(dp) = sys.process(d_pid_t) {
                daemon_mem = dp.memory();
                related_count += 1;
            }
            for (pid, proc_info) in sys.processes() {
                if *pid != d_pid_t && proc_info.parent() == Some(d_pid_t) {
                    worker_mem = worker_mem.saturating_add(proc_info.memory());
                    related_count += 1;
                }
            }
        } else {
            let pids = [current_pid];
            sys.refresh_processes_specifics(
                ProcessesToUpdate::Some(&pids),
                true,
                ProcessRefreshKind::nothing().with_memory(),
            );
            app_mem = sys.process(current_pid).map(|p| p.memory()).unwrap_or(0);
        }

        let app_rss_mb = (app_mem as f64) / (1024.0 * 1024.0);
        let daemon_rss_mb = (daemon_mem as f64) / (1024.0 * 1024.0);
        let worker_rss_mb = (worker_mem as f64) / (1024.0 * 1024.0);
        let total_rss_mb = app_rss_mb + daemon_rss_mb + worker_rss_mb;

        SystemMetrics {
            app_rss_mb: (app_rss_mb * 10.0).round() / 10.0,
            daemon_rss_mb: (daemon_rss_mb * 10.0).round() / 10.0,
            worker_rss_mb: (worker_rss_mb * 10.0).round() / 10.0,
            related_process_count: related_count,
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
