//! WinConky — a conky port for Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
// The demo metrics backend used on other systems leaves parts of the API unused.
#![cfg_attr(not(windows), allow(dead_code))]

mod app;
mod claude;
mod config;
mod eval;
#[cfg(windows)]
mod dwrite;
mod fonts;
mod holidays;
mod locale;
mod metrics;
mod render;
mod template;
mod util;
#[cfg(windows)]
mod winapp;

use app::{App, Options};
use std::path::PathBuf;

const USAGE: &str = "winconky — a conky port for Windows

Usage: winconky [options]

  -c, --config FILE       config file (default: %USERPROFILE%\\.config\\conky\\conky.conf,
                          %APPDATA%\\conky\\conky.conf, then %USERPROFILE%\\.conkyrc)
  -a, --alignment ALIGN   top_left, top_right, top_middle, bottom_left, bottom_right,
                          bottom_middle, middle_left, middle_right, middle_middle
  -x X / -y Y             gap_x / gap_y
  -t, --text TEXT         use TEXT instead of conky.text
  -u, --interval SECS     update interval
  -i COUNT                quit after COUNT updates
  -p, --pause SECS        wait SECS before starting
  -q, --quiet             no messages
  -o, --console           print to stdout instead of drawing a window
  -C, --print-config      print the default config and exit
  -s, --snapshot FILE     render the widget to a PNG and exit
      --snapshot-bg COLOR background colour for --snapshot (e.g. 2E3440)
      --snapshot-samples N  samples to collect before a snapshot (fills graphs)
      --snapshot-scale F  pixel scale of the snapshot (default 2)
      --sensors           list temperature sensors and fans and exit
      --report            dump everything the machine reports (GPU, battery, sensors, Wi-Fi) and exit
  -v, -V, --version       print version
  -h, --help              this help
";

fn fail(msg: &str) -> ! {
    eprintln!("winconky: {msg}");
    std::process::exit(2)
}

fn value(args: &mut Vec<String>, flag: &str) -> String {
    args.pop().unwrap_or_else(|| fail(&format!("{flag} needs a value")))
}

fn parse_options() -> Options {
    let mut o = Options { snapshot_samples: 4, snapshot_scale: 2.0, ..Default::default() };
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    args.reverse();
    while let Some(a) = args.pop() {
        match a.as_str() {
            "-c" | "--config" => o.config = Some(util::expand_tilde(&value(&mut args, &a))),
            "-a" | "--alignment" => o.alignment = Some(value(&mut args, &a)),
            "-x" => o.gap_x = value(&mut args, &a).parse().ok(),
            "-y" => o.gap_y = value(&mut args, &a).parse().ok(),
            "-t" | "--text" => o.text = Some(value(&mut args, &a)),
            "-u" | "--interval" => o.interval = value(&mut args, &a).parse().ok(),
            "-i" => o.iterations = value(&mut args, &a).parse().ok(),
            "-p" | "--pause" => o.pause = value(&mut args, &a).parse().unwrap_or(0.0),
            "-q" | "--quiet" => o.quiet = true,
            "-o" | "--console" => o.console = true,
            "-s" | "--snapshot" => o.snapshot = Some(util::expand_tilde(&value(&mut args, &a))),
            "--snapshot-bg" => o.snapshot_bg = Some(value(&mut args, &a)),
            "--snapshot-samples" => o.snapshot_samples = value(&mut args, &a).parse::<usize>().unwrap_or(4).max(2),
            "--snapshot-scale" => o.snapshot_scale = value(&mut args, &a).parse::<f32>().unwrap_or(2.0).clamp(0.5, 4.0),
            "-d" | "--daemonize" | "-b" | "--double-buffer" | "-D" | "--debug" => {}
            "-C" | "--print-config" => {
                print!("{}", app::DEFAULT_CONFIG);
                std::process::exit(0)
            }
            "--sensors" => {
                print_sensors();
                std::process::exit(0)
            }
            "--report" => {
                #[cfg(windows)]
                {
                    let admin = unsafe { windows::Win32::UI::Shell::IsUserAnAdmin() }.as_bool();
                    println!("Administrator: {}", if admin { "yes" } else { "no" });
                    println!("{}", fonts::rasterizer_report());
                }
                print!("{}", metrics::Monitor::new().report());
                std::process::exit(0)
            }
            "-v" | "-V" | "--version" => {
                println!("winconky {}", eval::APP_VERSION);
                std::process::exit(0)
            }
            "-h" | "--help" => {
                print!("{USAGE}");
                std::process::exit(0)
            }
            other => fail(&format!("unknown option {other} (see --help)")),
        }
    }
    o
}

fn run_console(app: &mut App) -> i32 {
    let upper = app.cfg.bool("uppercase", false);
    let iterations = app.opts.iterations.or_else(|| {
        let n = app.cfg.int("total_run_times", 0);
        if n > 0 { Some(n as u64) } else { None }
    });
    let mut n = 0u64;
    loop {
        let elems = app.update();
        println!("{}", eval::render_console(&elems, upper));
        n += 1;
        if iterations.is_some_and(|max| n >= max) {
            return 0;
        }
        std::thread::sleep(std::time::Duration::from_secs_f64(app.interval()));
    }
}

fn run_snapshot(app: &mut App, path: &PathBuf) -> i32 {
    // A PNG is viewed on any screen and scaled: no subpixel colour fringes in it.
    app.renderer.fonts.set_smoothing("grayscale");
    if app.uses("claude") {
        app.eval.claude.wait_for_first_scan(15);
    }
    // Several samples so rates (CPU, network, disk, processes) have deltas and graphs have a history.
    let samples = app.opts.snapshot_samples;
    let pause = if samples > 4 { 0.35 } else { 0.8 };
    for _ in 0..samples - 1 {
        app.update();
        std::thread::sleep(std::time::Duration::from_secs_f64(pause));
    }
    // Volumes, the public address and exec output arrive in the background.
    app.update();
    std::thread::sleep(std::time::Duration::from_millis(700));
    let elems = app.evaluate();
    app.renderer.layout(&elems);
    let bg = app.opts.snapshot_bg.as_deref().and_then(config::parse_color);
    let pm = app.renderer.draw(app.opts.snapshot_scale, bg);
    match pm.save_png(path) {
        Ok(()) => {
            if !app.opts.quiet {
                println!("{} ({}×{})", path.display(), pm.width(), pm.height());
            }
            0
        }
        Err(e) => {
            eprintln!("winconky: cannot write {}: {e}", path.display());
            1
        }
    }
}

fn main() {
    #[cfg(windows)]
    winapp::attach_console();
    let opts = parse_options();
    if opts.pause > 0.0 {
        std::thread::sleep(std::time::Duration::from_secs_f64(opts.pause));
    }
    let gui = opts.snapshot.is_none() && !opts.console;
    // After an update: an unedited default theme of an earlier version becomes the current one.
    if gui {
        if let Some(p) = app::upgrade_default_config(&opts) {
            eprintln!("[winconky] updated the default theme in {} (old one: .bak)", p.display());
        }
    }
    // First start: put the default theme where the user can edit it.
    if gui && app::find_config(&opts).is_none() {
        let p = app::default_config_path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&p, app::DEFAULT_CONFIG.replace('\n', "\r\n"));
    }
    let claude = claude::ClaudeUsage::new();
    let mut app = match App::new(opts.clone(), metrics::Monitor::new(), claude) {
        Ok(a) => a,
        Err(e) => {
            #[cfg(windows)]
            if gui {
                winapp::message_box(&e);
            }
            fail(&e)
        }
    };
    let console = opts.console || (app.cfg.bool("out_to_console", false) && !app.cfg.bool("out_to_x", true));
    let code = if let Some(path) = &opts.snapshot {
        run_snapshot(&mut app, path)
    } else if console {
        run_console(&mut app)
    } else {
        #[cfg(windows)]
        {
            winapp::run(app)
        }
        #[cfg(not(windows))]
        {
            eprintln!("winconky: the desktop window needs Windows; use -o (console) or -s FILE (snapshot)");
            2
        }
    };
    std::process::exit(code);
}

/// `--sensors`: every source of temperatures, fans, GPU load and battery wear, to see on a given
/// machine what WinConky can read and where each value comes from.
fn print_sensors() {
    let mut m = metrics::Monitor::new();
    m.wait_hw_monitor();
    m.tick(1.0);
    let _ = m.gpu();
    let _ = m.temperatures();
    std::thread::sleep(std::time::Duration::from_millis(1000));
    m.tick(1.0);
    match m.hw_monitor() {
        Some(src) => println!("Hardware monitor: {src} (CPU and motherboard sensors come from it)"),
        None => println!("Hardware monitor: none (run LibreHardwareMonitor for the CPU die temperature and fans)"),
    }
    println!("ACPI thermal zones:");
    let zones = m.thermal_zones();
    if zones.is_empty() {
        println!("  none");
    }
    for (name, value, state) in zones {
        println!("  {name:<40} {value:.1} °C  ({state})");
    }
    println!("Temperature sensors:");
    for s in m.temperatures() {
        println!("  {:<40} {:.1} °C", s.name, s.value);
    }
    let fmt_t = |t: Option<f64>| t.map(|t| format!("{t:.1} °C")).unwrap_or("n/a".into());
    println!("CPU temperature: {}", fmt_t(m.cpu_temperature(false)));
    match m.gpu() {
        Some(g) => println!("GPU: load {:.0}%, temperature {}, memory {:.0} MB", g.util, fmt_t(g.temperature), g.mem_used / 1048576.0),
        None => println!("GPU: none"),
    }
    println!("Fans: {}", m.fan_count());
    for i in 0..m.fan_count() {
        println!("  fan {i}: {:.0} rpm", m.fan_rpm(i).unwrap_or(0.0));
    }
    let b = m.battery();
    if b.present {
        println!("Battery: {:.0}%", b.percent);
        match m.battery_health() {
            Some(h) => println!(
                "  design {} mWh, full charge {} mWh, health {:.0}%, cycles {}",
                h.design_capacity,
                h.full_capacity,
                h.percent(),
                h.cycles.map(|c| c.to_string()).unwrap_or("not reported by the firmware".into())
            ),
            None => println!("  health: not available"),
        }
    } else {
        println!("Battery: none");
    }
}
