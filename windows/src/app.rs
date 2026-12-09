//! Config loading and the update cycle shared by the window, the console and snapshots.

use crate::claude::ClaudeUsage;
use crate::config::{Config, Value};
use crate::eval::{Elem, Evaluator};
use crate::metrics::Monitor;
use crate::render::{RenderStyle, Renderer};
use crate::template::TNode;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::SystemTime;

pub const DEFAULT_CONFIG: &str = include_str!("../../themes/glass-windows.conf");

#[derive(Default, Clone)]
pub struct Options {
    pub config: Option<PathBuf>,
    pub alignment: Option<String>,
    pub gap_x: Option<i64>,
    pub gap_y: Option<i64>,
    pub text: Option<String>,
    pub interval: Option<f64>,
    pub iterations: Option<u64>,
    pub pause: f64,
    pub console: bool,
    pub quiet: bool,
    pub snapshot: Option<PathBuf>,
    pub snapshot_bg: Option<String>,
    pub snapshot_samples: usize,
    pub snapshot_scale: f32,
}

/// Config search order: -c, ~/.config/conky/conky.conf, %APPDATA%\conky\conky.conf, ~/.conkyrc.
pub fn config_candidates() -> Vec<PathBuf> {
    let home = crate::util::home_dir();
    let mut v = vec![home.join(".config").join("conky").join("conky.conf")];
    if let Some(app) = std::env::var_os("APPDATA") {
        v.push(PathBuf::from(app).join("conky").join("conky.conf"));
    }
    v.push(home.join(".conkyrc"));
    v
}

/// Where a default config is written on first start.
pub fn default_config_path() -> PathBuf {
    match std::env::var_os("APPDATA") {
        Some(app) => PathBuf::from(app).join("conky").join("conky.conf"),
        None => crate::util::home_dir().join(".config").join("conky").join("conky.conf"),
    }
}

pub fn find_config(opts: &Options) -> Option<PathBuf> {
    if let Some(p) = &opts.config {
        return Some(p.clone());
    }
    config_candidates().into_iter().find(|p| p.is_file())
}

pub fn load_config(opts: &Options) -> Result<Config, String> {
    let mut cfg = match find_config(opts) {
        Some(p) => Config::load(&p).map_err(|e| format!("cannot read {}: {e}", p.display()))?,
        None => Config::parse(DEFAULT_CONFIG),
    };
    if let Some(a) = &opts.alignment {
        cfg.settings.insert("alignment".into(), Value::Str(a.clone()));
    }
    if let Some(x) = opts.gap_x {
        cfg.settings.insert("gap_x".into(), Value::Num(x as f64));
    }
    if let Some(y) = opts.gap_y {
        cfg.settings.insert("gap_y".into(), Value::Num(y as f64));
    }
    if let Some(i) = opts.interval {
        cfg.settings.insert("update_interval".into(), Value::Num(i));
    }
    if let Some(t) = &opts.text {
        cfg.text = t.replace("\\n", "\n");
    }
    Ok(cfg)
}

pub struct App {
    pub cfg: Rc<Config>,
    pub nodes: Vec<TNode>,
    pub eval: Evaluator,
    pub renderer: Renderer,
    pub config_path: Option<PathBuf>,
    pub config_mtime: Option<SystemTime>,
    pub opts: Options,
}

impl App {
    pub fn new(opts: Options, mon: Monitor, claude: ClaudeUsage) -> Result<App, String> {
        let cfg = Rc::new(load_config(&opts)?);
        let config_path = find_config(&opts);
        let config_mtime = config_path.as_ref().and_then(|p| std::fs::metadata(p).ok()).and_then(|m| m.modified().ok());
        let eval = Evaluator::new(cfg.clone(), mon, claude);
        let nodes = eval.parse_text(&cfg.text);
        let renderer = Renderer::new(RenderStyle::new(&cfg));
        Ok(App { cfg, nodes, eval, renderer, config_path, config_mtime, opts })
    }

    /// Re-reads the config (keeps the metrics state, so graphs and rates continue).
    pub fn reload(&mut self) -> Result<(), String> {
        let cfg = Rc::new(load_config(&self.opts)?);
        self.eval.reconfigure(cfg.clone());
        self.nodes = self.eval.parse_text(&cfg.text);
        self.renderer.style = RenderStyle::new(&cfg);
        self.config_path = find_config(&self.opts);
        self.config_mtime = self.current_mtime();
        self.cfg = cfg;
        Ok(())
    }

    pub fn current_mtime(&self) -> Option<SystemTime> {
        self.config_path.as_ref().and_then(|p| std::fs::metadata(p).ok()).and_then(|m| m.modified().ok())
    }

    /// True when the config file changed on disk since it was loaded.
    pub fn config_changed(&self) -> bool {
        self.config_path.is_some() && self.current_mtime() != self.config_mtime
    }

    pub fn interval(&self) -> f64 {
        self.eval.update_interval
    }

    /// Samples the system and evaluates the template.
    pub fn update(&mut self) -> Vec<Elem> {
        self.eval.current_update += 1;
        let iv = self.eval.update_interval;
        self.eval.mon.tick(iv);
        let nodes = std::mem::take(&mut self.nodes);
        let elems = self.eval.evaluate(&nodes);
        self.nodes = nodes;
        elems
    }

    /// Evaluates without sampling (redraw after background data arrived).
    pub fn evaluate(&mut self) -> Vec<Elem> {
        let nodes = std::mem::take(&mut self.nodes);
        let elems = self.eval.evaluate(&nodes);
        self.nodes = nodes;
        elems
    }

    pub fn uses(&self, what: &str) -> bool {
        self.cfg.text.contains(what) || self.cfg.settings.values().any(|v| v.as_string().contains(what))
    }
}
