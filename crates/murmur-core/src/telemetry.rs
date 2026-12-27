use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::store::TelemetrySample;

const BYTES_PER_GIB: f64 = 1024.0 * 1024.0 * 1024.0;
const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;
const SECTOR_BYTES: u64 = 512;

#[derive(Debug, Clone)]
pub struct SysfsRoots {
    pub proc_root: PathBuf,
    pub sys_root: PathBuf,
}

impl Default for SysfsRoots {
    fn default() -> Self {
        Self {
            proc_root: PathBuf::from("/proc"),
            sys_root: PathBuf::from("/sys"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostProfile {
    pub hostname: String,
    pub cpu_model: String,
    pub cpu_cores: usize,
    pub drm_card_name: Option<String>,
    pub gpu_vendor: Option<String>,
    pub gpu_device: Option<String>,
    pub gpu_driver: Option<String>,
    pub total_ram_bytes: u64,
    pub vram_total_bytes: u64,
    pub gtt_total_bytes: u64,
    pub has_zfs: bool,
    pub is_laptop: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SensorKind {
    TemperatureC,
    PowerW,
    FanRpm,
    VoltageMv,
    FrequencyMhz,
    CurrentMa,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SensorReading {
    pub chip: String,
    pub label: String,
    pub kind: SensorKind,
    pub value: f64,
    pub unit: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatteryStatus {
    pub name: String,
    pub capacity_pct: Option<u8>,
    pub status: Option<String>,
    pub ac_online: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ZfsArcStats {
    pub size_bytes: u64,
    pub c_bytes: u64,
    pub c_max_bytes: u64,
    pub hits: u64,
    pub misses: u64,
    pub hit_ratio_pct: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HardwareSnapshot {
    pub ts_epoch: f64,
    pub cpu_busy_pct: f64,
    pub cpu_freq_mhz: Option<f64>,
    pub load_1m: f64,
    pub load_5m: f64,
    pub load_15m: f64,
    pub mem_total_bytes: u64,
    pub mem_available_bytes: u64,
    pub mem_free_bytes: u64,
    pub mem_used_bytes: u64,
    pub cached_bytes: u64,
    pub buffers_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
    pub gpu_busy_pct: Option<f64>,
    pub vram_total_bytes: u64,
    pub vram_used_bytes: u64,
    pub gtt_total_bytes: u64,
    pub gtt_used_bytes: u64,
    pub sclk_mhz: Option<f64>,
    pub gpu_power_w: Option<f64>,
    pub vddgfx_mv: Option<f64>,
    pub vddnb_mv: Option<f64>,
    pub gpu_temp_c: Option<f64>,
    pub cpu_temp_c: Option<f64>,
    pub ram_temp_c: Option<f64>,
    pub nvme_temp_c: Option<f64>,
    pub ambient_temp_c: Option<f64>,
    pub fans_rpm: Vec<(String, u32)>,
    pub max_fan_rpm: Option<u32>,
    pub disk_read_mb_s: f64,
    pub disk_write_mb_s: f64,
    pub net_rx_mb_s: f64,
    pub net_tx_mb_s: f64,
    pub zfs_arc: Option<ZfsArcStats>,
    pub battery: Option<BatteryStatus>,
    pub sensors: Vec<SensorReading>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct InferenceMetrics {
    pub ai_mem_gb: f64,
    pub strata_mem_gb: f64,
    pub ollama_mem_gb: f64,
    pub decode_tps: f64,
    pub prefill_tps: f64,
    pub strata_decode_tps: f64,
    pub ollama_decode_tps: f64,
    pub ms_per_tok: f64,
    pub mtp_accept_pct: f64,
    pub unsloth_online: bool,
    pub unsloth_latency_ms: f64,
    pub local_gguf_count: u32,
}

impl HardwareSnapshot {
    pub fn to_telemetry_sample(&self, inf: &InferenceMetrics) -> TelemetrySample {
        let total_mem_gb = self.mem_total_bytes as f64 / BYTES_PER_GIB;
        let free_mem_gb = self.mem_available_bytes as f64 / BYTES_PER_GIB;
        let used_mem_gb = self.mem_used_bytes as f64 / BYTES_PER_GIB;
        let system_mem_gb = (used_mem_gb - inf.ai_mem_gb).max(0.0);
        let power_w = self.gpu_power_w.unwrap_or(0.0);
        let energy_tok_per_w = if power_w > 0.0 && inf.decode_tps > 0.0 {
            inf.decode_tps / power_w
        } else {
            0.0
        };
        let zfs_arc_gb = self
            .zfs_arc
            .as_ref()
            .map(|z| z.size_bytes as f64 / BYTES_PER_GIB)
            .unwrap_or(0.0);

        TelemetrySample {
            ts: self.ts_epoch,
            total_mem_gb,
            ai_mem_gb: inf.ai_mem_gb,
            strata_mem_gb: inf.strata_mem_gb,
            ollama_mem_gb: inf.ollama_mem_gb,
            system_mem_gb,
            free_mem_gb,
            gtt_used_gb: self.gtt_used_bytes as f64 / BYTES_PER_GIB,
            vram_used_gb: self.vram_used_bytes as f64 / BYTES_PER_GIB,
            cached_gb: self.cached_bytes as f64 / BYTES_PER_GIB,
            swap_used_gb: self.swap_used_bytes as f64 / BYTES_PER_GIB,
            zfs_arc_gb,
            decode_tps: inf.decode_tps,
            prefill_tps: inf.prefill_tps,
            strata_decode_tps: inf.strata_decode_tps,
            ollama_decode_tps: inf.ollama_decode_tps,
            ms_per_tok: inf.ms_per_tok,
            mtp_accept_pct: inf.mtp_accept_pct,
            energy_tok_per_w,
            gpu_busy: self.gpu_busy_pct.unwrap_or(0.0),
            sclk_mhz: self.sclk_mhz.unwrap_or(0.0),
            power_w,
            vddgfx_mv: self.vddgfx_mv.unwrap_or(0.0),
            vddnb_mv: self.vddnb_mv.unwrap_or(0.0),
            gpu_temp: self.gpu_temp_c.unwrap_or(0.0),
            cpu_busy: self.cpu_busy_pct,
            cpu_freq_mhz: self.cpu_freq_mhz.unwrap_or(0.0),
            load_1m: self.load_1m,
            cpu_temp: self.cpu_temp_c.unwrap_or(0.0),
            ram_temp: self.ram_temp_c.unwrap_or(0.0),
            nvme_temp: self.nvme_temp_c.unwrap_or(0.0),
            ambient_temp: self.ambient_temp_c.unwrap_or(0.0),
            fan_rpm: self.max_fan_rpm.unwrap_or(0) as f64,
            disk_read_mb_s: self.disk_read_mb_s,
            disk_write_mb_s: self.disk_write_mb_s,
            net_rx_mb_s: self.net_rx_mb_s,
            net_tx_mb_s: self.net_tx_mb_s,
            unsloth_online: if inf.unsloth_online { 1.0 } else { 0.0 },
            unsloth_latency_ms: inf.unsloth_latency_ms,
            local_gguf_count: inf.local_gguf_count as f64,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct CpuTotals {
    total: u64,
    idle: u64,
}

#[derive(Debug, Clone, Copy, Default)]
struct DiskTotals {
    read_sectors: u64,
    write_sectors: u64,
}

#[derive(Debug, Clone, Copy, Default)]
struct NetTotals {
    rx_bytes: u64,
    tx_bytes: u64,
}

#[derive(Debug, Clone, Copy)]
struct PrevCounters {
    ts_epoch: f64,
    cpu: CpuTotals,
    disk: DiskTotals,
    net: NetTotals,
}

fn read_trimmed(path: &Path) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn read_u64(path: &Path) -> Option<u64> {
    read_trimmed(path)?.parse::<u64>().ok()
}

fn read_f64(path: &Path) -> Option<f64> {
    read_trimmed(path)?.parse::<f64>().ok()
}

fn is_drm_card_dir_name(name: &str) -> bool {
    name.strip_prefix("card")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

fn find_primary_drm_card(sys_root: &Path) -> Option<(String, PathBuf)> {
    let drm_dir = sys_root.join("class").join("drm");
    let Ok(entries) = fs::read_dir(drm_dir) else {
        return None;
    };
    let mut candidates: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_drm_card_dir_name(&name) {
            continue;
        }
        let dev = entry.path().join("device");
        if dev.join("gpu_busy_percent").is_file() || dev.join("mem_info_vram_total").is_file() {
            candidates.push((name, dev));
        }
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    candidates.into_iter().next()
}

fn parse_uevent_driver(device_dir: &Path) -> Option<String> {
    let raw = fs::read_to_string(device_dir.join("uevent")).ok()?;
    for line in raw.lines() {
        if let Some(driver) = line.strip_prefix("DRIVER=") {
            let trimmed = driver.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn read_cpu_model_and_cores(proc_root: &Path) -> (String, usize) {
    let cpu_model = fs::read_to_string(proc_root.join("cpuinfo"))
        .ok()
        .and_then(|raw| {
            raw.lines().find_map(|line| {
                let (k, v) = line.split_once(':')?;
                (k.trim() == "model name").then(|| v.trim().to_string())
            })
        })
        .unwrap_or_else(|| "Unknown CPU".to_string());

    let cores = fs::read_to_string(proc_root.join("stat"))
        .ok()
        .map(|raw| {
            raw.lines()
                .filter(|line| {
                    line.split_whitespace().next().is_some_and(|tok| {
                        tok.strip_prefix("cpu")
                            .is_some_and(|rest| {
                                !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
                            })
                    })
                })
                .count()
        })
        .unwrap_or(0)
        .max(1);

    (cpu_model, cores)
}

fn detect_is_laptop(sys_root: &Path) -> bool {
    if let Some(chassis) = read_u64(&sys_root.join("class/dmi/id/chassis_type"))
        && matches!(chassis, 8 | 9 | 10 | 11 | 14 | 30 | 31 | 32)
    {
        return true;
    }

    let psy_dir = sys_root.join("class/power_supply");
    let Ok(entries) = fs::read_dir(psy_dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("BAT") && !name.starts_with("CMB") {
            continue;
        }
        let path = entry.path();
        let is_battery = read_trimmed(&path.join("type"))
            .is_some_and(|t| t.eq_ignore_ascii_case("Battery"));
        let is_device_scope = read_trimmed(&path.join("scope"))
            .is_some_and(|s| s.eq_ignore_ascii_case("Device"));
        if is_battery && !is_device_scope {
            return true;
        }
    }
    false
}

fn parse_meminfo(proc_root: &Path) -> HashMap<String, u64> {
    let mut map = HashMap::new();
    let Ok(raw) = fs::read_to_string(proc_root.join("meminfo")) else {
        return map;
    };
    for line in raw.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        if let Some(val_str) = rest.split_whitespace().next()
            && let Ok(kb) = val_str.parse::<u64>()
        {
            map.insert(key.trim().to_string(), kb.saturating_mul(1024));
        }
    }
    map
}

/// Memory figures in bytes, by their names in `/proc/meminfo`.
fn read_memory(proc_root: &Path) -> HashMap<String, u64> {
    if cfg!(target_os = "macos") && proc_root == Path::new("/proc") {
        // macOS has no /proc.
        let run = |program: &str, args: &[&str]| {
            let output = std::process::Command::new(program).args(args).output().ok()?;
            String::from_utf8(output.stdout).ok()
        };
        let total = run("/usr/sbin/sysctl", &["-n", "hw.memsize"]).unwrap_or_default();
        let pages = run("/usr/bin/vm_stat", &[]).unwrap_or_default();
        return parse_macos_memory(&total, &pages);
    }
    parse_meminfo(proc_root)
}

/// Reads the output of `sysctl -n hw.memsize` and `vm_stat`.
fn parse_macos_memory(total: &str, vm_stat: &str) -> HashMap<String, u64> {
    let page_size = vm_stat
        .split_once("page size of ")
        .and_then(|(_, rest)| rest.split_whitespace().next()?.parse::<u64>().ok());
    let bytes = |name: &str| {
        let line = vm_stat.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))?;
        let pages: u64 = line.trim().trim_end_matches('.').parse().ok()?;
        Some(pages.saturating_mul(page_size?))
    };
    let total = total.trim().parse::<u64>().ok();
    // Speculative pages were read ahead and can be dropped at any time.
    let free = bytes("Pages free").map(|free| free + bytes("Pages speculative").unwrap_or(0));
    // What Activity Monitor calls "Memory Used": apps, the system and compressed memory. Inactive
    // pages do not count as available, because many of them belong to apps.
    let used = ["Anonymous pages", "Pages wired down", "Pages occupied by compressor"]
        .into_iter()
        .map(bytes)
        .sum::<Option<u64>>();
    let available = total.zip(used).map(|(total, used)| total.saturating_sub(used));
    [
        ("MemTotal", total),
        ("MemFree", free),
        ("MemAvailable", available),
        ("Cached", bytes("File-backed pages")),
    ]
    .into_iter()
    .filter_map(|(name, bytes)| Some((name.to_string(), bytes?)))
    .collect()
}

fn parse_cpu_totals(proc_root: &Path) -> Option<CpuTotals> {
    let raw = fs::read_to_string(proc_root.join("stat")).ok()?;
    let line = raw.lines().find(|l| l.starts_with("cpu "))?;
    let fields: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|s| s.parse::<u64>().ok())
        .collect();
    if fields.len() < 4 {
        return None;
    }
    let idle = fields[3].saturating_add(fields.get(4).copied().unwrap_or(0));
    let total = fields.iter().copied().sum();
    Some(CpuTotals { total, idle })
}

fn parse_loadavg(proc_root: &Path) -> (f64, f64, f64) {
    let Ok(raw) = fs::read_to_string(proc_root.join("loadavg")) else {
        return (0.0, 0.0, 0.0);
    };
    let mut parts = raw.split_whitespace();
    let l1 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
    let l5 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
    let l15 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
    (l1, l5, l15)
}

fn read_avg_cpu_freq_mhz(sys_root: &Path) -> Option<f64> {
    let cpu_dir = sys_root.join("devices/system/cpu");
    let Ok(entries) = fs::read_dir(cpu_dir) else {
        return None;
    };
    let mut sum_khz = 0.0;
    let mut count = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.strip_prefix("cpu").is_some_and(|rest| {
            !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
        }) {
            continue;
        }
        let freq_path = entry.path().join("cpufreq/scaling_cur_freq");
        if let Some(khz) = read_f64(&freq_path)
            && khz > 0.0
        {
            sum_khz += khz;
            count += 1;
        }
    }
    (count > 0).then(|| (sum_khz / count as f64) / 1000.0)
}

fn is_whole_disk(name: &str) -> bool {
    if let Some(rest) = name.strip_prefix("nvme") {
        let Some((ctrl, ns)) = rest.split_once('n') else {
            return false;
        };
        return !ctrl.is_empty()
            && !ns.is_empty()
            && ctrl.bytes().all(|b| b.is_ascii_digit())
            && ns.bytes().all(|b| b.is_ascii_digit());
    }
    if let Some(rest) = name.strip_prefix("sd").or_else(|| name.strip_prefix("vd")) {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase());
    }
    false
}

fn parse_disk_totals(proc_root: &Path) -> DiskTotals {
    let Ok(raw) = fs::read_to_string(proc_root.join("diskstats")) else {
        return DiskTotals::default();
    };
    let mut totals = DiskTotals::default();
    for line in raw.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 10 {
            continue;
        }
        if !is_whole_disk(cols[2]) {
            continue;
        }
        let read_s = cols[5].parse::<u64>().unwrap_or(0);
        let write_s = cols[9].parse::<u64>().unwrap_or(0);
        totals.read_sectors = totals.read_sectors.saturating_add(read_s);
        totals.write_sectors = totals.write_sectors.saturating_add(write_s);
    }
    totals
}

fn is_excluded_iface(name: &str) -> bool {
    name == "lo"
        || name.starts_with("docker")
        || name.starts_with("br-")
        || name.starts_with("veth")
}

fn parse_net_totals(proc_root: &Path) -> NetTotals {
    let Ok(raw) = fs::read_to_string(proc_root.join("net/dev")) else {
        return NetTotals::default();
    };
    let mut totals = NetTotals::default();
    for line in raw.lines().skip(2) {
        let Some((iface_raw, rest)) = line.split_once(':') else {
            continue;
        };
        let iface = iface_raw.trim();
        if is_excluded_iface(iface) {
            continue;
        }
        let cols: Vec<&str> = rest.split_whitespace().collect();
        if cols.len() < 9 {
            continue;
        }
        let rx = cols[0].parse::<u64>().unwrap_or(0);
        let tx = cols[8].parse::<u64>().unwrap_or(0);
        totals.rx_bytes = totals.rx_bytes.saturating_add(rx);
        totals.tx_bytes = totals.tx_bytes.saturating_add(tx);
    }
    totals
}

fn parse_zfs_arcstats(proc_root: &Path) -> Option<ZfsArcStats> {
    let raw = fs::read_to_string(proc_root.join("spl/kstat/zfs/arcstats")).ok()?;
    let mut size = None;
    let mut c = None;
    let mut c_max = None;
    let mut hits = None;
    let mut misses = None;
    for line in raw.lines().skip(2) {
        let mut cols = line.split_whitespace();
        let Some(name) = cols.next() else {
            continue;
        };
        let _kind = cols.next();
        let Some(val_s) = cols.next() else {
            continue;
        };
        let Ok(val) = val_s.parse::<u64>() else {
            continue;
        };
        match name {
            "size" => size = Some(val),
            "c" => c = Some(val),
            "c_max" => c_max = Some(val),
            "hits" => hits = Some(val),
            "misses" => misses = Some(val),
            _ => {}
        }
    }
    let size_bytes = size?;
    let hits_v = hits.unwrap_or(0);
    let misses_v = misses.unwrap_or(0);
    let total_lookups = hits_v.saturating_add(misses_v);
    let hit_ratio_pct = if total_lookups > 0 {
        (hits_v as f64 / total_lookups as f64) * 100.0
    } else {
        0.0
    };
    Some(ZfsArcStats {
        size_bytes,
        c_bytes: c.unwrap_or(size_bytes),
        c_max_bytes: c_max.unwrap_or(size_bytes),
        hits: hits_v,
        misses: misses_v,
        hit_ratio_pct,
    })
}

fn read_battery_status(sys_root: &Path) -> Option<BatteryStatus> {
    let psy_dir = sys_root.join("class/power_supply");
    let Ok(entries) = fs::read_dir(psy_dir) else {
        return None;
    };
    let mut paths: Vec<(String, PathBuf)> = entries
        .flatten()
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect();
    paths.sort_by(|a, b| a.0.cmp(&b.0));

    let mut ac_online: Option<bool> = None;
    let mut battery: Option<(String, Option<u8>, Option<String>)> = None;

    for (name, path) in paths {
        let scope = read_trimmed(&path.join("scope"));
        if scope.is_some_and(|s| s.eq_ignore_ascii_case("Device")) {
            continue;
        }
        let kind = read_trimmed(&path.join("type")).unwrap_or_default();
        if kind.eq_ignore_ascii_case("Mains") {
            if let Some(online) = read_u64(&path.join("online")) {
                ac_online = Some(ac_online.unwrap_or(false) || online > 0);
            }
        } else if kind.eq_ignore_ascii_case("Battery")
            && (name.starts_with("BAT") || name.starts_with("CMB"))
            && battery.is_none()
        {
            let cap = read_u64(&path.join("capacity")).map(|v| v.min(100) as u8);
            let status = read_trimmed(&path.join("status"));
            battery = Some((name, cap, status));
        }
    }

    let (name, capacity_pct, status) = battery?;
    Some(BatteryStatus {
        name,
        capacity_pct,
        status,
        ac_online,
    })
}

fn parse_channel_index(filename: &str, prefix: &str, suffix: &str) -> Option<u32> {
    let mid = filename.strip_prefix(prefix)?.strip_suffix(suffix)?;
    (!mid.is_empty() && mid.bytes().all(|b| b.is_ascii_digit()))
        .then(|| mid.parse().ok())
        .flatten()
}

fn max_opt(current: Option<f64>, cand: f64) -> Option<f64> {
    Some(current.map_or(cand, |v| v.max(cand)))
}

#[derive(Default)]
struct HwmonAggregate {
    sclk_mhz: Option<f64>,
    gpu_power_w: Option<f64>,
    vddgfx_mv: Option<f64>,
    vddnb_mv: Option<f64>,
    gpu_temp_c: Option<f64>,
    k10_cpu_temp_c: Option<f64>,
    cros_cpu_temp_c: Option<f64>,
    spd_ram_temp_c: Option<f64>,
    cros_ram_temp_c: Option<f64>,
    nvme_temp_c: Option<f64>,
    ambient_temp_c: Option<f64>,
    fans_rpm: Vec<(String, u32)>,
    sensors: Vec<SensorReading>,
}

fn collect_hwmon(sys_root: &Path) -> HwmonAggregate {
    let mut agg = HwmonAggregate::default();
    let hwmon_root = sys_root.join("class/hwmon");
    let Ok(entries) = fs::read_dir(hwmon_root) else {
        return agg;
    };
    let mut dirs: Vec<(String, PathBuf)> = entries
        .flatten()
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect();
    dirs.sort_by(|a, b| a.0.cmp(&b.0));

    for (_dir_name, dir) in dirs {
        let Some(chip) = read_trimmed(&dir.join("name")) else {
            continue;
        };
        let Ok(files) = fs::read_dir(&dir) else {
            continue;
        };
        let mut filenames: Vec<String> = files
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        filenames.sort();

        for fname in &filenames {
            if let Some(idx) = parse_channel_index(fname, "temp", "_input") {
                let Some(milli_c) = read_f64(&dir.join(fname)) else {
                    continue;
                };
                if milli_c <= 0.0 || !milli_c.is_finite() {
                    continue;
                }
                let temp_c = milli_c / 1000.0;
                let label = read_trimmed(&dir.join(format!("temp{idx}_label")))
                    .unwrap_or_else(|| format!("temp{idx}"));
                let label_l = label.to_ascii_lowercase();

                agg.sensors.push(SensorReading {
                    chip: chip.clone(),
                    label: label.clone(),
                    kind: SensorKind::TemperatureC,
                    value: temp_c,
                    unit: "C".to_string(),
                });

                match chip.as_str() {
                    "amdgpu" if idx == 1 => agg.gpu_temp_c = Some(temp_c),
                    "k10temp" if idx == 1 => agg.k10_cpu_temp_c = Some(temp_c),
                    "nvme" if idx == 1 => agg.nvme_temp_c = max_opt(agg.nvme_temp_c, temp_c),
                    "spd5118" if idx == 1 => {
                        agg.spd_ram_temp_c = max_opt(agg.spd_ram_temp_c, temp_c)
                    }
                    "cros_ec" => {
                        if label_l.contains("ambient") {
                            agg.ambient_temp_c = max_opt(agg.ambient_temp_c, temp_c);
                        } else if label_l.contains("memory") {
                            agg.cros_ram_temp_c = max_opt(agg.cros_ram_temp_c, temp_c);
                        } else if label_l.contains("cpu") {
                            agg.cros_cpu_temp_c = max_opt(agg.cros_cpu_temp_c, temp_c);
                        }
                    }
                    _ => {}
                }
            } else if let Some(idx) = parse_channel_index(fname, "fan", "_input") {
                let Some(rpm_u64) = read_u64(&dir.join(fname)) else {
                    continue;
                };
                let rpm = rpm_u64 as u32;
                let label = read_trimmed(&dir.join(format!("fan{idx}_label")))
                    .unwrap_or_else(|| format!("{chip}:fan{idx}"));
                agg.fans_rpm.push((label.clone(), rpm));
                agg.sensors.push(SensorReading {
                    chip: chip.clone(),
                    label,
                    kind: SensorKind::FanRpm,
                    value: rpm as f64,
                    unit: "RPM".to_string(),
                });
            } else if let Some(idx) = parse_channel_index(fname, "in", "_input") {
                let Some(mv) = read_f64(&dir.join(fname)) else {
                    continue;
                };
                if mv < 0.0 || !mv.is_finite() {
                    continue;
                }
                let label = read_trimmed(&dir.join(format!("in{idx}_label")))
                    .unwrap_or_else(|| format!("in{idx}"));
                if chip == "amdgpu" {
                    if idx == 0 {
                        agg.vddgfx_mv = Some(mv);
                    } else if idx == 1 {
                        agg.vddnb_mv = Some(mv);
                    }
                }
                agg.sensors.push(SensorReading {
                    chip: chip.clone(),
                    label,
                    kind: SensorKind::VoltageMv,
                    value: mv,
                    unit: "mV".to_string(),
                });
            } else if let Some(idx) = parse_channel_index(fname, "freq", "_input") {
                let Some(hz) = read_f64(&dir.join(fname)) else {
                    continue;
                };
                if hz <= 0.0 || !hz.is_finite() {
                    continue;
                }
                let mhz = hz / 1_000_000.0;
                let label = read_trimmed(&dir.join(format!("freq{idx}_label")))
                    .unwrap_or_else(|| format!("freq{idx}"));
                if chip == "amdgpu" && idx == 1 {
                    agg.sclk_mhz = Some(mhz);
                }
                agg.sensors.push(SensorReading {
                    chip: chip.clone(),
                    label,
                    kind: SensorKind::FrequencyMhz,
                    value: mhz,
                    unit: "MHz".to_string(),
                });
            } else if let Some(idx) = parse_channel_index(fname, "curr", "_input") {
                let Some(ma) = read_f64(&dir.join(fname)) else {
                    continue;
                };
                let label = read_trimmed(&dir.join(format!("curr{idx}_label")))
                    .unwrap_or_else(|| format!("curr{idx}"));
                agg.sensors.push(SensorReading {
                    chip: chip.clone(),
                    label,
                    kind: SensorKind::CurrentMa,
                    value: ma,
                    unit: "mA".to_string(),
                });
            }
        }

        // Power: prefer power1_average when positive, falling back to power1_input.
        if chip == "amdgpu" {
            let p_avg = read_f64(&dir.join("power1_average")).filter(|v| *v > 0.0);
            let p_in = read_f64(&dir.join("power1_input")).filter(|v| *v > 0.0);
            if let Some(uw) = p_avg.or(p_in) {
                let watts = uw / 1_000_000.0;
                agg.gpu_power_w = Some(watts);
                let label = read_trimmed(&dir.join("power1_label"))
                    .unwrap_or_else(|| "PPT".to_string());
                agg.sensors.push(SensorReading {
                    chip: chip.clone(),
                    label,
                    kind: SensorKind::PowerW,
                    value: watts,
                    unit: "W".to_string(),
                });
            }
        }
    }

    agg
}

pub fn detect_host_profile(roots: &SysfsRoots) -> HostProfile {
    let hostname = read_trimmed(&roots.proc_root.join("sys/kernel/hostname"))
        .unwrap_or_else(|| "localhost".to_string());
    let (cpu_model, cpu_cores) = read_cpu_model_and_cores(&roots.proc_root);
    let mem = read_memory(&roots.proc_root);
    let total_ram_bytes = mem.get("MemTotal").copied().unwrap_or(0);

    let (drm_card_name, gpu_vendor, gpu_device, gpu_driver, vram_total_bytes, gtt_total_bytes) =
        if let Some((card_name, dev_path)) = find_primary_drm_card(&roots.sys_root) {
            (
                Some(card_name),
                read_trimmed(&dev_path.join("vendor")),
                read_trimmed(&dev_path.join("device")),
                parse_uevent_driver(&dev_path),
                read_u64(&dev_path.join("mem_info_vram_total")).unwrap_or(0),
                read_u64(&dev_path.join("mem_info_gtt_total")).unwrap_or(0),
            )
        } else {
            (None, None, None, None, 0, 0)
        };

    let has_zfs = roots.proc_root.join("spl/kstat/zfs/arcstats").is_file();
    let is_laptop = detect_is_laptop(&roots.sys_root);

    HostProfile {
        hostname,
        cpu_model,
        cpu_cores,
        drm_card_name,
        gpu_vendor,
        gpu_device,
        gpu_driver,
        total_ram_bytes,
        vram_total_bytes,
        gtt_total_bytes,
        has_zfs,
        is_laptop,
    }
}

pub struct TelemetryCollector {
    roots: SysfsRoots,
    profile: HostProfile,
    drm_device_dir: Option<PathBuf>,
    prev: Option<PrevCounters>,
}

impl Default for TelemetryCollector {
    fn default() -> Self {
        Self::new()
    }
}

impl TelemetryCollector {
    pub fn new() -> Self {
        Self::with_roots(SysfsRoots::default())
    }

    pub fn with_roots(roots: SysfsRoots) -> Self {
        let profile = detect_host_profile(&roots);
        let drm_device_dir = profile
            .drm_card_name
            .as_ref()
            .map(|name| roots.sys_root.join("class/drm").join(name).join("device"));
        Self {
            roots,
            profile,
            drm_device_dir,
            prev: None,
        }
    }

    pub fn host_profile(&self) -> &HostProfile {
        &self.profile
    }

    pub fn sample(&mut self) -> HardwareSnapshot {
        let ts_epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        self.sample_at(ts_epoch)
    }

    pub fn sample_at(&mut self, ts_epoch: f64) -> HardwareSnapshot {
        let cpu = parse_cpu_totals(&self.roots.proc_root).unwrap_or_default();
        let disk = parse_disk_totals(&self.roots.proc_root);
        let net = parse_net_totals(&self.roots.proc_root);

        let (cpu_busy_pct, disk_read_mb_s, disk_write_mb_s, net_rx_mb_s, net_tx_mb_s) =
            if let Some(prev) = self.prev {
                let dt = ts_epoch - prev.ts_epoch;
                let cpu_dt = cpu.total.saturating_sub(prev.cpu.total);
                let cpu_idle_dt = cpu.idle.saturating_sub(prev.cpu.idle);
                let cpu_pct = if cpu_dt > 0 {
                    ((cpu_dt.saturating_sub(cpu_idle_dt)) as f64 / cpu_dt as f64 * 100.0)
                        .clamp(0.0, 100.0)
                } else {
                    0.0
                };
                if dt > 0.0 {
                    let dr = (disk.read_sectors.saturating_sub(prev.disk.read_sectors)
                        .saturating_mul(SECTOR_BYTES)) as f64
                        / BYTES_PER_MIB
                        / dt;
                    let dw = (disk.write_sectors.saturating_sub(prev.disk.write_sectors)
                        .saturating_mul(SECTOR_BYTES)) as f64
                        / BYTES_PER_MIB
                        / dt;
                    let rx = (net.rx_bytes.saturating_sub(prev.net.rx_bytes)) as f64
                        / BYTES_PER_MIB
                        / dt;
                    let tx = (net.tx_bytes.saturating_sub(prev.net.tx_bytes)) as f64
                        / BYTES_PER_MIB
                        / dt;
                    (cpu_pct, dr, dw, rx, tx)
                } else {
                    (cpu_pct, 0.0, 0.0, 0.0, 0.0)
                }
            } else {
                (0.0, 0.0, 0.0, 0.0, 0.0)
            };

        self.prev = Some(PrevCounters {
            ts_epoch,
            cpu,
            disk,
            net,
        });

        let (load_1m, load_5m, load_15m) = parse_loadavg(&self.roots.proc_root);
        let cpu_freq_mhz = read_avg_cpu_freq_mhz(&self.roots.sys_root);

        let mem = read_memory(&self.roots.proc_root);
        let mem_total_bytes = mem.get("MemTotal").copied().unwrap_or(0);
        let mem_free_bytes = mem.get("MemFree").copied().unwrap_or(0);
        let mem_available_bytes = mem.get("MemAvailable").copied().unwrap_or(mem_free_bytes);
        let mem_used_bytes = mem_total_bytes.saturating_sub(mem_available_bytes);
        let cached_bytes = mem.get("Cached").copied().unwrap_or(0);
        let buffers_bytes = mem.get("Buffers").copied().unwrap_or(0);
        let swap_total_bytes = mem.get("SwapTotal").copied().unwrap_or(0);
        let swap_free_bytes = mem.get("SwapFree").copied().unwrap_or(0);
        let swap_used_bytes = swap_total_bytes.saturating_sub(swap_free_bytes);

        let (gpu_busy_pct, vram_total_bytes, vram_used_bytes, gtt_total_bytes, gtt_used_bytes) =
            if let Some(ref dev) = self.drm_device_dir {
                (
                    read_f64(&dev.join("gpu_busy_percent")),
                    read_u64(&dev.join("mem_info_vram_total")).unwrap_or(0),
                    read_u64(&dev.join("mem_info_vram_used")).unwrap_or(0),
                    read_u64(&dev.join("mem_info_gtt_total")).unwrap_or(0),
                    read_u64(&dev.join("mem_info_gtt_used")).unwrap_or(0),
                )
            } else {
                (None, 0, 0, 0, 0)
            };

        let hwmon = collect_hwmon(&self.roots.sys_root);
        let cpu_temp_c = hwmon.k10_cpu_temp_c.or(hwmon.cros_cpu_temp_c);
        let ram_temp_c = hwmon.spd_ram_temp_c.or(hwmon.cros_ram_temp_c);
        let max_fan_rpm = hwmon.fans_rpm.iter().map(|(_, rpm)| *rpm).max();

        let zfs_arc = parse_zfs_arcstats(&self.roots.proc_root);
        let battery = read_battery_status(&self.roots.sys_root);

        HardwareSnapshot {
            ts_epoch,
            cpu_busy_pct,
            cpu_freq_mhz,
            load_1m,
            load_5m,
            load_15m,
            mem_total_bytes,
            mem_available_bytes,
            mem_free_bytes,
            mem_used_bytes,
            cached_bytes,
            buffers_bytes,
            swap_total_bytes,
            swap_used_bytes,
            gpu_busy_pct,
            vram_total_bytes,
            vram_used_bytes,
            gtt_total_bytes,
            gtt_used_bytes,
            sclk_mhz: hwmon.sclk_mhz,
            gpu_power_w: hwmon.gpu_power_w,
            vddgfx_mv: hwmon.vddgfx_mv,
            vddnb_mv: hwmon.vddnb_mv,
            gpu_temp_c: hwmon.gpu_temp_c,
            cpu_temp_c,
            ram_temp_c,
            nvme_temp_c: hwmon.nvme_temp_c,
            ambient_temp_c: hwmon.ambient_temp_c,
            fans_rpm: hwmon.fans_rpm,
            max_fan_rpm,
            disk_read_mb_s,
            disk_write_mb_s,
            net_rx_mb_s,
            net_tx_mb_s,
            zfs_arc,
            battery,
            sensors: hwmon.sensors,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    fn build_laptop_fixture(root: &Path) -> SysfsRoots {
        let proc_root = root.join("proc");
        let sys_root = root.join("sys");

        write_file(&proc_root.join("sys/kernel/hostname"), "laptop\n");
        write_file(
            &proc_root.join("cpuinfo"),
            "processor\t: 0\nmodel name\t: AMD Ryzen 7 7840HS w/ Radeon 780M Graphics\n",
        );
        write_file(
            &proc_root.join("stat"),
            "cpu  1000 0 200 8800 0 0 0 0 0 0\ncpu0 500 0 100 4400 0 0 0 0 0 0\ncpu1 500 0 100 4400 0 0 0 0 0 0\n",
        );
        write_file(
            &proc_root.join("meminfo"),
            "MemTotal:       57377532 kB\nMemFree:        20060132 kB\nMemAvailable:   48969624 kB\nBuffers:            2956 kB\nCached:         28934804 kB\nSwapTotal:      57376764 kB\nSwapFree:       57375208 kB\n",
        );
        write_file(&proc_root.join("loadavg"), "0.80 0.65 0.46 2/1000 1234\n");
        write_file(
            &proc_root.join("diskstats"),
            " 259 0 nvme0n1 10 0 1000 0 10 0 2000 0 0 0 0\n 259 1 nvme0n1p1 10 0 500 0 10 0 1000 0 0 0 0\n",
        );
        write_file(
            &proc_root.join("net/dev"),
            "Inter-|\n face |bytes\n    lo: 99999 0 0 0 0 0 0 0 99999\n wlan0: 1048576 0 0 0 0 0 0 0 524288\ndocker0: 500000 0 0 0 0 0 0 0 500000\n",
        );

        // Connector dir should be ignored; card1/device selected.
        write_file(&sys_root.join("class/drm/card1-DP-1/device/device"), "");
        let card = sys_root.join("class/drm/card1/device");
        write_file(&card.join("vendor"), "0x1002\n");
        write_file(&card.join("device"), "0x15bf\n");
        write_file(&card.join("uevent"), "DRIVER=amdgpu\n");
        write_file(&card.join("gpu_busy_percent"), "12\n");
        write_file(&card.join("mem_info_vram_total"), "8589934592\n");
        write_file(&card.join("mem_info_vram_used"), "1073741824\n");
        write_file(&card.join("mem_info_gtt_total"), "29377294336\n");
        write_file(&card.join("mem_info_gtt_used"), "268435456\n");

        write_file(
            &sys_root.join("devices/system/cpu/cpu0/cpufreq/scaling_cur_freq"),
            "3800000\n",
        );
        write_file(&sys_root.join("class/dmi/id/chassis_type"), "10\n");
        write_file(&sys_root.join("class/power_supply/ACAD/type"), "Mains\n");
        write_file(&sys_root.join("class/power_supply/ACAD/online"), "1\n");
        write_file(&sys_root.join("class/power_supply/BAT1/type"), "Battery\n");
        write_file(&sys_root.join("class/power_supply/BAT1/capacity"), "96\n");
        write_file(
            &sys_root.join("class/power_supply/BAT1/status"),
            "Charging\n",
        );

        // hwmon: amdgpu, k10temp, spd5118, nvme, cros_ec
        let h_amd = sys_root.join("class/hwmon/hwmon1");
        write_file(&h_amd.join("name"), "amdgpu\n");
        write_file(&h_amd.join("temp1_input"), "48000\n");
        write_file(&h_amd.join("freq1_input"), "1100000000\n");
        write_file(&h_amd.join("power1_average"), "10157000\n");
        write_file(&h_amd.join("power1_input"), "21296000\n");
        write_file(&h_amd.join("in0_input"), "1294\n");
        write_file(&h_amd.join("in1_input"), "770\n");

        let h_k10 = sys_root.join("class/hwmon/hwmon2");
        write_file(&h_k10.join("name"), "k10temp\n");
        write_file(&h_k10.join("temp1_label"), "Tctl\n");
        write_file(&h_k10.join("temp1_input"), "50250\n");

        let h_spd = sys_root.join("class/hwmon/hwmon3");
        write_file(&h_spd.join("name"), "spd5118\n");
        write_file(&h_spd.join("temp1_input"), "47000\n");

        let h_nvme = sys_root.join("class/hwmon/hwmon4");
        write_file(&h_nvme.join("name"), "nvme\n");
        write_file(&h_nvme.join("temp1_label"), "Composite\n");
        write_file(&h_nvme.join("temp1_input"), "39850\n");

        let h_ec = sys_root.join("class/hwmon/hwmon5");
        write_file(&h_ec.join("name"), "cros_ec\n");
        write_file(&h_ec.join("temp1_label"), "ambient_f75303@4d\n");
        write_file(&h_ec.join("temp1_input"), "44000\n");
        write_file(&h_ec.join("temp4_label"), "cpu@4c\n");
        write_file(&h_ec.join("temp4_input"), "49000\n");
        write_file(&h_ec.join("temp5_input"), "0\n");
        write_file(&h_ec.join("temp8_label"), "gpu_temp@40\n");
        write_file(&h_ec.join("temp8_input"), "\n");
        write_file(&h_ec.join("fan1_input"), "1255\n");
        write_file(&h_ec.join("fan2_input"), "1227\n");

        SysfsRoots {
            proc_root,
            sys_root,
        }
    }

    fn build_desktop_zfs_fixture(root: &Path) -> SysfsRoots {
        let proc_root = root.join("proc");
        let sys_root = root.join("sys");

        write_file(&proc_root.join("sys/kernel/hostname"), "gpu-box\n");
        write_file(
            &proc_root.join("cpuinfo"),
            "processor\t: 0\nmodel name\t: AMD RYZEN AI MAX+ 395 w/ Radeon 8060S\n",
        );
        write_file(
            &proc_root.join("stat"),
            "cpu  2000 0 500 7500 0 0 0 0 0 0\ncpu0 2000 0 500 7500 0 0 0 0 0 0\n",
        );
        write_file(
            &proc_root.join("meminfo"),
            "MemTotal:       123414868 kB\nMemFree:        50000000 kB\nMemAvailable:   80000000 kB\nCached:         30000000 kB\nSwapTotal:      0 kB\nSwapFree:       0 kB\n",
        );
        write_file(&proc_root.join("loadavg"), "1.50 1.25 1.10 3/2000 5678\n");
        write_file(
            &proc_root.join("spl/kstat/zfs/arcstats"),
            "24 1 0x01 148 40256 1 2\nname type data\nhits 4 300\nmisses 4 100\nc 4 8589934592\nc_max 4 8589934592\nsize 4 6442450944\n",
        );

        let card = sys_root.join("class/drm/card1/device");
        write_file(&card.join("vendor"), "0x1002\n");
        write_file(&card.join("device"), "0x1586\n");
        write_file(&card.join("uevent"), "DRIVER=amdgpu\n");
        write_file(&card.join("gpu_busy_percent"), "88\n");
        write_file(&card.join("mem_info_vram_total"), "8589934592\n");
        write_file(&card.join("mem_info_vram_used"), "1159512064\n");
        write_file(&card.join("mem_info_gtt_total"), "120259084288\n");
        write_file(&card.join("mem_info_gtt_used"), "40000000000\n");

        // Desktop chassis + Logitech mouse battery with scope=Device -> NOT a laptop.
        write_file(&sys_root.join("class/dmi/id/chassis_type"), "35\n");
        write_file(
            &sys_root.join("class/power_supply/hidpp_battery_0/type"),
            "Battery\n",
        );
        write_file(
            &sys_root.join("class/power_supply/hidpp_battery_0/scope"),
            "Device\n",
        );

        let h_ec = sys_root.join("class/hwmon/hwmon8");
        write_file(&h_ec.join("name"), "cros_ec\n");
        write_file(&h_ec.join("temp2_label"), "mainboard_memory@4d\n");
        write_file(&h_ec.join("temp2_input"), "46000\n");
        write_file(&h_ec.join("temp3_label"), "mainboard_ambient@4d\n");
        write_file(&h_ec.join("temp3_input"), "45000\n");
        write_file(&h_ec.join("temp4_label"), "cpu@4c\n");
        write_file(&h_ec.join("temp4_input"), "55000\n");
        write_file(&h_ec.join("fan1_input"), "651\n");

        SysfsRoots {
            proc_root,
            sys_root,
        }
    }

    #[test]
    fn laptop_fixture_parses_sensors_and_deltas() {
        let dir = tempfile::tempdir().unwrap();
        let roots = build_laptop_fixture(dir.path());
        let mut collector = TelemetryCollector::with_roots(roots.clone());

        let profile = collector.host_profile();
        assert_eq!(profile.hostname, "laptop");
        assert_eq!(profile.cpu_cores, 2);
        assert_eq!(profile.drm_card_name.as_deref(), Some("card1"));
        assert!(!profile.has_zfs);
        assert!(profile.is_laptop);

        let s1 = collector.sample_at(100.0);
        assert_eq!(s1.gpu_temp_c, Some(48.0));
        assert_eq!(s1.cpu_temp_c, Some(50.25)); // k10temp beats cros_ec cpu@4c
        assert_eq!(s1.ram_temp_c, Some(47.0)); // spd5118
        assert_eq!(s1.nvme_temp_c, Some(39.85));
        assert_eq!(s1.ambient_temp_c, Some(44.0));
        assert_eq!(s1.max_fan_rpm, Some(1255));
        assert!((s1.gpu_power_w.unwrap() - 10.157).abs() < 0.001);
        assert_eq!(s1.sclk_mhz, Some(1100.0));
        assert_eq!(s1.vddgfx_mv, Some(1294.0));
        assert_eq!(s1.vddnb_mv, Some(770.0));
        assert!(s1.zfs_arc.is_none());
        assert_eq!(s1.battery.as_ref().unwrap().capacity_pct, Some(96));
        assert_eq!(s1.battery.as_ref().unwrap().ac_online, Some(true));

        // Update proc counters and sample 2s later.
        write_file(
            &roots.proc_root.join("stat"),
            "cpu  1400 0 300 9300 0 0 0 0 0 0\ncpu0 700 0 150 4650 0 0 0 0 0 0\ncpu1 700 0 150 4650 0 0 0 0 0 0\n",
        );
        write_file(
            &roots.proc_root.join("diskstats"),
            " 259 0 nvme0n1 20 0 5096 0 20 0 6096 0 0 0 0\n 259 1 nvme0n1p1 20 0 4596 0 20 0 5096 0 0 0 0\n",
        );
        write_file(
            &roots.proc_root.join("net/dev"),
            "Inter-|\n face |bytes\n    lo: 999999 0 0 0 0 0 0 0 999999\n wlan0: 5242880 0 0 0 0 0 0 0 2621440\ndocker0: 999999 0 0 0 0 0 0 0 999999\n",
        );

        let s2 = collector.sample_at(102.0);
        assert!((s2.cpu_busy_pct - 50.0).abs() < 0.01);
        assert!((s2.disk_read_mb_s - 1.0).abs() < 0.01);
        assert!((s2.disk_write_mb_s - 1.0).abs() < 0.01);
        assert!((s2.net_rx_mb_s - 2.0).abs() < 0.01);
        assert!((s2.net_tx_mb_s - 1.0).abs() < 0.01);
    }

    #[test]
    fn desktop_zfs_fixture_detects_desktop_and_zfs_arc() {
        let dir = tempfile::tempdir().unwrap();
        let roots = build_desktop_zfs_fixture(dir.path());
        let mut collector = TelemetryCollector::with_roots(roots);

        let profile = collector.host_profile();
        assert_eq!(profile.hostname, "gpu-box");
        assert!(profile.has_zfs);
        assert!(!profile.is_laptop); // Logitech hidpp_battery_0 scope=Device ignored

        let snap = collector.sample_at(200.0);
        assert_eq!(snap.cpu_temp_c, Some(55.0)); // fallback from cros_ec
        assert_eq!(snap.ram_temp_c, Some(46.0)); // cros_ec mainboard_memory@4d
        assert_eq!(snap.ambient_temp_c, Some(45.0));
        assert_eq!(snap.max_fan_rpm, Some(651));
        assert!(snap.battery.is_none());

        let zfs = snap.zfs_arc.as_ref().unwrap();
        assert_eq!(zfs.size_bytes, 6_442_450_944);
        assert!((zfs.hit_ratio_pct - 75.0).abs() < 0.01);

        let inf = InferenceMetrics {
            decode_tps: 40.0,
            ..Default::default()
        };
        let sample = snap.to_telemetry_sample(&inf);
        assert!((sample.zfs_arc_gb - 6.0).abs() < 0.01);
        assert_eq!(sample.decode_tps, 40.0);
    }

    #[test]
    fn macos_memory_is_read_from_its_tools() {
        // From a Mac with 32 GiB.
        let vm_stat = "Mach Virtual Memory Statistics: (page size of 16384 bytes)
Pages free:                                   132846.
Pages active:                                 754614.
Pages inactive:                               640818.
Pages speculative:                            113510.
Pages wired down:                             219335.
\"Translation faults\":                     2837670486.
File-backed pages:                            564656.
Anonymous pages:                              944286.
Pages stored in compressor:                   977960.
Pages occupied by compressor:                 180798.
";
        let memory = parse_macos_memory("34359738368\n", vm_stat);
        let expected = [
            ("MemTotal", 2_097_152),
            ("MemFree", 132_846 + 113_510),
            ("MemAvailable", 752_733), // 11.5 GiB
            ("Cached", 564_656),
        ];
        assert_eq!(memory, expected.map(|(name, pages)| (name.to_string(), pages * 16384)).into());
        assert!(parse_macos_memory("", "").is_empty());
    }

    #[test]
    fn live_host_smoke_test() {
        let mut collector = TelemetryCollector::new();
        let profile = collector.host_profile();
        assert!(!profile.hostname.is_empty());
        assert!(profile.cpu_cores >= 1);
        assert!(profile.total_ram_bytes > 0);

        let snap = collector.sample();
        assert!(snap.mem_total_bytes > 0);
        assert!(snap.mem_available_bytes > 0);
        assert!(snap.mem_available_bytes <= snap.mem_total_bytes);
    }
}
