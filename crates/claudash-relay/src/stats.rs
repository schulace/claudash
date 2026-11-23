//! Process and host metrics (design §7b), sent in `Heartbeat.stats` with the
//! names in [`claudash_proto::ingest::stats`].
//!
//! - [`TreeSampler`]: a wrapped process plus all its descendants (found by
//!   parent pid on every sample, so new workers count), summed: RSS and its
//!   peak, CPU in cores, disk bytes per second, process count.
//! - [`HostSampler`]: machine-wide memory and CPU, for the daemon.
//! - GPU through NVML when the driver library is present (cargo feature
//!   `nvml`, loaded at runtime): device utilization and memory, and the
//!   tree's GPU memory where the driver reports it.

use claudash_proto::MetricName;
use claudash_proto::ingest::Value;
use claudash_proto::ingest::stats as names;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Instant;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

pub type Stats = BTreeMap<MetricName, Value>;

fn put(out: &mut Stats, name: &str, v: f64) {
    if let Ok(n) = MetricName::new(name) {
        out.insert(n, Value::from_f64(v));
    }
}

#[cfg(feature = "nvml")]
mod gpu {
    use super::{Stats, put};
    use claudash_proto::ingest::stats as names;
    use nvml_wrapper::Nvml;
    use nvml_wrapper::enums::device::UsedGpuMemory;
    use std::collections::HashSet;
    use std::sync::OnceLock;

    pub type Handle = Nvml;

    /// NVML, initialized once per process. `None` (logged once at debug)
    /// if the driver library is missing or init fails.
    pub fn handle() -> Option<&'static Nvml> {
        static NVML: OnceLock<Option<Nvml>> = OnceLock::new();
        NVML.get_or_init(|| match Nvml::init() {
            Ok(n) => Some(n),
            Err(e) => {
                tracing::debug!("no GPU stats: NVML unavailable ({e})");
                None
            }
        })
        .as_ref()
    }

    /// Device-wide `gpu.<i>.*`, and `gpu.proc_mem_bytes` for `pids` when
    /// the driver reports per-process memory (not under Windows WDDM).
    pub fn sample(nvml: Option<&Nvml>, pids: Option<&HashSet<u32>>, out: &mut Stats) {
        let Some(nvml) = nvml else { return };
        let Ok(n) = nvml.device_count() else { return };
        let mut proc_mem: Option<u64> = None;
        for i in 0..n {
            let Ok(dev) = nvml.device_by_index(i) else { continue };
            if let Ok(u) = dev.utilization_rates() {
                put(out, &format!("{}.{i}.util", names::GPU_PREFIX), u.gpu as f64 / 100.0);
            }
            if let Ok(m) = dev.memory_info() {
                put(out, &format!("{}.{i}.mem_used_bytes", names::GPU_PREFIX), m.used as f64);
                put(out, &format!("{}.{i}.mem_total_bytes", names::GPU_PREFIX), m.total as f64);
            }
            let Some(pids) = pids else { continue };
            let procs = dev.running_compute_processes().into_iter().chain(dev.running_graphics_processes()).flatten();
            for p in procs {
                if pids.contains(&p.pid)
                    && let UsedGpuMemory::Used(b) = p.used_gpu_memory
                {
                    *proc_mem.get_or_insert(0) += b;
                }
            }
        }
        if let Some(b) = proc_mem {
            put(out, names::GPU_PROC_MEM_BYTES, b as f64);
        }
    }
}

#[cfg(not(feature = "nvml"))]
mod gpu {
    use super::Stats;
    use std::collections::HashSet;

    /// Without the `nvml` feature there is never a GPU handle.
    pub enum Handle {}

    pub fn handle() -> Option<&'static Handle> {
        None
    }

    pub fn sample(_: Option<&Handle>, _: Option<&HashSet<u32>>, _: &mut Stats) {}
}

pub use gpu::Handle as GpuHandle;

/// The process-wide NVML handle, if there is one.
pub fn gpu_handle() -> Option<&'static GpuHandle> {
    gpu::handle()
}

/// GPU stats into `out` (nothing without NVML).
pub fn gpu_stats(nvml: Option<&GpuHandle>, pids: Option<&HashSet<u32>>, out: &mut Stats) {
    gpu::sample(nvml, pids, out)
}

/// Samples a process tree.
pub struct TreeSampler {
    sys: System,
    root: Pid,
    /// Cumulative (read, written) bytes per pid at the last sample.
    io: HashMap<Pid, (u64, u64)>,
    last: Option<Instant>,
    peak: u64,
    gpu: Option<&'static GpuHandle>,
}

impl TreeSampler {
    pub fn new(root_pid: u32) -> Self {
        Self::with_gpu(root_pid, gpu_handle())
    }

    pub fn with_gpu(root_pid: u32, gpu: Option<&'static GpuHandle>) -> Self {
        Self { sys: System::new(), root: Pid::from_u32(root_pid), io: HashMap::new(), last: None, peak: 0, gpu }
    }

    /// The root and its descendants that are alive now.
    fn tree(&mut self) -> Vec<Pid> {
        self.sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
        if self.sys.process(self.root).is_none() {
            return Vec::new();
        }
        let mut children: HashMap<Pid, Vec<Pid>> = HashMap::new();
        for (pid, p) in self.sys.processes() {
            if let Some(parent) = p.parent()
                && parent != *pid
            {
                children.entry(parent).or_default().push(*pid);
            }
        }
        let mut tree = vec![self.root];
        let mut seen: HashSet<Pid> = tree.iter().copied().collect();
        let mut i = 0;
        while i < tree.len() {
            if let Some(kids) = children.get(&tree[i]) {
                for k in kids {
                    if seen.insert(*k) {
                        tree.push(*k);
                    }
                }
            }
            i += 1;
        }
        tree
    }

    /// One sample. Empty once the root has exited. CPU and disk rates need
    /// a previous sample, so the first one leaves them out.
    pub fn sample(&mut self) -> Stats {
        let mut out = Stats::new();
        let tree = self.tree();
        if tree.is_empty() {
            return out;
        }
        let kind = ProcessRefreshKind::nothing().with_memory().with_cpu().with_disk_usage();
        self.sys.refresh_processes_specifics(ProcessesToUpdate::Some(&tree), false, kind);
        let now = Instant::now();
        let first = self.last.is_none();
        let secs = self.last.map(|t| now.duration_since(t).as_secs_f64()).unwrap_or(0.0);
        let (mut rss, mut cpu, mut read, mut written, mut count) = (0u64, 0f64, 0u64, 0u64, 0u64);
        let mut io = HashMap::new();
        for pid in &tree {
            let Some(p) = self.sys.process(*pid) else { continue };
            count += 1;
            rss += p.memory();
            cpu += p.cpu_usage() as f64 / 100.0;
            let d = p.disk_usage();
            let (r0, w0) = self.io.get(pid).copied().unwrap_or((0, 0));
            read += d.total_read_bytes.saturating_sub(r0);
            written += d.total_written_bytes.saturating_sub(w0);
            io.insert(*pid, (d.total_read_bytes, d.total_written_bytes));
        }
        self.io = io;
        self.last = Some(now);
        self.peak = self.peak.max(rss);
        put(&mut out, names::PROC_RSS_BYTES, rss as f64);
        put(&mut out, names::PROC_RSS_PEAK_BYTES, self.peak as f64);
        put(&mut out, names::PROC_COUNT, count as f64);
        if !first && secs > 0.0 {
            put(&mut out, names::PROC_CPU_CORES, cpu);
            put(&mut out, names::PROC_READ_BYTES_PER_S, read as f64 / secs);
            put(&mut out, names::PROC_WRITE_BYTES_PER_S, written as f64 / secs);
        }
        let pids: HashSet<u32> = tree.iter().map(|p| p.as_u32()).collect();
        gpu_stats(self.gpu, Some(&pids), &mut out);
        out
    }
}

/// Machine-wide stats for the daemon.
pub struct HostSampler {
    sys: System,
    primed: bool,
    gpu: Option<&'static GpuHandle>,
}

impl Default for HostSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl HostSampler {
    pub fn new() -> Self {
        Self { sys: System::new(), primed: false, gpu: gpu_handle() }
    }

    /// `host.*` and device-wide `gpu.*`. CPU use needs a previous sample.
    pub fn sample(&mut self) -> Stats {
        let mut out = Stats::new();
        self.sys.refresh_memory();
        self.sys.refresh_cpu_usage();
        put(&mut out, names::HOST_MEM_USED_BYTES, self.sys.used_memory() as f64);
        put(&mut out, names::HOST_MEM_TOTAL_BYTES, self.sys.total_memory() as f64);
        let cores = self.sys.cpus().len() as f64;
        put(&mut out, names::HOST_CPU_CORES_TOTAL, cores);
        if self.primed {
            put(&mut out, names::HOST_CPU_CORES, self.sys.global_cpu_usage() as f64 / 100.0 * cores);
        }
        self.primed = true;
        gpu_stats(self.gpu, None, &mut out);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn get(s: &Stats, k: &str) -> Option<f64> {
        s.get(&MetricName::new(k).unwrap()).map(|v| v.as_f64())
    }

    #[test]
    fn samples_this_process_cheaply() {
        let mut s = TreeSampler::with_gpu(std::process::id(), None);
        let first = s.sample();
        assert!(get(&first, names::PROC_RSS_BYTES).unwrap() > 1e6);
        assert!(get(&first, names::PROC_COUNT).unwrap() >= 1.0);
        assert_eq!(get(&first, names::PROC_CPU_CORES), None, "no CPU baseline on the first sample");
        let burn = Instant::now();
        let mut x = 0u64;
        while burn.elapsed() < Duration::from_millis(200) {
            x = x.wrapping_mul(31).wrapping_add(7);
        }
        std::hint::black_box(x);
        let t = Instant::now();
        let n = 5;
        let mut last = Stats::new();
        for _ in 0..n {
            last = s.sample();
        }
        eprintln!("tree sample cost: {:?} per sample", t.elapsed() / n);
        assert!(get(&last, names::PROC_CPU_CORES).is_some());
        assert!(get(&last, names::PROC_READ_BYTES_PER_S).is_some());
        assert!(get(&last, names::PROC_RSS_PEAK_BYTES).unwrap() >= get(&last, names::PROC_RSS_BYTES).unwrap());
    }

    #[test]
    fn gone_process_gives_nothing() {
        let mut c = std::process::Command::new(std::env::current_exe().unwrap());
        c.arg("--list").stdout(std::process::Stdio::null());
        let mut child = c.spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        assert!(TreeSampler::with_gpu(pid, None).sample().is_empty());
    }

    #[test]
    fn host_stats() {
        let mut h = HostSampler { gpu: None, ..HostSampler::new() };
        let a = h.sample();
        assert!(get(&a, names::HOST_MEM_TOTAL_BYTES).unwrap() > 0.0);
        assert!(get(&a, names::HOST_CPU_CORES_TOTAL).unwrap() >= 1.0);
        assert_eq!(get(&a, names::HOST_CPU_CORES), None);
        std::thread::sleep(Duration::from_millis(250));
        assert!(get(&h.sample(), names::HOST_CPU_CORES).is_some());
    }

    #[test]
    fn without_nvml_no_gpu_stats() {
        let mut out = Stats::new();
        gpu_stats(None, Some(&HashSet::from([1])), &mut out);
        assert!(out.is_empty());
        assert!(TreeSampler::with_gpu(std::process::id(), None).sample().keys().all(|k| !k.as_str().starts_with("gpu")));
    }

    /// Prints what NVML reports here (nothing to assert: machines differ).
    #[test]
    fn nvml_report() {
        let mut out = Stats::new();
        let pids = HashSet::from([std::process::id()]);
        gpu_stats(gpu_handle(), Some(&pids), &mut out);
        eprintln!("NVML available: {}; gpu stats: {out:?}", gpu_handle().is_some());
        #[cfg(feature = "nvml")]
        if let Some(n) = gpu_handle() {
            use nvml_wrapper::enums::device::UsedGpuMemory;
            for i in 0..n.device_count().unwrap_or(0) {
                let Ok(d) = n.device_by_index(i) else { continue };
                let procs: Vec<_> = d.running_compute_processes().into_iter().chain(d.running_graphics_processes()).flatten().collect();
                let used = procs.iter().filter(|p| matches!(p.used_gpu_memory, UsedGpuMemory::Used(_))).count();
                eprintln!("gpu {i}: {} processes on the GPU, {used} with per-process memory reported", procs.len());
            }
        }
    }
}
