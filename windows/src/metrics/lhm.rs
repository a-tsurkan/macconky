//! Real hardware sensors through LibreHardwareMonitor / OpenHardwareMonitor.
//!
//! Windows gives ordinary programs no CPU die temperature and no motherboard fans: that needs a
//! kernel driver. When LibreHardwareMonitor (or the older OpenHardwareMonitor) is running, it
//! publishes every sensor it reads in WMI (`root\LibreHardwareMonitor`, class `Sensor`), and
//! WinConky takes CPU / GPU temperatures, GPU load and fans from there. A background thread polls
//! WMI every two seconds, so the UI thread never waits on COM.

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{BSTR, PCWSTR};
use windows::Win32::System::Com::*;
use windows::Win32::System::Variant::*;
use windows::Win32::System::Wmi::*;

#[derive(Clone, Debug)]
pub struct HwSensor {
    /// e.g. "/amdcpu/0/temperature/2", "/gpu-nvidia/0/fan/0", "/lpc/nct6798d/fan/1".
    pub identifier: String,
    /// e.g. "Core (Tctl/Tdie)", "CPU Package", "GPU Core", "Fan #1".
    pub name: String,
    /// "Temperature", "Fan", "Load", …
    pub kind: String,
    pub value: f64,
}

impl HwSensor {
    /// Hardware path of the sensor: "/amdcpu/0".
    pub fn hardware(&self) -> &str {
        let mut it = self.identifier.match_indices('/');
        match (it.next(), it.next(), it.next()) {
            (Some(_), Some(_), Some((third, _))) => &self.identifier[..third],
            _ => &self.identifier,
        }
    }

    pub fn is_cpu(&self) -> bool {
        let h = self.hardware();
        h.starts_with("/amdcpu") || h.starts_with("/intelcpu") || h.starts_with("/cpu")
    }

    pub fn is_gpu(&self) -> bool {
        self.hardware().starts_with("/gpu") || self.hardware().starts_with("/atigpu") || self.hardware().starts_with("/nvidiagpu")
    }
}

#[derive(Default)]
struct State {
    sensors: Vec<HwSensor>,
    source: Option<&'static str>,
    updated: Option<Instant>,
    /// root\WMI BatteryCycleCount: the battery class driver's own WMI data, read once a minute.
    battery_cycles: Option<u32>,
    /// Battery state code from the laptop maker's interface (GIGABYTE GetBatteryHealth: 1 = normal).
    battery_status: Option<u32>,
    /// GIGABYTE embedded controller (Aero / AORUS, WinConky running as administrator).
    gb: GigabyteSensors,
}

/// Sensors of a GIGABYTE laptop's embedded controller.
#[derive(Clone, Default, Debug)]
pub struct GigabyteSensors {
    pub cpu_temp: Option<f64>,
    pub gpu_temp: Option<f64>,
    /// (name, rpm)
    pub fans: Vec<(String, f64)>,
}

pub struct Lhm {
    state: Arc<Mutex<State>>,
}

const NAMESPACES: [(&str, &str); 2] = [
    ("ROOT\\LibreHardwareMonitor", "LibreHardwareMonitor"),
    ("ROOT\\OpenHardwareMonitor", "OpenHardwareMonitor"),
];

impl Lhm {
    pub fn start() -> Lhm {
        let state = Arc::new(Mutex::new(State::default()));
        let s = state.clone();
        let _ = std::thread::Builder::new().name("lhm".into()).spawn(move || poll(s));
        Lhm { state }
    }

    /// Current sensors; empty when no hardware monitor is running.
    pub fn sensors(&self) -> Vec<HwSensor> {
        let st = self.state.lock().unwrap();
        // A monitor that was closed: its last values must not stay on screen.
        if st.updated.is_some_and(|t| t.elapsed() < Duration::from_secs(15)) { st.sensors.clone() } else { Vec::new() }
    }

    pub fn source(&self) -> Option<&'static str> {
        let st = self.state.lock().unwrap();
        if st.sensors.is_empty() { None } else { st.source }
    }

    /// Charge cycles from the battery driver's WMI class, when it reports them.
    pub fn battery_cycles(&self) -> Option<u32> {
        self.state.lock().unwrap().battery_cycles
    }

    /// The GIGABYTE controller's sensors, while WinConky can reach them (they are refreshed with
    /// the hardware monitor's, every two seconds).
    pub fn gigabyte(&self) -> GigabyteSensors {
        let st = self.state.lock().unwrap();
        if st.updated.is_some_and(|t| t.elapsed() < Duration::from_secs(15)) { st.gb.clone() } else { GigabyteSensors::default() }
    }

    pub fn battery_status(&self) -> Option<u32> {
        self.state.lock().unwrap().battery_status
    }

    /// Blocks up to `timeout` for the first poll (used by `--sensors`).
    pub fn wait_first(&self, timeout: Duration) {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if self.state.lock().unwrap().updated.is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// CPU die temperature: package / Tctl first, then the hottest core.
    pub fn cpu_temperature(&self) -> Option<f64> {
        let temps: Vec<HwSensor> = self.sensors().into_iter().filter(|s| s.kind == "Temperature" && s.is_cpu() && valid_temp(s.value)).collect();
        const PREFERRED: [&str; 7] = ["Core (Tctl/Tdie)", "CPU Package", "Package", "Core (Tdie)", "Core (Tctl)", "Tdie", "CPU Cores"];
        for p in PREFERRED {
            if let Some(s) = temps.iter().find(|s| s.name.eq_ignore_ascii_case(p)) {
                return Some(s.value);
            }
        }
        temps.iter().filter(|s| !s.name.contains("Distance")).map(|s| s.value).reduce(f64::max)
    }

    pub fn gpu_temperature(&self) -> Option<f64> {
        let temps: Vec<HwSensor> = self.sensors().into_iter().filter(|s| s.kind == "Temperature" && s.is_gpu() && valid_temp(s.value)).collect();
        temps.iter().find(|s| s.name == "GPU Core").or_else(|| temps.first()).map(|s| s.value)
    }

    pub fn gpu_load(&self) -> Option<f64> {
        let loads: Vec<HwSensor> = self.sensors().into_iter().filter(|s| s.kind == "Load" && s.is_gpu()).collect();
        loads.iter().find(|s| s.name == "GPU Core").or_else(|| loads.iter().find(|s| s.name.starts_with("D3D 3D"))).map(|s| s.value)
    }

    /// Fans (rpm), motherboard and GPU, in a stable order.
    pub fn fans(&self) -> Vec<HwSensor> {
        let mut f: Vec<HwSensor> = self.sensors().into_iter().filter(|s| s.kind == "Fan").collect();
        f.sort_by(|a, b| a.identifier.cmp(&b.identifier));
        f
    }
}

fn valid_temp(t: f64) -> bool {
    t > 1.0 && t < 150.0
}

fn poll(state: Arc<Mutex<State>>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut conn: Option<(IWbemServices, &'static str)> = None;
    let mut next_connect = Instant::now();
    let mut next_battery = Instant::now();
    // GIGABYTE controller: the WMI connection, the instance path and the getter list; looked up
    // again once a minute while missing (it needs administrator rights).
    let mut gb: Option<(IWbemServices, String, Vec<(String, bool, Vec<String>)>)> = None;
    let mut next_gb = Instant::now();
    let mut fan_swap: [Option<bool>; 4] = [None; 4];
    loop {
        if gb.is_none() && Instant::now() >= next_gb {
            next_gb = Instant::now() + Duration::from_secs(60);
            gb = unsafe { connect("ROOT\\WMI") }.and_then(|svc| unsafe {
                let methods = gigabyte_methods(&svc)?;
                let path = get_string(objects(&svc, "SELECT * FROM GB_WMIACPI_Get")?.first()?, "__PATH")?;
                Some((svc, path, methods))
            });
        }
        let gb_now = gb.as_ref().map(|(svc, path, methods)| unsafe { gigabyte_sensors(svc, path, methods, &mut fan_swap) }).unwrap_or_default();
        state.lock().unwrap().gb = gb_now;
        if Instant::now() >= next_battery {
            next_battery = Instant::now() + Duration::from_secs(60);
            let (mut cycles, mut health) = (None, None);
            if let Some(svc) = unsafe { connect("ROOT\\WMI") } {
                cycles = unsafe { objects(&svc, "SELECT CycleCount FROM BatteryCycleCount") }
                    .map(|v| v.iter().filter_map(|o| unsafe { get_number(o, "CycleCount") }).filter(|c| *c > 0.0 && *c < 100000.0).fold(0.0, f64::max))
                    .filter(|c| *c > 0.0)
                    .map(|c| c as u32);
                if let Some(gb) = unsafe { gigabyte_battery(&svc) } {
                    cycles = cycles.or(gb.cycles);
                    health = gb.status;
                }
            }
            let mut st = state.lock().unwrap();
            st.battery_cycles = cycles;
            st.battery_status = health;
        }
        if conn.is_none() && Instant::now() >= next_connect {
            conn = NAMESPACES.iter().find_map(|(ns, name)| unsafe { connect(ns) }.map(|s| (s, *name)));
            // The monitor may be started later: look again in a while.
            next_connect = Instant::now() + Duration::from_secs(30);
        }
        let mut sensors = Vec::new();
        if let Some((svc, _)) = &conn {
            match unsafe { query(svc) } {
                Some(s) => sensors = s,
                None => conn = None,
            }
        }
        {
            let mut st = state.lock().unwrap();
            st.source = conn.as_ref().map(|c| c.1);
            st.sensors = sensors;
            st.updated = Some(Instant::now());
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

unsafe fn connect(namespace: &str) -> Option<IWbemServices> {
    unsafe {
        let loc: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).ok()?;
        let svc = loc
            .ConnectServer(&BSTR::from(namespace), &BSTR::new(), &BSTR::new(), &BSTR::new(), 0, &BSTR::new(), None)
            .ok()?;
        CoSetProxyBlanket(
            &svc,
            10, // RPC_C_AUTHN_WINNT
            0,  // RPC_C_AUTHZ_NONE
            PCWSTR::null(),
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        )
        .ok()?;
        Some(svc)
    }
}

unsafe fn query(svc: &IWbemServices) -> Option<Vec<HwSensor>> {
    let objs = unsafe { objects(svc, "SELECT Identifier, Name, SensorType, Value FROM Sensor")? };
    Some(
        objs.iter()
            .filter_map(|o| unsafe {
                Some(HwSensor {
                    identifier: get_string(o, "Identifier")?,
                    name: get_string(o, "Name")?,
                    kind: get_string(o, "SensorType")?,
                    value: get_number(o, "Value")?,
                })
            })
            .collect(),
    )
}

/// Every object a WQL query returns; None when the query fails (no such namespace or class).
unsafe fn objects(svc: &IWbemServices, wql: &str) -> Option<Vec<IWbemClassObject>> {
    unsafe {
        let en = svc
            .ExecQuery(&BSTR::from("WQL"), &BSTR::from(wql), WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY, None)
            .ok()?;
        let mut out = Vec::new();
        loop {
            let mut objs: [Option<IWbemClassObject>; 16] = Default::default();
            let mut n = 0u32;
            let hr = en.Next(5000, &mut objs, &mut n);
            if hr.is_err() {
                return if out.is_empty() { None } else { Some(out) };
            }
            out.extend(objs.into_iter().take(n as usize).flatten());
            if n == 0 || hr != windows::Win32::Foundation::S_OK {
                // S_FALSE: fewer objects than asked, the enumeration is over.
                break;
            }
        }
        Some(out)
    }
}

/// GIGABYTE getters, lower case: the two cycle counters (the larger one is the count) and health.
const GIGABYTE_CYCLES: [&str; 2] = ["getbattcyc", "getbattcyc1"];
const GIGABYTE_HEALTH: [&str; 1] = ["getbatteryhealth"];

pub struct GigabyteBattery {
    pub cycles: Option<u32>,
    /// GetBatteryHealth: a state code (1 = normal), not a percentage.
    pub status: Option<u32>,
}

/// Methods of GB_WMIACPI_Get: (name, takes input, output parameter names).
unsafe fn gigabyte_methods(svc: &IWbemServices) -> Option<Vec<(String, bool, Vec<String>)>> {
    unsafe {
        let mut class: Option<IWbemClassObject> = None;
        svc.GetObject(&BSTR::from("GB_WMIACPI_Get"), WBEM_GENERIC_FLAG_TYPE(0), None, Some(&mut class), None).ok()?;
        let class = class?;
        let mut methods = Vec::new();
        class.BeginMethodEnumeration(0).ok()?;
        for _ in 0..400 {
            let mut name = BSTR::new();
            let mut ins: Option<IWbemClassObject> = None;
            let mut outs: Option<IWbemClassObject> = None;
            // WBEM_S_NO_MORE_DATA is a success code: the end shows as an empty name.
            if class.NextMethod(0, &mut name, &mut ins, &mut outs).is_err() || name.is_empty() {
                break;
            }
            let params = |o: &Option<IWbemClassObject>| -> Vec<String> {
                let Some(o) = o else { return Vec::new() };
                let Ok(sa) = o.GetNames(PCWSTR::null(), WBEM_FLAG_NONSYSTEM_ONLY, std::ptr::null()) else { return Vec::new() };
                let names = safearray_strings(sa);
                let _ = windows::Win32::System::Ole::SafeArrayDestroy(sa);
                names
            };
            let in_params = params(&ins);
            methods.push((String::from_utf16_lossy(&name), !in_params.is_empty(), params(&outs)));
        }
        let _ = class.EndMethodEnumeration();
        Some(methods)
    }
}

/// Calls a getter without input; its first numeric output ("Data" on GIGABYTE).
unsafe fn call_getter(svc: &IWbemServices, path: &str, method: &str, outs: &[String]) -> Result<Option<f64>, i32> {
    unsafe {
        let mut res: Option<IWbemClassObject> = None;
        svc.ExecMethod(&BSTR::from(path), &BSTR::from(method), WBEM_GENERIC_FLAG_TYPE(0), None, None, Some(&mut res), None)
            .map_err(|e| e.code().0)?;
        let Some(o) = res else { return Ok(None) };
        let mut names: Vec<&String> = outs.iter().filter(|p| p.as_str() == "Data").collect();
        names.extend(outs.iter().filter(|p| p.as_str() != "Data" && p.as_str() != "ReturnValue"));
        Ok(names.iter().find_map(|p| get_number(&o, p)))
    }
}

/// GIGABYTE laptops (Aero, AORUS): their firmware leaves the ACPI cycle count at 0 and copies the
/// design capacity into the full-charge one; the embedded controller has the real values behind
/// GIGABYTE's ACPI WMI driver (installed with Control Center): `root\WMI` `GB_WMIACPI_Get`,
/// getters such as `getBattCyc` / `getBattCyc1` and `GetBatteryHealth` (as AeroCtl and the Linux
/// aorus-laptop driver call them).
pub unsafe fn gigabyte_battery(svc: &IWbemServices) -> Option<GigabyteBattery> {
    unsafe {
        let methods = gigabyte_methods(svc)?;
        let inst = objects(svc, "SELECT * FROM GB_WMIACPI_Get")?;
        let path = get_string(inst.first()?, "__PATH")?;
        let (mut cycles, mut health): (Option<f64>, Option<f64>) = (None, None);
        // Only the getters whose meaning is known (AeroCtl, aorus-laptop): other methods with
        // "battery" in the name return modes and flags, not counts.
        for (name, has_in, outs) in &methods {
            if *has_in {
                continue;
            }
            let l = name.to_lowercase();
            let is_cycles = GIGABYTE_CYCLES.contains(&l.as_str());
            let is_health = GIGABYTE_HEALTH.contains(&l.as_str());
            if !is_cycles && !is_health {
                continue;
            }
            let Ok(Some(v)) = call_getter(svc, &path, name, outs) else { continue };
            if is_cycles && v > 0.0 && v < 5000.0 {
                cycles = Some(cycles.map_or(v, |c| c.max(v)));
            }
            if is_health && (0.0..256.0).contains(&v) {
                health = Some(v);
            }
        }
        Some(GigabyteBattery { cycles: cycles.map(|c| c as u32), status: health.map(|h| h as u32) })
    }
}

/// `--report`: GIGABYTE's WMI interface, raw: its classes, the methods of GB_WMIACPI_Get with
/// their output parameters, and what each battery-looking getter answers (or the error, e.g.
/// 0x80041003 "access denied" when the methods are reserved to administrators).
pub fn gigabyte_report() -> Vec<String> {
    std::thread::spawn(|| unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mut out = Vec::new();
        let Some(svc) = connect("ROOT\\WMI") else { return vec!["no root\\WMI".to_string()] };
        match objects(&svc, "SELECT * FROM meta_class WHERE __CLASS LIKE 'GB%'") {
            Some(classes) => {
                let names: Vec<String> = classes.iter().filter_map(|c| get_string(c, "__CLASS")).collect();
                out.push(format!("classes: {}", if names.is_empty() { "none".into() } else { names.join(", ") }));
            }
            None => out.push("classes: query failed".into()),
        }
        let instances = objects(&svc, "SELECT * FROM GB_WMIACPI_Get");
        out.push(format!(
            "GB_WMIACPI_Get instances: {}",
            instances
                .as_ref()
                .map(|v| v.len().to_string())
                .unwrap_or("query failed (the controller answers administrators only: run WinConky as administrator)".into())
        ));
        let path = instances.as_ref().and_then(|v| v.first()).and_then(|i| get_string(i, "__PATH"));
        let Some(methods) = gigabyte_methods(&svc) else {
            out.push("GB_WMIACPI_Get: class not found (GIGABYTE ACPI WMI driver missing)".into());
            return out;
        };
        out.push(format!(
            "methods: {}",
            methods.iter().map(|m| format!("{}{}", m.0, if m.1 { "(in)" } else { "" })).collect::<Vec<_>>().join(", ")
        ));
        let Some(path) = path else {
            out.push("no instance to call the methods on".into());
            return out;
        };
        for (name, has_in, outs) in &methods {
            let l = name.to_lowercase();
            let sensor = l.starts_with("getrpm") || l.contains("temp") || l.contains("fanduty");
            if *has_in || !(l.contains("batt") || l.contains("cyc") || l.contains("health") || sensor) {
                continue;
            }
            match call_getter(&svc, &path, name, outs) {
                Err(code) => out.push(format!("{name}(): error 0x{:08x}{}", code, if code as u32 == 0x8004_1003 { " (access denied: needs administrator)" } else { "" })),
                Ok(v) => {
                    let ln = l.as_str();
                    let role = if GIGABYTE_CYCLES.contains(&ln) {
                        " <- cycles"
                    } else if GIGABYTE_HEALTH.contains(&ln) {
                        " <- health"
                    } else {
                        ""
                    };
                    out.push(format!("{name}(): {v:?} (outputs {}){role}", outs.join(", ")))
                }
            }
        }
        out
    })
    .join()
    .unwrap_or_default()
}

unsafe fn safearray_strings(sa: *mut SAFEARRAY) -> Vec<String> {
    use windows::Win32::System::Ole::{SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound};
    let mut out = Vec::new();
    unsafe {
        let (Ok(lo), Ok(hi)) = (SafeArrayGetLBound(sa, 1), SafeArrayGetUBound(sa, 1)) else { return out };
        for i in lo..=hi {
            let mut b = BSTR::new();
            if SafeArrayGetElement(sa, &i, &mut b as *mut BSTR as *mut c_void).is_ok() {
                out.push(String::from_utf16_lossy(&b));
            }
        }
    }
    out
}

/// A fan speed from the controller: a 16-bit value whose bytes some models swap (AeroCtl swaps
/// them on Aero 15 and P75, the Linux aorus-laptop driver on most models). The byte order is
/// settled per fan by the first reading only one order makes a plausible speed (≤ 9000 rpm), and
/// kept; until then the swapped order, as AeroCtl reads it.
fn fan_rpm(raw: f64, swap: &mut Option<bool>) -> f64 {
    let v = raw as u32 as u16;
    let (swapped, plain) = (v.rotate_left(8) as f64, v as f64);
    let ok = |r: f64| r <= 9000.0;
    if swap.is_none() {
        match (ok(swapped), ok(plain)) {
            (true, false) => *swap = Some(true),
            (false, true) => *swap = Some(false),
            _ => {}
        }
    }
    let r = if swap.unwrap_or(true) { swapped } else { plain };
    if ok(r) { r } else { 0.0 }
}

/// CPU / GPU temperatures (°C) and fan speeds from GIGABYTE's controller getters.
unsafe fn gigabyte_sensors(svc: &IWbemServices, path: &str, methods: &[(String, bool, Vec<String>)], swap: &mut [Option<bool>; 4]) -> GigabyteSensors {
    let get = |name: &str| -> Option<f64> {
        let (n, _, outs) = methods.iter().find(|m| !m.1 && m.0.eq_ignore_ascii_case(name))?;
        unsafe { call_getter(svc, path, n, outs) }.ok().flatten()
    };
    let temp = |name: &str| get(name).filter(|t| *t > 1.0 && *t < 120.0);
    let mut s = GigabyteSensors { cpu_temp: temp("getCpuTemp"), gpu_temp: temp("getGpuTemp1").or_else(|| temp("getGpuTemp2")), fans: Vec::new() };
    for (i, label) in ["CPU fan", "GPU fan", "Fan 3", "Fan 4"].iter().enumerate() {
        if let Some(raw) = get(&format!("getRpm{}", i + 1)) {
            s.fans.push((label.to_string(), fan_rpm(raw, &mut swap[i])));
        }
    }
    s
}

/// For `--report`: the listed properties of every object of a WQL query, one line per object.
/// Runs on its own thread, so COM is set up the way WMI wants whatever the caller's thread is.
pub fn dump(namespace: &'static str, wql: &'static str, props: &'static [&'static str]) -> Result<Vec<String>, String> {
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let svc = connect(namespace).ok_or_else(|| format!("no WMI namespace {namespace}"))?;
        let objs = objects(&svc, wql).ok_or_else(|| "query failed (class not provided here)".to_string())?;
        Ok(objs
            .iter()
            .map(|o| {
                props
                    .iter()
                    .map(|p| {
                        let v = get_string(o, p).or_else(|| get_number(o, p).map(|x| x.to_string())).unwrap_or("-".into());
                        format!("{p}={v}")
                    })
                    .collect::<Vec<_>>()
                    .join("  ")
            })
            .collect())
    })
    .join()
    .unwrap_or_else(|_| Err("WMI thread failed".into()))
}

unsafe fn get_variant(o: &IWbemClassObject, name: &str) -> Option<VARIANT> {
    let w = crate::util::wide(name);
    let mut v = VARIANT::default();
    unsafe { o.Get(PCWSTR(w.as_ptr()), 0, &mut v, None, None).ok()? };
    Some(v)
}

unsafe fn get_string(o: &IWbemClassObject, name: &str) -> Option<String> {
    unsafe {
        let mut v = get_variant(o, name)?;
        let inner = &v.Anonymous.Anonymous;
        let s = if inner.vt == VT_BSTR { Some(String::from_utf16_lossy(&inner.Anonymous.bstrVal)) } else { None };
        let _ = VariantClear(&mut v);
        s
    }
}

unsafe fn get_number(o: &IWbemClassObject, name: &str) -> Option<f64> {
    unsafe {
        let mut v = get_variant(o, name)?;
        let inner = &v.Anonymous.Anonymous;
        let r = match inner.vt {
            VT_R4 => Some(inner.Anonymous.fltVal as f64),
            VT_R8 => Some(inner.Anonymous.dblVal),
            VT_I4 | VT_INT => Some(inner.Anonymous.lVal as f64),
            VT_UI4 | VT_UINT => Some(inner.Anonymous.ulVal as f64),
            VT_I2 => Some(inner.Anonymous.iVal as f64),
            VT_UI2 => Some(inner.Anonymous.uiVal as f64),
            VT_UI1 => Some(inner.Anonymous.bVal as f64),
            VT_I8 => Some(inner.Anonymous.llVal as f64),
            VT_UI8 => Some(inner.Anonymous.ullVal as f64),
            VT_BOOL => Some(if inner.Anonymous.boolVal.0 != 0 { 1.0 } else { 0.0 }),
            _ => None,
        };
        let _ = VariantClear(&mut v);
        r.filter(|x| x.is_finite())
    }
}
