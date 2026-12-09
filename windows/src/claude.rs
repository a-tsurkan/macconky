//! Claude Code plan usage estimated from the local session logs (~/.claude/projects/**/*.jsonl).
//! No credentials and no network: every response in the logs records its token usage.

use chrono::{DateTime, Datelike, Duration, Local, NaiveTime, TimeZone, Utc, Weekday};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

#[derive(Clone, Debug)]
pub struct Entry {
    pub time: DateTime<Utc>,
    pub input: i64,
    pub output: i64,
    pub cache_create: i64,
    pub cache_read: i64,
    pub model: String,
}

impl Entry {
    pub fn total(&self) -> i64 {
        self.input + self.output + self.cache_create + self.cache_read
    }

    /// Cost against the plan limits in Opus input-token equivalents: output ×5, cache writes ×1.25,
    /// cache reads ×0.1; Sonnet and Haiku cost 3/5 and 1/5 of Opus.
    pub fn weighted(&self) -> f64 {
        let m = self.model.to_lowercase();
        let factor = if m.contains("haiku") {
            0.2
        } else if m.contains("sonnet") {
            0.6
        } else {
            1.0
        };
        (self.input as f64 + 5.0 * self.output as f64 + 1.25 * self.cache_create as f64 + 0.1 * self.cache_read as f64) * factor
    }
}

#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub block_start: Option<DateTime<Utc>>,
    pub block_end: Option<DateTime<Utc>>,
    pub block_tokens: i64,
    pub block_output: i64,
    pub block_messages: i64,
    pub max_block_tokens: i64,
    pub today_tokens: i64,
    pub today_messages: i64,
    pub week_tokens: i64,
    pub week_messages: i64,
    pub last_model: String,
    pub burn_per_minute: f64,
    pub block_weighted: f64,
    pub today_weighted: f64,
    pub week_weighted: f64,
    pub max_block_weighted: f64,
    pub max_day_weighted: f64,
    pub max_week_weighted: f64,
    pub week_start: Option<DateTime<Local>>,
    pub week_end: Option<DateTime<Local>>,
}

impl Stats {
    pub fn active(&self) -> bool {
        self.block_end.is_some_and(|e| e > Utc::now())
    }
}

const WINDOW_HOURS: i64 = 5;
pub const HISTORY_DAYS: i64 = 35;

#[derive(Default)]
struct Inner {
    entries: HashMap<String, Entry>,
    offsets: HashMap<PathBuf, u64>,
    stats: Stats,
    last_scan: Option<Instant>,
    scanning: bool,
    week_reset: Option<(Weekday, u32, u32)>,
}

#[derive(Clone)]
pub struct ClaudeUsage {
    inner: Arc<Mutex<Inner>>,
    roots: Arc<Vec<PathBuf>>,
}

impl ClaudeUsage {
    pub fn new() -> Self {
        let home = crate::util::home_dir();
        let mut dirs = Vec::new();
        if let Ok(env) = std::env::var("CLAUDE_CONFIG_DIR") {
            for d in env.split([',', ';']) {
                dirs.push(PathBuf::from(d).join("projects"));
            }
        }
        dirs.push(home.join(".claude").join("projects"));
        dirs.push(home.join(".config").join("claude").join("projects"));
        let roots = dirs.into_iter().filter(|d| d.exists()).collect();
        ClaudeUsage { inner: Arc::new(Mutex::new(Inner::default())), roots: Arc::new(roots) }
    }

    pub fn available(&self) -> bool {
        !self.roots.is_empty()
    }

    /// "Wed 04:00": weekly limit reset (local time); None = rolling 7 days.
    pub fn configure(&self, spec: Option<&str>) {
        let parsed = spec.and_then(parse_week_reset);
        let mut g = self.inner.lock().unwrap();
        if g.week_reset != parsed {
            g.week_reset = parsed;
            if g.last_scan.is_some() {
                let all: Vec<Entry> = g.entries.values().cloned().collect();
                g.stats = compute(&all, Utc::now(), parsed);
            }
        }
    }

    /// Current statistics; rescans in the background at most every 30 s.
    pub fn current(&self) -> Stats {
        let (stats, due, first) = {
            let mut g = self.inner.lock().unwrap();
            let due = !g.scanning && g.last_scan.is_none_or(|t| t.elapsed().as_secs() >= 30);
            if due {
                g.scanning = true;
            }
            (g.stats.clone(), due, g.last_scan.is_none())
        };
        if due && self.available() {
            let me = self.clone();
            let handle = std::thread::spawn(move || {
                me.scan();
                if !first {
                    crate::util::request_redraw();
                }
            });
            if first {
                // Give the first scan a moment so the widget does not start with zeros.
                let start = Instant::now();
                while !handle.is_finished() && start.elapsed().as_millis() < 300 {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                if handle.is_finished() {
                    return self.inner.lock().unwrap().stats.clone();
                }
                std::thread::spawn(|| {
                    std::thread::sleep(std::time::Duration::from_secs(3));
                    crate::util::request_redraw();
                });
            }
        } else if due {
            self.inner.lock().unwrap().scanning = false;
        }
        stats
    }

    /// Blocks until the first scan is done (snapshot mode).
    pub fn wait_for_first_scan(&self, timeout_secs: u64) {
        if !self.available() {
            return;
        }
        let _ = self.current();
        let start = Instant::now();
        while start.elapsed().as_secs() < timeout_secs {
            if self.inner.lock().unwrap().last_scan.is_some() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    fn scan(&self) {
        let horizon = SystemTime::now() - std::time::Duration::from_secs(((HISTORY_DAYS + 1) * 86400) as u64);
        let mut files = Vec::new();
        for root in self.roots.iter() {
            walk(root, &mut files, 0);
        }
        let mut offsets = self.inner.lock().unwrap().offsets.clone();
        let mut found: HashMap<String, Entry> = HashMap::new();
        for f in files {
            let Ok(meta) = std::fs::metadata(&f) else { continue };
            if meta.modified().is_ok_and(|m| m < horizon) {
                continue;
            }
            read_new(&f, meta.len(), &mut offsets, &mut found);
        }
        let cutoff = Utc::now() - Duration::days(HISTORY_DAYS + 1);
        let mut g = self.inner.lock().unwrap();
        g.offsets = offsets;
        g.entries.extend(found);
        g.entries.retain(|_, e| e.time >= cutoff);
        let all: Vec<Entry> = g.entries.values().cloned().collect();
        let reset = g.week_reset;
        drop(g);
        let s = compute(&all, Utc::now(), reset);
        let mut g = self.inner.lock().unwrap();
        g.stats = s;
        g.last_scan = Some(Instant::now());
        g.scanning = false;
    }
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth > 6 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        match e.file_type() {
            Ok(t) if t.is_dir() => walk(&p, out, depth + 1),
            Ok(_) if p.extension().is_some_and(|x| x == "jsonl") => out.push(p),
            _ => {}
        }
    }
}

fn read_new(path: &Path, size: u64, offsets: &mut HashMap<PathBuf, u64>, found: &mut HashMap<String, Entry>) {
    let mut offset = *offsets.get(path).unwrap_or(&0);
    if size < offset {
        offset = 0; // rewritten
    }
    if size <= offset {
        return;
    }
    let Ok(mut f) = std::fs::File::open(path) else { return };
    if f.seek(SeekFrom::Start(offset)).is_err() {
        return;
    }
    let mut data = Vec::new();
    if f.read_to_end(&mut data).is_err() || data.is_empty() {
        return;
    }
    // Only complete lines: a partially written last line is read next time.
    let Some(last_nl) = data.iter().rposition(|&b| b == b'\n') else { return };
    let chunk = &data[..=last_nl];
    offsets.insert(path.to_path_buf(), offset + chunk.len() as u64);
    for line in chunk.split(|&b| b == b'\n') {
        if line.len() < 50 || !contains(line, b"\"usage\"") {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(line) else { continue };
        let Some(msg) = v.get("message") else { continue };
        let Some(usage) = msg.get("usage") else { continue };
        let Some(ts) = v.get("timestamp").and_then(|t| t.as_str()) else { continue };
        let Ok(time) = DateTime::parse_from_rfc3339(ts) else { continue };
        let model = msg.get("model").and_then(|m| m.as_str()).unwrap_or("").to_string();
        if model == "<synthetic>" {
            continue;
        }
        let n = |k: &str| usage.get(k).and_then(|x| x.as_i64()).unwrap_or(0);
        let id = msg.get("id").and_then(|x| x.as_str()).map(str::to_string).unwrap_or_else(|| format!("{}{}", ts, line.len()));
        let req = v.get("requestId").and_then(|x| x.as_str()).unwrap_or("");
        found.insert(
            format!("{id}:{req}"),
            Entry {
                time: time.with_timezone(&Utc),
                input: n("input_tokens"),
                output: n("output_tokens"),
                cache_create: n("cache_creation_input_tokens"),
                cache_read: n("cache_read_input_tokens"),
                model,
            },
        );
    }
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

fn parse_week_reset(spec: &str) -> Option<(Weekday, u32, u32)> {
    let lower = spec.to_lowercase();
    let mut parts = lower.split([' ', ',']).filter(|s| !s.is_empty());
    let day = parts.next()?;
    let days = [
        ("mon", Weekday::Mon), ("tue", Weekday::Tue), ("wed", Weekday::Wed), ("thu", Weekday::Thu),
        ("fri", Weekday::Fri), ("sat", Weekday::Sat), ("sun", Weekday::Sun),
    ];
    let wd = days.iter().find(|(p, _)| day.starts_with(p))?.1;
    let hm: Vec<u32> = parts.next().unwrap_or("0:00").split(':').filter_map(|x| x.parse().ok()).collect();
    Some((wd, *hm.first().unwrap_or(&0), *hm.get(1).unwrap_or(&0)))
}

fn local_midnight(d: chrono::NaiveDate) -> DateTime<Local> {
    Local.from_local_datetime(&d.and_time(NaiveTime::MIN)).earliest().unwrap_or_else(Local::now)
}

pub fn compute(list: &[Entry], now: DateTime<Utc>, week_reset: Option<(Weekday, u32, u32)>) -> Stats {
    let mut s = Stats::default();
    let mut sorted: Vec<&Entry> = list.iter().collect();
    sorted.sort_by_key(|e| e.time);

    // 5-hour sessions start at the first message after the previous one has expired.
    struct Block {
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        tokens: i64,
        weighted: f64,
        output: i64,
        count: i64,
    }
    let mut blocks: Vec<Block> = Vec::new();
    for e in &sorted {
        match blocks.last_mut() {
            Some(b) if e.time < b.end => {
                b.tokens += e.total();
                b.weighted += e.weighted();
                b.output += e.output;
                b.count += 1;
            }
            _ => blocks.push(Block {
                start: e.time,
                end: e.time + Duration::hours(WINDOW_HOURS),
                tokens: e.total(),
                weighted: e.weighted(),
                output: e.output,
                count: 1,
            }),
        }
    }
    s.max_block_tokens = blocks.iter().map(|b| b.tokens).max().unwrap_or(0);
    s.max_block_weighted = blocks.iter().map(|b| b.weighted).fold(0.0, f64::max);
    if let Some(b) = blocks.last() {
        if b.end > now {
            s.block_start = Some(b.start);
            s.block_end = Some(b.end);
            s.block_tokens = b.tokens;
            s.block_weighted = b.weighted;
            s.block_output = b.output;
            s.block_messages = b.count;
            let minutes = ((now - b.start).num_seconds() as f64 / 60.0).max(1.0);
            s.burn_per_minute = b.tokens as f64 / minutes;
        }
    }

    let now_local = now.with_timezone(&Local);
    let today = now_local.date_naive();
    let start_of_day = local_midnight(today);
    if let Some((wd, h, m)) = week_reset {
        let back = (now_local.weekday().num_days_from_monday() + 7 - wd.num_days_from_monday()) % 7;
        let day = today - Duration::days(back as i64);
        let mut start = Local
            .from_local_datetime(&day.and_hms_opt(h, m, 0).unwrap_or(day.and_time(NaiveTime::MIN)))
            .earliest()
            .unwrap_or(now_local);
        if start > now_local {
            start -= Duration::days(7);
        }
        s.week_start = Some(start);
        s.week_end = Some(start + Duration::days(7));
    } else {
        s.week_start = Some(local_midnight(today - Duration::days(6)));
    }
    let week_start = s.week_start.unwrap().with_timezone(&Utc);
    let mut per_day: HashMap<i64, f64> = HashMap::new();
    let mut per_week: HashMap<i64, f64> = HashMap::new();
    for e in &sorted {
        if e.time >= start_of_day.with_timezone(&Utc) {
            s.today_tokens += e.total();
            s.today_weighted += e.weighted();
            s.today_messages += 1;
        }
        if e.time >= week_start {
            s.week_tokens += e.total();
            s.week_weighted += e.weighted();
            s.week_messages += 1;
        }
        let ago = (today - e.time.with_timezone(&Local).date_naive()).num_days();
        if (0..=HISTORY_DAYS).contains(&ago) {
            *per_day.entry(ago).or_default() += e.weighted();
        }
        if week_reset.is_some() && e.time < now {
            let secs = (week_start - e.time).num_seconds() as f64;
            let w = (secs / (7.0 * 86400.0)).ceil() as i64;
            *per_week.entry(w.max(0)).or_default() += e.weighted();
        }
    }
    s.max_day_weighted = per_day.values().cloned().fold(0.0, f64::max);
    if week_reset.is_some() {
        s.max_week_weighted = per_week.values().cloned().fold(0.0, f64::max);
    } else {
        for end in 0..=HISTORY_DAYS {
            let sum: f64 = (end..end + 7).map(|d| per_day.get(&d).copied().unwrap_or(0.0)).sum();
            s.max_week_weighted = s.max_week_weighted.max(sum);
        }
    }
    s.last_model = sorted.last().map(|e| e.model.clone()).unwrap_or_default();
    s
}

/// "claude-opus-5-5" → "Opus 5.5"
pub fn pretty_model(id: &str) -> String {
    let stripped = id.replace("claude-", "");
    let mut parts = stripped.split('-');
    let Some(family) = parts.next() else { return id.to_string() };
    let version: Vec<&str> = parts.take_while(|p| p.len() <= 2 && p.parse::<u32>().is_ok()).collect();
    let mut name: String = family.chars().take(1).flat_map(char::to_uppercase).chain(family.chars().skip(1)).collect();
    if !version.is_empty() {
        name.push(' ');
        name.push_str(&version.join("."));
    }
    name
}

pub fn format_tokens(n: i64) -> String {
    let v = n as f64;
    if v >= 1e9 {
        format!("{:.1}B", v / 1e9)
    } else if v >= 1e7 {
        format!("{:.0}M", v / 1e6)
    } else if v >= 1e6 {
        format!("{:.1}M", v / 1e6)
    } else if v >= 1e4 {
        format!("{:.0}K", v / 1e3)
    } else if v >= 1e3 {
        format!("{:.1}K", v / 1e3)
    } else {
        n.to_string()
    }
}
