//! conky configuration: the modern Lua syntax (conky 1.10+) and the legacy 1.9 syntax,
//! plus colours and font specs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Str(String),
    Num(f64),
    Bool(bool),
}

impl Value {
    pub fn as_string(&self) -> String {
        match self {
            Value::Str(s) => s.clone(),
            Value::Num(d) => {
                if d.fract() == 0.0 && d.abs() < 1e15 {
                    format!("{}", *d as i64)
                } else {
                    format!("{d}")
                }
            }
            Value::Bool(b) => if *b { "true" } else { "false" }.into(),
        }
    }
}

#[derive(Default, Clone, Debug)]
pub struct Config {
    pub settings: HashMap<String, Value>,
    pub text: String,
    pub path: Option<PathBuf>,
}

impl Config {
    pub fn opt(&self, key: &str) -> Option<String> {
        self.settings.get(key).map(|v| v.as_string())
    }

    pub fn string(&self, key: &str, def: &str) -> String {
        self.opt(key).unwrap_or_else(|| def.to_string())
    }

    pub fn double(&self, key: &str, def: f64) -> f64 {
        match self.settings.get(key) {
            Some(Value::Num(d)) => *d,
            Some(Value::Str(s)) => s.trim().parse().unwrap_or(def),
            Some(Value::Bool(b)) => {
                if *b {
                    1.0
                } else {
                    0.0
                }
            }
            None => def,
        }
    }

    pub fn int(&self, key: &str, def: i64) -> i64 {
        self.double(key, def as f64) as i64
    }

    pub fn bool(&self, key: &str, def: bool) -> bool {
        match self.settings.get(key) {
            Some(Value::Bool(b)) => *b,
            Some(Value::Num(d)) => *d != 0.0,
            Some(Value::Str(s)) => match s.to_lowercase().as_str() {
                "yes" | "true" | "on" | "1" => true,
                "no" | "false" | "off" | "0" => false,
                _ => def,
            },
            None => def,
        }
    }

    /// First of several keys that is set (Windows names first, then the macOS ones).
    pub fn bool_any(&self, keys: &[&str], def: bool) -> bool {
        for k in keys {
            if self.settings.contains_key(*k) {
                return self.bool(k, def);
            }
        }
        def
    }

    pub fn opt_any(&self, keys: &[&str]) -> Option<String> {
        keys.iter().find_map(|k| self.opt(k))
    }

    pub fn double_any(&self, keys: &[&str], def: f64) -> f64 {
        for k in keys {
            if self.settings.contains_key(*k) {
                return self.double(k, def);
            }
        }
        def
    }

    pub fn color(&self, key: &str, def: Color) -> Color {
        self.opt(key).and_then(|s| parse_color(&s)).unwrap_or(def)
    }

    pub fn opt_color(&self, key: &str) -> Option<Color> {
        self.opt(key).and_then(|s| parse_color(&s))
    }

    pub fn template(&self, n: usize) -> Option<String> {
        self.opt(&format!("template{n}"))
    }

    pub fn load(path: &Path) -> std::io::Result<Config> {
        let bytes = std::fs::read(path)?;
        let src = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
        let mut c = Config::parse(&src);
        c.path = Some(path.to_path_buf());
        Ok(c)
    }

    pub fn parse(src: &str) -> Config {
        if is_lua(src) {
            LuaParser::new(src).parse()
        } else {
            parse_legacy(src)
        }
    }
}

fn is_lua(src: &str) -> bool {
    // conky\s*.\s*(config|text)
    let b = src.as_bytes();
    let mut i = 0;
    while let Some(p) = src[i..].find("conky") {
        let mut j = i + p + 5;
        while j < b.len() && (b[j] as char).is_whitespace() {
            j += 1;
        }
        if j < b.len() && b[j] == b'.' {
            j += 1;
            while j < b.len() && (b[j] as char).is_whitespace() {
                j += 1;
            }
            if src[j..].starts_with("config") || src[j..].starts_with("text") {
                return true;
            }
        }
        i = i + p + 5;
    }
    false
}

fn parse_legacy(src: &str) -> Config {
    let mut cfg = Config::default();
    let lines: Vec<&str> = src.split('\n').collect();
    let mut text_start = None;
    for (i, raw) in lines.iter().enumerate() {
        let line = raw.trim();
        if line == "TEXT" {
            text_start = Some(i + 1);
            break;
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let no_comment = line.split(" #").next().unwrap_or(line);
        let mut parts = no_comment.splitn(2, ' ');
        let key = match parts.next() {
            Some(k) if !k.is_empty() => k,
            _ => continue,
        };
        let value = parts.next().map(|v| v.trim()).unwrap_or("yes");
        let v = match value.parse::<f64>() {
            Ok(d) => Value::Num(d),
            Err(_) => Value::Str(value.to_string()),
        };
        cfg.settings.insert(key.to_string(), v);
    }
    if let Some(s) = text_start {
        let mut t = lines[s..].join("\n");
        if t.ends_with('\n') {
            t.pop();
        }
        cfg.text = t;
    }
    cfg
}

// ---------------------------------------------------------------------------
// Minimal Lua parser: conky.config = { … }, conky.text = [[ … ]], `..`, local strings

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    Str(String),
    Num(f64),
    Sym(String),
}

struct Lexer {
    s: Vec<char>,
    i: usize,
}

impl Lexer {
    fn peek(&self, o: usize) -> Option<char> {
        self.s.get(self.i + o).copied()
    }

    fn long_level(&self, pos: usize) -> Option<usize> {
        if self.s.get(pos) != Some(&'[') {
            return None;
        }
        let mut j = pos + 1;
        let mut level = 0;
        while self.s.get(j) == Some(&'=') {
            level += 1;
            j += 1;
        }
        if self.s.get(j) == Some(&'[') { Some(level) } else { None }
    }

    fn read_long(&mut self, level: usize) -> String {
        self.i += level + 2;
        if self.peek(0) == Some('\r') {
            self.i += 1;
        }
        if self.peek(0) == Some('\n') {
            self.i += 1;
        }
        let mut close = vec![']'];
        close.extend(std::iter::repeat_n('=', level));
        close.push(']');
        let mut out = String::new();
        while self.i < self.s.len() {
            if self.s[self.i] == ']' && self.i + close.len() <= self.s.len() && self.s[self.i..self.i + close.len()] == close[..] {
                self.i += close.len();
                return out;
            }
            out.push(self.s[self.i]);
            self.i += 1;
        }
        out
    }

    fn next(&mut self) -> Option<Tok> {
        loop {
            let c = *self.s.get(self.i)?;
            if c.is_whitespace() {
                self.i += 1;
                continue;
            }
            if c == '-' && self.peek(1) == Some('-') {
                self.i += 2;
                if let Some(l) = self.long_level(self.i) {
                    self.read_long(l);
                    continue;
                }
                while self.i < self.s.len() && self.s[self.i] != '\n' {
                    self.i += 1;
                }
                continue;
            }
            break;
        }
        let c = self.s[self.i];
        if let Some(l) = self.long_level(self.i) {
            return Some(Tok::Str(self.read_long(l)));
        }
        if c == '"' || c == '\'' {
            self.i += 1;
            let mut out = String::new();
            while self.i < self.s.len() && self.s[self.i] != c {
                if self.s[self.i] == '\\' && self.i + 1 < self.s.len() {
                    self.i += 1;
                    match self.s[self.i] {
                        'n' => out.push('\n'),
                        't' => out.push('\t'),
                        'r' => out.push('\r'),
                        other => out.push(other),
                    }
                } else {
                    out.push(self.s[self.i]);
                }
                self.i += 1;
            }
            self.i += 1;
            return Some(Tok::Str(out));
        }
        if c.is_alphabetic() || c == '_' {
            let mut out = String::new();
            while self.i < self.s.len() && (self.s[self.i].is_alphanumeric() || self.s[self.i] == '_') {
                out.push(self.s[self.i]);
                self.i += 1;
            }
            return Some(Tok::Ident(out));
        }
        if c.is_ascii_digit() || (c == '.' && self.peek(1).is_some_and(|d| d.is_ascii_digit())) {
            let mut out = String::new();
            while self.i < self.s.len() {
                let d = self.s[self.i];
                let exp_sign = (d == '-' || d == '+') && out.ends_with(['e', 'E']) && !out.starts_with("0x");
                if d.is_ascii_hexdigit() || d == '.' || d == 'x' || d == 'X' || exp_sign {
                    out.push(d);
                    self.i += 1;
                } else {
                    break;
                }
            }
            let lower = out.to_lowercase();
            if let Some(h) = lower.strip_prefix("0x") {
                return Some(Tok::Num(i64::from_str_radix(h, 16).unwrap_or(0) as f64));
            }
            return Some(Tok::Num(out.parse().unwrap_or(0.0)));
        }
        if c == '.' && self.peek(1) == Some('.') {
            self.i += 2;
            return Some(Tok::Sym("..".into()));
        }
        if c == '=' && self.peek(1) == Some('=') {
            self.i += 2;
            return Some(Tok::Sym("==".into()));
        }
        self.i += 1;
        Some(Tok::Sym(c.to_string()))
    }
}

struct LuaParser {
    toks: Vec<Tok>,
    p: usize,
}

impl LuaParser {
    fn new(src: &str) -> Self {
        let mut lx = Lexer { s: src.chars().collect(), i: 0 };
        let mut toks = Vec::new();
        while let Some(t) = lx.next() {
            toks.push(t);
        }
        LuaParser { toks, p: 0 }
    }

    fn at(&self, o: usize) -> Option<&Tok> {
        self.toks.get(self.p + o)
    }

    fn is_sym(&self, o: usize, s: &str) -> bool {
        matches!(self.at(o), Some(Tok::Sym(x)) if x == s)
    }

    fn is_ident(&self, o: usize, s: &str) -> bool {
        matches!(self.at(o), Some(Tok::Ident(x)) if x == s)
    }

    fn parse(mut self) -> Config {
        let mut cfg = Config::default();
        let mut vars: HashMap<String, String> = HashMap::new();
        while self.p < self.toks.len() {
            if self.is_ident(0, "conky") && self.is_sym(1, ".") && self.is_sym(3, "=") {
                if let Some(Tok::Ident(field)) = self.at(2).cloned() {
                    self.p += 4;
                    if field == "config" {
                        self.parse_table(&mut cfg.settings);
                    } else if field == "text" {
                        let mut t = self.parse_string_expr(&vars).unwrap_or_default();
                        if t.ends_with('\n') {
                            t.pop();
                        }
                        cfg.text = t;
                    }
                    continue;
                }
            }
            if self.is_ident(0, "local") && self.is_sym(2, "=") {
                if let Some(Tok::Ident(name)) = self.at(1).cloned() {
                    self.p += 3;
                    if let Some(s) = self.parse_string_expr(&vars) {
                        vars.insert(name, s);
                    }
                    continue;
                }
            }
            self.p += 1;
        }
        cfg
    }

    fn parse_string_expr(&mut self, vars: &HashMap<String, String>) -> Option<String> {
        let mut result: Option<String> = None;
        loop {
            match self.at(0).cloned() {
                Some(Tok::Str(s)) => {
                    result.get_or_insert_with(String::new).push_str(&s);
                    self.p += 1;
                }
                Some(Tok::Ident(n)) if vars.contains_key(&n) => {
                    result.get_or_insert_with(String::new).push_str(&vars[&n]);
                    self.p += 1;
                }
                _ => return result,
            }
            if self.is_sym(0, "..") {
                self.p += 1;
            } else {
                return result;
            }
        }
    }

    fn parse_table(&mut self, dict: &mut HashMap<String, Value>) {
        if !self.is_sym(0, "{") {
            return;
        }
        self.p += 1;
        while self.p < self.toks.len() {
            if self.is_sym(0, "}") {
                self.p += 1;
                return;
            }
            if self.is_sym(0, ",") || self.is_sym(0, ";") {
                self.p += 1;
                continue;
            }
            let mut key = None;
            if let (Some(Tok::Ident(k)), true) = (self.at(0).cloned(), self.is_sym(1, "=")) {
                key = Some(k);
                self.p += 2;
            } else if self.is_sym(0, "[") && self.is_sym(2, "]") && self.is_sym(3, "=") {
                if let Some(Tok::Str(k)) = self.at(1).cloned() {
                    key = Some(k);
                    self.p += 4;
                }
            }
            let value = self.parse_value();
            if let (Some(k), Some(v)) = (key, value) {
                dict.insert(k, v);
            }
        }
    }

    fn parse_value(&mut self) -> Option<Value> {
        let t = self.at(0)?.clone();
        match t {
            Tok::Str(_) => {
                let mut s = String::new();
                while let Some(Tok::Str(part)) = self.at(0).cloned() {
                    s.push_str(&part);
                    self.p += 1;
                    if self.is_sym(0, "..") {
                        self.p += 1;
                    } else {
                        break;
                    }
                }
                Some(Value::Str(s))
            }
            Tok::Num(d) => {
                self.p += 1;
                Some(Value::Num(d))
            }
            Tok::Sym(s) if s == "-" => {
                self.p += 1;
                if let Some(Tok::Num(d)) = self.at(0).cloned() {
                    self.p += 1;
                    return Some(Value::Num(-d));
                }
                None
            }
            Tok::Ident(s) if s == "true" => {
                self.p += 1;
                Some(Value::Bool(true))
            }
            Tok::Ident(s) if s == "false" => {
                self.p += 1;
                Some(Value::Bool(false))
            }
            Tok::Sym(s) if s == "{" => {
                let mut ignored = HashMap::new();
                self.parse_table(&mut ignored);
                None
            }
            _ => {
                self.p += 1;
                None
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Colours

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const WHITE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
    pub const BLACK: Color = Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 };

    pub fn rgb(v: u32) -> Color {
        Color {
            r: ((v >> 16) & 0xFF) as f32 / 255.0,
            g: ((v >> 8) & 0xFF) as f32 / 255.0,
            b: (v & 0xFF) as f32 / 255.0,
            a: 1.0,
        }
    }

    pub fn with_alpha(self, a: f32) -> Color {
        Color { a, ..self }
    }

    pub fn skia(self) -> tiny_skia::Color {
        tiny_skia::Color::from_rgba(
            self.r.clamp(0.0, 1.0),
            self.g.clamp(0.0, 1.0),
            self.b.clamp(0.0, 1.0),
            self.a.clamp(0.0, 1.0),
        )
        .unwrap_or(tiny_skia::Color::BLACK)
    }
}

pub const X11_COLORS: &[(&str, u32)] = &[
    ("white", 0xFFFFFF), ("black", 0x000000), ("red", 0xFF0000), ("green", 0x00FF00), ("blue", 0x0000FF),
    ("yellow", 0xFFFF00), ("cyan", 0x00FFFF), ("magenta", 0xFF00FF), ("gray", 0xBEBEBE), ("grey", 0xBEBEBE),
    ("orange", 0xFFA500), ("purple", 0xA020F0), ("pink", 0xFFC0CB), ("brown", 0xA52A2A), ("gold", 0xFFD700),
    ("silver", 0xC0C0C0), ("navy", 0x000080), ("teal", 0x008080), ("maroon", 0xB03060), ("olive", 0x808000),
    ("lime", 0x00FF00), ("aqua", 0x00FFFF), ("fuchsia", 0xFF00FF), ("violet", 0xEE82EE), ("tan", 0xD2B48C),
    ("khaki", 0xF0E68C), ("coral", 0xFF7F50), ("salmon", 0xFA8072), ("turquoise", 0x40E0D0), ("skyblue", 0x87CEEB),
    ("steelblue", 0x4682B4), ("slategray", 0x708090), ("slategrey", 0x708090), ("dimgray", 0x696969),
    ("dimgrey", 0x696969), ("lightgray", 0xD3D3D3), ("lightgrey", 0xD3D3D3), ("darkgray", 0xA9A9A9),
    ("darkgrey", 0xA9A9A9), ("lightblue", 0xADD8E6), ("darkblue", 0x00008B), ("lightgreen", 0x90EE90),
    ("darkgreen", 0x006400), ("darkred", 0x8B0000), ("darkorange", 0xFF8C00), ("orangered", 0xFF4500),
    ("tomato", 0xFF6347), ("firebrick", 0xB22222), ("crimson", 0xDC143C), ("indianred", 0xCD5C5C),
    ("chocolate", 0xD2691E), ("goldenrod", 0xDAA520), ("beige", 0xF5F5DC), ("ivory", 0xFFFFF0),
    ("wheat", 0xF5DEB3), ("linen", 0xFAF0E6), ("lavender", 0xE6E6FA), ("plum", 0xDDA0DD), ("orchid", 0xDA70D6),
    ("indigo", 0x4B0082), ("dodgerblue", 0x1E90FF), ("deepskyblue", 0x00BFFF), ("royalblue", 0x4169E1),
    ("cornflowerblue", 0x6495ED), ("cadetblue", 0x5F9EA0), ("aquamarine", 0x7FFFD4), ("seagreen", 0x2E8B57),
    ("springgreen", 0x00FF7F), ("forestgreen", 0x228B22), ("limegreen", 0x32CD32), ("yellowgreen", 0x9ACD32),
    ("chartreuse", 0x7FFF00), ("lawngreen", 0x7CFC00), ("darkcyan", 0x008B8B), ("lightcyan", 0xE0FFFF),
    ("darkmagenta", 0x8B008B), ("deeppink", 0xFF1493), ("hotpink", 0xFF69B4), ("lightpink", 0xFFB6C1),
    ("lightyellow", 0xFFFFE0), ("gainsboro", 0xDCDCDC), ("whitesmoke", 0xF5F5F5), ("snow", 0xFFFAFA),
    ("honeydew", 0xF0FFF0), ("mintcream", 0xF5FFFA), ("azure", 0xF0FFFF), ("aliceblue", 0xF0F8FF),
    ("ghostwhite", 0xF8F8FF), ("seashell", 0xFFF5EE), ("oldlace", 0xFDF5E6), ("lightslategray", 0x778899),
    ("darkslategray", 0x2F4F4F), ("darkslategrey", 0x2F4F4F), ("midnightblue", 0x191970), ("sienna", 0xA0522D),
    ("peru", 0xCD853F), ("rosybrown", 0xBC8F8F), ("sandybrown", 0xF4A460), ("burlywood", 0xDEB887),
    ("moccasin", 0xFFE4B5),
];

pub fn x11_color(name: &str) -> Option<u32> {
    X11_COLORS.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
}

/// `#rrggbb`, `rrggbb`, `#rgb`, `#rrggbbaa`, X11 names and `grey50`.
pub fn parse_color(raw: &str) -> Option<Color> {
    let s = raw.trim().to_lowercase();
    if s.is_empty() {
        return None;
    }
    if let Some(v) = x11_color(&s.replace(' ', "")) {
        return Some(Color::rgb(v));
    }
    for p in ["gray", "grey"] {
        if let Some(n) = s.strip_prefix(p).and_then(|n| n.parse::<u32>().ok()) {
            if n <= 100 {
                let g = n as f32 / 100.0;
                return Some(Color { r: g, g, b: g, a: 1.0 });
            }
        }
    }
    let mut h = s.trim_start_matches('#').to_string();
    if !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    if h.len() == 3 {
        h = h.chars().flat_map(|c| [c, c]).collect();
    }
    match h.len() {
        6 => u32::from_str_radix(&h, 16).ok().map(Color::rgb),
        8 => u32::from_str_radix(&h, 16).ok().map(|v| Color::rgb(v >> 8).with_alpha((v & 0xFF) as f32 / 255.0)),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Fonts

#[derive(Clone, Debug, PartialEq)]
pub struct FontSpec {
    pub family: String,
    pub size: f32,
    pub weight: u16,
    pub italic: bool,
    pub kern: f32,
}

fn weight_name(s: &str) -> Option<u16> {
    Some(match s {
        "ultralight" | "extralight" | "hairline" => 200,
        "thin" => 100,
        "light" => 300,
        "semilight" => 350,
        "regular" | "normal" | "book" | "roman" => 400,
        "medium" => 500,
        "semibold" | "demibold" | "demi" => 600,
        "bold" => 700,
        "extrabold" | "ultrabold" | "heavy" => 800,
        "black" => 900,
        _ => return None,
    })
}

/// Xft-style specs: `DejaVu Sans Mono:size=10`, `Ubuntu:bold:size=12`, `System:weight=semibold:size=9:kern=1.6`.
pub fn parse_font(spec: &str, fallback_size: f32) -> FontSpec {
    let parts: Vec<String> = spec.split(':').map(|p| p.trim().to_string()).collect();
    let mut family = parts.first().cloned().unwrap_or_default();
    let mut f = FontSpec { family: String::new(), size: fallback_size, weight: 400, italic: false, kern: 0.0 };
    for p in parts.iter().skip(1) {
        let lp = p.to_lowercase();
        let value = lp.rsplit('=').next().unwrap_or(&lp).replace(' ', "");
        if lp.starts_with("size=") || lp.starts_with("pixelsize=") {
            if let Ok(v) = value.parse() {
                f.size = v;
            }
        } else if lp.starts_with("kern=") || lp.starts_with("spacing=") || lp.starts_with("tracking=") {
            f.kern = value.parse().unwrap_or(0.0);
        } else if lp.starts_with("weight=") || lp.starts_with("style=") || weight_name(&lp).is_some() {
            if let Some(w) = weight_name(&value) {
                f.weight = w;
            }
            if let Ok(n) = value.parse::<u16>() {
                f.weight = n;
            }
            if value.contains("italic") || value.contains("oblique") {
                f.italic = true;
            }
            if value.contains("bold") && f.weight == 400 {
                f.weight = 700;
            }
        } else if lp.contains("italic") || lp.contains("oblique") {
            f.italic = true;
        }
    }
    // "DejaVu Sans Mono 10"
    if family.contains(' ') {
        if let Some(last) = family.rsplit(' ').next() {
            if let Ok(v) = last.parse::<f32>() {
                f.size = v;
                family = family[..family.len() - last.len()].trim().to_string();
            }
        }
    }
    f.family = if family.is_empty() { "Consolas".into() } else { family };
    f
}
