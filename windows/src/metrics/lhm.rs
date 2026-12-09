//! Real hardware sensors through LibreHardwareMonitor / OpenHardwareMonitor.
//!
//! Windows gives ordinary programs no CPU die temperature and no motherboard fans: that needs a
//! kernel driver. When LibreHardwareMonitor (or the older OpenHardwareMonitor) is running, it
//! publishes every sensor it reads in WMI (`root\LibreHardwareMonitor`, class `Sensor`), and
//! WinConky takes CPU / GPU temperatures, GPU load and fans from there. A background thread polls
//! WMI every two seconds, so the UI thread never waits on COM.

#![allow(non_snake_case)]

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
    /// Wear in percent from the laptop maker's interface (GIGABYTE), when the firmware's ACPI
    /// battery data has none.
    battery_health: Option<f64>,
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

    pub fn battery_health(&self) -> Option<f64> {
        self.state.lock().unwrap().battery_health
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
    loop {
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
                    health = gb.health;
                }
            }
            let mut st = state.lock().unwrap();
            st.battery_cycles = cycles;
            st.battery_health = health;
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

pub struct GigabyteBattery {
    pub cycles: Option<u32>,
    pub health: Option<f64>,
    /// Raw results, for `--report`.
    pub raw: Vec<String>,
}

/// GIGABYTE laptops (Aero, AORUS): their firmware leaves the ACPI cycle count at 0, but the
/// embedded controller has it, behind GIGABYTE's ACPI WMI driver (installed with Control Center):
/// `root\WMI` `GB_WMIACPI_Get`, methods `getBattCyc` / `getBattCyc1` (the larger counts) and
/// `GetBatteryHealth`, each returning `Data`. Same calls as AeroCtl and the Linux aorus-laptop driver.
pub unsafe fn gigabyte_battery(svc: &IWbemServices) -> Option<GigabyteBattery> {
    unsafe {
        let objs = objects(svc, "SELECT * FROM GB_WMIACPI_Get")?;
        let inst = objs.first()?;
        let path = get_string(inst, "__PATH")?;
        let mut raw = Vec::new();
        let mut call = |method: &str| -> Option<f64> {
            let mut out: Option<IWbemClassObject> = None;
            let r = svc.ExecMethod(&BSTR::from(path.as_str()), &BSTR::from(method), WBEM_GENERIC_FLAG_TYPE(0), None, None, Some(&mut out), None);
            let v = match r {
                Ok(()) => out.as_ref().and_then(|o| get_number(o, "Data")),
                Err(e) => {
                    raw.push(format!("{method}: error 0x{:08x}", e.code().0));
                    return None;
                }
            };
            raw.push(format!("{method}: {v:?}"));
            v
        };
        let c1 = call("getBattCyc");
        let c2 = call("getBattCyc1");
        let h = call("GetBatteryHealth");
        let cycles = [c1, c2].into_iter().flatten().filter(|c| *c > 0.0 && *c < 10000.0).fold(None, |m: Option<f64>, c| Some(m.map_or(c, |m| m.max(c))));
        Some(GigabyteBattery { cycles: cycles.map(|c| c as u32), health: h.filter(|h| *h > 0.0 && *h <= 100.0), raw })
    }
}

/// `--report`: GIGABYTE's battery methods, raw.
pub fn gigabyte_report() -> Vec<String> {
    std::thread::spawn(|| unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Some(svc) = connect("ROOT\\WMI") else { return vec!["no root\\WMI".to_string()] };
        match gigabyte_battery(&svc) {
            Some(g) => g.raw,
            None => vec!["GB_WMIACPI_Get: not present (GIGABYTE ACPI WMI driver not installed, or not a GIGABYTE laptop)".to_string()],
        }
    })
    .join()
    .unwrap_or_default()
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
