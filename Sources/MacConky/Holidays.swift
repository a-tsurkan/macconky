import Foundation

/// A public holiday. `partial` days are observed only by part of the economy (public sector, banks).
struct Holiday {
    let month: Int
    let day: Int
    let names: [String: String]   // language code → name
    let partial: Bool

    func name(_ lang: String) -> String { names[lang] ?? names["en"] ?? "" }
}

enum Holidays {
    /// Orthodox Easter (Gregorian date) — Meeus' Julian algorithm + 13 days (valid 1900–2099).
    static func orthodoxEaster(_ year: Int) -> DateComponents {
        let a = year % 4, b = year % 7, c = year % 19
        let d = (19 * c + 15) % 30
        let e = (2 * a + 4 * b - d + 34) % 7
        let month = (d + e + 114) / 31
        let day = (d + e + 114) % 31 + 1
        var cal = Calendar(identifier: .gregorian)
        cal.timeZone = TimeZone(identifier: "UTC")!
        let julian = cal.date(from: DateComponents(year: year, month: month, day: day))!
        let greg = cal.date(byAdding: .day, value: 13, to: julian)!
        return cal.dateComponents([.year, .month, .day], from: greg)
    }

    private static func offset(_ base: DateComponents, _ days: Int) -> (Int, Int) {
        var cal = Calendar(identifier: .gregorian)
        cal.timeZone = TimeZone(identifier: "UTC")!
        let d = cal.date(byAdding: .day, value: days, to: cal.date(from: base)!)!
        let c = cal.dateComponents([.month, .day], from: d)
        return (c.month!, c.day!)
    }

    private static func h(_ m: Int, _ d: Int, _ en: String, _ ru: String, _ el: String, partial: Bool = false) -> Holiday {
        Holiday(month: m, day: d, names: ["en": en, "ru": ru, "el": el], partial: partial)
    }

    /// Republic of Cyprus public holidays.
    static func cyprus(_ year: Int) -> [Holiday] {
        let easter = orthodoxEaster(year)
        func rel(_ days: Int, _ en: String, _ ru: String, _ el: String, partial: Bool = false) -> Holiday {
            let (m, d) = offset(easter, days)
            return h(m, d, en, ru, el, partial: partial)
        }
        return [
            h(1, 1, "New Year's Day", "Новый год", "Πρωτοχρονιά"),
            h(1, 6, "Epiphany", "Крещение", "Θεοφάνεια"),
            rel(-48, "Green Monday", "Чистый понедельник", "Καθαρά Δευτέρα"),
            h(3, 25, "Greek Independence Day", "День независимости Греции", "Ευαγγελισμός"),
            h(4, 1, "Cyprus National Day", "Национальный день Кипра", "Εθνική Επέτειος"),
            rel(-2, "Good Friday", "Страстная пятница", "Μεγάλη Παρασκευή"),
            rel(0, "Easter Sunday", "Пасха", "Κυριακή του Πάσχα"),
            rel(1, "Easter Monday", "Пасхальный понедельник", "Δευτέρα του Πάσχα"),
            rel(2, "Easter Tuesday", "Пасхальный вторник", "Τρίτη του Πάσχα", partial: true),
            h(5, 1, "Labour Day", "День труда", "Πρωτομαγιά"),
            rel(50, "Kataklysmos", "Катаклизмос (Троица)", "Κατακλυσμός"),
            h(8, 15, "Assumption", "Успение Богородицы", "Κοίμηση της Θεοτόκου"),
            h(10, 1, "Independence Day", "День независимости Кипра", "Ημέρα Ανεξαρτησίας"),
            h(10, 28, "Ochi Day", "День «Охи»", "Επέτειος του Όχι"),
            h(12, 24, "Christmas Eve", "Сочельник", "Παραμονή Χριστουγέννων", partial: true),
            h(12, 25, "Christmas Day", "Рождество", "Χριστούγεννα"),
            h(12, 26, "Boxing Day", "Второй день Рождества", "Σύναξη της Θεοτόκου"),
        ]
    }

    /// Holidays for a comma-separated list of country codes plus an optional user file.
    /// File lines: `YYYY-MM-DD Name`, `MM-DD Name` (every year); a leading `~` marks a partial holiday.
    static func list(countries: String?, file: String?, year: Int) -> [Holiday] {
        var out: [Holiday] = []
        for code in (countries ?? "").uppercased().split(separator: ",").map({ $0.trimmingCharacters(in: .whitespaces) }) {
            switch code {
            case "CY", "CYPRUS": out += cyprus(year)
            default: break
            }
        }
        if let file, let text = try? String(contentsOfFile: (file as NSString).expandingTildeInPath, encoding: .utf8) {
            for raw in text.split(separator: "\n") {
                var line = raw.trimmingCharacters(in: .whitespaces)
                if line.isEmpty || line.hasPrefix("#") { continue }
                var partial = false
                if line.hasPrefix("~") { partial = true; line.removeFirst() }
                let parts = line.split(separator: " ", maxSplits: 1).map(String.init)
                let date = parts[0].split(separator: "-").compactMap { Int($0) }
                let name = parts.count > 1 ? parts[1] : ""
                if date.count == 3, date[0] == year {
                    out.append(Holiday(month: date[1], day: date[2], names: ["en": name], partial: partial))
                } else if date.count == 2 {
                    out.append(Holiday(month: date[0], day: date[1], names: ["en": name], partial: partial))
                }
            }
        }
        return out
    }
}
