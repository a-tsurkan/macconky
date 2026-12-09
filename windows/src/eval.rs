//! Turns the parsed template into a flat list of render elements, sampling the system as needed.

use crate::claude::{self, ClaudeUsage, Stats};
use crate::config::{parse_color, parse_font, x11_color, Color, Config, FontSpec};
use crate::holidays::{self, Holiday};
use crate::locale::Locale;
use crate::metrics::{drive_key, Monitor, NetIf, ProcInfo};
use crate::template::{self, TNode, VarNode};
use crate::util;
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, Utc};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug)]
pub struct GraphData {
    pub values: Vec<f64>,
    /// None = autoscale
    pub scale: Option<f64>,
    /// 0 = fill to the right edge
    pub width: f32,
    pub height: f32,
    pub color1: Option<Color>,
    pub color2: Option<Color>,
    pub temp_gradient: bool,
    pub log: bool,
}

#[derive(Clone, Debug)]
pub struct ImageSpec {
    pub path: String,
    pub x: f32,
    pub y: f32,
    pub width: Option<f32>,
    pub height: Option<f32>,
}

#[derive(Clone, Debug)]
pub enum Elem {
    Text(String),
    Newline,
    Color(Option<Color>),
    Font(Option<FontSpec>),
    ShadeColor(Option<Color>),
    OutlineColor(Option<Color>),
    Goto(f32),
    Offset(f32),
    VOffset(f32),
    AlignR,
    AlignC,
    /// Centres the following run (until the next alignment) inside [x, x + width].
    Cell(f32, f32),
    /// Draws a pill behind the following text (None ends it).
    Highlight(Option<Color>),
    Hr(f32, bool),
    Bar(f64, f32, f32),
    Gauge(f64, f32, f32),
    Graph(GraphData),
    Image(ImageSpec),
}

// ---- per-variable state

#[derive(Default)]
struct History {
    values: Vec<f64>,
    last_update: u64,
}

impl History {
    fn push(&mut self, v: f64) {
        self.values.push(if v.is_finite() { v } else { 0.0 });
        if self.values.len() > 2048 {
            let extra = self.values.len() - 2048;
            self.values.drain(..extra);
        }
    }
}

#[derive(Default)]
struct CmdShared {
    output: String,
    running: bool,
    has_run: bool,
}

struct AsyncCommand {
    command: String,
    interval: f64,
    last_run: Option<Instant>,
    shared: Arc<Mutex<CmdShared>>,
    parsed: Option<(String, Rc<Vec<TNode>>)>,
    history: History,
}

impl AsyncCommand {
    fn new(command: &str, interval: f64) -> AsyncCommand {
        AsyncCommand {
            command: command.to_string(),
            interval,
            last_run: None,
            shared: Arc::new(Mutex::new(CmdShared::default())),
            parsed: None,
            history: History::default(),
        }
    }
}

#[derive(Default)]
struct ScrollState {
    position: usize,
    last_update: u64,
}

#[derive(Default)]
struct CurlShared {
    text: String,
    fetching: bool,
}

#[derive(Default)]
struct CurlState {
    last: Option<Instant>,
    shared: Arc<Mutex<CurlShared>>,
}

#[derive(Default)]
struct VolumeTemplates {
    parsed: HashMap<String, Rc<Vec<TNode>>>,
}

#[derive(Default)]
struct GraphArgs {
    device: Option<String>,
    h: f32,
    w: f32,
    c1: Option<Color>,
    c2: Option<Color>,
    scale: Option<f64>,
    temp: bool,
    log: bool,
}

// ---- helpers

fn is_size(s: &str) -> bool {
    let parts: Vec<&str> = s.split(',').collect();
    !s.is_empty()
        && parts.len() <= 2
        && parts.iter().all(|p| {
            !p.is_empty() && p.chars().all(|c| c.is_ascii_digit() || c == '.') && p.starts_with(|c: char| c.is_ascii_digit()) && p.matches('.').count() <= 1
        })
}

fn parse_size(s: &str, def_h: f32, def_w: f32) -> (f32, f32) {
    let parts: Vec<f32> = s.split(',').filter_map(|x| x.parse().ok()).collect();
    (parts.first().copied().unwrap_or(def_h), parts.get(1).copied().unwrap_or(def_w))
}

fn is_color_token(t: &str) -> bool {
    let l = t.to_lowercase();
    if x11_color(&l).is_some() {
        return true;
    }
    let hex = l.strip_prefix('#').unwrap_or(&l);
    (hex.len() == 6 || hex.len() == 8)
        && hex.chars().all(|c| c.is_ascii_hexdigit())
        && (l.starts_with('#') || l.parse::<f64>().is_err() || hex.len() == 6)
}

fn trim_nl(s: &str) -> String {
    util::trim_end_newlines(s)
}

fn int_arg(s: &str) -> Option<i64> {
    s.trim().parse().ok()
}

fn unquote(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

fn find_outside_quotes(s: &str, op: &str) -> Option<usize> {
    let mut quoted = false;
    for (i, c) in s.char_indices() {
        if c == '"' {
            quoted = !quoted;
        }
        if !quoted && s[i..].starts_with(op) {
            return Some(i);
        }
    }
    None
}

fn eval_match(expr: &str) -> bool {
    for op in ["==", "!=", "<=", ">=", "<", ">"] {
        let Some(i) = find_outside_quotes(expr, op) else { continue };
        let l = unquote(&expr[..i]);
        let r = unquote(&expr[i + op.len()..]);
        if let (Ok(a), Ok(b)) = (l.parse::<f64>(), r.parse::<f64>()) {
            return match op {
                "==" => a == b,
                "!=" => a != b,
                "<=" => a <= b,
                ">=" => a >= b,
                "<" => a < b,
                _ => a > b,
            };
        }
        return match op {
            "==" => l == r,
            "!=" => l != r,
            "<=" => l <= r,
            ">=" => l >= r,
            "<" => l < r,
            _ => l > r,
        };
    }
    let v = unquote(expr);
    if let Ok(d) = v.parse::<f64>() {
        return d != 0.0;
    }
    !v.is_empty()
}

/// strftime through chrono; an invalid format is returned as is.
pub fn strftime<Tz: chrono::TimeZone>(fmt: &str, t: &DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    use chrono::format::{Item, StrftimeItems};
    let f = if fmt.is_empty() { "%F %T" } else { fmt };
    let items: Vec<Item> = StrftimeItems::new(f).collect();
    if items.iter().any(|i| matches!(i, Item::Error)) {
        return f.to_string();
    }
    use std::fmt::Write;
    let mut s = String::new();
    if write!(s, "{}", t.format_with_items(items.into_iter())).is_err() {
        return f.to_string();
    }
    s
}

fn parse_offset(tz: &str) -> Option<chrono::FixedOffset> {
    let t = tz.trim().trim_start_matches("UTC").trim_start_matches("GMT");
    if t.is_empty() {
        return chrono::FixedOffset::east_opt(0);
    }
    let sign = if t.starts_with('-') { -1 } else { 1 };
    let body = t.trim_start_matches(['+', '-']);
    let (h, m) = match body.split_once(':') {
        Some((h, m)) => (h.parse::<i32>().ok()?, m.parse::<i32>().ok()?),
        None if body.len() == 4 => (body[..2].parse().ok()?, body[2..].parse().ok()?),
        None => (body.parse().ok()?, 0),
    };
    chrono::FixedOffset::east_opt(sign * (h * 3600 + m * 60))
}

// ---- formatting

#[derive(Clone, Copy)]
pub struct Fmt {
    short_units: bool,
    pad_percents: usize,
    human_readable: bool,
}

impl Fmt {
    pub fn human(&self, value: f64) -> String {
        if !self.human_readable {
            return (value as i64).to_string();
        }
        let units: [&str; 6] =
            if self.short_units { ["B", "K", "M", "G", "T", "P"] } else { ["B", "KiB", "MiB", "GiB", "TiB", "PiB"] };
        let mut v = value;
        if v.abs() < 1024.0 {
            return format!("{}{}", v as i64, units[0]);
        }
        let mut i = 0;
        while v.abs() >= 1024.0 && i < units.len() - 1 {
            v /= 1024.0;
            i += 1;
        }
        let s = if v.abs() < 10.0 {
            format!("{v:.2}")
        } else if v.abs() < 100.0 {
            format!("{v:.1}")
        } else {
            format!("{v:.0}")
        };
        s + units[i]
    }

    pub fn percent(&self, v: f64) -> String {
        let n = v.max(0.0).round() as i64;
        let s = n.to_string();
        if self.pad_percents > 0 && s.len() < self.pad_percents {
            return " ".repeat(self.pad_percents - s.len()) + &s;
        }
        s
    }

    pub fn duration(&self, seconds: f64, short: bool) -> String {
        let t = seconds.max(0.0) as i64;
        let (d, h, m, s) = (t / 86400, (t % 86400) / 3600, (t % 3600) / 60, t % 60);
        if short {
            if d > 0 {
                return format!("{d}d {h}h");
            }
            if h > 0 {
                return format!("{h}h {m}m");
            }
            return format!("{m}m {s}s");
        }
        if d > 0 {
            return format!("{d}d {h}h {m}m {s}s");
        }
        if h > 0 {
            return format!("{h}h {m}m {s}s");
        }
        format!("{m}m {s}s")
    }

}

// ---- evaluator

pub struct Evaluator {
    pub cfg: Rc<Config>,
    pub mon: Monitor,
    pub claude: ClaudeUsage,
    pub current_update: u64,
    pub update_interval: f64,
    short_units: bool,
    pad_percents: usize,
    top_name_width: usize,
    bar_h: f32,
    bar_w: f32,
    graph_h: f32,
    graph_w: f32,
    gauge_h: f32,
    gauge_w: f32,
    if_up_strictness: String,
    human_readable: bool,
    holiday_cache: HashMap<i32, Vec<Holiday>>,
    top_cache: HashMap<String, (u64, Rc<Vec<ProcInfo>>)>,
    locale: Locale,
}

impl Evaluator {
    pub fn new(cfg: Rc<Config>, mon: Monitor, claude: ClaudeUsage) -> Evaluator {
        let mut e = Evaluator {
            cfg: cfg.clone(),
            mon,
            claude,
            current_update: 0,
            update_interval: 3.0,
            short_units: false,
            pad_percents: 0,
            top_name_width: 15,
            bar_h: 6.0,
            bar_w: 0.0,
            graph_h: 25.0,
            graph_w: 0.0,
            gauge_h: 25.0,
            gauge_w: 40.0,
            if_up_strictness: "up".into(),
            human_readable: true,
            holiday_cache: HashMap::new(),
            top_cache: HashMap::new(),
            locale: Locale::new(None),
        };
        e.reconfigure(cfg);
        e
    }

    /// Applies a (re)loaded config; metrics state and graph histories are kept.
    pub fn reconfigure(&mut self, cfg: Rc<Config>) {
        let c = &cfg;
        self.mon.set_options(
            c.int("cpu_avg_samples", 2).max(1) as usize,
            c.int("net_avg_samples", 2).max(1) as usize,
            c.bool("top_cpu_separate", false),
            c.opt("public_ip_url"),
            c.opt("public_ip6_url"),
        );
        self.claude.configure(c.opt("claude_week_reset").as_deref());
        self.update_interval = c.double("update_interval", 3.0).max(0.1);
        self.short_units = c.bool("short_units", false);
        self.pad_percents = c.int("pad_percents", 0).max(0) as usize;
        self.top_name_width = c.int("top_name_width", 15).max(1) as usize;
        self.bar_h = c.double("default_bar_height", 6.0) as f32;
        self.bar_w = c.double("default_bar_width", 0.0) as f32;
        self.graph_h = c.double("default_graph_height", 25.0) as f32;
        self.graph_w = c.double("default_graph_width", 0.0) as f32;
        self.gauge_h = c.double("default_gauge_height", 25.0) as f32;
        self.gauge_w = c.double("default_gauge_width", 40.0) as f32;
        self.if_up_strictness = c.string("if_up_strictness", "up");
        self.human_readable = c.bool("format_human_readable", true);
        self.holiday_cache.clear();
        self.top_cache.clear();
        self.locale = Locale::new(c.opt("calendar_locale").as_deref());
        self.cfg = cfg;
    }

    pub fn parse_text(&self, text: &str) -> Vec<TNode> {
        let cfg = self.cfg.clone();
        template::parse(text, &move |n| cfg.template(n))
    }

    pub fn evaluate(&mut self, nodes: &[TNode]) -> Vec<Elem> {
        let mut out = Vec::new();
        self.eval(nodes, &mut out);
        out
    }

    fn eval(&mut self, nodes: &[TNode], out: &mut Vec<Elem>) {
        for n in nodes {
            match n {
                TNode::Text(s) => emit_text(s, out),
                TNode::Var(v) => self.eval_var(v, out),
                TNode::Cond(c) => {
                    if self.condition(&c.cond) {
                        self.eval(&c.then_b, out)
                    } else {
                        self.eval(&c.else_b, out)
                    }
                }
            }
        }
    }

    fn plain_text(&mut self, nodes: &[TNode]) -> String {
        let mut s = String::new();
        for e in self.evaluate(nodes) {
            match e {
                Elem::Text(t) => s.push_str(&t),
                Elem::Newline => s.push('\n'),
                _ => {}
            }
        }
        s
    }

    /// Arguments with nested `${…}` variables expanded.
    fn expanded_args(&mut self, v: &VarNode) -> String {
        if !v.args.contains('$') {
            return v.args.clone();
        }
        let nodes = {
            let mut slot = v.arg_nodes.borrow_mut();
            if slot.is_none() {
                *slot = Some(Rc::new(self.parse_text(&v.args)));
            }
            slot.as_ref().unwrap().clone()
        };
        self.plain_text(&nodes)
    }

    // ---- formatting

    pub fn fmt(&self) -> Fmt {
        Fmt { short_units: self.short_units, pad_percents: self.pad_percents, human_readable: self.human_readable }
    }

    // ---- argument helpers

    /// Parses `[device] [h,w] [color1 color2] [scale] [-t] [-l]`.
    fn graph_args(&self, args: &str, def_h: f32, def_w: f32, is_device: &dyn Fn(&str) -> bool) -> GraphArgs {
        let mut g = GraphArgs { h: def_h, w: def_w, ..Default::default() };
        let mut toks = util::tokens(args);
        if let Some(f) = toks.first() {
            if !f.starts_with('-') && !is_size(f) && is_device(f) {
                g.device = Some(f.clone());
                toks.remove(0);
            }
        }
        let mut colors = Vec::new();
        for t in &toks {
            if t == "-t" {
                g.temp = true;
            } else if t == "-l" {
                g.log = true;
            } else if is_size(t) && colors.is_empty() && g.scale.is_none() {
                (g.h, g.w) = parse_size(t, def_h, def_w);
            } else if let Some(c) = is_color_token(t).then(|| parse_color(t)).flatten() {
                colors.push(c);
            } else if let Ok(d) = t.parse::<f64>() {
                g.scale = Some(d);
            }
        }
        g.c1 = colors.first().copied();
        g.c2 = colors.get(1).copied();
        g
    }

    fn bar_args(&self, args: &str) -> GraphArgs {
        self.graph_args(args, self.bar_h, self.bar_w, &|_| false)
    }

    /// Samples once per update (a graph evaluated twice in the same update doesn't double-push).
    fn graph(&self, v: &VarNode, value: f64, g: &GraphArgs, scale: Option<f64>) -> Elem {
        let cu = self.current_update;
        let values = v.state(History::default, |h| {
            if h.values.is_empty() || h.last_update != cu {
                h.push(value);
                h.last_update = cu;
            }
            let n = h.values.len();
            h.values[n.saturating_sub(1024)..].to_vec()
        });
        Elem::Graph(GraphData {
            values,
            scale: g.scale.or(scale),
            width: g.w,
            height: g.h,
            color1: g.c1,
            color2: g.c2,
            temp_gradient: g.temp,
            log: g.log,
        })
    }

    fn cpu_value(&mut self, dev: Option<&str>) -> f64 {
        let i = dev.and_then(|d| d.strip_prefix("cpu")).and_then(|n| n.parse::<usize>().ok()).unwrap_or(0);
        self.mon.cpu_usage().get(i).copied().unwrap_or(0.0)
    }

    fn net(&mut self, name: Option<&str>) -> NetIf {
        self.mon.interface(name.unwrap_or("")).unwrap_or_default()
    }

    // ---- exec

    fn command<R>(&mut self, v: &VarNode, cmd: &str, interval: f64, threaded: bool, f: impl FnOnce(&mut AsyncCommand) -> R) -> R {
        let cmd = cmd.to_string();
        v.state(
            || AsyncCommand::new(&cmd, interval),
            |ac| {
                if ac.command != cmd {
                    *ac = AsyncCommand::new(&cmd, interval);
                }
                let due = ac.last_run.is_none_or(|t| t.elapsed().as_secs_f64() >= ac.interval - 0.05);
                let running = ac.shared.lock().unwrap().running;
                if due && !running {
                    ac.last_run = Some(Instant::now());
                    let first = !ac.shared.lock().unwrap().has_run;
                    if first && !threaded {
                        let out = trim_nl(&util::run_shell(&cmd, std::time::Duration::from_secs(3)).unwrap_or_default());
                        let mut s = ac.shared.lock().unwrap();
                        s.output = out;
                        s.has_run = true;
                    } else {
                        ac.shared.lock().unwrap().running = true;
                        let shared = ac.shared.clone();
                        let c = cmd.clone();
                        let timeout = std::time::Duration::from_secs_f64((interval * 2.0).max(10.0));
                        std::thread::spawn(move || {
                            let out = trim_nl(&util::run_shell(&c, timeout).unwrap_or_default());
                            let mut s = shared.lock().unwrap();
                            let changed = s.output != out;
                            s.output = out;
                            s.running = false;
                            s.has_run = true;
                            drop(s);
                            if changed {
                                util::request_redraw();
                            }
                        });
                    }
                }
                f(ac)
            },
        )
    }

    fn command_output(&mut self, v: &VarNode, cmd: &str, interval: f64, threaded: bool) -> String {
        self.command(v, cmd, interval, threaded, |ac| ac.shared.lock().unwrap().output.clone())
    }

    /// Splits `interval command…`.
    fn interval_and_rest(&self, args: &str) -> (f64, String) {
        let t = args.trim();
        if let Some((a, b)) = t.split_once(' ') {
            if let Ok(iv) = a.parse::<f64>() {
                return (iv, b.trim().to_string());
            }
        }
        (self.update_interval, t.to_string())
    }

    /// Splits an optional leading `h,w` size from the rest.
    fn size_and_rest(&self, s: &str, def_h: f32, def_w: f32) -> (f32, f32, String) {
        let t = s.trim();
        let (first, rest) = t.split_once(' ').unwrap_or((t, ""));
        if is_size(first) {
            let (h, w) = parse_size(first, def_h, def_w);
            return (h, w, rest.trim().to_string());
        }
        (def_h, def_w, t.to_string())
    }

    fn exec_graph_args(&self, s: &str) -> (GraphArgs, String) {
        let t = s.trim();
        if let Some(rest) = t.strip_prefix('"') {
            if let Some(end) = rest.find('"') {
                let cmd = rest[..end].to_string();
                return (self.graph_args(&rest[end + 1..], self.graph_h, self.graph_w, &|_| false), cmd);
            }
        }
        let mut g = GraphArgs { h: self.graph_h, w: self.graph_w, ..Default::default() };
        let mut toks: Vec<&str> = t.split_whitespace().collect();
        while let Some(f) = toks.first().copied() {
            if f == "-t" {
                g.temp = true;
            } else if f == "-l" {
                g.log = true;
            } else if is_size(f) {
                (g.h, g.w) = parse_size(f, self.graph_h, self.graph_w);
            } else {
                break;
            }
            toks.remove(0);
        }
        (g, toks.join(" "))
    }

    fn read_file(path: &str) -> Option<String> {
        std::fs::read(util::expand_tilde(path.trim())).ok().map(|b| String::from_utf8_lossy(&b).replace("\r\n", "\n"))
    }

    // ---- conditions

    fn condition(&mut self, v: &VarNode) -> bool {
        let args = self.expanded_args(v);
        let a = args.trim();
        match v.name.as_str() {
            "if_up" => match self.mon.interface(a) {
                Some(n) => match self.if_up_strictness.as_str() {
                    "address" => n.up && !(n.ipv4.is_empty() && n.ipv6.is_empty()),
                    _ => n.up,
                },
                None => false,
            },
            "if_existing" => {
                let t = util::tokens(&args);
                let Some(path) = t.first() else { return false };
                let p = util::expand_tilde(path);
                if !p.exists() {
                    return false;
                }
                if t.len() > 1 {
                    return Self::read_file(path).is_some_and(|c| c.contains(&t[1..].join(" ")));
                }
                true
            }
            "if_running" => {
                let name = a.trim_end_matches(".exe").to_lowercase();
                self.mon.processes().iter().any(|p| p.name.to_lowercase() == name)
            }
            "if_match" => eval_match(&args),
            "if_empty" => a.is_empty(),
            "if_mounted" => {
                let k = drive_key(a);
                self.mon.mount_points().iter().any(|m| m.eq_ignore_ascii_case(&k))
            }
            "if_gw" => self.mon.gateway().is_some(),
            "if_updatenr" => match int_arg(a) {
                Some(n) if n > 0 => (self.current_update as i64 % n) == n - 1,
                _ => true,
            },
            "if_battery" | "if_smapi_bat_installed" => self.mon.battery().present,
            "if_charging" => self.mon.battery().charging,
            "if_awdl" => false,
            "if_bluetooth" => self.mon.bluetooth_status() == "on",
            "if_link" => self.mon.link_status(a) == "active",
            "if_fan" => self.mon.fan_rpm(int_arg(a).unwrap_or(0) as usize).unwrap_or(0.0) > 0.0,
            "if_public_ip" => !self.mon.public_ip(false, 600.0).is_empty(),
            "if_holiday" => self.next_holiday(true).is_some_and(|h| h.2 == 0),
            "if_holiday_soon" => {
                let n = int_arg(a).unwrap_or(7);
                self.next_holiday(false).is_some_and(|h| h.2 <= n)
            }
            "if_claude_active" => self.claude.current().active(),
            "if_claude" => self.claude.available(),
            "if_gpu" => self.mon.gpu().is_some(),
            _ => false,
        }
    }

    // ---- variables

    fn eval_var(&mut self, v: &Rc<VarNode>, out: &mut Vec<Elem>) {
        let name = v.name.as_str();
        macro_rules! text {
            ($e:expr) => {
                emit_text(&$e, out)
            };
        }

        if name.len() == 6 && name.starts_with("color") {
            if let Ok(n) = name[5..].parse::<u32>() {
                out.push(Elem::Color(Some(self.cfg.color(&format!("color{n}"), Color::WHITE))));
                return;
            }
        }
        if name.len() == 5 && name.starts_with("font") {
            if let Ok(n) = name[4..].parse::<u32>() {
                let base = self.cfg.opt("font").map(|f| parse_font(&f, 11.0).size).unwrap_or(11.0);
                out.push(Elem::Font(self.cfg.opt(&format!("font{n}")).map(|f| parse_font(&f, base))));
                return;
            }
        }
        let args = v.args.clone();
        let at = args.trim();

        match name {
            // ---- layout / style
            "color" => {
                let a = self.expanded_args(v);
                out.push(Elem::Color(if a.trim().is_empty() { None } else { parse_color(a.trim()) }));
            }
            "font" => {
                let a = self.expanded_args(v);
                let base = self.cfg.opt("font").map(|f| parse_font(&f, 11.0).size).unwrap_or(11.0);
                out.push(Elem::Font(if a.trim().is_empty() { None } else { Some(parse_font(a.trim(), base)) }));
            }
            "shadecolor" => out.push(Elem::ShadeColor(if at.is_empty() { None } else { parse_color(at) })),
            "outlinecolor" => out.push(Elem::OutlineColor(if at.is_empty() { None } else { parse_color(at) })),
            "goto" => out.push(Elem::Goto(at.parse().unwrap_or(0.0))),
            "offset" => out.push(Elem::Offset(at.parse().unwrap_or(0.0))),
            "voffset" => out.push(Elem::VOffset(at.parse().unwrap_or(0.0))),
            "tab" => out.push(Elem::Offset(util::tokens(at).first().and_then(|t| t.parse().ok()).unwrap_or(10.0))),
            "alignr" => out.push(Elem::AlignR),
            "alignc" => out.push(Elem::AlignC),
            "hr" => out.push(Elem::Hr(at.parse().unwrap_or(1.0), false)),
            "stippled_hr" => {
                let t = util::tokens(at);
                out.push(Elem::Hr(t.get(1).and_then(|x| x.parse().ok()).unwrap_or(1.0), true));
            }
            "image" => out.push(Elem::Image(image_spec(at))),
            "nothing" | "lua" | "lua_parse" | "lua_bar" | "lua_graph" | "lua_gauge" => {}
            "cell" => {
                let t: Vec<f32> = util::tokens(at).iter().filter_map(|x| x.parse().ok()).collect();
                if t.len() >= 2 {
                    out.push(Elem::Cell(t[0], t[1]));
                }
            }
            "highlight" => out.push(Elem::Highlight(if at.is_empty() { None } else { parse_color(at) })),
            "calendar" => self.calendar(at, out),
            "holiday_today" => {
                let lang = self.locale.language();
                text!(self.next_holiday(true).filter(|h| h.2 == 0).map(|h| h.0.name(&lang)).unwrap_or_default())
            }
            "holiday_next" => {
                let lang = self.locale.language();
                text!(self.next_holiday(false).map(|h| h.0.name(&lang)).unwrap_or_default())
            }
            "holiday_next_date" => {
                if let Some((_, d, _)) = self.next_holiday(false) {
                    let pat = if at.is_empty() { "d MMMM" } else { at };
                    text!(self.locale.format(pat, &d.and_hms_opt(0, 0, 0).unwrap()));
                }
            }
            "holiday_next_days" => text!(self.next_holiday(false).map(|h| h.2.to_string()).unwrap_or_default()),
            "calendar_title" => {
                let t = util::tokens(at);
                let loc = t.iter().position(|x| x == "-l").and_then(|i| t.get(i + 1)).cloned();
                let locale = loc.map(|l| Locale::new(Some(&l)));
                let l = locale.as_ref().unwrap_or(&self.locale);
                let now = Local::now();
                let title = format!("{} {}", l.month_standalone(now.month()), now.year());
                text!(if t.iter().any(|x| x == "-u") { title.to_uppercase() } else { title })
            }
            "ldate" => {
                let now = Local::now().naive_local();
                text!(if at.is_empty() { self.locale.long_date(&now) } else { self.locale.format(at, &now) })
            }

            // ---- time & system info
            "time" => text!(strftime(at, &Local::now())),
            "utime" => text!(strftime(at, &Utc::now())),
            "tztime" => {
                let (tz, fmt) = at.split_once(' ').unwrap_or((at, ""));
                match parse_offset(tz) {
                    Some(off) => text!(strftime(fmt.trim(), &Utc::now().with_timezone(&off))),
                    None => text!(strftime(fmt.trim(), &Local::now())),
                }
            }
            "uptime" => text!(self.fmt().duration(self.mon.uptime(), false)),
            "uptime_short" => text!(self.fmt().duration(self.mon.uptime(), true)),
            "nodename" => text!(self.mon.hostname()),
            "nodename_short" => text!(self.mon.hostname().split('.').next().unwrap_or("").to_string()),
            "sysname" => text!(if cfg!(windows) { "Windows_NT".to_string() } else { std::env::consts::OS.to_string() }),
            "kernel" => text!(self.mon.kernel()),
            "machine" | "conky_build_arch" => text!(std::env::consts::ARCH.to_string()),
            "conky_version" => text!(APP_VERSION.to_string()),
            "conky_build_date" => text!(env!("WINCONKY_BUILD_DATE").to_string()),
            "windows_version" | "macos_version" | "distribution" | "os_version" => text!(self.mon.os_name()),
            "user_names" | "user" => text!(self.mon.user()),
            "user_number" => text!("1".to_string()),

            // ---- load / processes
            "loadavg" => {
                let l = self.mon.load_average();
                match int_arg(at) {
                    Some(n @ 1..=3) => text!(format!("{:.2}", l[n as usize - 1])),
                    _ => text!(l.iter().map(|x| format!("{x:.2}")).collect::<Vec<_>>().join(" ")),
                }
            }
            "loadgraph" => {
                let g = self.graph_args(at, self.graph_h, self.graph_w, &|_| false);
                let val = self.mon.load_average()[0];
                out.push(self.graph(v, val, &g, None));
            }
            "processes" => text!(self.mon.process_count().to_string()),
            "running_processes" => text!(self.mon.processes().iter().filter(|p| p.cpu > 0.05).count().max(1).to_string()),
            "threads" => text!(self.mon.thread_count().to_string()),
            "running_threads" => text!(self.mon.processes().iter().filter(|p| p.cpu > 0.05).count().to_string()),

            // ---- CPU
            "cpu" => text!(self.fmt().percent(self.cpu_value(Some(at)))),
            "cpubar" => {
                let g = self.graph_args(at, self.bar_h, self.bar_w, &|d| d.starts_with("cpu"));
                out.push(Elem::Bar(self.cpu_value(g.device.as_deref()) / 100.0, g.w, g.h));
            }
            "cpugauge" => {
                let g = self.graph_args(at, self.gauge_h, self.gauge_w, &|d| d.starts_with("cpu"));
                out.push(Elem::Gauge(self.cpu_value(g.device.as_deref()) / 100.0, g.w, g.h));
            }
            "cpugraph" => {
                let g = self.graph_args(at, self.graph_h, self.graph_w, &|d| d.starts_with("cpu"));
                let val = self.cpu_value(g.device.as_deref());
                out.push(self.graph(v, val, &g, Some(100.0)));
            }
            "cpu_count" | "cpu_cores" => text!(self.mon.cpu_count().to_string()),
            "cpu_model" | "model" => text!(self.mon.cpu_model()),
            "freq" => text!(self.mon.cpu_freq_mhz().map(|f| (f as i64).to_string()).unwrap_or("N/A".into())),
            "freq_g" => text!(self.mon.cpu_freq_mhz().map(|f| format!("{:.2}", f / 1000.0)).unwrap_or("N/A".into())),

            // ---- temperatures & fans
            "cputemp" | "acpitemp" | "hwmon" | "platform" | "ibm_temps" | "cputemp_max" => {
                text!(fmt_temp(self.mon.cpu_temperature(at == "max" || name == "cputemp_max")))
            }
            "gputemp" | "gputemp_max" => {
                let i = int_arg(at).unwrap_or(0).max(0) as usize;
                text!(fmt_temp(self.mon.gpu_at(i).and_then(|g| g.temperature)))
            }
            "cputempbar" | "gputempbar" => {
                let g = self.bar_args(at);
                let t = if name == "cputempbar" { self.mon.cpu_temperature(false) } else { self.mon.gpu_temperature() };
                out.push(Elem::Bar(t.unwrap_or(0.0) / 100.0, g.w, g.h));
            }
            "cputempgraph" | "gputempgraph" => {
                let g = self.graph_args(at, self.graph_h, self.graph_w, &|_| false);
                let t = if name == "cputempgraph" { self.mon.cpu_temperature(false) } else { self.mon.gpu_temperature() };
                out.push(self.graph(v, t.unwrap_or(0.0), &g, Some(100.0)));
            }
            "temp" => {
                let a = self.expanded_args(v);
                let val = if a.trim().is_empty() { self.mon.cpu_temperature(false) } else { self.mon.temperature(a.trim()) };
                text!(fmt_temp(val))
            }
            "tempbar" => {
                let g = self.graph_args(at, self.bar_h, self.bar_w, &|d| !is_size(d));
                let val = match &g.device {
                    Some(d) => self.mon.temperature(d),
                    None => self.mon.cpu_temperature(false),
                };
                out.push(Elem::Bar(val.unwrap_or(0.0) / 100.0, g.w, g.h));
            }
            "tempgraph" => {
                let g = self.graph_args(at, self.graph_h, self.graph_w, &|d| !is_size(d) && !d.starts_with('-'));
                let val = match &g.device {
                    Some(d) => self.mon.temperature(d),
                    None => self.mon.cpu_temperature(false),
                };
                out.push(self.graph(v, val.unwrap_or(0.0), &g, Some(100.0)));
            }
            "fan" | "acpifan" | "ibm_fan" => {
                let idx = int_arg(at).unwrap_or(0) as usize;
                if self.mon.fan_count() == 0 {
                    text!("N/A".to_string())
                } else {
                    text!(self.mon.fan_rpm(idx).map(|r| (r as i64).to_string()).unwrap_or("N/A".into()))
                }
            }
            "fan_count" => text!(self.mon.fan_count().to_string()),
            "fan_max" | "fan_min" => {
                let idx = int_arg(at).unwrap_or(0) as usize;
                let val = if name == "fan_max" { self.mon.fan_max(idx) } else { self.mon.fan_min(idx) };
                text!(val.map(|r| (r as i64).to_string()).unwrap_or("N/A".into()))
            }
            "fan_perc" => {
                let idx = int_arg(at).unwrap_or(0) as usize;
                match (self.mon.fan_rpm(idx), self.mon.fan_max(idx)) {
                    (Some(r), Some(m)) if m > 0.0 => text!(self.fmt().percent(r / m * 100.0)),
                    _ => text!("N/A".to_string()),
                }
            }
            "fanbar" => {
                let (h, w, rest) = self.size_and_rest(at, self.bar_h, self.bar_w);
                let idx = int_arg(&rest).unwrap_or(0) as usize;
                let frac = self.mon.fan_rpm(idx).unwrap_or(0.0) / self.mon.fan_max(idx).unwrap_or(6000.0).max(1.0);
                out.push(Elem::Bar(frac, w, h));
            }

            // ---- public address
            "public_ip" | "external_ip" | "public_ip6" => {
                let minutes: f64 = at.parse().unwrap_or(10.0);
                let ip = self.mon.public_ip(name == "public_ip6", minutes.max(1.0) * 60.0);
                text!(if ip.is_empty() { "…".to_string() } else { ip })
            }

            // ---- GPU
            // Text variables take a GPU number: 0 (default) is the main GPU, 1 the next (the
            // integrated one on a laptop with switchable graphics).
            "gpu" | "gpu_util" => {
                let i = int_arg(at).unwrap_or(0).max(0) as usize;
                text!(self.mon.gpu_at(i).map(|g| self.fmt().percent(g.util)).unwrap_or("N/A".into()))
            }
            "gpu_name" => text!(self.mon.gpu_at(int_arg(at).unwrap_or(0).max(0) as usize).map(|g| g.name).filter(|n| !n.is_empty()).unwrap_or("N/A".into())),
            "gpu_count" => text!(self.mon.gpus().len().to_string()),
            "gpu_mem_total" | "gpu_memmax" => {
                let i = int_arg(at).unwrap_or(0).max(0) as usize;
                text!(self.mon.gpu_at(i).filter(|g| g.mem_total > 0.0).map(|g| self.fmt().human(g.mem_total)).unwrap_or("N/A".into()))
            }
            "gpu_memperc" => {
                let i = int_arg(at).unwrap_or(0).max(0) as usize;
                text!(self
                    .mon
                    .gpu_at(i)
                    .filter(|g| g.mem_total > 0.0)
                    .map(|g| self.fmt().percent(g.mem_used / g.mem_total * 100.0))
                    .unwrap_or("N/A".into()))
            }
            "gpu_membar" => {
                let g = self.bar_args(at);
                let frac = self.mon.gpu().filter(|x| x.mem_total > 0.0).map(|x| x.mem_used / x.mem_total).unwrap_or(0.0);
                out.push(Elem::Bar(frac, g.w, g.h));
            }
            "gpubar" => {
                let g = self.bar_args(at);
                out.push(Elem::Bar(self.mon.gpu().map(|x| x.util).unwrap_or(0.0) / 100.0, g.w, g.h));
            }
            "gpugauge" => {
                let g = self.graph_args(at, self.gauge_h, self.gauge_w, &|_| false);
                out.push(Elem::Gauge(self.mon.gpu().map(|x| x.util).unwrap_or(0.0) / 100.0, g.w, g.h));
            }
            "gpugraph" => {
                let g = self.graph_args(at, self.graph_h, self.graph_w, &|_| false);
                let val = self.mon.gpu().map(|x| x.util).unwrap_or(0.0);
                out.push(self.graph(v, val, &g, Some(100.0)));
            }
            "gpu_mem" => {
                let i = int_arg(at).unwrap_or(0).max(0) as usize;
                text!(self.mon.gpu_at(i).filter(|g| g.mem_total > 0.0).map(|g| self.fmt().human(g.mem_used)).unwrap_or("N/A".into()))
            }

            // ---- memory
            "mem" | "memwithbuffers" | "memactive" => text!(self.fmt().human(self.mon.memory().used)),
            "memmax" => text!(self.fmt().human(self.mon.memory().total)),
            "memfree" | "memeasyfree" => text!(self.fmt().human(self.mon.memory().free)),
            "memperc" => text!(self.fmt().percent(self.mon.memory().percent())),
            "membar" | "memwithbuffersbar" => {
                let g = self.bar_args(at);
                out.push(Elem::Bar(self.mon.memory().percent() / 100.0, g.w, g.h));
            }
            "memgauge" => {
                let g = self.graph_args(at, self.gauge_h, self.gauge_w, &|_| false);
                out.push(Elem::Gauge(self.mon.memory().percent() / 100.0, g.w, g.h));
            }
            "memgraph" => {
                let g = self.graph_args(at, self.graph_h, self.graph_w, &|_| false);
                let val = self.mon.memory().percent();
                out.push(self.graph(v, val, &g, Some(100.0)));
            }
            "cached" | "meminactive" => text!(self.fmt().human(self.mon.memory().cached)),
            "buffers" | "memdirty" | "shmem" => text!(self.fmt().human(0.0)),
            "memwired" => text!(self.fmt().human(self.mon.memory().wired)),
            "memcompressed" => text!(self.fmt().human(self.mon.memory().compressed)),
            "memapp" => text!(self.fmt().human(self.mon.memory().app)),
            "memcommit" => text!(self.fmt().human(self.mon.memory().commit)),
            "memcommit_limit" => text!(self.fmt().human(self.mon.memory().commit_limit)),
            "swap" => text!(self.fmt().human(self.mon.memory().swap_used)),
            "swapmax" => text!(self.fmt().human(self.mon.memory().swap_total)),
            "swapfree" => {
                let m = self.mon.memory();
                text!(self.fmt().human((m.swap_total - m.swap_used).max(0.0)))
            }
            "swapperc" => {
                let m = self.mon.memory();
                text!(if m.swap_total > 0.0 { self.fmt().percent(m.swap_percent()) } else { "No swap".into() })
            }
            "swapbar" => {
                let g = self.bar_args(at);
                out.push(Elem::Bar(self.mon.memory().swap_percent() / 100.0, g.w, g.h));
            }

            // ---- filesystems
            "fs_used" | "fs_size" | "fs_free" | "fs_used_perc" | "fs_free_perc" | "fs_type" => {
                let path = if at.is_empty() { "/" } else { at };
                let Some(fs) = self.mon.file_system(path) else {
                    text!("N/A".to_string());
                    return;
                };
                text!(match name {
                    "fs_used" => self.fmt().human(fs.used()),
                    "fs_size" => self.fmt().human(fs.size),
                    "fs_free" => self.fmt().human(fs.free),
                    "fs_used_perc" => self.fmt().percent(fs.used_percent()),
                    "fs_free_perc" => self.fmt().percent(100.0 - fs.used_percent()),
                    _ => fs.fs_type.clone(),
                })
            }
            "fs_bar" | "fs_bar_free" => {
                let (h, w, rest) = self.size_and_rest(at, self.bar_h, self.bar_w);
                let path = if rest.is_empty() { "/".to_string() } else { rest };
                let mut frac = self.mon.file_system(&path).map(|f| f.used_percent() / 100.0).unwrap_or(0.0);
                if name == "fs_bar_free" {
                    frac = 1.0 - frac;
                }
                out.push(Elem::Bar(frac, w, h));
            }

            // ---- all volumes: ${volumes N [internal,external,network,optical]} repeats templateN,
            // \1 = drive ("C:"), \2 = name, \3 = kind.
            "volumes" => {
                let t = util::tokens(at);
                let tpl = t.first().and_then(|n| n.parse::<usize>().ok()).and_then(|n| self.cfg.template(n));
                let Some(tpl) = tpl else {
                    text!("${volumes needs a template number}".to_string());
                    return;
                };
                let kinds: Option<Vec<String>> = t.get(1).map(|k| k.split(',').map(str::to_string).collect());
                let vols: Vec<_> =
                    self.mon.volumes().into_iter().filter(|vol| kinds.as_ref().is_none_or(|k| k.contains(&vol.kind))).collect();
                for (i, vol) in vols.iter().enumerate() {
                    if i > 0 {
                        out.push(Elem::Newline);
                    }
                    let short = if vol.name.chars().count() > 18 { format!("{}…", vol.name.chars().take(17).collect::<String>().trim_end()) } else { vol.name.clone() };
                    let body = tpl.replace("\\1", &vol.path).replace("\\2", &short).replace("\\3", &vol.kind);
                    let cached = v.state(VolumeTemplates::default, |c| c.parsed.get(&body).cloned());
                    let nodes = match cached {
                        Some(n) => n,
                        None => {
                            let n = Rc::new(self.parse_text(&body));
                            v.state(VolumeTemplates::default, |c| {
                                if c.parsed.len() > 64 {
                                    c.parsed.clear();
                                }
                                c.parsed.insert(body.clone(), n.clone())
                            });
                            n
                        }
                    };
                    self.eval(&nodes, out);
                }
            }
            "volume_count" => text!(self.mon.volumes().len().to_string()),
            "vol_name" | "vol_free" | "vol_size" | "vol_used" | "vol_perc" | "vol_free_perc" | "vol_kind" | "vol_type" => {
                let a = self.expanded_args(v);
                let path = if a.trim().is_empty() { "/".to_string() } else { a.trim().to_string() };
                let Some(vol) = self.mon.volume(&path) else {
                    text!("N/A".to_string());
                    return;
                };
                if vol.size <= 0.0 && !matches!(name, "vol_name" | "vol_kind" | "vol_type") {
                    text!("n/a".to_string());
                    return;
                }
                text!(match name {
                    "vol_name" => vol.name.clone(),
                    "vol_free" => self.fmt().human(vol.free),
                    "vol_size" => self.fmt().human(vol.size),
                    "vol_used" => self.fmt().human(vol.used()),
                    "vol_perc" => self.fmt().percent(vol.used_percent()),
                    "vol_free_perc" => self.fmt().percent(100.0 - vol.used_percent()),
                    "vol_kind" => vol.kind.clone(),
                    _ => vol.fs_type.clone(),
                })
            }
            "vol_bar" => {
                let a = self.expanded_args(v);
                let (h, w, rest) = self.size_and_rest(&a, self.bar_h, self.bar_w);
                let vol = self.mon.volume(if rest.is_empty() { "/" } else { &rest });
                out.push(Elem::Bar(vol.map(|x| x.used_percent()).unwrap_or(0.0) / 100.0, w, h));
            }

            // ---- link status
            "awdl_status" => text!("N/A".to_string()),
            "bluetooth_status" => text!(self.mon.bluetooth_status()),
            "link_status" => text!(self.mon.link_status(at)),

            // ---- disk I/O
            "diskio" | "diskio_read" | "diskio_write" => {
                let d = self.mon.disk_io(at);
                let val = match name {
                    "diskio" => d.read + d.write,
                    "diskio_read" => d.read,
                    _ => d.write,
                };
                text!(self.fmt().human(val))
            }
            "diskiograph" | "diskiograph_read" | "diskiograph_write" => {
                let g = self.graph_args(at, self.graph_h, self.graph_w, &|d| {
                    d.starts_with("/dev") || d.starts_with("disk") || d.ends_with(':') || d.chars().all(|c| c.is_ascii_digit())
                });
                let d = self.mon.disk_io(g.device.as_deref().unwrap_or(""));
                let val = match name {
                    "diskiograph" => d.read + d.write,
                    "diskiograph_read" => d.read,
                    _ => d.write,
                };
                out.push(self.graph(v, val / 1024.0, &g, None));
            }

            // ---- network
            "downspeed" | "upspeed" | "downspeedf" | "upspeedf" | "totaldown" | "totalup" => {
                let n = self.net(Some(at));
                text!(match name {
                    "downspeed" => self.fmt().human(n.rx_speed),
                    "upspeed" => self.fmt().human(n.tx_speed),
                    "downspeedf" => format!("{:.1}", n.rx_speed / 1024.0),
                    "upspeedf" => format!("{:.1}", n.tx_speed / 1024.0),
                    "totaldown" => self.fmt().human(n.rx_total),
                    _ => self.fmt().human(n.tx_total),
                })
            }
            "downspeedgraph" | "upspeedgraph" => {
                let g = self.graph_args(at, self.graph_h, self.graph_w, &|d| !is_color_token(d) && d.parse::<f64>().is_err());
                let n = self.net(g.device.as_deref());
                let val = if name == "downspeedgraph" { n.rx_speed } else { n.tx_speed };
                out.push(self.graph(v, val / 1024.0, &g, None));
            }
            "addr" => text!(self.net(Some(at)).ipv4.first().cloned().unwrap_or("No Address".into())),
            "addrs" => {
                let a = self.net(Some(at)).ipv4;
                text!(if a.is_empty() { "No Address".into() } else { a.join(", ") })
            }
            "v6addrs" => {
                let a = self.net(Some(at)).ipv6;
                text!(if a.is_empty() { "No Address".into() } else { a.join(", ") })
            }
            "gw_ip" => text!(self.mon.gateway().map(|g| g.0).unwrap_or("multiple".into())),
            "gw_iface" => text!(self.mon.gateway().map(|g| g.1).unwrap_or("multiple".into())),
            "iface_name" => text!(self.mon.resolve_iface(at)),
            "wireless_essid" => text!(self.mon.wifi(at).map(|w| w.ssid).unwrap_or("N/A".into())),
            "wireless_ap" => text!(self.mon.wifi(at).map(|w| w.bssid).unwrap_or("N/A".into())),
            "wireless_bitrate" => {
                let r = self.mon.wifi(at).map(|w| w.tx_rate_mbps.max(w.rx_rate_mbps)).unwrap_or(0.0);
                text!(if r > 0.0 { format!("{}Mb/s", r as i64) } else { "N/A".into() })
            }
            "wireless_channel" => {
                text!(self.mon.wifi(at).filter(|w| w.channel > 0).map(|w| w.channel.to_string()).unwrap_or("N/A".into()))
            }
            "wireless_mode" => text!(self.mon.wifi(at).map(|_| "Managed".to_string()).unwrap_or("N/A".into())),
            "wireless_link_qual" | "wireless_link_qual_perc" => {
                text!(self.mon.wifi(at).map(|w| self.fmt().percent(w.quality as f64)).unwrap_or("N/A".into()))
            }
            "wireless_link_qual_max" => text!("100".to_string()),
            "wireless_link_bar" => {
                let g = self.graph_args(at, self.bar_h, self.bar_w, &|d| !is_size(d));
                let q = self.mon.wifi(g.device.as_deref().unwrap_or("")).map(|w| w.quality as f64).unwrap_or(0.0);
                out.push(Elem::Bar(q / 100.0, g.w, g.h));
            }
            "wireless_rssi" => {
                let r = self.mon.wifi(at).map(|w| w.rssi).unwrap_or(0);
                text!(if r == 0 { "N/A".into() } else { format!("{r} dBm") })
            }

            // ---- battery
            "battery" | "battery_short" | "battery_percent" | "battery_time" | "battery_status" => {
                let b = self.mon.battery();
                if !b.present {
                    text!(if name == "battery_percent" { "0".to_string() } else { "AC".to_string() });
                    return;
                }
                let pct = self.fmt().percent(b.percent);
                let status = if b.charging {
                    "charging"
                } else if b.on_ac {
                    if b.percent >= 99.0 { "charged" } else { "not charging" }
                } else {
                    "discharging"
                };
                text!(match name {
                    "battery" => format!("{status} {pct}%"),
                    "battery_short" => {
                        let code = if b.charging { "C" } else if b.on_ac { "F" } else { "D" };
                        if code == "F" { "F".into() } else { format!("{code} {pct}%") }
                    }
                    "battery_percent" => pct,
                    "battery_status" => status.to_string(),
                    _ => match b.seconds_left {
                        Some(s) if s > 0.0 && !b.on_ac => self.fmt().duration(s, true),
                        _ => (if b.on_ac { "AC" } else { "calculating" }).to_string(),
                    },
                })
            }
            "battery_bar" => {
                let g = self.graph_args(at, self.bar_h, self.bar_w, &|d| !is_size(d));
                out.push(Elem::Bar(self.mon.battery().percent / 100.0, g.w, g.h));
            }
            "battery_health" | "battery_cycles" | "battery_cycles_max" | "battery_condition" | "battery_capacity"
            | "battery_design_capacity" | "battery_temp" => {
                let Some(h) = self.mon.battery_health() else {
                    text!("N/A".to_string());
                    return;
                };
                text!(match name {
                    "battery_health" if h.wear_unknown => "N/A".into(),
                    "battery_health" => self.fmt().percent(h.percent()),
                    "battery_cycles" => h.cycles.map(|c| c.to_string()).unwrap_or("N/A".into()),
                    "battery_cycles_max" => "N/A".into(),
                    "battery_condition" => h.condition(),
                    "battery_capacity" => h.full_capacity.to_string(),
                    "battery_design_capacity" => h.design_capacity.to_string(),
                    _ => fmt_temp(h.temperature),
                })
            }
            "battery_health_bar" => {
                let g = self.bar_args(at);
                out.push(Elem::Bar(self.mon.battery_health().filter(|h| !h.wear_unknown).map(|h| h.percent()).unwrap_or(0.0) / 100.0, g.w, g.h));
            }
            "acpiacadapter" => text!(if self.mon.battery().on_ac { "on-line".to_string() } else { "off-line".to_string() }),

            // ---- SSD health (NVMe), optional argument: physical drive index
            "ssd_health" | "ssd_wear" | "ssd_spare" | "ssd_temp" | "ssd_written" | "ssd_read" | "ssd_power_on"
            | "ssd_power_on_hours" | "ssd_power_cycles" | "ssd_unsafe_shutdowns" | "ssd_media_errors" | "ssd_model"
            | "ssd_status" => {
                let idx = int_arg(at).unwrap_or(0).max(0) as usize;
                let Some(d) = self.mon.ssd_health(idx) else {
                    text!("N/A".to_string());
                    return;
                };
                text!(match name {
                    "ssd_health" => self.fmt().percent(100.0 - d.percent_used.min(100) as f64),
                    "ssd_wear" => self.fmt().percent(d.percent_used as f64),
                    "ssd_spare" => self.fmt().percent(d.available_spare as f64),
                    "ssd_temp" => fmt_temp(d.temperature),
                    "ssd_written" => self.fmt().human(d.bytes_written),
                    "ssd_read" => self.fmt().human(d.bytes_read),
                    "ssd_power_on" => {
                        let hrs = d.power_on_hours as i64;
                        if hrs >= 48 { format!("{}d", hrs / 24) } else { format!("{hrs}h") }
                    }
                    "ssd_power_on_hours" => (d.power_on_hours as i64).to_string(),
                    "ssd_power_cycles" => (d.power_cycles as i64).to_string(),
                    "ssd_unsafe_shutdowns" => (d.unsafe_shutdowns as i64).to_string(),
                    "ssd_media_errors" => (d.media_errors as i64).to_string(),
                    "ssd_model" => d.model.clone(),
                    _ => {
                        let bad = d.critical_warning != 0 || d.media_errors > 0.0 || d.available_spare < d.spare_threshold;
                        (if bad { "Warning" } else { "OK" }).to_string()
                    }
                })
            }
            "ssd_health_bar" => {
                let (h, w, rest) = self.size_and_rest(at, self.bar_h, self.bar_w);
                let used = self.mon.ssd_health(int_arg(&rest).unwrap_or(0).max(0) as usize).map(|d| d.percent_used as f64).unwrap_or(100.0);
                out.push(Elem::Bar((100.0 - used).max(0.0) / 100.0, w, h));
            }

            // ---- Claude Code usage (local session logs)
            n if n.starts_with("claude_") && !n.ends_with("_bar") => {
                let st = self.claude.current();
                let key = n.replace("claude_session_", "claude_block_");
                let fmt_arg = |def: &str| if at.is_empty() { def.to_string() } else { at.to_string() };
                text!(match key.as_str() {
                    "claude_block_tokens" => claude::format_tokens(st.block_tokens),
                    "claude_block_output" => claude::format_tokens(st.block_output),
                    "claude_block_messages" => st.block_messages.to_string(),
                    "claude_block_max" => claude::format_tokens(self.claude_limit("block", &st) as i64),
                    "claude_block_perc" => self.fmt().percent(self.claude_fraction("block", &st) * 100.0),
                    "claude_block_reset" => match st.block_end {
                        Some(e) if st.active() => self.fmt().duration((e - Utc::now()).num_seconds() as f64, true),
                        _ => "—".into(),
                    },
                    "claude_block_reset_time" => match st.block_end {
                        Some(e) if st.active() => strftime(&fmt_arg("%H:%M"), &e.with_timezone(&Local)),
                        _ => "—".into(),
                    },
                    "claude_burn_rate" => claude::format_tokens(st.burn_per_minute as i64) + "/min",
                    "claude_today_tokens" => claude::format_tokens(st.today_tokens),
                    "claude_today_messages" => st.today_messages.to_string(),
                    "claude_week_tokens" => claude::format_tokens(st.week_tokens),
                    "claude_week_messages" => st.week_messages.to_string(),
                    "claude_today_perc" => self.fmt().percent(self.claude_fraction("today", &st) * 100.0),
                    "claude_week_perc" => self.fmt().percent(self.claude_fraction("week", &st) * 100.0),
                    "claude_today_max" => claude::format_tokens(self.claude_limit("today", &st) as i64),
                    "claude_week_max" => claude::format_tokens(self.claude_limit("week", &st) as i64),
                    "claude_today_reset" => {
                        let now = Local::now();
                        let tomorrow = now.date_naive() + Duration::days(1);
                        let midnight = tomorrow.and_hms_opt(0, 0, 0).unwrap().and_local_timezone(Local).earliest().unwrap_or(now);
                        self.fmt().duration((midnight - now).num_seconds() as f64, true)
                    }
                    "claude_week_reset" => match st.week_end {
                        Some(e) => self.fmt().duration((e - Local::now()).num_seconds() as f64, true),
                        None => "—".into(),
                    },
                    "claude_week_reset_time" => match st.week_end {
                        Some(e) => strftime(&fmt_arg("%a %H:%M"), &e),
                        None => "—".into(),
                    },
                    "claude_model" => claude::pretty_model(&st.last_model),
                    _ => format!("${{{n}}}"),
                })
            }
            "claude_block_bar" | "claude_session_bar" | "claude_today_bar" | "claude_week_bar" => {
                let g = self.bar_args(at);
                let st = self.claude.current();
                let which = match name {
                    "claude_today_bar" => "today",
                    "claude_week_bar" => "week",
                    _ => "block",
                };
                out.push(Elem::Bar(self.claude_fraction(which, &st).min(1.0), g.w, g.h));
            }

            // ---- top
            "top" | "top_mem" | "top_time" | "top_io" => text!(self.top(at, name)),

            // ---- exec family
            "exec" => text!(self.command_output(v, &args, self.update_interval, false)),
            "execi" | "texeci" => {
                let (iv, cmd) = self.interval_and_rest(&args);
                text!(self.command_output(v, &cmd, iv, name == "texeci"))
            }
            "execp" | "execpi" | "texecpi" => {
                let (iv, cmd) = if name == "execp" { (self.update_interval, args.clone()) } else { self.interval_and_rest(&args) };
                let output = self.command_output(v, &cmd, iv, name == "texecpi");
                let cached = self.command(v, &cmd, iv, name == "texecpi", |ac| {
                    ac.parsed.as_ref().filter(|p| p.0 == output).map(|p| p.1.clone())
                });
                let nodes = match cached {
                    Some(n) => n,
                    None => {
                        let n = Rc::new(self.parse_text(&output));
                        let o = output.clone();
                        let n2 = n.clone();
                        self.command(v, &cmd, iv, name == "texecpi", move |ac| ac.parsed = Some((o, n2)));
                        n
                    }
                };
                self.eval(&nodes, out);
            }
            "execbar" | "execibar" => {
                let (iv, rest) = if name == "execibar" { self.interval_and_rest(&args) } else { (self.update_interval, args.clone()) };
                let (h, w, cmd) = self.size_and_rest(&rest, self.bar_h, self.bar_w);
                let val: f64 = self.command_output(v, &cmd, iv, false).trim().parse().unwrap_or(0.0);
                out.push(Elem::Bar(val / 100.0, w, h));
            }
            "execgauge" | "execigauge" => {
                let (iv, rest) = if name == "execigauge" { self.interval_and_rest(&args) } else { (self.update_interval, args.clone()) };
                let (h, w, cmd) = self.size_and_rest(&rest, self.gauge_h, self.gauge_w);
                let val: f64 = self.command_output(v, &cmd, iv, false).trim().parse().unwrap_or(0.0);
                out.push(Elem::Gauge(val / 100.0, w, h));
            }
            "execgraph" | "execigraph" => {
                let (iv, rest) = if name == "execigraph" { self.interval_and_rest(&args) } else { (self.update_interval, args.clone()) };
                let (g, cmd) = self.exec_graph_args(&rest);
                let cu = self.current_update;
                let values = self.command(v, &cmd, iv, false, |ac| {
                    let val: f64 = ac.shared.lock().unwrap().output.trim().parse().unwrap_or(0.0);
                    if ac.history.values.is_empty() || ac.history.last_update != cu {
                        ac.history.push(val);
                        ac.history.last_update = cu;
                    }
                    let n = ac.history.values.len();
                    ac.history.values[n.saturating_sub(1024)..].to_vec()
                });
                out.push(Elem::Graph(GraphData {
                    values,
                    scale: g.scale.or(Some(100.0)),
                    width: g.w,
                    height: g.h,
                    color1: g.c1,
                    color2: g.c2,
                    temp_gradient: g.temp,
                    log: g.log,
                }));
            }
            "pre_exec" => {
                let out_s = v.state(
                    || None::<String>,
                    |s| {
                        if s.is_none() {
                            *s = Some(trim_nl(&util::run_shell(&args, std::time::Duration::from_secs(5)).unwrap_or_default()));
                        }
                        s.clone().unwrap()
                    },
                );
                text!(out_s)
            }

            // ---- files
            "cat" => {
                let p = self.expanded_args(v);
                text!(trim_nl(&Self::read_file(&p).unwrap_or_default()))
            }
            "catp" => {
                let p = self.expanded_args(v);
                let content = trim_nl(&Self::read_file(&p).unwrap_or_default());
                let nodes = self.parse_text(&content);
                self.eval(&nodes, out);
            }
            "head" | "tail" => {
                let t = util::tokens(at);
                let Some(path) = t.first() else { return };
                let Some(content) = Self::read_file(path) else { return };
                let n = t.get(1).and_then(|x| x.parse::<usize>().ok()).unwrap_or(10);
                let mut lines: Vec<&str> = content.split('\n').collect();
                if lines.last() == Some(&"") {
                    lines.pop();
                }
                let sel: Vec<&str> =
                    if name == "head" { lines.iter().take(n).copied().collect() } else { lines[lines.len().saturating_sub(n)..].to_vec() };
                text!(sel.join("\n"))
            }
            "lines" => {
                let c = Self::read_file(at).unwrap_or_default();
                text!((c.split('\n').count() - usize::from(c.ends_with('\n'))).to_string())
            }
            "words" => text!(Self::read_file(at).unwrap_or_default().split_whitespace().count().to_string()),

            // ---- text helpers
            "scroll" => {
                let s = self.scroll(v);
                text!(s)
            }
            "lowercase" => {
                let a = self.expanded_args(v);
                text!(a.to_lowercase())
            }
            "uppercase" => {
                let a = self.expanded_args(v);
                text!(a.to_uppercase())
            }
            "format_time" => {
                let t = util::tokens(at);
                let secs: f64 = t.first().and_then(|x| x.parse().ok()).unwrap_or(0.0);
                text!(self.format_time(secs, &t.get(1..).map(|r| r.join(" ")).unwrap_or_default()))
            }
            "curl" => text!(self.curl(v)),

            _ => text!(if at.is_empty() { format!("${{{name}}}") } else { format!("${{{name} {at}}}") }),
        }
    }

    // ---- holidays

    fn holidays(&mut self, year: i32) -> &Vec<Holiday> {
        let cfg = self.cfg.clone();
        self.holiday_cache.entry(year).or_insert_with(|| {
            holidays::list(cfg.opt("calendar_holidays").as_deref(), cfg.opt("calendar_holidays_file").as_deref(), year)
        })
    }

    /// Next holiday strictly after today (or today's with `include_today`): (holiday, date, days away).
    fn next_holiday(&mut self, include_today: bool) -> Option<(Holiday, NaiveDate, i64)> {
        let today = Local::now().date_naive();
        let mut best: Option<(Holiday, NaiveDate, i64)> = None;
        for y in [today.year(), today.year() + 1] {
            for h in self.holidays(y).clone() {
                let Some(d) = NaiveDate::from_ymd_opt(y, h.month, h.day) else { continue };
                let days = (d - today).num_days();
                if days < 0 || (days == 0 && !include_today) {
                    continue;
                }
                let better = match &best {
                    None => true,
                    Some(b) => days < b.2 || (days == b.2 && !h.partial && b.0.partial),
                };
                if better {
                    best = Some((h, d, days));
                }
            }
        }
        best
    }

    // ---- calendar

    /// `${calendar [-t] [-l locale] [-w width]}`: the current month as a grid, today highlighted.
    fn calendar(&mut self, args: &str, out: &mut Vec<Elem>) {
        let mut t = util::tokens(args);
        let mut show_title = false;
        let mut locale_id = self.cfg.opt("calendar_locale");
        let mut width: Option<f32> = None;
        while !t.is_empty() {
            let a = t.remove(0);
            if a == "-t" {
                show_title = true;
            } else if a == "-l" && !t.is_empty() {
                locale_id = Some(t.remove(0));
            } else if a == "-w" && !t.is_empty() {
                width = t.remove(0).parse().ok();
            }
        }
        let locale = Locale::new(locale_id.as_deref());
        let c = &self.cfg;
        let first_weekday = c.opt("calendar_first_weekday").and_then(|x| x.parse::<u32>().ok()).unwrap_or_else(|| locale.first_weekday());
        let width = match width {
            Some(w) if w > 0.0 => w,
            _ => {
                let total = c.double("maximum_width", c.double("minimum_width", 0.0));
                let pad = c.double("border_inner_margin", 3.0)
                    + c.double("border_outer_margin", 1.0)
                    + if c.bool("draw_borders", false) { c.double("border_width", 1.0) } else { 0.0 };
                if total > 0.0 { (total - 2.0 * pad) as f32 } else { 210.0 }
            }
        };
        let col_w = width / 7.0;
        let header = c.opt_color("calendar_header_color");
        let weekend = c.opt_color("calendar_weekend_color");
        let today_fg = c.opt_color("calendar_today_color");
        let today_bg = c.opt_color("calendar_today_background").unwrap_or(Color::rgb(0x7AA2F7));
        let holiday_color = c.opt_color("calendar_holiday_color").unwrap_or(Color::rgb(0xF7768E));
        let partial_color = c.opt_color("calendar_partial_holiday_color").unwrap_or(Color::rgb(0xE0AF68));
        let row_spacing = c.double("calendar_row_spacing", 0.0) as f32;

        let now = Local::now().date_naive();
        let first = NaiveDate::from_ymd_opt(now.year(), now.month(), 1).unwrap();
        let next = if now.month() == 12 {
            NaiveDate::from_ymd_opt(now.year() + 1, 1, 1).unwrap()
        } else {
            NaiveDate::from_ymd_opt(now.year(), now.month() + 1, 1).unwrap()
        };
        let days = (next - first).num_days() as u32;

        if show_title {
            emit_text(&format!("{} {}", locale.month_standalone(now.month()), now.year()), out);
            out.push(Elem::Newline);
        }
        out.push(Elem::Color(header));
        for col in 0..7u32 {
            let wd = (first_weekday - 1 + col) % 7; // 0 = Sunday
            out.push(Elem::Cell(col_w * col as f32, col_w));
            out.push(Elem::Text(locale.weekday_short(wd)));
        }
        out.push(Elem::Color(None));

        let month_holidays: HashMap<u32, Holiday> =
            self.holidays(now.year()).iter().filter(|h| h.month == now.month()).map(|h| (h.day, h.clone())).collect();
        let first_wd = first.weekday().num_days_from_sunday() + 1; // 1 = Sunday
        let mut col = (first_wd + 7 - first_weekday) % 7;
        out.push(Elem::Newline);
        if row_spacing != 0.0 {
            out.push(Elem::VOffset(row_spacing));
        }
        for day in 1..=days {
            let wd = (first_weekday - 1 + col) % 7;
            let is_weekend = wd == 0 || wd == 6;
            out.push(Elem::Cell(col_w * col as f32, col_w));
            if day == now.day() {
                out.push(Elem::Highlight(Some(today_bg)));
                out.push(Elem::Color(today_fg));
                out.push(Elem::Text(day.to_string()));
                out.push(Elem::Highlight(None));
            } else if let Some(h) = month_holidays.get(&day) {
                out.push(Elem::Color(Some(if h.partial { partial_color } else { holiday_color })));
                out.push(Elem::Text(day.to_string()));
            } else {
                out.push(Elem::Color(if is_weekend { weekend } else { None }));
                out.push(Elem::Text(day.to_string()));
            }
            col += 1;
            if col == 7 && day < days {
                col = 0;
                out.push(Elem::Newline);
                if row_spacing != 0.0 {
                    out.push(Elem::VOffset(row_spacing));
                }
            }
        }
        out.push(Elem::Color(None));
    }

    // ---- Claude

    /// Reference for a usage percentage, in weighted tokens: claude_session_limit (or claude_block_limit),
    /// claude_day_limit, claude_week_limit from the config, otherwise the busiest session / day / week.
    fn claude_limit(&self, which: &str, st: &Stats) -> f64 {
        let (limit, peak) = match which {
            "today" => (self.cfg.int("claude_day_limit", 0), st.max_day_weighted),
            "week" => (self.cfg.int("claude_week_limit", 0), st.max_week_weighted),
            _ => (self.cfg.int("claude_session_limit", self.cfg.int("claude_block_limit", 0)), st.max_block_weighted),
        };
        if limit > 0 { limit as f64 } else { peak }
    }

    fn claude_fraction(&self, which: &str, st: &Stats) -> f64 {
        let used = match which {
            "today" => st.today_weighted,
            "week" => st.week_weighted,
            _ => {
                if st.active() {
                    st.block_weighted
                } else {
                    0.0
                }
            }
        };
        used / self.claude_limit(which, st).max(1.0)
    }

    // ---- top

    /// One sort per process refresh and order, shared by every ${top …} on the page.
    fn sorted_processes(&mut self, sort: &str) -> Rc<Vec<ProcInfo>> {
        let procs = self.mon.processes(); // always called: it schedules the next refresh
        let generation = self.mon.proc_generation();
        if let Some((g, list)) = self.top_cache.get(sort) {
            if *g == generation {
                return list.clone();
            }
        }
        let mut v: Vec<ProcInfo> = procs.as_ref().clone();
        match sort {
            "top_mem" => v.sort_by(|a, b| b.rss.total_cmp(&a.rss)),
            "top_time" => v.sort_by(|a, b| b.cpu_time.total_cmp(&a.cpu_time)),
            _ => v.sort_by(|a, b| if a.cpu != b.cpu { b.cpu.total_cmp(&a.cpu) } else { b.rss.total_cmp(&a.rss) }),
        }
        let rc = Rc::new(v);
        self.top_cache.insert(sort.to_string(), (generation, rc.clone()));
        rc
    }

    fn top(&mut self, args: &str, sort: &str) -> String {
        let t = util::tokens(args);
        let (Some(field), Some(n)) = (t.first(), t.get(1).and_then(|x| x.parse::<usize>().ok())) else { return String::new() };
        if n < 1 {
            return String::new();
        }
        let procs = self.sorted_processes(sort);
        let Some(p) = procs.get(n - 1) else { return String::new() };
        match field.as_str() {
            "name" => {
                let name: String = p.name.chars().take(self.top_name_width).collect();
                let pad = self.top_name_width.saturating_sub(name.chars().count());
                name + &" ".repeat(pad)
            }
            "pid" => format!("{:5}", p.pid),
            "cpu" => format!("{:6.2}", p.cpu),
            "mem" => format!("{:6.2}", p.mem_percent),
            "mem_res" => self.fmt().human(p.rss),
            "mem_vsize" => self.fmt().human(p.vsize),
            "time" => format!("{}:{:05.2}", p.cpu_time as i64 / 60, p.cpu_time % 60.0),
            "threads" => p.threads.to_string(),
            "uid" => "0".into(),
            "user" => p.user.clone(),
            "io_perc" | "io_read" | "io_write" => "0".into(),
            _ => String::new(),
        }
    }

    fn scroll(&mut self, v: &VarNode) -> String {
        // ${scroll (direction) length (step) text}
        let mut t = v.args.trim().to_string();
        let mut direction = "left";
        for d in ["left", "right", "wait"] {
            if t.starts_with(&format!("{d} ")) {
                direction = d;
                t = t[d.len()..].trim().to_string();
            }
        }
        let take_int = |t: &mut String| -> Option<usize> {
            let (a, b) = t.split_once(' ')?;
            let n = a.parse().ok()?;
            *t = b.trim().to_string();
            Some(n)
        };
        let length = take_int(&mut t).unwrap_or(20).max(1);
        let step = take_int(&mut t).unwrap_or(1);
        let nodes = {
            let mut slot = v.arg_nodes.borrow_mut();
            if slot.is_none() {
                *slot = Some(Rc::new(self.parse_text(&t)));
            }
            slot.as_ref().unwrap().clone()
        };
        let content = self.plain_text(&nodes).replace('\n', " ");
        let chars: Vec<char> = content.chars().collect();
        if chars.len() <= length {
            return content.clone() + &" ".repeat(length - chars.len());
        }
        let mut lp = chars.clone();
        lp.extend("   ".chars());
        let cu = self.current_update;
        v.state(ScrollState::default, |st| {
            let res: String = (0..length).map(|i| lp[(st.position + i) % lp.len()]).collect();
            if st.last_update != cu {
                st.last_update = cu;
                st.position = match direction {
                    "right" => (st.position + lp.len() * 4 - step % lp.len()) % lp.len(),
                    "wait" => {
                        if st.position + length >= lp.len() - 1 {
                            0
                        } else {
                            st.position + step
                        }
                    }
                    _ => (st.position + step) % lp.len(),
                };
            }
            res
        })
    }

    fn format_time(&self, seconds: f64, fmt: &str) -> String {
        let f = unquote(fmt);
        if f.is_empty() {
            return self.fmt().duration(seconds, false);
        }
        let t = seconds as i64;
        f.replace("\\d", &(t / 86400).to_string())
            .replace("\\h", &((t % 86400) / 3600).to_string())
            .replace("\\m", &((t % 3600) / 60).to_string())
            .replace("\\S", &format!("{:.3}", seconds % 60.0))
            .replace("\\s", &(t % 60).to_string())
    }

    fn curl(&mut self, v: &VarNode) -> String {
        let t = util::tokens(&v.args);
        let Some(url) = t.first().cloned() else { return String::new() };
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return String::new();
        }
        let interval = t.get(1).and_then(|x| x.parse::<f64>().ok()).unwrap_or(15.0) * 60.0;
        v.state(CurlState::default, |st| {
            let fetching = st.shared.lock().unwrap().fetching;
            if !fetching && st.last.is_none_or(|l| l.elapsed().as_secs_f64() >= interval) {
                st.last = Some(Instant::now());
                st.shared.lock().unwrap().fetching = true;
                let shared = st.shared.clone();
                std::thread::spawn(move || {
                    let s = util::http_get(&url, std::time::Duration::from_secs(15)).unwrap_or_default();
                    let mut g = shared.lock().unwrap();
                    g.text = trim_nl(&s);
                    g.fetching = false;
                    drop(g);
                    util::request_redraw();
                });
            }
            st.shared.lock().unwrap().text.clone()
        })
    }
}

fn emit_text(s: &str, out: &mut Vec<Elem>) {
    if s.is_empty() {
        return;
    }
    for (i, p) in s.split('\n').enumerate() {
        if i > 0 {
            out.push(Elem::Newline);
        }
        if !p.is_empty() {
            out.push(Elem::Text(p.to_string()));
        }
    }
}

fn fmt_temp(t: Option<f64>) -> String {
    t.map(|v| (v.round() as i64).to_string()).unwrap_or("N/A".into())
}

fn image_spec(args: &str) -> ImageSpec {
    let mut t = util::tokens(args);
    let mut spec = ImageSpec { path: String::new(), x: 0.0, y: 0.0, width: None, height: None };
    let mut parts = Vec::new();
    while !t.is_empty() {
        let f = t.remove(0);
        if f == "-p" && !t.is_empty() {
            let p = t.remove(0);
            let xy: Vec<f32> = p.split(',').filter_map(|x| x.parse().ok()).collect();
            if xy.len() == 2 {
                spec.x = xy[0];
                spec.y = xy[1];
            }
        } else if f == "-s" && !t.is_empty() {
            let s = t.remove(0).to_lowercase();
            let wh: Vec<f32> = s.split('x').filter_map(|x| x.parse().ok()).collect();
            if wh.len() == 2 {
                spec.width = Some(wh[0]);
                spec.height = Some(wh[1]);
            }
        } else if f == "-n" {
            continue;
        } else if f == "-f" {
            if !t.is_empty() {
                t.remove(0);
            }
        } else {
            parts.push(f);
        }
    }
    spec.path = util::expand_tilde(&parts.join(" ")).to_string_lossy().into_owned();
    spec
}

/// Plain-text rendering for `out_to_console`.
pub fn render_console(elems: &[Elem], uppercase: bool) -> String {
    let mut s = String::new();
    for e in elems {
        match e {
            Elem::Text(t) => s.push_str(&if uppercase { t.to_uppercase() } else { t.clone() }),
            Elem::Newline => s.push('\n'),
            Elem::Bar(f, _, _) | Elem::Gauge(f, _, _) => {
                let n = (f.clamp(0.0, 1.0) * 10.0).round() as usize;
                s.push_str(&"#".repeat(n));
                s.push_str(&"_".repeat(10 - n));
            }
            Elem::Hr(..) => s.push_str("------------------------------"),
            Elem::AlignR | Elem::AlignC => s.push(' '),
            Elem::Cell(x, w) => {
                let line_start = s.rfind('\n').map(|i| i + 1).unwrap_or(0);
                let target = (x / w.max(1.0)).round() as usize * 4;
                let have = s[line_start..].chars().count();
                if have < target {
                    s.push_str(&" ".repeat(target - have));
                }
            }
            _ => {}
        }
    }
    s
}
