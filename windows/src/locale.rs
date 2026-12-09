//! Localized month / weekday names and ICU-style date patterns ("EEEE, d MMMM").
//! On Windows the names come from the NLS API; elsewhere from small English / Russian tables.

use chrono::{Datelike, NaiveDateTime, Timelike};

pub struct Locale {
    /// BCP-47 name ("ru-RU"); empty = the user's default.
    pub name: String,
}

#[derive(Debug, PartialEq)]
enum Tok {
    Lit(String),
    Field(char, usize),
}

fn tokenize(pattern: &str) -> Vec<Tok> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    let mut lit = String::new();
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            if i + 1 < chars.len() && chars[i + 1] == '\'' {
                lit.push('\'');
                i += 2;
                continue;
            }
            i += 1;
            while i < chars.len() {
                if chars[i] == '\'' {
                    if i + 1 < chars.len() && chars[i + 1] == '\'' {
                        lit.push('\'');
                        i += 2;
                        continue;
                    }
                    break;
                }
                lit.push(chars[i]);
                i += 1;
            }
            i += 1;
            continue;
        }
        if c.is_ascii_alphabetic() {
            if !lit.is_empty() {
                out.push(Tok::Lit(std::mem::take(&mut lit)));
            }
            let mut n = 1;
            while i + n < chars.len() && chars[i + n] == c {
                n += 1;
            }
            out.push(Tok::Field(c, n));
            i += n;
            continue;
        }
        lit.push(c);
        i += 1;
    }
    if !lit.is_empty() {
        out.push(Tok::Lit(lit));
    }
    out
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

fn time_field(c: char, n: usize, dt: &NaiveDateTime) -> Option<String> {
    let pad = |v: u32| if n >= 2 { format!("{v:02}") } else { v.to_string() };
    Some(match c {
        'H' => pad(dt.hour()),
        'k' => pad(if dt.hour() == 0 { 24 } else { dt.hour() }),
        'h' => pad(match dt.hour() % 12 { 0 => 12, h => h }),
        'K' => pad(dt.hour() % 12),
        'm' => pad(dt.minute()),
        's' => pad(dt.second()),
        'a' => (if dt.hour() < 12 { "AM" } else { "PM" }).to_string(),
        _ => return None,
    })
}

impl Locale {
    pub fn new(id: Option<&str>) -> Locale {
        Locale { name: id.unwrap_or("").trim().replace('_', "-") }
    }

    /// Two-letter language code ("ru").
    pub fn language(&self) -> String {
        let n = if self.name.is_empty() { sys::default_name() } else { self.name.clone() };
        n.split('-').next().unwrap_or("en").to_lowercase()
    }

    /// Nominative month name, capitalized ("Декабрь"). month: 1…12.
    pub fn month_standalone(&self, month: u32) -> String {
        capitalize(&sys::month_name(&self.name, month))
    }

    /// Short weekday name for the calendar header. weekday: 0 = Sunday … 6 = Saturday.
    pub fn weekday_short(&self, weekday: u32) -> String {
        let s: String = sys::weekday_shortest(&self.name, weekday).replace('.', "").chars().take(2).collect();
        capitalize(&s)
    }

    /// First day of the week, 1 = Sunday … 7 = Saturday.
    pub fn first_weekday(&self) -> u32 {
        sys::first_weekday(&self.name)
    }

    /// Long date ("вторник, 9 декабря 2026 г.").
    pub fn long_date(&self, dt: &NaiveDateTime) -> String {
        sys::long_date(&self.name, dt)
    }

    /// ICU-style pattern: d dd M MM MMM MMMM LLLL E EEE EEEE y yy yyyy H HH h hh m mm s ss a, 'quoted'.
    pub fn format(&self, pattern: &str, dt: &NaiveDateTime) -> String {
        let toks = tokenize(pattern);
        sys::format(&self.name, &toks, dt)
    }
}

#[cfg(windows)]
mod sys {
    use super::*;
    use crate::util::{from_wide, wide};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::Globalization::*;

    fn name_ptr(name: &str, buf: &mut Vec<u16>) -> PCWSTR {
        if name.is_empty() {
            PCWSTR::null()
        } else {
            *buf = wide(name);
            PCWSTR(buf.as_ptr())
        }
    }

    fn info(name: &str, lctype: u32) -> String {
        let mut nb = Vec::new();
        let p = name_ptr(name, &mut nb);
        let mut buf = vec![0u16; 128];
        let n = unsafe { GetLocaleInfoEx(p, lctype, Some(&mut buf)) };
        if n <= 0 {
            return String::new();
        }
        from_wide(&buf)
    }

    pub fn default_name() -> String {
        let mut buf = vec![0u16; 85];
        let n = unsafe { GetUserDefaultLocaleName(&mut buf) };
        if n > 0 { from_wide(&buf) } else { "en-US".into() }
    }

    pub fn month_name(name: &str, month: u32) -> String {
        let s = info(name, LOCALE_SMONTHNAME1 + (month.clamp(1, 12) - 1));
        if s.is_empty() { super::fallback::month_name("en", month) } else { s }
    }

    pub fn weekday_shortest(name: &str, weekday: u32) -> String {
        // LOCALE_SSHORTESTDAYNAME1 is Monday.
        let idx = (weekday + 6) % 7;
        let s = info(name, LOCALE_SSHORTESTDAYNAME1 + idx);
        if s.is_empty() { super::fallback::weekday_short("en", weekday) } else { s }
    }

    pub fn first_weekday(name: &str) -> u32 {
        // 0 = Monday … 6 = Sunday
        match info(name, LOCALE_IFIRSTDAYOFWEEK).trim().parse::<u32>() {
            Ok(v) => (v + 1) % 7 + 1,
            Err(_) => 2,
        }
    }

    fn systemtime(dt: &NaiveDateTime) -> SYSTEMTIME {
        SYSTEMTIME {
            wYear: dt.year() as u16,
            wMonth: dt.month() as u16,
            wDayOfWeek: dt.weekday().num_days_from_sunday() as u16,
            wDay: dt.day() as u16,
            wHour: dt.hour() as u16,
            wMinute: dt.minute() as u16,
            wSecond: dt.second() as u16,
            wMilliseconds: 0,
        }
    }

    fn date_format(name: &str, flags: u32, picture: Option<&str>, dt: &NaiveDateTime) -> String {
        let mut nb = Vec::new();
        let p = name_ptr(name, &mut nb);
        let st = systemtime(dt);
        let pic = picture.map(wide);
        let pic_ptr = pic.as_ref().map(|w| PCWSTR(w.as_ptr())).unwrap_or(PCWSTR::null());
        let mut buf = vec![0u16; 256];
        let n = unsafe { GetDateFormatEx(p, ENUM_DATE_FORMATS_FLAGS(flags), Some(&st), pic_ptr, Some(&mut buf), PCWSTR::null()) };
        if n <= 0 { String::new() } else { from_wide(&buf) }
    }

    pub fn long_date(name: &str, dt: &NaiveDateTime) -> String {
        date_format(name, 2, None, dt) // DATE_LONGDATE
    }

    fn quote(s: &str) -> String {
        format!("'{}'", s.replace('\'', "''"))
    }

    pub fn format(name: &str, toks: &[Tok], dt: &NaiveDateTime) -> String {
        // Builds a Windows date picture; time fields and standalone names become literals.
        let mut pic = String::new();
        for t in toks {
            match t {
                Tok::Lit(s) => pic.push_str(&quote(s)),
                Tok::Field(c, n) => {
                    let n = *n;
                    match c {
                        'd' => pic.push_str(if n >= 2 { "dd" } else { "d" }),
                        'M' => pic.push_str(match n { 1 => "M", 2 => "MM", 3 => "MMM", _ => "MMMM" }),
                        'L' => match n {
                            1 => pic.push('M'),
                            2 => pic.push_str("MM"),
                            _ => pic.push_str(&quote(&month_name(name, dt.month()))),
                        },
                        'E' | 'e' | 'c' => pic.push_str(if n >= 4 { "dddd" } else { "ddd" }),
                        'y' | 'Y' | 'u' => pic.push_str(if n == 2 { "yy" } else { "yyyy" }),
                        'G' => pic.push_str("gg"),
                        _ => match time_field(*c, n, dt) {
                            Some(s) => pic.push_str(&quote(&s)),
                            None => pic.push_str(&quote(&c.to_string().repeat(n))),
                        },
                    }
                }
            }
        }
        let s = date_format(name, 0, Some(&pic), dt);
        if s.is_empty() { super::fallback::format("en", toks, dt) } else { s }
    }
}

#[cfg(not(windows))]
mod sys {
    use super::*;

    pub fn default_name() -> String {
        std::env::var("LANG").ok().map(|l| l.split('.').next().unwrap_or("").replace('_', "-")).filter(|l| !l.is_empty() && l != "C").unwrap_or_else(|| "en-US".into())
    }
    fn lang(name: &str) -> String {
        let n = if name.is_empty() { default_name() } else { name.to_string() };
        n.split('-').next().unwrap_or("en").to_lowercase()
    }
    pub fn month_name(name: &str, month: u32) -> String {
        super::fallback::month_name(&lang(name), month)
    }
    pub fn weekday_shortest(name: &str, weekday: u32) -> String {
        super::fallback::weekday_short(&lang(name), weekday)
    }
    pub fn first_weekday(name: &str) -> u32 {
        if lang(name) == "en" && (name.is_empty() || name.ends_with("US")) { 1 } else { 2 }
    }
    pub fn long_date(name: &str, dt: &NaiveDateTime) -> String {
        super::fallback::format(&lang(name), &tokenize("EEEE, d MMMM y"), dt)
    }
    pub fn format(name: &str, toks: &[Tok], dt: &NaiveDateTime) -> String {
        super::fallback::format(&lang(name), toks, dt)
    }
}

#[allow(dead_code)]
mod fallback {
    use super::*;

    const EN_MONTHS: [&str; 12] =
        ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    const RU_MONTHS: [&str; 12] =
        ["январь", "февраль", "март", "апрель", "май", "июнь", "июль", "август", "сентябрь", "октябрь", "ноябрь", "декабрь"];
    const RU_MONTHS_GEN: [&str; 12] =
        ["января", "февраля", "марта", "апреля", "мая", "июня", "июля", "августа", "сентября", "октября", "ноября", "декабря"];
    const EN_DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
    const RU_DAYS: [&str; 7] = ["воскресенье", "понедельник", "вторник", "среда", "четверг", "пятница", "суббота"];
    const RU_DAYS_SHORT: [&str; 7] = ["вс", "пн", "вт", "ср", "чт", "пт", "сб"];

    pub fn month_name(lang: &str, month: u32) -> String {
        let i = (month.clamp(1, 12) - 1) as usize;
        if lang == "ru" { RU_MONTHS[i].into() } else { EN_MONTHS[i].into() }
    }

    pub fn weekday_short(lang: &str, weekday: u32) -> String {
        let i = (weekday % 7) as usize;
        if lang == "ru" { RU_DAYS_SHORT[i].into() } else { EN_DAYS[i][..2].into() }
    }

    pub fn format(lang: &str, toks: &[Tok], dt: &NaiveDateTime) -> String {
        let ru = lang == "ru";
        let has_day = toks.iter().any(|t| matches!(t, Tok::Field('d', _)));
        let mi = dt.month0() as usize;
        let wi = dt.weekday().num_days_from_sunday() as usize;
        let mut s = String::new();
        for t in toks {
            match t {
                Tok::Lit(l) => s.push_str(l),
                Tok::Field(c, n) => {
                    let n = *n;
                    match c {
                        'd' => s.push_str(&if n >= 2 { format!("{:02}", dt.day()) } else { dt.day().to_string() }),
                        'M' | 'L' => match n {
                            1 => s.push_str(&dt.month().to_string()),
                            2 => s.push_str(&format!("{:02}", dt.month())),
                            _ => {
                                let full = if ru {
                                    if *c == 'M' && has_day { RU_MONTHS_GEN[mi] } else { RU_MONTHS[mi] }
                                } else {
                                    EN_MONTHS[mi]
                                };
                                if n == 3 {
                                    s.extend(full.chars().take(3));
                                } else {
                                    s.push_str(full);
                                }
                            }
                        },
                        'E' | 'e' | 'c' => {
                            let full = if ru { RU_DAYS[wi] } else { EN_DAYS[wi] };
                            if n >= 4 {
                                s.push_str(full);
                            } else if ru {
                                s.push_str(RU_DAYS_SHORT[wi]);
                            } else {
                                s.extend(full.chars().take(3));
                            }
                        }
                        'y' | 'Y' | 'u' => {
                            if n == 2 {
                                s.push_str(&format!("{:02}", dt.year() % 100))
                            } else {
                                s.push_str(&dt.year().to_string())
                            }
                        }
                        _ => match time_field(*c, n, dt) {
                            Some(v) => s.push_str(&v),
                            None => s.push_str(&c.to_string().repeat(n)),
                        },
                    }
                }
            }
        }
        s
    }
}
