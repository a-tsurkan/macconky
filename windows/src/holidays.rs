//! Public holidays for the calendar: Cyprus (with Orthodox Easter) and a user file.

use chrono::{Datelike, Duration, NaiveDate};

#[derive(Clone, Debug)]
pub struct Holiday {
    pub month: u32,
    pub day: u32,
    pub names: Vec<(&'static str, String)>,
    /// Observed only by part of the economy (public sector, banks).
    pub partial: bool,
}

impl Holiday {
    pub fn name(&self, lang: &str) -> String {
        self.names
            .iter()
            .find(|(l, _)| *l == lang)
            .or_else(|| self.names.iter().find(|(l, _)| *l == "en"))
            .map(|(_, n)| n.clone())
            .unwrap_or_default()
    }
}

/// Orthodox Easter as a Gregorian date: Meeus' Julian algorithm + 13 days (1900–2099).
pub fn orthodox_easter(year: i32) -> NaiveDate {
    let a = year % 4;
    let b = year % 7;
    let c = year % 19;
    let d = (19 * c + 15) % 30;
    let e = (2 * a + 4 * b - d + 34) % 7;
    let month = (d + e + 114) / 31;
    let day = (d + e + 114) % 31 + 1;
    NaiveDate::from_ymd_opt(year, month as u32, day as u32).unwrap() + Duration::days(13)
}

fn h(m: u32, d: u32, en: &str, ru: &str, el: &str, partial: bool) -> Holiday {
    Holiday {
        month: m,
        day: d,
        names: vec![("en", en.into()), ("ru", ru.into()), ("el", el.into())],
        partial,
    }
}

pub fn cyprus(year: i32) -> Vec<Holiday> {
    let easter = orthodox_easter(year);
    let rel = |days: i64, en: &str, ru: &str, el: &str, partial: bool| {
        let d = easter + Duration::days(days);
        h(d.month(), d.day(), en, ru, el, partial)
    };
    vec![
        h(1, 1, "New Year's Day", "Новый год", "Πρωτοχρονιά", false),
        h(1, 6, "Epiphany", "Крещение", "Θεοφάνεια", false),
        rel(-48, "Green Monday", "Чистый понедельник", "Καθαρά Δευτέρα", false),
        h(3, 25, "Greek Independence Day", "День независимости Греции", "Ευαγγελισμός", false),
        h(4, 1, "Cyprus National Day", "Национальный день Кипра", "Εθνική Επέτειος", false),
        rel(-2, "Good Friday", "Страстная пятница", "Μεγάλη Παρασκευή", false),
        rel(0, "Easter Sunday", "Пасха", "Κυριακή του Πάσχα", false),
        rel(1, "Easter Monday", "Пасхальный понедельник", "Δευτέρα του Πάσχα", false),
        rel(2, "Easter Tuesday", "Пасхальный вторник", "Τρίτη του Πάσχα", true),
        h(5, 1, "Labour Day", "День труда", "Πρωτομαγιά", false),
        rel(50, "Kataklysmos", "Катаклизмос (Троица)", "Κατακλυσμός", false),
        h(8, 15, "Assumption", "Успение Богородицы", "Κοίμηση της Θεοτόκου", false),
        h(10, 1, "Independence Day", "День независимости Кипра", "Ημέρα Ανεξαρτησίας", false),
        h(10, 28, "Ochi Day", "День «Охи»", "Επέτειος του Όχι", false),
        h(12, 24, "Christmas Eve", "Сочельник", "Παραμονή Χριστουγέννων", true),
        h(12, 25, "Christmas Day", "Рождество", "Χριστούγεννα", false),
        h(12, 26, "Boxing Day", "Второй день Рождества", "Σύναξη της Θεοτόκου", false),
    ]
}

/// Holidays for comma-separated country codes plus an optional file
/// (`YYYY-MM-DD Name`, `MM-DD Name`; a leading `~` marks a partial holiday).
pub fn list(countries: Option<&str>, file: Option<&str>, year: i32) -> Vec<Holiday> {
    let mut out = Vec::new();
    for code in countries.unwrap_or("").to_uppercase().split(',').map(str::trim) {
        if code == "CY" || code == "CYPRUS" {
            out.extend(cyprus(year));
        }
    }
    if let Some(file) = file {
        if let Ok(text) = std::fs::read_to_string(crate::util::expand_tilde(file)) {
            for raw in text.lines() {
                let mut line = raw.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let mut partial = false;
                if let Some(l) = line.strip_prefix('~') {
                    partial = true;
                    line = l;
                }
                let mut parts = line.splitn(2, ' ');
                let date: Vec<i64> = parts.next().unwrap_or("").split('-').filter_map(|x| x.parse().ok()).collect();
                let name = parts.next().unwrap_or("").to_string();
                let mk = |m: i64, d: i64| Holiday { month: m as u32, day: d as u32, names: vec![("en", name.clone())], partial };
                if date.len() == 3 && date[0] == year as i64 {
                    out.push(mk(date[1], date[2]));
                } else if date.len() == 2 {
                    out.push(mk(date[0], date[1]));
                }
            }
        }
    }
    out
}
