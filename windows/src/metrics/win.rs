//! Windows metrics: NT system information, PDH counters, IP Helper, WLAN, D3DKMT, battery and
//! storage IOCTLs. Everything works without administrator rights.

#![allow(non_snake_case, clippy::upper_case_acronyms)]

use super::*;
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::core::{GUID, PCWSTR, PWSTR};
use windows::Wdk::Graphics::Direct3D::*;
use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS};
use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Devices::Bluetooth::*;
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Foundation::*;
use windows::Win32::NetworkManagement::IpHelper::*;
use windows::Win32::NetworkManagement::WiFi::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::*;
use windows::Win32::System::Performance::*;
use windows::Win32::System::Power::*;
use windows::Win32::System::ProcessStatus::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::SystemInformation::*;
use windows::Win32::System::WindowsProgramming::GetUserNameW;

// ---------------------------------------------------------------------------
// helpers

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;

pub use crate::util::{from_wide, wide};

unsafe fn from_pwstr(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { p.to_string().unwrap_or_default() }
}

pub fn reg_string(root: HKEY, sub: &str, value: &str) -> Option<String> {
    let (s, v) = (wide(sub), wide(value));
    unsafe {
        let mut size = 0u32;
        let r = RegGetValueW(root, PCWSTR(s.as_ptr()), PCWSTR(v.as_ptr()), RRF_RT_REG_SZ, None, None, Some(&mut size));
        if r.0 != 0 || size == 0 {
            return None;
        }
        let mut buf = vec![0u16; size as usize / 2 + 1];
        let r = RegGetValueW(
            root,
            PCWSTR(s.as_ptr()),
            PCWSTR(v.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut c_void),
            Some(&mut size),
        );
        if r.0 != 0 {
            return None;
        }
        Some(from_wide(&buf))
    }
}

pub fn reg_dword(root: HKEY, sub: &str, value: &str) -> Option<u32> {
    let (s, v) = (wide(sub), wide(value));
    let mut data = 0u32;
    let mut size = 4u32;
    let r = unsafe {
        RegGetValueW(
            root,
            PCWSTR(s.as_ptr()),
            PCWSTR(v.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut data as *mut u32 as *mut c_void),
            Some(&mut size),
        )
    };
    if r.0 == 0 { Some(data) } else { None }
}

/// (value name, data) pairs of a registry key's string values.
pub fn reg_values(root: HKEY, sub: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let s = wide(sub);
    let mut key = HKEY::default();
    unsafe {
        if RegOpenKeyExW(root, PCWSTR(s.as_ptr()), None, KEY_READ, &mut key).0 != 0 {
            return out;
        }
        let mut i = 0;
        loop {
            let mut name = vec![0u16; 16384];
            let mut name_len = name.len() as u32;
            let mut data = vec![0u8; 4096];
            let mut data_len = data.len() as u32;
            let mut ty = 0u32;
            let r = RegEnumValueW(
                key,
                i,
                Some(PWSTR(name.as_mut_ptr())),
                &mut name_len,
                None,
                Some(&mut ty),
                Some(data.as_mut_ptr()),
                Some(&mut data_len),
            );
            if r.0 != 0 {
                break;
            }
            i += 1;
            if ty == 1 || ty == 2 {
                let words: Vec<u16> = data[..data_len as usize].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                out.push((String::from_utf16_lossy(&name[..name_len as usize]), from_wide(&words)));
            }
        }
        let _ = RegCloseKey(key);
    }
    out
}

/// Byte buffer with 8-byte alignment, for the variable-length NT / PDH structures read in place.
struct AlignedBuf {
    words: Vec<u64>,
    len: usize,
}

impl AlignedBuf {
    fn new(len: usize) -> AlignedBuf {
        AlignedBuf { words: vec![0u64; len.div_ceil(8).max(1)], len }
    }
    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.words.as_mut_ptr() as *mut u8
    }
}

impl std::ops::Deref for AlignedBuf {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.words.as_ptr() as *const u8, self.len) }
    }
}

fn nt_query(class: i32, initial: usize) -> Option<AlignedBuf> {
    let mut size = initial;
    for _ in 0..8 {
        let mut buf = AlignedBuf::new(size);
        let mut ret = 0u32;
        let st = unsafe {
            NtQuerySystemInformation(SYSTEM_INFORMATION_CLASS(class), buf.as_mut_ptr() as *mut c_void, size as u32, &mut ret)
        };
        if st.0 >= 0 {
            buf.len = (ret as usize).clamp(1, size);
            return Some(buf);
        }
        // STATUS_INFO_LENGTH_MISMATCH / BUFFER_TOO_SMALL
        size = (ret as usize).max(size * 2) + 64 * 1024;
    }
    None
}

fn sockaddr_to_string(sa: *const u8, len: i32) -> Option<String> {
    if sa.is_null() || len < 8 {
        return None;
    }
    unsafe {
        let family = u16::from_le_bytes([*sa, *sa.add(1)]);
        if family == 2 && len >= 8 {
            let a = std::slice::from_raw_parts(sa.add(4), 4);
            return Some(std::net::Ipv4Addr::new(a[0], a[1], a[2], a[3]).to_string());
        }
        if family == 23 && len >= 24 {
            let a = std::slice::from_raw_parts(sa.add(8), 16);
            let mut b = [0u8; 16];
            b.copy_from_slice(a);
            return Some(std::net::Ipv6Addr::from(b).to_string());
        }
    }
    None
}

fn open_device(path: &str, access: u32) -> Option<HANDLE> {
    let w = wide(path);
    unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .ok()
        .filter(|h| !h.is_invalid())
    }
}

fn ioctl(h: HANDLE, code: u32, input: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut ret = 0u32;
    unsafe {
        DeviceIoControl(
            h,
            code,
            Some(input.as_ptr() as *const c_void),
            input.len() as u32,
            Some(out.as_mut_ptr() as *mut c_void),
            out.len() as u32,
            Some(&mut ret),
            None,
        )
        .ok()
        .map(|_| ret as usize)
    }
}

fn as_bytes<T>(v: &T) -> &[u8] {
    unsafe { std::slice::from_raw_parts(v as *const T as *const u8, std::mem::size_of::<T>()) }
}

fn u128_le(b: &[u8]) -> f64 {
    let mut a = [0u8; 16];
    a.copy_from_slice(&b[..16]);
    u128::from_le_bytes(a) as f64
}

// ---------------------------------------------------------------------------
// NT structures not (fully) described by the metadata

#[repr(C)]
#[derive(Clone, Copy)]
struct ProcessorPerf {
    idle: i64,
    kernel: i64,
    user: i64,
    dpc: i64,
    interrupt: i64,
    interrupt_count: u32,
}

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[repr(C)]
struct SystemProcessInformation {
    next_entry_offset: u32,
    number_of_threads: u32,
    working_set_private_size: i64,
    hard_fault_count: u32,
    number_of_threads_high_watermark: u32,
    cycle_time: u64,
    create_time: i64,
    user_time: i64,
    kernel_time: i64,
    image_name: UnicodeString,
    base_priority: i32,
    unique_process_id: usize,
    inherited_from_unique_process_id: usize,
    handle_count: u32,
    session_id: u32,
    unique_process_key: usize,
    peak_virtual_size: usize,
    virtual_size: usize,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_page_count: usize,
}

#[repr(C)]
struct SystemPageFileInformation {
    next_entry_offset: u32,
    total_size: u32,
    total_in_use: u32,
    peak_usage: u32,
    page_file_name: UnicodeString,
}

// ---------------------------------------------------------------------------
// PDH

struct Pdh {
    query: PDH_HQUERY,
    counters: HashMap<String, Option<PDH_HCOUNTER>>,
    collected_tick: u64,
}

impl Pdh {
    fn new() -> Option<Pdh> {
        let mut q = PDH_HQUERY::default();
        let r = unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut q) };
        if r != 0 {
            return None;
        }
        Some(Pdh { query: q, counters: HashMap::new(), collected_tick: 0 })
    }

    fn counter(&mut self, path: &str) -> Option<PDH_HCOUNTER> {
        if let Some(c) = self.counters.get(path) {
            return *c;
        }
        let w = wide(path);
        let mut c = PDH_HCOUNTER::default();
        let ok = unsafe { PdhAddEnglishCounterW(self.query, PCWSTR(w.as_ptr()), 0, &mut c) } == 0;
        let v = if ok { Some(c) } else { None };
        self.counters.insert(path.to_string(), v);
        if ok {
            unsafe { PdhCollectQueryData(self.query) };
        }
        v
    }

    fn collect(&mut self, tick: u64) {
        if self.collected_tick != tick && !self.counters.is_empty() {
            unsafe { PdhCollectQueryData(self.query) };
            self.collected_tick = tick;
        }
    }

    fn value(&mut self, path: &str) -> Option<f64> {
        let c = self.counter(path)?;
        let mut v = PDH_FMT_COUNTERVALUE::default();
        let r = unsafe { PdhGetFormattedCounterValue(c, PDH_FMT(PDH_FMT_DOUBLE.0 | 0x8000), None, &mut v) };
        if r != 0 || v.CStatus > 1 {
            return None;
        }
        Some(unsafe { v.Anonymous.doubleValue })
    }

    fn array(&mut self, path: &str) -> Vec<(String, f64)> {
        let Some(c) = self.counter(path) else { return Vec::new() };
        let fmt = PDH_FMT(PDH_FMT_DOUBLE.0 | 0x8000);
        let mut size = 0u32;
        let mut count = 0u32;
        let r = unsafe { PdhGetFormattedCounterArrayW(c, fmt, &mut size, &mut count, None) };
        if r != PDH_MORE_DATA || size == 0 {
            return Vec::new();
        }
        // New instances (processes, GPU engines) can appear between the size query and the read:
        // then the call asks for more room again.
        let mut attempt = 0;
        let (buf, items) = loop {
            let mut buf = AlignedBuf::new(size as usize + 4096);
            size = (buf.len() - 16) as u32;
            let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
            let r = unsafe { PdhGetFormattedCounterArrayW(c, fmt, &mut size, &mut count, Some(items)) };
            if r == 0 {
                break (buf, items);
            }
            attempt += 1;
            if r != PDH_MORE_DATA || attempt >= 3 {
                return Vec::new();
            }
        };
        let _keep = &buf;
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count as usize {
            let it = unsafe { &*items.add(i) };
            if it.FmtValue.CStatus > 1 {
                continue;
            }
            let name = unsafe { from_pwstr(it.szName) };
            out.push((name, unsafe { it.FmtValue.Anonymous.doubleValue }));
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Monitor

struct GpuAdapter {
    handle: u32,
    luid: LUID,
    name: String,
    /// HybridDiscrete: the dGPU of a laptop with switchable graphics.
    discrete: bool,
    fan_seen: bool,
    fan_max: f64,
    /// Per-node (engine) running time, 100 ns units, at `sampled`: GPU load the way Task Manager
    /// and System Informer compute it.
    nodes: Vec<i64>,
    sampled: Option<Instant>,
}

/// One ACPI thermal zone, with what is needed to tell a live sensor from a constant the firmware
/// reports (many boards return a fixed 27.8 °C or 40 °C forever).
struct Zone {
    value: f64,
    first_seen: Instant,
    changed: bool,
}

/// A zone that has not moved for this long is a constant, not a sensor.
const ZONE_STATIC_SECS: u64 = 180;

#[derive(Default)]
struct VolState {
    list: Vec<Volume>,
    time: Option<Instant>,
    refreshing: bool,
}

pub struct Monitor {
    tick: u64,
    interval: f64,
    cpu_count: usize,
    cpu_prev: Option<Vec<ProcessorPerf>>,
    cpu_hist: VecDeque<Vec<f64>>,
    cpu_cached: (u64, Vec<f64>),
    cpu_avg: usize,
    net_avg: usize,
    top_cpu_separate: bool,
    load: [f64; 3],
    load_time: Option<Instant>,
    cpu_model: Option<String>,
    base_mhz: Option<f64>,
    mem_cached: (u64, MemoryInfo),
    procs: Arc<Vec<ProcInfo>>,
    proc_gen: u64,
    proc_time: Option<Instant>,
    proc_prev: HashMap<u32, f64>,
    proc_threads: usize,
    proc_count: usize,
    compressed: f64,
    pdh: Option<Pdh>,
    net: HashMap<String, NetIf>,
    net_tick: u64,
    net_prev: HashMap<String, (f64, f64, Instant)>,
    net_hist: HashMap<String, VecDeque<(f64, f64)>>,
    addr_time: Option<Instant>,
    addrs: HashMap<u32, (Vec<String>, Vec<String>, Option<String>)>,
    default_if: (Option<Instant>, String),
    wlan: Option<HANDLE>,
    wifi_cache: (Option<Instant>, Option<WifiInfo>),
    gpus: Option<Vec<GpuAdapter>>,
    gpu_cached: (u64, Vec<GpuInfo>),
    zones: HashMap<String, Zone>,
    zones_tick: u64,
    lhm: super::lhm::Lhm,
    lhm_fan_max: HashMap<String, f64>,
    bat_health: (Option<Instant>, Option<BatteryHealth>),
    ssd: HashMap<usize, (Instant, Option<SsdHealth>)>,
    vols: Arc<Mutex<VolState>>,
    fs_cache: HashMap<String, (u64, Option<Volume>)>,
    bt: (Option<Instant>, String),
    public_ip: PublicIp,
    os: (String, String),
    host: String,
    user: String,
}

impl Monitor {
    pub fn new() -> Monitor {
        let mut si = SYSTEM_INFO::default();
        unsafe { GetSystemInfo(&mut si) };
        let mut m = Monitor {
            tick: 0,
            interval: 1.0,
            cpu_count: si.dwNumberOfProcessors.max(1) as usize,
            cpu_prev: None,
            cpu_hist: VecDeque::new(),
            cpu_cached: (u64::MAX, Vec::new()),
            cpu_avg: 2,
            net_avg: 2,
            top_cpu_separate: false,
            load: [0.0; 3],
            load_time: None,
            cpu_model: None,
            base_mhz: None,
            mem_cached: (u64::MAX, MemoryInfo::default()),
            procs: Arc::new(Vec::new()),
            proc_gen: 0,
            proc_time: None,
            proc_prev: HashMap::new(),
            proc_threads: 0,
            proc_count: 0,
            compressed: 0.0,
            pdh: Pdh::new(),
            net: HashMap::new(),
            net_tick: u64::MAX,
            net_prev: HashMap::new(),
            net_hist: HashMap::new(),
            addr_time: None,
            addrs: HashMap::new(),
            default_if: (None, String::new()),
            wlan: None,
            wifi_cache: (None, None),
            gpus: None,
            gpu_cached: (u64::MAX, Vec::new()),
            zones: HashMap::new(),
            zones_tick: u64::MAX,
            lhm: super::lhm::Lhm::start(),
            lhm_fan_max: HashMap::new(),
            bat_health: (None, None),
            ssd: HashMap::new(),
            vols: Arc::new(Mutex::new(VolState::default())),
            fs_cache: HashMap::new(),
            bt: (None, String::new()),
            public_ip: PublicIp::default(),
            os: os_version(),
            host: hostname(),
            user: username(),
        };
        m.sample_cpu();
        m
    }

    pub fn set_options(&mut self, cpu_avg: usize, net_avg: usize, top_sep: bool, v4: Option<String>, v6: Option<String>) {
        self.cpu_avg = cpu_avg.max(1);
        self.net_avg = net_avg.max(1);
        self.top_cpu_separate = top_sep;
        self.public_ip.url_v4 = v4;
        self.public_ip.url_v6 = v6;
    }

    /// Called once per update, before the template is evaluated.
    pub fn tick(&mut self, interval: f64) {
        self.tick += 1;
        self.interval = interval;
        if let Some(p) = self.pdh.as_mut() {
            p.collect(self.tick);
        }
        self.sample_cpu();
        // Load average emulation: exponentially damped number of busy CPUs.
        let busy = self.cpu_hist.back().and_then(|v| v.first()).copied().unwrap_or(0.0) / 100.0 * self.cpu_count as f64;
        let now = Instant::now();
        let dt = self.load_time.map(|t| t.duration_since(now).as_secs_f64().abs()).unwrap_or(interval).max(0.05);
        self.load_time = Some(now);
        for (i, period) in [60.0, 300.0, 900.0].iter().enumerate() {
            let k = (-dt / period).exp();
            self.load[i] = self.load[i] * k + busy * (1.0 - k);
        }
    }

    // ---- CPU

    fn sample_cpu(&mut self) {
        let n = self.cpu_count;
        let size = n * std::mem::size_of::<ProcessorPerf>();
        let Some(buf) = nt_query(8, size) else { return };
        let count = (buf.len() / std::mem::size_of::<ProcessorPerf>()).min(n);
        let cur: Vec<ProcessorPerf> = (0..count)
            .map(|i| unsafe { std::ptr::read_unaligned((buf.as_ptr() as *const ProcessorPerf).add(i)) })
            .collect();
        if let Some(prev) = &self.cpu_prev {
            let mut per = Vec::with_capacity(count);
            let (mut ti, mut tt) = (0i64, 0i64);
            for (c, p) in cur.iter().zip(prev.iter()) {
                let idle = c.idle - p.idle;
                let total = (c.kernel - p.kernel) + (c.user - p.user);
                ti += idle;
                tt += total;
                per.push(if total > 0 { (1.0 - idle as f64 / total as f64).clamp(0.0, 1.0) * 100.0 } else { 0.0 });
            }
            let mut v = vec![if tt > 0 { (1.0 - ti as f64 / tt as f64).clamp(0.0, 1.0) * 100.0 } else { 0.0 }];
            v.extend(per);
            self.cpu_hist.push_back(v);
            while self.cpu_hist.len() > 16 {
                self.cpu_hist.pop_front();
            }
        }
        self.cpu_prev = Some(cur);
    }

    pub fn cpu_usage(&mut self) -> Vec<f64> {
        if self.cpu_cached.0 == self.tick {
            return self.cpu_cached.1.clone();
        }
        let k = self.cpu_avg.min(self.cpu_hist.len()).max(1);
        let recent: Vec<&Vec<f64>> = self.cpu_hist.iter().rev().take(k).collect();
        let len = recent.first().map(|v| v.len()).unwrap_or(self.cpu_count + 1);
        let mut avg = vec![0.0; len];
        for v in &recent {
            for (i, x) in v.iter().enumerate() {
                if i < len {
                    avg[i] += x / recent.len() as f64;
                }
            }
        }
        self.cpu_cached = (self.tick, avg.clone());
        avg
    }

    pub fn cpu_count(&self) -> usize {
        self.cpu_count
    }

    pub fn cpu_model(&mut self) -> String {
        if self.cpu_model.is_none() {
            let key = "HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0";
            let name = reg_string(HKEY_LOCAL_MACHINE, key, "ProcessorNameString").unwrap_or_else(|| "Unknown CPU".into());
            self.cpu_model = Some(short_cpu_name(&name));
            self.base_mhz = reg_dword(HKEY_LOCAL_MACHINE, key, "~MHz").map(|v| v as f64);
        }
        self.cpu_model.clone().unwrap_or_default()
    }

    pub fn cpu_freq_mhz(&mut self) -> Option<f64> {
        let _ = self.cpu_model();
        let base = self.base_mhz?;
        let perf = self.pdh.as_mut().and_then(|p| p.value("\\Processor Information(_Total)\\% Processor Performance"));
        Some(match perf {
            Some(p) if p > 0.0 => base * p / 100.0,
            _ => base,
        })
    }

    pub fn load_average(&mut self) -> [f64; 3] {
        self.load
    }

    pub fn uptime(&self) -> f64 {
        unsafe { GetTickCount64() as f64 / 1000.0 }
    }

    // ---- memory

    pub fn memory(&mut self) -> MemoryInfo {
        if self.mem_cached.0 == self.tick {
            return self.mem_cached.1.clone();
        }
        let mut ms = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        let _ = unsafe { GlobalMemoryStatusEx(&mut ms) };
        let mut pi = PERFORMANCE_INFORMATION { cb: std::mem::size_of::<PERFORMANCE_INFORMATION>() as u32, ..Default::default() };
        let _ = unsafe { GetPerformanceInfo(&mut pi, pi.cb) };
        let page = pi.PageSize.max(4096) as f64;
        let total = ms.ullTotalPhys as f64;
        let free = ms.ullAvailPhys as f64;
        let used = total - free;
        let wired = pi.KernelNonpaged as f64 * page;
        let (mut swap_total, mut swap_used) = (0.0, 0.0);
        if let Some(buf) = nt_query(18, 4096) {
            let mut off = 0usize;
            while off + std::mem::size_of::<SystemPageFileInformation>() <= buf.len() {
                let e = unsafe { &*(buf.as_ptr().add(off) as *const SystemPageFileInformation) };
                swap_total += e.total_size as f64 * page;
                swap_used += e.total_in_use as f64 * page;
                if e.next_entry_offset == 0 {
                    break;
                }
                off += e.next_entry_offset as usize;
            }
        }
        let _ = self.processes(); // keeps the "Memory Compression" size fresh
        let m = MemoryInfo {
            total,
            used,
            free,
            cached: pi.SystemCache as f64 * page,
            wired,
            app: (used - wired - self.compressed).max(0.0),
            compressed: self.compressed,
            commit: pi.CommitTotal as f64 * page,
            commit_limit: pi.CommitLimit as f64 * page,
            swap_total,
            swap_used,
        };
        self.mem_cached = (self.tick, m.clone());
        m
    }

    // ---- processes

    pub fn processes(&mut self) -> Arc<Vec<ProcInfo>> {
        let due = self.proc_time.is_none_or(|t| t.elapsed().as_secs_f64() >= 1.9_f64.min(self.interval * 2.0).max(0.9));
        if due {
            self.refresh_processes();
        }
        self.procs.clone()
    }

    fn refresh_processes(&mut self) {
        let Some(buf) = nt_query(5, 512 * 1024) else { return };
        let now = Instant::now();
        let elapsed = self.proc_time.map(|t| now.duration_since(t).as_secs_f64()).unwrap_or(0.0);
        let mut ms = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        let _ = unsafe { GlobalMemoryStatusEx(&mut ms) };
        let total_mem = ms.ullTotalPhys.max(1) as f64;
        let mut list = Vec::new();
        let mut times = HashMap::new();
        let mut threads = 0usize;
        let mut off = 0usize;
        loop {
            if off + std::mem::size_of::<SystemProcessInformation>() > buf.len() {
                break;
            }
            let p = unsafe { &*(buf.as_ptr().add(off) as *const SystemProcessInformation) };
            threads += p.number_of_threads as usize;
            let pid = p.unique_process_id as u32;
            let name = if p.image_name.buffer.is_null() || p.image_name.length == 0 {
                if pid == 0 { "Idle".to_string() } else { "System".to_string() }
            } else {
                let s = unsafe { std::slice::from_raw_parts(p.image_name.buffer, p.image_name.length as usize / 2) };
                String::from_utf16_lossy(s)
            };
            let cpu_time = (p.user_time + p.kernel_time) as f64 / 1e7;
            times.insert(pid, cpu_time);
            if name == "Memory Compression" {
                self.compressed = p.working_set_size as f64;
            }
            if pid != 0 {
                let cpu = match (self.proc_prev.get(&pid), elapsed > 0.0) {
                    (Some(prev), true) => {
                        let mut c = (cpu_time - prev).max(0.0) / elapsed * 100.0;
                        if !self.top_cpu_separate {
                            c /= self.cpu_count as f64;
                        }
                        c
                    }
                    _ => 0.0,
                };
                let private = p.working_set_private_size.max(0) as f64;
                let rss = if private > 0.0 { private } else { p.working_set_size as f64 };
                list.push(ProcInfo {
                    pid,
                    name: name.trim_end_matches(".exe").trim_end_matches(".EXE").to_string(),
                    cpu,
                    mem_percent: rss / total_mem * 100.0,
                    rss,
                    vsize: p.virtual_size as f64,
                    cpu_time,
                    threads: p.number_of_threads,
                    user: String::new(),
                });
            }
            if p.next_entry_offset == 0 {
                break;
            }
            off += p.next_entry_offset as usize;
        }
        self.proc_count = list.len();
        self.proc_threads = threads;
        self.proc_prev = times;
        self.proc_time = Some(now);
        self.procs = Arc::new(list);
        self.proc_gen += 1;
    }

    pub fn proc_generation(&self) -> u64 {
        self.proc_gen
    }

    pub fn process_count(&mut self) -> usize {
        let _ = self.processes();
        self.proc_count
    }

    pub fn thread_count(&mut self) -> usize {
        let _ = self.processes();
        self.proc_threads
    }

    // ---- network

    fn refresh_addresses(&mut self) {
        let mut size = 32 * 1024u32;
        let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_SKIP_DNS_SERVER | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_ANYCAST;
        let mut buf: Vec<u64> = Vec::new();
        for _ in 0..4 {
            buf = vec![0u64; size as usize / 8 + 1];
            let r = unsafe { GetAdaptersAddresses(0, flags, None, Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH), &mut size) };
            if r == 0 {
                break;
            }
            if r != 111 {
                // ERROR_BUFFER_OVERFLOW
                return;
            }
        }
        let mut map = HashMap::new();
        let mut p = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !p.is_null() {
            let a = unsafe { &*p };
            let idx = unsafe { a.Anonymous1.Anonymous.IfIndex };
            let (mut v4, mut v6, mut gw) = (Vec::new(), Vec::new(), None);
            let mut u = a.FirstUnicastAddress;
            while !u.is_null() {
                let ua = unsafe { &*u };
                if let Some(s) = sockaddr_to_string(ua.Address.lpSockaddr as *const u8, ua.Address.iSockaddrLength) {
                    if s.contains(':') { v6.push(s) } else { v4.push(s) }
                }
                u = ua.Next;
            }
            let mut g = a.FirstGatewayAddress;
            while !g.is_null() {
                let ga = unsafe { &*g };
                if let Some(s) = sockaddr_to_string(ga.Address.lpSockaddr as *const u8, ga.Address.iSockaddrLength) {
                    if gw.is_none() || (!s.contains(':') && gw.as_ref().is_some_and(|x: &String| x.contains(':'))) {
                        gw = Some(s);
                    }
                }
                g = ga.Next;
            }
            map.insert(idx, (v4, v6, gw));
            p = a.Next;
        }
        self.addrs = map;
        self.addr_time = Some(Instant::now());
    }

    pub fn interfaces(&mut self) -> HashMap<String, NetIf> {
        if self.net_tick == self.tick {
            return self.net.clone();
        }
        self.net_tick = self.tick;
        if self.addr_time.is_none_or(|t| t.elapsed().as_secs() >= 10) {
            self.refresh_addresses();
        }
        let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if unsafe { GetIfTable2(&mut table) }.0 != 0 || table.is_null() {
            return self.net.clone();
        }
        let now = Instant::now();
        let mut result: HashMap<String, NetIf> = HashMap::new();
        unsafe {
            let n = (*table).NumEntries as usize;
            let rows = std::slice::from_raw_parts((*table).Table.as_ptr(), n);
            for r in rows {
                let flags = r.InterfaceAndOperStatusFlags._bitfield;
                let hardware = flags & 1 != 0;
                let filter = flags & 2 != 0;
                if !hardware || filter {
                    continue;
                }
                let name = from_wide(&r.Alias);
                let mut ni = NetIf {
                    name: name.clone(),
                    description: from_wide(&r.Description),
                    wireless: r.Type == 71,
                    up: r.OperStatus.0 == 1,
                    rx_total: r.InOctets as f64,
                    tx_total: r.OutOctets as f64,
                    index: r.InterfaceIndex,
                    ..Default::default()
                };
                if let Some((v4, v6, gw)) = self.addrs.get(&r.InterfaceIndex) {
                    ni.ipv4 = v4.clone();
                    ni.ipv6 = v6.clone();
                    ni.gateway = gw.clone();
                }
                if let Some((prx, ptx, pt)) = self.net_prev.get(&name) {
                    let dt = now.duration_since(*pt).as_secs_f64().max(0.001);
                    let rx = ((ni.rx_total - prx) / dt).max(0.0);
                    let tx = ((ni.tx_total - ptx) / dt).max(0.0);
                    let h = self.net_hist.entry(name.clone()).or_default();
                    h.push_back((rx, tx));
                    while h.len() > self.net_avg {
                        h.pop_front();
                    }
                    ni.rx_speed = h.iter().map(|x| x.0).sum::<f64>() / h.len() as f64;
                    ni.tx_speed = h.iter().map(|x| x.1).sum::<f64>() / h.len() as f64;
                }
                self.net_prev.insert(name.clone(), (ni.rx_total, ni.tx_total, now));
                // Prefer the entry that is up when the alias repeats.
                if result.get(&name).is_none_or(|old| !old.up && ni.up) {
                    result.insert(name, ni);
                }
            }
            FreeMibTable(table as *const c_void);
        }
        self.net = result;
        self.net.clone()
    }

    pub fn default_interface(&mut self) -> String {
        if self.default_if.0.is_some_and(|t| t.elapsed().as_secs() < 5) && !self.default_if.1.is_empty() {
            return self.default_if.1.clone();
        }
        let mut idx = 0u32;
        let dest = u32::from_ne_bytes([1, 1, 1, 1]);
        let ok = unsafe { GetBestInterface(dest, &mut idx) } == 0;
        let nets = self.interfaces();
        let name = nets
            .values()
            .find(|n| ok && n.index == idx)
            .or_else(|| nets.values().filter(|n| n.up && n.gateway.is_some()).max_by(|a, b| a.rx_total.total_cmp(&b.rx_total)))
            .or_else(|| nets.values().find(|n| n.up))
            .map(|n| n.name.clone())
            .unwrap_or_default();
        self.default_if = (Some(Instant::now()), name.clone());
        name
    }

    /// Accepts Windows aliases ("Wi-Fi", "Ethernet") and Unix names: en0/wlan0/wlp* → Wi-Fi,
    /// eth0/enp*/en1 → Ethernet, anything else → the default route interface.
    pub fn resolve_iface(&mut self, name: &str) -> String {
        let nets = self.interfaces();
        let n = name.trim();
        if n.is_empty() {
            return self.default_interface();
        }
        if let Some(k) = nets.keys().find(|k| k.eq_ignore_ascii_case(n)) {
            return k.clone();
        }
        let l = n.to_lowercase();
        let wireless = l == "en0" || l.starts_with("wlan") || l.starts_with("wlp") || l.starts_with("wl") || l == "wifi";
        let wired = l.starts_with("eth") || l.starts_with("enp") || l.starts_with("eno") || l == "en1";
        let pick = |want_wireless: bool| {
            let mut c: Vec<&NetIf> = nets.values().filter(|x| x.wireless == want_wireless).collect();
            c.sort_by_key(|x| (!x.up, x.index));
            c.first().map(|x| x.name.clone())
        };
        if wireless {
            if let Some(x) = pick(true) {
                return x;
            }
        }
        if wired {
            if let Some(x) = pick(false) {
                return x;
            }
        }
        self.default_interface()
    }

    pub fn interface(&mut self, name: &str) -> Option<NetIf> {
        let k = self.resolve_iface(name);
        self.interfaces().remove(&k)
    }

    pub fn gateway(&mut self) -> Option<(String, String)> {
        let d = self.default_interface();
        let n = self.interfaces().remove(&d)?;
        n.gateway.map(|g| (g, d))
    }

    pub fn link_status(&mut self, iface: &str) -> String {
        if iface.to_lowercase().starts_with("awdl") {
            return "N/A".into();
        }
        match self.interface(iface) {
            Some(n) if n.up => "active".into(),
            Some(_) => "inactive".into(),
            None => "N/A".into(),
        }
    }

    pub fn wifi(&mut self, _iface: &str) -> Option<WifiInfo> {
        if self.wifi_cache.0.is_some_and(|t| t.elapsed().as_secs_f64() < 3.0) {
            return self.wifi_cache.1.clone();
        }
        let info = self.query_wifi();
        self.wifi_cache = (Some(Instant::now()), info.clone());
        info
    }

    fn query_wifi(&mut self) -> Option<WifiInfo> {
        unsafe {
            if self.wlan.is_none() {
                let mut ver = 0u32;
                let mut h = HANDLE::default();
                if WlanOpenHandle(2, None, &mut ver, &mut h) != 0 {
                    return None;
                }
                self.wlan = Some(h);
            }
            let h = self.wlan?;
            let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
            if WlanEnumInterfaces(h, None, &mut list) != 0 || list.is_null() {
                return None;
            }
            let n = (*list).dwNumberOfItems as usize;
            let infos = std::slice::from_raw_parts((*list).InterfaceInfo.as_ptr(), n);
            let mut result = None;
            // A connected interface first (Wi-Fi Direct and other virtual adapters come and go).
            let mut order: Vec<&WLAN_INTERFACE_INFO> = infos.iter().collect();
            order.sort_by_key(|it| it.isState != wlan_interface_state_connected);
            for it in order {
                let guid: GUID = it.InterfaceGuid;
                let connected = it.isState == wlan_interface_state_connected;
                let mut size = 0u32;
                let mut data: *mut c_void = std::ptr::null_mut();
                let mut info = if WlanQueryInterface(h, &guid, wlan_intf_opcode_current_connection, None, &mut size, &mut data, None) == 0
                    && !data.is_null()
                {
                    let attrs = &*(data as *const WLAN_CONNECTION_ATTRIBUTES);
                    let a = &attrs.wlanAssociationAttributes;
                    let ssid_len = (a.dot11Ssid.uSSIDLength as usize).min(32);
                    let info = WifiInfo {
                        ssid: String::from_utf8_lossy(&a.dot11Ssid.ucSSID[..ssid_len]).into_owned(),
                        bssid: a.dot11Bssid.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":"),
                        quality: a.wlanSignalQuality,
                        rx_rate_mbps: a.ulRxRate as f64 / 1000.0,
                        tx_rate_mbps: a.ulTxRate as f64 / 1000.0,
                        ..Default::default()
                    };
                    WlanFreeMemory(data);
                    info
                } else if connected {
                    // Windows 11 24H2+: without location access ("Let desktop apps access your
                    // location") the connection attributes are refused, since SSID and BSSID reveal
                    // where the computer is. The interface still says it is connected: name the
                    // network the way the taskbar does, and take the rates from the adapter.
                    let (rx, tx) = link_speed_mbps(&guid);
                    WifiInfo {
                        ssid: network_name(&guid).unwrap_or_else(|| "Wi-Fi".into()),
                        rx_rate_mbps: rx,
                        tx_rate_mbps: tx,
                        ..Default::default()
                    }
                } else {
                    continue;
                };
                let mut d2: *mut c_void = std::ptr::null_mut();
                if WlanQueryInterface(h, &guid, wlan_intf_opcode_rssi, None, &mut size, &mut d2, None) == 0 && !d2.is_null() {
                    info.rssi = *(d2 as *const i32);
                    WlanFreeMemory(d2);
                }
                if info.quality == 0 && info.rssi < 0 {
                    // The mapping Windows uses for signal quality: -100 dBm = 0 %, -50 dBm = 100 %.
                    info.quality = ((info.rssi + 100) * 2).clamp(0, 100) as u32;
                }
                let mut d3: *mut c_void = std::ptr::null_mut();
                if WlanQueryInterface(h, &guid, wlan_intf_opcode_channel_number, None, &mut size, &mut d3, None) == 0
                    && !d3.is_null()
                {
                    info.channel = *(d3 as *const u32);
                    WlanFreeMemory(d3);
                }
                result = Some(info);
                break;
            }
            WlanFreeMemory(list as *const c_void);
            result
        }
    }

    pub fn bluetooth_status(&mut self) -> String {
        if self.bt.0.is_some_and(|t| t.elapsed().as_secs() < 10) {
            return self.bt.1.clone();
        }
        let params = BLUETOOTH_FIND_RADIO_PARAMS { dwSize: std::mem::size_of::<BLUETOOTH_FIND_RADIO_PARAMS>() as u32 };
        let mut radio = HANDLE::default();
        let s = match unsafe { BluetoothFindFirstRadio(&params, &mut radio) } {
            Ok(find) => {
                unsafe {
                    let _ = CloseHandle(radio);
                    let _ = BluetoothFindRadioClose(find);
                }
                "on"
            }
            Err(_) => "off",
        };
        self.bt = (Some(Instant::now()), s.to_string());
        s.into()
    }

    // ---- disks

    pub fn disk_io(&mut self, disk: &str) -> DiskIo {
        let Some(p) = self.pdh.as_mut() else { return DiskIo::default() };
        let d = disk.trim().trim_start_matches("/dev/").to_string();
        if d.is_empty() {
            return DiskIo {
                read: p.value("\\PhysicalDisk(_Total)\\Disk Read Bytes/sec").unwrap_or(0.0),
                write: p.value("\\PhysicalDisk(_Total)\\Disk Write Bytes/sec").unwrap_or(0.0),
            };
        }
        // "disk0", "0", "C:" → the PhysicalDisk instance ("0 C:")
        let want = d.trim_start_matches("disk").to_uppercase();
        let pick = |list: Vec<(String, f64)>| -> f64 {
            list.iter()
                .filter(|(n, _)| n != "_Total")
                .find(|(n, _)| n.split(' ').next() == Some(want.as_str()) || n.to_uppercase().contains(&want))
                .map(|x| x.1)
                .unwrap_or(0.0)
        };
        let r = pick(p.array("\\PhysicalDisk(*)\\Disk Read Bytes/sec"));
        let w = pick(p.array("\\PhysicalDisk(*)\\Disk Write Bytes/sec"));
        DiskIo { read: r, write: w }
    }

    pub fn volumes(&mut self) -> Vec<Volume> {
        let (list, stale, first) = {
            let mut g = self.vols.lock().unwrap();
            let stale = !g.refreshing && g.time.is_none_or(|t| t.elapsed().as_secs() >= 30);
            if stale {
                g.refreshing = true;
            }
            (g.list.clone(), stale, g.time.is_none())
        };
        if stale {
            let state = self.vols.clone();
            let h = std::thread::spawn(move || {
                let v = enumerate_volumes();
                let mut g = state.lock().unwrap();
                let changed = g.list.len() != v.len();
                g.list = v;
                g.time = Some(Instant::now());
                g.refreshing = false;
                drop(g);
                if changed {
                    crate::util::request_redraw();
                }
            });
            if first {
                let start = Instant::now();
                while !h.is_finished() && start.elapsed().as_millis() < 1500 {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                return self.vols.lock().unwrap().list.clone();
            }
        }
        list
    }

    /// Forces the next volumes() call to re-enumerate (drive arrival / removal).
    pub fn invalidate_volumes(&mut self) {
        let mut g = self.vols.lock().unwrap();
        if g.time.is_some() {
            g.time = Some(Instant::now() - std::time::Duration::from_secs(3600));
        }
    }

    pub fn volume(&mut self, path: &str) -> Option<Volume> {
        let k = drive_key(path);
        if let Some(v) = self.volumes().into_iter().find(|v| v.path.eq_ignore_ascii_case(&k)) {
            return Some(v);
        }
        self.file_system(path)
    }

    pub fn file_system(&mut self, path: &str) -> Option<Volume> {
        let k = drive_key(path);
        if let Some((t, v)) = self.fs_cache.get(&k) {
            if *t == self.tick {
                return v.clone();
            }
        }
        let v = volume_info(&k, false);
        self.fs_cache.insert(k, (self.tick, v.clone()));
        v
    }

    pub fn mount_points(&mut self) -> Vec<String> {
        self.volumes().into_iter().map(|v| v.path).collect()
    }

    // ---- power

    pub fn battery(&mut self) -> BatteryInfo {
        let mut s = SYSTEM_POWER_STATUS::default();
        if unsafe { GetSystemPowerStatus(&mut s) }.is_err() {
            return BatteryInfo::default();
        }
        let present = s.BatteryFlag != 128 && s.BatteryFlag != 255 && s.BatteryLifePercent <= 100;
        BatteryInfo {
            present,
            percent: if present { s.BatteryLifePercent as f64 } else { 0.0 },
            on_ac: s.ACLineStatus == 1,
            charging: s.BatteryFlag & 8 != 0,
            seconds_left: if s.BatteryLifeTime != u32::MAX && s.ACLineStatus != 1 { Some(s.BatteryLifeTime as f64) } else { None },
        }
    }

    pub fn battery_health(&mut self) -> Option<BatteryHealth> {
        if !self.bat_health.0.is_some_and(|t| t.elapsed().as_secs() < 60) {
            self.bat_health = (Some(Instant::now()), query_battery_health());
        }
        let mut h = self.bat_health.1.clone()?;
        // Cycles the IOCTL leaves at 0 may still be in the driver's WMI data (polled in the
        // background, so it is asked every time rather than cached with the rest).
        if h.cycles.is_none() {
            h.cycles = self.lhm.battery_cycles();
        }
        // Firmware that tracks no wear reports the design capacity as the full-charge capacity,
        // to the mWh (GIGABYTE AORUS, among others): "100 % health" would be made up.
        if h.full_capacity == h.design_capacity {
            h.wear_unknown = true;
            // GIGABYTE's GetBatteryHealth is a state code, 1 = normal ("Норма" in Control Center),
            // not a percentage.
            h.status = self.lhm.battery_status().filter(|s| *s == 1).map(|_| "Normal".to_string());
        }
        if h.wear_unknown && h.cycles.is_none() && h.status.is_none() {
            return None;
        }
        Some(h)
    }

    pub fn ssd_health(&mut self, idx: usize) -> Option<SsdHealth> {
        if let Some((t, v)) = self.ssd.get(&idx) {
            if t.elapsed().as_secs() < 60 {
                return v.clone();
            }
        }
        let v = query_nvme_health(idx);
        self.ssd.insert(idx, (Instant::now(), v.clone()));
        v
    }

    // ---- GPU, temperatures, fans

    fn adapters(&mut self) -> &mut Vec<GpuAdapter> {
        if self.gpus.is_none() {
            let mut list = Vec::new();
            unsafe {
                let mut e = D3DKMT_ENUMADAPTERS2::default();
                if D3DKMTEnumAdapters2(&mut e).0 >= 0 && e.NumAdapters > 0 {
                    let mut infos = vec![D3DKMT_ADAPTERINFO::default(); e.NumAdapters as usize];
                    e.pAdapters = infos.as_mut_ptr();
                    if D3DKMTEnumAdapters2(&mut e).0 >= 0 {
                        for a in infos.iter().take(e.NumAdapters as usize) {
                            let kind = adapter_type(a.hAdapter).unwrap_or(1);
                            let name = adapter_name(a.hAdapter).unwrap_or_default();
                            // Microsoft Basic Render Driver, display-only adapters (DisplayLink, …).
                            let software = kind & 0x4 != 0 || name.contains("Basic Render") || name.contains("Basic Display");
                            if software || kind & 0x1 == 0 {
                                continue;
                            }
                            list.push(GpuAdapter {
                                handle: a.hAdapter,
                                luid: a.AdapterLuid,
                                name,
                                discrete: kind & 0x10 != 0,
                                fan_seen: false,
                                fan_max: 0.0,
                                nodes: Vec::new(),
                                sampled: None,
                            });
                        }
                    }
                }
            }
            self.gpus = Some(list);
        }
        self.gpus.as_mut().unwrap()
    }

    fn perf_data(handle: u32) -> Option<D3DKMT_ADAPTER_PERFDATA> {
        let mut pd = D3DKMT_ADAPTER_PERFDATA::default();
        let mut q = D3DKMT_QUERYADAPTERINFO {
            hAdapter: handle,
            Type: KMTQAITYPE_ADAPTERPERFDATA,
            pPrivateDriverData: &mut pd as *mut _ as *mut c_void,
            PrivateDriverDataSize: std::mem::size_of::<D3DKMT_ADAPTER_PERFDATA>() as u32,
        };
        let st = unsafe { D3DKMTQueryAdapterInfo(&mut q) };
        if st.0 >= 0 { Some(pd) } else { None }
    }

    /// Running time of every engine (node) of an adapter, in 100 ns units.
    fn node_times(luid: LUID, nodes: u32) -> Vec<i64> {
        (0..nodes.min(256))
            .map(|node| unsafe {
                let mut q = D3DKMT_QUERYSTATISTICS { Type: D3DKMT_QUERYSTATISTICS_NODE, AdapterLuid: luid, ..Default::default() };
                q.Anonymous.QueryNode = D3DKMT_QUERYSTATISTICS_QUERY_NODE { NodeId: node };
                if D3DKMTQueryStatistics(&q).0 >= 0 { q.QueryResult.NodeInformation.GlobalInformation.RunningTime } else { 0 }
            })
            .collect()
    }

    /// Video memory in use and its size, from the kernel's per-segment statistics (as System
    /// Informer reads it): dedicated VRAM for a discrete GPU; for an integrated one, whose
    /// "dedicated" segment is a small BIOS carve-out, the shared system memory it uses.
    fn video_memory(luid: LUID, segments: u32, ram: f64) -> (f64, f64) {
        let (mut ded_used, mut ded_total, mut sh_used, mut sh_total) = (0u64, 0u64, 0u64, 0u64);
        for seg in 0..segments.min(64) {
            unsafe {
                let mut q = D3DKMT_QUERYSTATISTICS { Type: D3DKMT_QUERYSTATISTICS_SEGMENT, AdapterLuid: luid, ..Default::default() };
                q.Anonymous.QuerySegment = D3DKMT_QUERYSTATISTICS_QUERY_SEGMENT { SegmentId: seg };
                if D3DKMTQueryStatistics(&q).0 < 0 {
                    continue;
                }
                let si = q.QueryResult.SegmentInformation;
                // Some drivers (Intel) report an "unlimited" segment, CommitLimit ≈ 2^64: count
                // what is resident in it, not its size.
                let limit = if si.CommitLimit < 1 << 50 { si.CommitLimit } else { 0 };
                if si.Aperture != 0 {
                    sh_used = sh_used.saturating_add(si.BytesResident);
                    sh_total = sh_total.saturating_add(limit);
                } else {
                    ded_used = ded_used.saturating_add(si.BytesResident);
                    ded_total = ded_total.saturating_add(limit);
                }
            }
        }
        if ded_total >= 512 << 20 {
            (ded_used as f64, ded_total as f64)
        } else {
            // Shared GPU memory: Windows lets a GPU take up to half of the RAM, as Task Manager shows.
            (sh_used as f64, if ram > 0.0 { ram / 2.0 } else { sh_total as f64 })
        }
    }

    /// Every GPU, the main one first: the discrete GPU of a hybrid laptop, else the one with the
    /// most video memory. Load is the busiest engine, as in Task Manager.
    pub fn gpus(&mut self) -> Vec<GpuInfo> {
        if self.gpu_cached.0 == self.tick {
            return self.gpu_cached.1.clone();
        }
        let now = Instant::now();
        let ram = self.memory().total;
        let mut out: Vec<(bool, GpuInfo)> = Vec::new();
        let count = self.adapters().len();
        for i in 0..count {
            let ad = &mut self.adapters()[i];
            let (luid, handle) = (ad.luid, ad.handle);
            let q = D3DKMT_QUERYSTATISTICS { Type: D3DKMT_QUERYSTATISTICS_ADAPTER, AdapterLuid: luid, ..Default::default() };
            let (nodes, segments) = if unsafe { D3DKMTQueryStatistics(&q) }.0 >= 0 {
                let a = unsafe { q.QueryResult.AdapterInformation };
                (a.NodeCount, a.NbSegments)
            } else {
                (0, 0)
            };
            let times = Self::node_times(luid, nodes);
            let mut util = None;
            if let Some(prev_t) = ad.sampled {
                let dt = now.duration_since(prev_t).as_secs_f64() * 1e7;
                if dt > 0.0 && ad.nodes.len() == times.len() && !times.is_empty() {
                    util = Some(
                        times.iter().zip(&ad.nodes).map(|(t, p)| (t - p).max(0) as f64 / dt * 100.0).fold(0.0, f64::max).min(100.0),
                    );
                }
            }
            ad.nodes = times;
            ad.sampled = Some(now);
            let (mem_used, mem_total) = Self::video_memory(luid, segments, ram);
            let mut temperature = None;
            let mut fan_rpm = None;
            if let Some(pd) = Self::perf_data(handle) {
                // Deci-degrees Celsius; drivers without a sensor report 0.
                if pd.Temperature > 0 && pd.Temperature < 1500 {
                    temperature = Some(pd.Temperature as f64 / 10.0);
                }
                if pd.FanRPM > 0 && pd.FanRPM < 20000 {
                    ad.fan_seen = true;
                    ad.fan_max = ad.fan_max.max(pd.FanRPM as f64);
                }
                if ad.fan_seen {
                    fan_rpm = Some(pd.FanRPM as f64);
                }
            }
            let info = GpuInfo { util: util.unwrap_or(0.0), mem_used, mem_total, temperature, fan_rpm, name: short_gpu_name(&ad.name) };
            out.push((ad.discrete, info));
        }
        out.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.mem_total.total_cmp(&a.1.mem_total)));
        let mut list: Vec<GpuInfo> = out.into_iter().map(|x| x.1).collect();
        // No kernel statistics: Task Manager's counters, then the hardware monitor.
        if let Some(first) = list.first_mut() {
            if first.temperature.is_none() {
                first.temperature = self.lhm.gpu_temperature().or_else(|| self.lhm.gigabyte().gpu_temp);
            }
        }
        if list.iter().all(|g| g.util == 0.0) {
            let mut util = None;
            if let Some(p) = self.pdh.as_mut() {
                let mut engines: HashMap<String, f64> = HashMap::new();
                for (name, v) in p.array("\\GPU Engine(*)\\Utilization Percentage") {
                    let key = name.split("_luid_").nth(1).unwrap_or(&name).to_string();
                    *engines.entry(key).or_default() += v;
                }
                if !engines.is_empty() {
                    util = Some(engines.values().cloned().fold(0.0, f64::max).min(100.0));
                }
            }
            if let (Some(first), Some(u)) = (list.first_mut(), util.or_else(|| self.lhm.gpu_load())) {
                first.util = u;
            }
        }
        self.gpu_cached = (self.tick, list.clone());
        list
    }

    pub fn gpu(&mut self) -> Option<GpuInfo> {
        self.gpus().into_iter().next()
    }

    pub fn gpu_at(&mut self, i: usize) -> Option<GpuInfo> {
        self.gpus().into_iter().nth(i)
    }

    /// ACPI thermal zones, in °C, with the time each was first seen and whether it ever moved.
    fn refresh_zones(&mut self) {
        if self.zones_tick == self.tick {
            return;
        }
        self.zones_tick = self.tick;
        let Some(p) = self.pdh.as_mut() else { return };
        // Tenths of a kelvin (Windows 10+); the plain counter is whole kelvins.
        let mut raw: Vec<(String, f64)> = p
            .array("\\Thermal Zone Information(*)\\High Precision Temperature")
            .into_iter()
            .map(|(n, k)| (n, k / 10.0))
            .collect();
        if raw.is_empty() {
            raw = p.array("\\Thermal Zone Information(*)\\Temperature");
        }
        let now = Instant::now();
        let mut seen = std::collections::HashSet::new();
        for (name, k) in raw {
            if k <= 200.0 {
                continue;
            }
            let c = k - 273.15;
            if !(5.0..130.0).contains(&c) {
                continue;
            }
            seen.insert(name.clone());
            let z = self.zones.entry(name).or_insert(Zone { value: c, first_seen: now, changed: false });
            if (z.value - c).abs() > 0.05 {
                z.changed = true;
            }
            z.value = c;
        }
        self.zones.retain(|n, _| seen.contains(n));
    }

    /// ACPI zones that behave like sensors: only those seen to change. Firmware stubs report a
    /// constant (\_TZ.TZ00 at 27.85 °C on many Intel laptops), so a zone is not trusted until it
    /// moves.
    fn live_zones(&mut self) -> Vec<Sensor> {
        self.refresh_zones();
        let mut v: Vec<Sensor> = self
            .zones
            .iter()
            .filter(|(_, z)| z.changed)
            .map(|(n, z)| Sensor { name: n.clone(), value: z.value })
            .collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    pub fn temperatures(&mut self) -> Vec<Sensor> {
        let mut out = self.live_zones();
        for s in self.lhm.sensors() {
            if s.kind == "Temperature" && s.value > 1.0 && s.value < 150.0 {
                out.push(Sensor { name: format!("{} {}", s.hardware().trim_start_matches('/'), s.name), value: s.value });
            }
        }
        let gb = self.lhm.gigabyte();
        if let Some(t) = gb.cpu_temp {
            out.push(Sensor { name: "GIGABYTE CPU".into(), value: t });
        }
        if let Some(t) = gb.gpu_temp {
            out.push(Sensor { name: "GIGABYTE GPU".into(), value: t });
        }
        if let Some(t) = self.gpu_temperature() {
            out.push(Sensor { name: "GPU".into(), value: t });
        }
        out
    }

    /// Every ACPI zone, constants included, for `--sensors`.
    pub fn thermal_zones(&mut self) -> Vec<(String, f64, &'static str)> {
        self.refresh_zones();
        let mut v: Vec<(String, f64, &'static str)> = self
            .zones
            .iter()
            .map(|(n, z)| {
                let state = if z.changed {
                    "live"
                } else if z.first_seen.elapsed().as_secs() < ZONE_STATIC_SECS {
                    "not changed yet, not shown until it does"
                } else {
                    "constant, ignored"
                };
                (n.clone(), z.value, state)
            })
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    pub fn hw_monitor(&self) -> Option<&'static str> {
        self.lhm.source()
    }

    pub fn wait_hw_monitor(&self) {
        self.lhm.wait_first(std::time::Duration::from_secs(3));
    }

    /// CPU temperature. Windows has no API for the die temperature: it comes from
    /// LibreHardwareMonitor / OpenHardwareMonitor when one is running. Otherwise an ACPI zone
    /// named like the CPU, then the hottest zone that is a real sensor; zones that report a
    /// constant are skipped, so the theme shows a dash rather than a made-up number.
    pub fn cpu_temperature(&mut self, _max: bool) -> Option<f64> {
        if let Some(t) = self.lhm.cpu_temperature() {
            return Some(t);
        }
        // GIGABYTE laptops: the embedded controller's CPU sensor (WinConky as administrator).
        if let Some(t) = self.lhm.gigabyte().cpu_temp {
            return Some(t);
        }
        let zones = self.live_zones();
        let cpu: Vec<&Sensor> = zones
            .iter()
            .filter(|s| {
                let n = s.name.to_uppercase();
                n.contains("CPU") || n.contains("PROC") || n.contains("PKG") || n.contains("CORE")
            })
            .collect();
        let pick = if cpu.is_empty() { zones.iter().collect::<Vec<_>>() } else { cpu };
        pick.iter().map(|s| s.value).reduce(f64::max)
    }

    pub fn gpu_temperature(&mut self) -> Option<f64> {
        self.gpu().and_then(|g| g.temperature)
    }

    pub fn temperature(&mut self, matching: &str) -> Option<f64> {
        let m = matching.to_lowercase();
        if m == "gpu" {
            return self.gpu_temperature();
        }
        if m == "cpu" {
            return self.cpu_temperature(false);
        }
        self.temperatures().into_iter().find(|s| s.name.to_lowercase().contains(&m)).map(|s| s.value)
    }

    /// Fans: from the hardware monitor when it runs (motherboard and GPU), else the GPU driver's.
    /// (rpm, highest rpm seen)
    fn fans(&mut self) -> Vec<(f64, f64)> {
        let lhm = self.lhm.fans();
        let gb = self.lhm.gigabyte().fans;
        if lhm.is_empty() && !gb.is_empty() {
            return gb
                .into_iter()
                .map(|(name, rpm)| {
                    let max = self.lhm_fan_max.entry(format!("gigabyte/{name}")).or_insert(0.0);
                    *max = max.max(rpm);
                    (rpm, *max)
                })
                .collect();
        }
        if !lhm.is_empty() {
            return lhm
                .into_iter()
                .map(|f| {
                    let max = self.lhm_fan_max.entry(f.identifier.clone()).or_insert(0.0);
                    *max = max.max(f.value);
                    (f.value, *max)
                })
                .collect();
        }
        let _ = self.gpu();
        let list: Vec<(u32, f64)> = self.adapters().iter().filter(|a| a.fan_seen).map(|a| (a.handle, a.fan_max)).collect();
        list.into_iter().map(|(h, max)| (Self::perf_data(h).map(|p| p.FanRPM as f64).unwrap_or(0.0), max)).collect()
    }

    pub fn fan_count(&mut self) -> usize {
        self.fans().len()
    }

    pub fn fan_rpm(&mut self, i: usize) -> Option<f64> {
        self.fans().get(i).map(|f| f.0)
    }

    pub fn fan_max(&mut self, i: usize) -> Option<f64> {
        self.fans().get(i).map(|f| f.1.max(2500.0))
    }

    pub fn fan_min(&mut self, i: usize) -> Option<f64> {
        if i < self.fan_count() { Some(0.0) } else { None }
    }

    // ---- misc

    pub fn public_ip(&mut self, v6: bool, interval_secs: f64) -> String {
        let d = self.default_interface();
        let key = format!("{}|{}", d, self.interfaces().get(&d).and_then(|n| n.ipv4.first().cloned()).unwrap_or_default());
        self.public_ip.get(v6, interval_secs, &key)
    }

    pub fn os_name(&self) -> String {
        self.os.0.clone()
    }

    pub fn kernel(&self) -> String {
        self.os.1.clone()
    }

    pub fn hostname(&self) -> String {
        self.host.clone()
    }

    pub fn user(&self) -> String {
        self.user.clone()
    }
}

/// "13th Gen Intel(R) Core(TM) i7-13700K", "AMD Ryzen 7 5800X 8-Core Processor",
/// "Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz" -> "Intel Core i7-13700K", "AMD Ryzen 7 5800X", "Intel Core i5-8250U".
/// D3DKMT_ADAPTERTYPE bits: 0x1 render, 0x4 software, 0x10 hybrid discrete, 0x20 hybrid integrated.
fn adapter_type(handle: u32) -> Option<u32> {
    let mut t = D3DKMT_ADAPTERTYPE::default();
    let mut q = D3DKMT_QUERYADAPTERINFO {
        hAdapter: handle,
        Type: KMTQAITYPE_ADAPTERTYPE,
        pPrivateDriverData: &mut t as *mut _ as *mut c_void,
        PrivateDriverDataSize: std::mem::size_of::<D3DKMT_ADAPTERTYPE>() as u32,
    };
    if unsafe { D3DKMTQueryAdapterInfo(&mut q) }.0 >= 0 { Some(unsafe { t.Anonymous.Value }) } else { None }
}

/// The adapter's marketing name, as Device Manager shows it.
fn adapter_name(handle: u32) -> Option<String> {
    let mut r = Box::<D3DKMT_ADAPTERREGISTRYINFO>::default();
    let mut q = D3DKMT_QUERYADAPTERINFO {
        hAdapter: handle,
        Type: KMTQAITYPE_ADAPTERREGISTRYINFO,
        pPrivateDriverData: &mut *r as *mut _ as *mut c_void,
        PrivateDriverDataSize: std::mem::size_of::<D3DKMT_ADAPTERREGISTRYINFO>() as u32,
    };
    if unsafe { D3DKMTQueryAdapterInfo(&mut q) }.0 >= 0 {
        let n = from_wide(&r.AdapterString);
        if !n.trim().is_empty() {
            return Some(n.trim().to_string());
        }
    }
    let mut d = Box::<D3DKMT_DRIVER_DESCRIPTION>::default();
    let mut q = D3DKMT_QUERYADAPTERINFO {
        hAdapter: handle,
        Type: KMTQAITYPE_DRIVER_DESCRIPTION,
        pPrivateDriverData: &mut *d as *mut _ as *mut c_void,
        PrivateDriverDataSize: std::mem::size_of::<D3DKMT_DRIVER_DESCRIPTION>() as u32,
    };
    if unsafe { D3DKMTQueryAdapterInfo(&mut q) }.0 >= 0 {
        let n = from_wide(&d.DriverDescription);
        if !n.trim().is_empty() {
            return Some(n.trim().to_string());
        }
    }
    None
}

/// "NVIDIA GeForce RTX 3060 Laptop GPU" → "GeForce RTX 3060 Laptop",
/// "Intel(R) UHD Graphics" → "Intel UHD Graphics", "AMD Radeon(TM) 780M Graphics" → "Radeon 780M Graphics".
fn short_gpu_name(raw: &str) -> String {
    let mut s = raw.replace("(R)", "").replace("(TM)", "").replace("(tm)", "");
    for prefix in ["NVIDIA ", "AMD "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.to_string();
        }
    }
    if let Some(rest) = s.strip_suffix(" Laptop GPU") {
        s = format!("{rest} Laptop");
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn short_cpu_name(raw: &str) -> String {
    let mut s = raw.replace("(R)", "").replace("(r)", "").replace("(TM)", "").replace("(tm)", "");
    if let Some(i) = s.find(" @ ") {
        s.truncate(i);
    }
    if let Some(i) = s.find(" with Radeon") {
        s.truncate(i);
    }
    let words: Vec<&str> = s.split_whitespace().collect();
    let mut out: Vec<&str> = Vec::new();
    for (i, w) in words.iter().enumerate() {
        let lw = w.to_ascii_lowercase();
        let core_count = lw.ends_with("-core") || lw.ends_with("-cores");
        let generation = i == 0 && words.get(1).is_some_and(|n| n.eq_ignore_ascii_case("gen"));
        if core_count || generation || (i == 1 && lw == "gen") || lw == "processor" || lw == "cpu" {
            continue;
        }
        out.push(w);
    }
    if out.is_empty() { raw.trim().to_string() } else { out.join(" ") }
}

fn os_version() -> (String, String) {
    let mut v = OSVERSIONINFOW { dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
    let _ = unsafe { RtlGetVersion(&mut v) };
    let key = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion";
    let display = reg_string(HKEY_LOCAL_MACHINE, key, "DisplayVersion").unwrap_or_default();
    let server = reg_string(HKEY_LOCAL_MACHINE, key, "InstallationType").is_some_and(|t| t.eq_ignore_ascii_case("server"));
    let product = reg_string(HKEY_LOCAL_MACHINE, key, "ProductName").unwrap_or_default();
    let name = if server && product.starts_with("Windows Server") {
        // "Windows Server 2025 Datacenter" -> "Windows Server 2025"
        product.split_whitespace().take(3).collect::<Vec<_>>().join(" ")
    } else if v.dwMajorVersion >= 10 && v.dwBuildNumber >= 22000 {
        "Windows 11".to_string()
    } else if v.dwMajorVersion >= 10 {
        "Windows 10".to_string()
    } else {
        format!("Windows {}.{}", v.dwMajorVersion, v.dwMinorVersion)
    };
    let full = if display.is_empty() { name } else { format!("{name} {display}") };
    (full, format!("{}.{}.{}", v.dwMajorVersion, v.dwMinorVersion, v.dwBuildNumber))
}

fn hostname() -> String {
    let mut buf = vec![0u16; 256];
    let mut n = buf.len() as u32;
    unsafe {
        if GetComputerNameExW(ComputerNamePhysicalDnsHostname, Some(PWSTR(buf.as_mut_ptr())), &mut n).is_ok() {
            return String::from_utf16_lossy(&buf[..n as usize]);
        }
    }
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

fn username() -> String {
    let mut buf = vec![0u16; 257];
    let mut n = buf.len() as u32;
    unsafe {
        if GetUserNameW(Some(PWSTR(buf.as_mut_ptr())), &mut n).is_ok() {
            return from_wide(&buf);
        }
    }
    std::env::var("USERNAME").unwrap_or_default()
}

// ---- volumes

fn bus_type(drive: &str) -> Option<i32> {
    let h = open_device(&format!("\\\\.\\{drive}"), 0)?;
    let q = STORAGE_PROPERTY_QUERY { PropertyId: StorageDeviceProperty, QueryType: PropertyStandardQuery, AdditionalParameters: [0] };
    let mut out = vec![0u8; 1024];
    let r = ioctl(h, IOCTL_STORAGE_QUERY_PROPERTY, as_bytes(&q), &mut out);
    unsafe {
        let _ = CloseHandle(h);
    }
    r?;
    let d = unsafe { &*(out.as_ptr() as *const STORAGE_DEVICE_DESCRIPTOR) };
    Some(d.BusType.0)
}

fn volume_info(drive: &str, classify: bool) -> Option<Volume> {
    let root = format!("{drive}\\");
    let w = wide(&root);
    let ty = unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) };
    if ty <= 1 {
        return None;
    }
    let mut label = vec![0u16; 261];
    let mut fs = vec![0u16; 261];
    let has_media = unsafe {
        GetVolumeInformationW(PCWSTR(w.as_ptr()), Some(&mut label), None, None, None, Some(&mut fs)).is_ok()
    };
    if !has_media && ty != DRIVE_REMOTE {
        return None;
    }
    let (mut free, mut total) = (0u64, 0u64);
    let _ = unsafe { GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), Some(&mut free), Some(&mut total), None) };
    let mut kind = match ty {
        DRIVE_REMOVABLE => "external",
        DRIVE_REMOTE => "network",
        DRIVE_CDROM => "optical",
        _ => "internal",
    }
    .to_string();
    if classify && ty == DRIVE_FIXED {
        if let Some(b) = bus_type(drive) {
            if b == BusTypeUsb.0 || b == 12 || b == 13 {
                kind = "external".into(); // USB, SD, MMC
            }
        }
    }
    let mut name = from_wide(&label);
    if name.is_empty() {
        name = match kind.as_str() {
            "network" => "Network Drive".into(),
            "external" => "USB Drive".into(),
            "optical" => "DVD Drive".into(),
            _ => "Local Disk".into(),
        };
    }
    Some(Volume {
        path: drive.to_string(),
        name: format!("{name} ({drive})"),
        kind,
        fs_type: from_wide(&fs),
        size: total as f64,
        free: free as f64,
    })
}

fn enumerate_volumes() -> Vec<Volume> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| volume_info(&format!("{}:", (b'A' + i) as char), true))
        .collect()
}

// ---- Wi-Fi without location access

/// Receive / transmit link rates of an adapter, in Mb/s.
fn link_speed_mbps(guid: &GUID) -> (f64, f64) {
    unsafe {
        let mut row = MIB_IF_ROW2::default();
        if ConvertInterfaceGuidToLuid(guid, &mut row.InterfaceLuid).0 != 0 || GetIfEntry2(&mut row).0 != 0 {
            return (0.0, 0.0);
        }
        let mbps = |bps: u64| if bps == 0 || bps == u64::MAX { 0.0 } else { bps as f64 / 1e6 };
        (mbps(row.ReceiveLinkSpeed), mbps(row.TransmitLinkSpeed))
    }
}

/// The name Windows gives the network an adapter is connected to (for Wi-Fi, normally the SSID),
/// from the Network List Manager, which needs no location access.
fn network_name(adapter: &GUID) -> Option<String> {
    use windows::Win32::Networking::NetworkListManager::*;
    use windows::Win32::System::Com::*;
    unsafe {
        // Fine if COM is already initialised on this thread in another mode.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let nlm: INetworkListManager = CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL).ok()?;
        let conns = nlm.GetNetworkConnections().ok()?;
        loop {
            let mut item: [Option<INetworkConnection>; 1] = [None];
            let mut fetched = 0u32;
            if conns.Next(&mut item, Some(&mut fetched)).is_err() || fetched == 0 {
                return None;
            }
            let c = item[0].take()?;
            if c.GetAdapterId().ok().as_ref() == Some(adapter) {
                let name = c.GetNetwork().ok()?.GetName().ok()?;
                let name = String::from_utf16_lossy(&name);
                return if name.is_empty() { None } else { Some(name) };
            }
        }
    }
}

// ---- battery

/// Device paths of every battery interface (GUID_DEVICE_BATTERY).
fn battery_paths() -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let Ok(info) = SetupDiGetClassDevsW(Some(&GUID_DEVCLASS_BATTERY), PCWSTR::null(), None, DIGCF_PRESENT | DIGCF_DEVICEINTERFACE) else {
            return out;
        };
        for index in 0..8u32 {
            let mut did = SP_DEVICE_INTERFACE_DATA { cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32, ..Default::default() };
            if SetupDiEnumDeviceInterfaces(info, None, &GUID_DEVCLASS_BATTERY, index, &mut did).is_err() {
                break;
            }
            let mut need = 0u32;
            let _ = SetupDiGetDeviceInterfaceDetailW(info, &did, None, 0, Some(&mut need), None);
            if need == 0 {
                continue;
            }
            let mut buf = AlignedBuf::new(need as usize + 8);
            let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            if SetupDiGetDeviceInterfaceDetailW(info, &did, Some(detail), need, None, None).is_ok() {
                let path_ptr = std::ptr::addr_of!((*detail).DevicePath) as *const u16;
                let len = (0..).take_while(|&i| *path_ptr.add(i) != 0).count();
                out.push(String::from_utf16_lossy(std::slice::from_raw_parts(path_ptr, len)));
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(info);
    }
    out
}

fn query_battery_health() -> Option<BatteryHealth> {
    // Every battery the system has (some laptops have two, and the first interface is not always
    // the system battery): capacities add up, cycles are the most worn one's.
    let all: Vec<BatteryHealth> = battery_paths().iter().filter_map(|p| battery_from_device(p)).collect();
    let first = all.first()?.clone();
    Some(BatteryHealth {
        design_capacity: all.iter().map(|h| h.design_capacity).sum(),
        full_capacity: all.iter().map(|h| h.full_capacity).sum(),
        cycles: all.iter().filter_map(|h| h.cycles).max(),
        temperature: first.temperature.or_else(|| all.iter().find_map(|h| h.temperature)),
        wear_unknown: false,
        status: None,
    })
}

fn battery_from_device(path: &str) -> Option<BatteryHealth> {
    let h = open_device(path, 0x8000_0000 | 0x4000_0000)?; // GENERIC_READ | GENERIC_WRITE
    let mut tag_out = [0u8; 4];
    let wait = 0u32;
    let tag = ioctl(h, IOCTL_BATTERY_QUERY_TAG, &wait.to_le_bytes(), &mut tag_out).map(|_| u32::from_le_bytes(tag_out));
    let mut res = None;
    if let Some(tag) = tag.filter(|t| *t != 0) {
        let q = BATTERY_QUERY_INFORMATION { BatteryTag: tag, InformationLevel: BatteryInformation, AtRate: 0 };
        let mut bi = BATTERY_INFORMATION::default();
        let out = unsafe {
            std::slice::from_raw_parts_mut(&mut bi as *mut _ as *mut u8, std::mem::size_of::<BATTERY_INFORMATION>())
        };
        // BATTERY_SYSTEM_BATTERY: not a peripheral's battery.
        if ioctl(h, IOCTL_BATTERY_QUERY_INFORMATION, as_bytes(&q), out).is_some()
            && bi.DesignedCapacity > 0
            && bi.Capabilities & 0x8000_0000 != 0
        {
            let mut health = BatteryHealth {
                design_capacity: bi.DesignedCapacity,
                full_capacity: bi.FullChargedCapacity,
                cycles: if bi.CycleCount > 0 { Some(bi.CycleCount) } else { None },
                temperature: None,
                wear_unknown: false,
                status: None,
            };
            let qt = BATTERY_QUERY_INFORMATION { BatteryTag: tag, InformationLevel: BatteryTemperature, AtRate: 0 };
            let mut t = [0u8; 4];
            if ioctl(h, IOCTL_BATTERY_QUERY_INFORMATION, as_bytes(&qt), &mut t).is_some() {
                let k = u32::from_le_bytes(t) as f64 / 10.0;
                if k > 250.0 && k < 400.0 {
                    health.temperature = Some(k - 273.15);
                }
            }
            res = Some(health);
        }
    }
    unsafe {
        let _ = CloseHandle(h);
    }
    res
}

// ---- NVMe SMART / health log

fn query_nvme_health(index: usize) -> Option<SsdHealth> {
    let path = format!("\\\\.\\PhysicalDrive{index}");
    let h = open_device(&path, 0).or_else(|| open_device(&path, 0x8000_0000))?;
    let mut model = String::new();
    {
        let q = STORAGE_PROPERTY_QUERY { PropertyId: StorageDeviceProperty, QueryType: PropertyStandardQuery, AdditionalParameters: [0] };
        let mut out = vec![0u8; 1024];
        if let Some(n) = ioctl(h, IOCTL_STORAGE_QUERY_PROPERTY, as_bytes(&q), &mut out) {
            let d = unsafe { &*(out.as_ptr() as *const STORAGE_DEVICE_DESCRIPTOR) };
            let off = d.ProductIdOffset as usize;
            if off > 0 && off < n {
                let end = out[off..n].iter().position(|&b| b == 0).map(|e| off + e).unwrap_or(n);
                model = String::from_utf8_lossy(&out[off..end]).trim().to_string();
            }
        }
    }
    // STORAGE_PROPERTY_QUERY header (8 bytes) followed by STORAGE_PROTOCOL_SPECIFIC_DATA and 512 bytes of log.
    let psd_size = std::mem::size_of::<STORAGE_PROTOCOL_SPECIFIC_DATA>();
    let total = 8 + psd_size + 512;
    let mut buf = vec![0u8; total];
    buf[0..4].copy_from_slice(&StorageDeviceProtocolSpecificProperty.0.to_le_bytes());
    buf[4..8].copy_from_slice(&PropertyStandardQuery.0.to_le_bytes());
    let psd = STORAGE_PROTOCOL_SPECIFIC_DATA {
        ProtocolType: ProtocolTypeNvme,
        DataType: NVMeDataTypeLogPage.0 as u32,
        ProtocolDataRequestValue: 2,
        ProtocolDataRequestSubValue: 0,
        ProtocolDataOffset: psd_size as u32,
        ProtocolDataLength: 512,
        ..Default::default()
    };
    buf[8..8 + psd_size].copy_from_slice(as_bytes(&psd));
    let mut out = vec![0u8; total];
    let r = ioctl(h, IOCTL_STORAGE_QUERY_PROPERTY, &buf, &mut out);
    unsafe {
        let _ = CloseHandle(h);
    }
    r?;
    // Output: STORAGE_PROTOCOL_DATA_DESCRIPTOR { Version, Size, ProtocolSpecificData } + data at
    // 8 + ProtocolDataOffset.
    let data_off = u32::from_le_bytes([out[8 + 16], out[8 + 17], out[8 + 18], out[8 + 19]]) as usize;
    let start = 8 + data_off;
    if start + 512 > out.len() {
        return None;
    }
    let log = &out[start..start + 512];
    let temp_k = u16::from_le_bytes([log[1], log[2]]) as f64;
    Some(SsdHealth {
        model,
        critical_warning: log[0] as u32,
        temperature: if temp_k > 200.0 { Some(temp_k - 273.15) } else { None },
        available_spare: log[3] as u32,
        spare_threshold: log[4] as u32,
        percent_used: log[5] as u32,
        bytes_read: u128_le(&log[32..48]) * 512_000.0,
        bytes_written: u128_le(&log[48..64]) * 512_000.0,
        power_cycles: u128_le(&log[112..128]),
        power_on_hours: u128_le(&log[128..144]),
        unsafe_shutdowns: u128_le(&log[144..160]),
        media_errors: u128_le(&log[160..176]),
    })
}

/// Installed fonts: (registry display name, full file path).
pub fn font_files() -> Vec<(String, std::path::PathBuf)> {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let sys_fonts = std::path::PathBuf::from(&windir).join("Fonts");
    let key = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Fonts";
    let mut out = Vec::new();
    for (root, is_user) in [(HKEY_LOCAL_MACHINE, false), (HKEY_CURRENT_USER, true)] {
        for (name, file) in reg_values(root, key) {
            let p = std::path::PathBuf::from(&file);
            let full = if p.is_absolute() {
                p
            } else if is_user {
                std::env::var("LOCALAPPDATA")
                    .map(|l| std::path::PathBuf::from(l).join("Microsoft\\Windows\\Fonts").join(&file))
                    .unwrap_or_else(|_| sys_fonts.join(&file))
            } else {
                sys_fonts.join(&file)
            };
            out.push((name, full));
        }
    }
    out
}

// ---- --report: raw data, to see what a given machine provides

fn battery_string(h: HANDLE, tag: u32, level: BATTERY_QUERY_INFORMATION_LEVEL) -> String {
    let q = BATTERY_QUERY_INFORMATION { BatteryTag: tag, InformationLevel: level, AtRate: 0 };
    let mut buf = [0u8; 512];
    match ioctl(h, IOCTL_BATTERY_QUERY_INFORMATION, as_bytes(&q), &mut buf) {
        Some(n) => {
            let w: Vec<u16> = buf[..n.min(512)].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            from_wide(&w)
        }
        None => format!("(error {})", unsafe { GetLastError().0 }),
    }
}

fn battery_raw(path: &str) -> Vec<String> {
    let mut out = vec![format!("device {path}")];
    let Some(h) = open_device(path, 0x8000_0000 | 0x4000_0000) else {
        out.push(format!("  open failed (error {})", unsafe { GetLastError().0 }));
        return out;
    };
    let mut tag_out = [0u8; 4];
    let tag = ioctl(h, IOCTL_BATTERY_QUERY_TAG, &0u32.to_le_bytes(), &mut tag_out).map(|_| u32::from_le_bytes(tag_out));
    match tag.filter(|t| *t != 0) {
        None => out.push(format!("  no battery tag (error {})", unsafe { GetLastError().0 })),
        Some(tag) => {
            let q = BATTERY_QUERY_INFORMATION { BatteryTag: tag, InformationLevel: BatteryInformation, AtRate: 0 };
            let mut bi = BATTERY_INFORMATION::default();
            let buf = unsafe { std::slice::from_raw_parts_mut(&mut bi as *mut _ as *mut u8, std::mem::size_of::<BATTERY_INFORMATION>()) };
            match ioctl(h, IOCTL_BATTERY_QUERY_INFORMATION, as_bytes(&q), buf) {
                Some(n) => out.push(format!(
                    "  BATTERY_INFORMATION ({n} bytes): Capabilities=0x{:08x} Technology={} Chemistry={:?} Designed={} FullCharged={} Alert1={} Alert2={} CriticalBias={} CycleCount={}",
                    bi.Capabilities,
                    bi.Technology,
                    String::from_utf8_lossy(&bi.Chemistry),
                    bi.DesignedCapacity,
                    bi.FullChargedCapacity,
                    bi.DefaultAlert1,
                    bi.DefaultAlert2,
                    bi.CriticalBias,
                    bi.CycleCount
                )),
                None => out.push(format!("  BatteryInformation failed (error {})", unsafe { GetLastError().0 })),
            }
            out.push(format!("  name: {}", battery_string(h, tag, BatteryDeviceName)));
            out.push(format!("  manufacturer: {}", battery_string(h, tag, BatteryManufactureName)));
            let qt = BATTERY_QUERY_INFORMATION { BatteryTag: tag, InformationLevel: BatteryTemperature, AtRate: 0 };
            let mut t = [0u8; 4];
            match ioctl(h, IOCTL_BATTERY_QUERY_INFORMATION, as_bytes(&qt), &mut t) {
                Some(_) => out.push(format!("  temperature: {} (tenths of K)", u32::from_le_bytes(t))),
                None => out.push(format!("  temperature: not reported (error {})", unsafe { GetLastError().0 })),
            }
        }
    }
    unsafe {
        let _ = CloseHandle(h);
    }
    out
}

impl Monitor {
    /// Everything WinConky can read on this machine, raw, for `--report`.
    pub fn report(&mut self) -> String {
        use std::fmt::Write;
        let mut r = String::new();
        let _ = writeln!(r, "WinConky {} report", crate::eval::APP_VERSION);
        let _ = writeln!(r, "OS: {} ({})", self.os_name(), self.kernel());
        let _ = writeln!(r, "CPU: {}", self.cpu_model());

        // Warm-up: rates need two samples, the hardware monitor thread its first poll.
        self.lhm.wait_first(std::time::Duration::from_secs(3));
        self.tick(1.0);
        let _ = self.gpus();
        let _ = self.temperatures();
        std::thread::sleep(std::time::Duration::from_millis(1000));
        self.tick(1.0);

        let _ = writeln!(r, "\n== Machine (WMI)");
        for (ns, q, p) in [
            ("ROOT\\CIMV2", "SELECT Manufacturer, Model, SystemFamily FROM Win32_ComputerSystem", &["Manufacturer", "Model", "SystemFamily"][..]),
            ("ROOT\\CIMV2", "SELECT Name, AdapterRAM, DriverVersion, VideoProcessor FROM Win32_VideoController", &["Name", "AdapterRAM", "DriverVersion", "VideoProcessor"][..]),
        ] {
            report_wmi(&mut r, ns, q, p);
        }

        let _ = writeln!(r, "\n== GPU adapters (D3DKMT)");
        let list: Vec<(u32, LUID, String, bool)> = self.adapters().iter().map(|a| (a.handle, a.luid, a.name.clone(), a.discrete)).collect();
        if list.is_empty() {
            let _ = writeln!(r, "none");
        }
        for (handle, luid, name, discrete) in list {
            let _ = writeln!(
                r,
                "{name}: type=0x{:x} discrete={discrete} luid={:08x}:{:08x}",
                adapter_type(handle).unwrap_or(0),
                luid.HighPart,
                luid.LowPart
            );
            let q = D3DKMT_QUERYSTATISTICS { Type: D3DKMT_QUERYSTATISTICS_ADAPTER, AdapterLuid: luid, ..Default::default() };
            let st = unsafe { D3DKMTQueryStatistics(&q) };
            if st.0 < 0 {
                let _ = writeln!(r, "  statistics: failed 0x{:08x}", st.0);
                continue;
            }
            let a = unsafe { q.QueryResult.AdapterInformation };
            let _ = writeln!(r, "  nodes={} segments={}", a.NodeCount, a.NbSegments);
            for seg in 0..a.NbSegments.min(64) {
                let mut q = D3DKMT_QUERYSTATISTICS { Type: D3DKMT_QUERYSTATISTICS_SEGMENT, AdapterLuid: luid, ..Default::default() };
                q.Anonymous.QuerySegment = D3DKMT_QUERYSTATISTICS_QUERY_SEGMENT { SegmentId: seg };
                if unsafe { D3DKMTQueryStatistics(&q) }.0 >= 0 {
                    let si = unsafe { q.QueryResult.SegmentInformation };
                    let _ = writeln!(
                        r,
                        "  segment {seg}: aperture={} commit_limit={:.0} MB committed={:.0} MB resident={:.0} MB",
                        si.Aperture,
                        si.CommitLimit as f64 / 1048576.0,
                        si.BytesCommitted as f64 / 1048576.0,
                        si.BytesResident as f64 / 1048576.0
                    );
                }
            }
            match Self::perf_data(handle) {
                Some(pd) => {
                    let _ = writeln!(r, "  perfdata: temperature={} (deci-°C) fan={} rpm power={}", pd.Temperature, pd.FanRPM, pd.Power);
                }
                None => {
                    let _ = writeln!(r, "  perfdata: not supported by the driver");
                }
            }
        }
        let _ = writeln!(r, "Parsed:");
        for (i, g) in self.gpus().iter().enumerate() {
            let _ = writeln!(
                r,
                "  gpu {i}: {} load {:.0}% vram {:.0} / {:.0} MB temp {:?} fan {:?}",
                g.name,
                g.util,
                g.mem_used / 1048576.0,
                g.mem_total / 1048576.0,
                g.temperature,
                g.fan_rpm
            );
        }

        let _ = writeln!(r, "\n== Battery (IOCTL)");
        let paths = battery_paths();
        if paths.is_empty() {
            let _ = writeln!(r, "no battery devices");
        }
        for p in paths {
            for line in battery_raw(&p) {
                let _ = writeln!(r, "{line}");
            }
        }
        let _ = writeln!(r, "Parsed: {:?}", self.battery_health());
        let _ = writeln!(r, "\n== Battery (WMI)");
        for (ns, q, p) in [
            ("ROOT\\WMI", "SELECT InstanceName, CycleCount FROM BatteryCycleCount", &["InstanceName", "CycleCount"][..]),
            ("ROOT\\WMI", "SELECT InstanceName, DesignedCapacity, DeviceName, ManufactureName, Chemistry FROM BatteryStaticData", &["InstanceName", "DesignedCapacity", "DeviceName", "ManufactureName", "Chemistry"][..]),
            ("ROOT\\WMI", "SELECT InstanceName, FullChargedCapacity FROM BatteryFullChargedCapacity", &["InstanceName", "FullChargedCapacity"][..]),
            ("ROOT\\CIMV2", "SELECT Name, DesignCapacity, FullChargeCapacity, EstimatedChargeRemaining, BatteryStatus FROM Win32_Battery", &["Name", "DesignCapacity", "FullChargeCapacity", "EstimatedChargeRemaining", "BatteryStatus"][..]),
        ] {
            report_wmi(&mut r, ns, q, p);
        }

        let _ = writeln!(r, "\n== Battery (GIGABYTE ACPI WMI)");
        for line in super::lhm::gigabyte_report() {
            let _ = writeln!(r, "{line}");
        }

        let _ = writeln!(r, "\n== Temperatures");
        let _ = writeln!(r, "Hardware monitor: {}", self.lhm.source().unwrap_or("none"));
        for (name, value, state) in self.thermal_zones() {
            let _ = writeln!(r, "ACPI {name}: {value:.1} °C ({state})");
        }
        report_wmi(&mut r, "ROOT\\WMI", "SELECT InstanceName, CurrentTemperature FROM MSAcpi_ThermalZoneTemperature", &["InstanceName", "CurrentTemperature"]);
        for s in self.lhm.sensors() {
            let _ = writeln!(r, "{} {} [{}] = {:.1}", s.identifier, s.name, s.kind, s.value);
        }
        let _ = writeln!(r, "GIGABYTE controller: {:?}", self.lhm.gigabyte());
        let _ = writeln!(r, "Parsed: cpu {:?} gpu {:?}, fans {}", self.cpu_temperature(false), self.gpu_temperature(), self.fan_count());

        let _ = writeln!(r, "\n== Wi-Fi (WLAN API)");
        unsafe {
            let mut ver = 0u32;
            let mut h = HANDLE::default();
            let e = WlanOpenHandle(2, None, &mut ver, &mut h);
            if e != 0 {
                let _ = writeln!(r, "WlanOpenHandle: error {e}");
            } else {
                let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
                if WlanEnumInterfaces(h, None, &mut list) == 0 && !list.is_null() {
                    let infos = std::slice::from_raw_parts((*list).InterfaceInfo.as_ptr(), (*list).dwNumberOfItems as usize);
                    for it in infos {
                        let mut size = 0u32;
                        let mut data: *mut c_void = std::ptr::null_mut();
                        let e = WlanQueryInterface(h, &it.InterfaceGuid, wlan_intf_opcode_current_connection, None, &mut size, &mut data, None);
                        if !data.is_null() {
                            WlanFreeMemory(data);
                        }
                        let _ = writeln!(
                            r,
                            "{}: state={} current_connection={} network={:?} link={:?}",
                            from_wide(&it.strInterfaceDescription),
                            it.isState.0,
                            if e == 0 { "ok".to_string() } else { format!("error {e} (5 = no location access)") },
                            network_name(&it.InterfaceGuid),
                            link_speed_mbps(&it.InterfaceGuid)
                        );
                    }
                    WlanFreeMemory(list as *const c_void);
                }
                WlanCloseHandle(h, None);
            }
        }
        let _ = writeln!(r, "Parsed: {:?}", self.wifi(""));
        r
    }
}

fn report_wmi(r: &mut String, ns: &'static str, q: &'static str, props: &'static [&'static str]) {
    use std::fmt::Write;
    let class = q.rsplit(' ').next().unwrap_or(q);
    match super::lhm::dump(ns, q, props) {
        Ok(rows) if rows.is_empty() => {
            let _ = writeln!(r, "{class}: no objects");
        }
        Ok(rows) => {
            for row in rows {
                let _ = writeln!(r, "{class}: {row}");
            }
        }
        Err(e) => {
            let _ = writeln!(r, "{class}: {e}");
        }
    }
}
