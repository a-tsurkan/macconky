//! Demo metrics for developing the renderer on non-Windows systems: plausible, slowly varying values.

use super::*;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

pub struct Monitor {
    start: Instant,
    t: f64,
    procs: Arc<Vec<ProcInfo>>,
    generation: u64,
    public_ip: PublicIp,
}

fn wave(t: f64, period: f64, lo: f64, hi: f64) -> f64 {
    lo + (hi - lo) * (0.5 + 0.5 * (t / period * std::f64::consts::TAU).sin())
}

impl Monitor {
    pub fn new() -> Monitor {
        Monitor { start: Instant::now(), t: 0.0, procs: Arc::new(Vec::new()), generation: 0, public_ip: PublicIp::default() }
    }

    pub fn set_options(&mut self, _cpu_avg: usize, _net_avg: usize, _top_sep: bool, v4: Option<String>, v6: Option<String>) {
        self.public_ip.url_v4 = v4;
        self.public_ip.url_v6 = v6;
    }

    pub fn tick(&mut self, _interval: f64) {
        self.t = self.start.elapsed().as_secs_f64() + 1000.0;
        let names = ["chrome", "Code", "explorer", "dwm", "MsMpEng", "Teams", "svchost", "winconky"];
        let mut v: Vec<ProcInfo> = names
            .iter()
            .enumerate()
            .map(|(i, n)| ProcInfo {
                pid: 1000 + i as u32 * 412,
                name: n.to_string(),
                cpu: wave(self.t + i as f64 * 7.0, 13.0 + i as f64, 0.0, 12.0 / (i as f64 + 1.0)),
                mem_percent: 8.0 / (i as f64 + 1.0),
                rss: 1.3e9 / (i as f64 + 1.0),
                vsize: 4e9,
                cpu_time: 3600.0 / (i as f64 + 1.0),
                threads: 40,
                user: "user".into(),
            })
            .collect();
        v.sort_by(|a, b| b.cpu.total_cmp(&a.cpu));
        self.procs = Arc::new(v);
        self.generation += 1;
    }

    pub fn cpu_usage(&mut self) -> Vec<f64> {
        let mut v = vec![wave(self.t, 17.0, 8.0, 46.0)];
        for i in 0..8 {
            v.push(wave(self.t + i as f64 * 3.0, 11.0, 2.0, 70.0));
        }
        v
    }
    pub fn cpu_count(&self) -> usize {
        8
    }
    pub fn cpu_model(&mut self) -> String {
        "AMD Ryzen 7 7840U".into()
    }
    pub fn cpu_freq_mhz(&mut self) -> Option<f64> {
        Some(wave(self.t, 9.0, 3300.0, 4900.0))
    }
    pub fn memory(&mut self) -> MemoryInfo {
        let total = 32.0 * 1073741824.0;
        let used = wave(self.t, 60.0, 0.48, 0.55) * total;
        MemoryInfo {
            total,
            used,
            free: total - used,
            cached: 6.2e9,
            wired: 1.1e9,
            app: used - 1.1e9,
            compressed: 0.4e9,
            commit: 21e9,
            commit_limit: 38e9,
            swap_total: 4.0 * 1073741824.0,
            swap_used: 0.6e9,
        }
    }
    pub fn load_average(&mut self) -> [f64; 3] {
        [1.42, 1.18, 0.97]
    }
    pub fn uptime(&self) -> f64 {
        3.0 * 86400.0 + 5.0 * 3600.0
    }
    pub fn processes(&mut self) -> Arc<Vec<ProcInfo>> {
        self.procs.clone()
    }
    pub fn proc_generation(&self) -> u64 {
        self.generation
    }
    pub fn process_count(&mut self) -> usize {
        287
    }
    pub fn thread_count(&mut self) -> usize {
        3912
    }
    pub fn interfaces(&mut self) -> HashMap<String, NetIf> {
        let mut m = HashMap::new();
        m.insert(
            "Wi-Fi".to_string(),
            NetIf {
                name: "Wi-Fi".into(),
                description: "Intel(R) Wi-Fi 6E AX211".into(),
                wireless: true,
                up: true,
                rx_total: 3.4e9,
                tx_total: 0.42e9,
                rx_speed: wave(self.t, 7.0, 2e3, 900e3),
                tx_speed: wave(self.t, 5.0, 1e3, 60e3),
                ipv4: vec!["192.168.1.20".into()],
                ipv6: vec![],
                gateway: Some("192.168.1.1".into()),
                index: 12,
            },
        );
        m
    }
    pub fn resolve_iface(&mut self, name: &str) -> String {
        let _ = name;
        "Wi-Fi".into()
    }
    pub fn interface(&mut self, name: &str) -> Option<NetIf> {
        let n = self.resolve_iface(name);
        self.interfaces().remove(&n)
    }
    pub fn default_interface(&mut self) -> String {
        "Wi-Fi".into()
    }
    pub fn gateway(&mut self) -> Option<(String, String)> {
        Some(("192.168.1.1".into(), "Wi-Fi".into()))
    }
    pub fn wifi(&mut self, _iface: &str) -> Option<WifiInfo> {
        Some(WifiInfo {
            ssid: "Home".into(),
            bssid: "aa:bb:cc:dd:ee:ff".into(),
            quality: 78,
            rssi: -58,
            rx_rate_mbps: 1201.0,
            tx_rate_mbps: 960.0,
            channel: 36,
        })
    }
    pub fn disk_io(&mut self, _disk: &str) -> DiskIo {
        DiskIo { read: wave(self.t, 6.0, 0.0, 4e6), write: wave(self.t, 8.0, 0.0, 2e6) }
    }
    pub fn battery(&mut self) -> BatteryInfo {
        BatteryInfo { present: true, percent: 76.0, on_ac: false, charging: false, seconds_left: Some(5.0 * 3600.0 + 12.0 * 60.0) }
    }
    pub fn battery_health(&mut self) -> Option<BatteryHealth> {
        Some(BatteryHealth { design_capacity: 75000, full_capacity: 69100, cycles: Some(184), temperature: None, wear_unknown: false, status: None })
    }
    pub fn ssd_health(&mut self, _idx: usize) -> Option<SsdHealth> {
        Some(SsdHealth {
            model: "Samsung SSD 990 PRO 1TB".into(),
            percent_used: 3,
            available_spare: 100,
            spare_threshold: 10,
            critical_warning: 0,
            temperature: Some(41.0),
            bytes_read: 21.4e12,
            bytes_written: 14.9e12,
            power_on_hours: 2140.0,
            power_cycles: 912.0,
            unsafe_shutdowns: 21.0,
            media_errors: 0.0,
        })
    }
    pub fn gpus(&mut self) -> Vec<GpuInfo> {
        vec![
            GpuInfo {
                util: wave(self.t, 12.0, 2.0, 35.0),
                mem_used: 1.2e9,
                mem_total: 6.0e9,
                temperature: Some(wave(self.t, 30.0, 44.0, 52.0)),
                fan_rpm: Some(0.0),
                name: "GeForce RTX 3060 Laptop".into(),
            },
            GpuInfo { util: 6.0, mem_used: 0.6e9, mem_total: 16.0e9, temperature: None, fan_rpm: None, name: "Intel UHD Graphics".into() },
        ]
    }
    pub fn gpu(&mut self) -> Option<GpuInfo> {
        self.gpus().into_iter().next()
    }
    pub fn gpu_at(&mut self, i: usize) -> Option<GpuInfo> {
        self.gpus().into_iter().nth(i)
    }
    pub fn cpu_temperature(&mut self, _max: bool) -> Option<f64> {
        Some(wave(self.t, 25.0, 48.0, 66.0))
    }
    pub fn gpu_temperature(&mut self) -> Option<f64> {
        self.gpu().and_then(|g| g.temperature)
    }
    pub fn temperature(&mut self, _matching: &str) -> Option<f64> {
        self.cpu_temperature(false)
    }
    pub fn temperatures(&mut self) -> Vec<Sensor> {
        vec![Sensor { name: "\\_TZ.THM0".into(), value: 55.0 }]
    }
    pub fn thermal_zones(&mut self) -> Vec<(String, f64, &'static str)> {
        vec![("\\_TZ.THM0".into(), 55.0, "live")]
    }
    pub fn hw_monitor(&self) -> Option<&'static str> {
        None
    }
    pub fn wait_hw_monitor(&self) {}
    pub fn report(&mut self) -> String {
        "demo metrics: --report reads real hardware on Windows only\n".into()
    }
    pub fn fan_count(&mut self) -> usize {
        1
    }
    pub fn fan_rpm(&mut self, _i: usize) -> Option<f64> {
        Some(0.0)
    }
    pub fn fan_max(&mut self, _i: usize) -> Option<f64> {
        Some(4000.0)
    }
    pub fn fan_min(&mut self, _i: usize) -> Option<f64> {
        Some(0.0)
    }
    pub fn public_ip(&mut self, v6: bool, interval_secs: f64) -> String {
        let _ = (v6, interval_secs);
        "203.0.113.24".into()
    }
    pub fn volumes(&mut self) -> Vec<Volume> {
        vec![
            Volume { path: "C:".into(), name: "Windows".into(), kind: "internal".into(), fs_type: "NTFS".into(), size: 951e9, free: 412e9 },
            Volume { path: "D:".into(), name: "Data".into(), kind: "internal".into(), fs_type: "NTFS".into(), size: 1.0e12, free: 88e9 },
            Volume { path: "E:".into(), name: "Backup".into(), kind: "external".into(), fs_type: "exFAT".into(), size: 2.0e12, free: 1.3e12 },
        ]
    }
    pub fn volume(&mut self, path: &str) -> Option<Volume> {
        let k = drive_key(path);
        self.volumes().into_iter().find(|v| v.path == k)
    }
    pub fn file_system(&mut self, path: &str) -> Option<Volume> {
        self.volume(path)
    }
    pub fn link_status(&mut self, _iface: &str) -> String {
        "active".into()
    }
    pub fn bluetooth_status(&mut self) -> String {
        "on".into()
    }
    pub fn os_name(&self) -> String {
        "Windows 11 24H2".into()
    }
    pub fn kernel(&self) -> String {
        "10.0.26100".into()
    }
    pub fn hostname(&self) -> String {
        "DESKTOP-DEMO".into()
    }
    pub fn user(&self) -> String {
        "user".into()
    }
    pub fn mount_points(&mut self) -> Vec<String> {
        self.volumes().into_iter().map(|v| v.path).collect()
    }
}
