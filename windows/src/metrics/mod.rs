//! System metrics. The Windows implementation reads Win32 / NT / PDH / D3DKMT / WLAN APIs;
//! on other systems a demo source with plausible values is used, for developing the renderer.

#[cfg(not(windows))]
mod demo;
#[cfg(windows)]
pub mod lhm;
#[cfg(windows)]
pub mod win;

#[cfg(not(windows))]
pub use demo::Monitor;
#[cfg(windows)]
pub use win::Monitor;

#[derive(Clone, Debug, Default)]
pub struct MemoryInfo {
    pub total: f64,
    pub used: f64,
    pub free: f64,
    pub cached: f64,
    pub wired: f64,
    pub app: f64,
    pub compressed: f64,
    pub commit: f64,
    pub commit_limit: f64,
    pub swap_total: f64,
    pub swap_used: f64,
}

impl MemoryInfo {
    pub fn percent(&self) -> f64 {
        if self.total > 0.0 { self.used / self.total * 100.0 } else { 0.0 }
    }
    pub fn swap_percent(&self) -> f64 {
        if self.swap_total > 0.0 { self.swap_used / self.swap_total * 100.0 } else { 0.0 }
    }
}

#[derive(Clone, Debug, Default)]
#[allow(dead_code)]
pub struct NetIf {
    pub name: String,
    pub description: String,
    pub wireless: bool,
    pub up: bool,
    pub rx_total: f64,
    pub tx_total: f64,
    pub rx_speed: f64,
    pub tx_speed: f64,
    pub ipv4: Vec<String>,
    pub ipv6: Vec<String>,
    pub gateway: Option<String>,
    pub index: u32,
}

#[derive(Clone, Debug, Default)]
pub struct WifiInfo {
    pub ssid: String,
    pub bssid: String,
    pub quality: u32,
    pub rssi: i32,
    pub rx_rate_mbps: f64,
    pub tx_rate_mbps: f64,
    pub channel: u32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct DiskIo {
    pub read: f64,
    pub write: f64,
}

#[derive(Clone, Debug, Default)]
pub struct BatteryInfo {
    pub present: bool,
    pub percent: f64,
    pub on_ac: bool,
    pub charging: bool,
    pub seconds_left: Option<f64>,
}

#[derive(Clone, Debug, Default)]
pub struct BatteryHealth {
    pub design_capacity: u32,
    pub full_capacity: u32,
    pub cycles: Option<u32>,
    pub temperature: Option<f64>,
    /// The firmware tracks no wear: it reports the design capacity as the full-charge capacity,
    /// so the health percentage is unknown (cycles may still be known).
    pub wear_unknown: bool,
    /// State reported by the laptop maker's interface ("Normal"), when there is one.
    pub status: Option<String>,
}

impl BatteryHealth {
    pub fn percent(&self) -> f64 {
        if self.design_capacity > 0 { (self.full_capacity as f64 / self.design_capacity as f64 * 100.0).min(100.0) } else { 0.0 }
    }
    pub fn condition(&self) -> String {
        if let Some(s) = &self.status {
            return s.clone();
        }
        if self.wear_unknown {
            return "N/A".into();
        }
        (if self.percent() >= 80.0 { "Normal" } else { "Replace Soon" }).into()
    }
}

#[derive(Clone, Debug, Default)]
pub struct SsdHealth {
    pub model: String,
    pub percent_used: u32,
    pub available_spare: u32,
    pub spare_threshold: u32,
    pub critical_warning: u32,
    pub temperature: Option<f64>,
    pub bytes_read: f64,
    pub bytes_written: f64,
    pub power_on_hours: f64,
    pub power_cycles: f64,
    pub unsafe_shutdowns: f64,
    pub media_errors: f64,
}

#[derive(Clone, Debug, Default)]
#[allow(dead_code)]
pub struct GpuInfo {
    pub util: f64,
    pub mem_used: f64,
    pub mem_total: f64,
    pub temperature: Option<f64>,
    pub fan_rpm: Option<f64>,
    pub name: String,
}

#[derive(Clone, Debug, Default)]
pub struct Volume {
    /// Drive path without the trailing backslash: "C:".
    pub path: String,
    pub name: String,
    /// internal, external, network, optical
    pub kind: String,
    pub fs_type: String,
    pub size: f64,
    pub free: f64,
}

impl Volume {
    pub fn used(&self) -> f64 {
        (self.size - self.free).max(0.0)
    }
    pub fn used_percent(&self) -> f64 {
        if self.size > 0.0 { self.used() / self.size * 100.0 } else { 0.0 }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ProcInfo {
    pub pid: u32,
    pub name: String,
    pub cpu: f64,
    pub mem_percent: f64,
    pub rss: f64,
    pub vsize: f64,
    pub cpu_time: f64,
    pub threads: u32,
    pub user: String,
}

#[derive(Clone, Debug)]
pub struct Sensor {
    pub name: String,
    pub value: f64,
}

/// Normalises a drive argument: "c", "C:", "C:\", "/" (system drive) → "C:".
pub fn drive_key(path: &str) -> String {
    let p = path.trim().trim_matches('"');
    if p.is_empty() || p == "/" {
        return std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()).to_uppercase();
    }
    let c: Vec<char> = p.chars().collect();
    if c[0].is_ascii_alphabetic() && (c.len() == 1 || c[1] == ':') {
        return format!("{}:", c[0].to_ascii_uppercase());
    }
    p.trim_end_matches(['\\', '/']).to_string()
}

/// Public address fetched over HTTPS in the background, refreshed on an interval or when the
/// network changes; retried after 30 s on failure.
#[derive(Default)]
pub struct PublicIp {
    state: std::sync::Arc<std::sync::Mutex<PublicIpState>>,
    pub url_v4: Option<String>,
    pub url_v6: Option<String>,
}

#[derive(Default)]
struct PublicIpState {
    v4: Slot,
    v6: Slot,
}

#[derive(Default)]
struct Slot {
    value: String,
    fetched: Option<std::time::Instant>,
    failed: bool,
    fetching: bool,
    network_key: String,
}

impl PublicIp {
    pub fn get(&self, v6: bool, interval_secs: f64, network_key: &str) -> String {
        let url = if v6 {
            self.url_v6.clone().unwrap_or_else(|| "https://api64.ipify.org".into())
        } else {
            self.url_v4.clone().unwrap_or_else(|| "https://api.ipify.org".into())
        };
        let mut g = self.state.lock().unwrap();
        let slot = if v6 { &mut g.v6 } else { &mut g.v4 };
        let age = slot.fetched.map(|t| t.elapsed().as_secs_f64());
        let wait = if slot.failed { 30.0 } else { interval_secs };
        let due = age.is_none_or(|a| a >= wait) || slot.network_key != network_key;
        if due && !slot.fetching {
            slot.fetching = true;
            slot.network_key = network_key.to_string();
            let state = self.state.clone();
            std::thread::spawn(move || {
                let res = crate::util::http_get(&url, std::time::Duration::from_secs(8))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty() && s.len() < 64 && s.chars().all(|c| c.is_ascii_hexdigit() || c == '.' || c == ':'));
                let mut g = state.lock().unwrap();
                let slot = if v6 { &mut g.v6 } else { &mut g.v4 };
                slot.fetching = false;
                slot.fetched = Some(std::time::Instant::now());
                match res {
                    Some(ip) => {
                        slot.failed = false;
                        let changed = slot.value != ip;
                        slot.value = ip;
                        drop(g);
                        if changed {
                            crate::util::request_redraw();
                        }
                    }
                    None => slot.failed = true,
                }
            });
        }
        slot.value.clone()
    }
}
