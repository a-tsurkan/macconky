import AppKit
import Foundation

/// A value from `conky.config`.
enum ConfigValue: CustomStringConvertible {
    case string(String)
    case number(Double)
    case bool(Bool)

    var description: String {
        switch self {
        case .string(let s): return s
        case .number(let d): return d == d.rounded() ? String(Int(d)) : String(d)
        case .bool(let b): return b ? "true" : "false"
        }
    }
}

/// Parsed conky configuration (both the modern Lua syntax and the legacy 1.9 syntax).
final class ConkyConfig {
    var settings: [String: ConfigValue] = [:]
    var text: String = ""
    var path: String?

    init() {}

    // MARK: Accessors

    func string(_ key: String, _ def: String) -> String {
        guard let v = settings[key] else { return def }
        return v.description
    }

    func optionalString(_ key: String) -> String? { settings[key]?.description }

    func double(_ key: String, _ def: Double) -> Double {
        guard let v = settings[key] else { return def }
        switch v {
        case .number(let d): return d
        case .string(let s): return Double(s.trimmingCharacters(in: .whitespaces)) ?? def
        case .bool(let b): return b ? 1 : 0
        }
    }

    func int(_ key: String, _ def: Int) -> Int { Int(double(key, Double(def))) }

    func bool(_ key: String, _ def: Bool) -> Bool {
        guard let v = settings[key] else { return def }
        switch v {
        case .bool(let b): return b
        case .number(let d): return d != 0
        case .string(let s):
            switch s.lowercased() {
            case "yes", "true", "on", "1": return true
            case "no", "false", "off", "0": return false
            default: return def
            }
        }
    }

    func color(_ key: String, _ def: NSColor) -> NSColor {
        guard let s = optionalString(key), let c = parseColor(s) else { return def }
        return c
    }

    /// `template0` … `template9` from the config.
    func template(_ n: Int) -> String? { optionalString("template\(n)") }

    // MARK: Loading

    static func load(path: String) throws -> ConkyConfig {
        let src = try String(contentsOfFile: path, encoding: .utf8)
        let cfg = parse(source: src)
        cfg.path = path
        return cfg
    }

    static func parse(source: String) -> ConkyConfig {
        if source.range(of: #"conky\s*\.\s*(config|text)"#, options: .regularExpression) != nil {
            var parser = LuaConfigParser(source)
            return parser.parse()
        }
        return parseLegacy(source)
    }

    /// Legacy conky 1.9 syntax: `key value` lines, then `TEXT`, then the template.
    static func parseLegacy(_ src: String) -> ConkyConfig {
        let cfg = ConkyConfig()
        var lines = src.components(separatedBy: "\n")
        var textLines: [String] = []
        var i = 0
        while i < lines.count {
            let raw = lines[i]
            let line = raw.trimmingCharacters(in: .whitespaces)
            i += 1
            if line == "TEXT" {
                textLines = Array(lines[i...])
                break
            }
            if line.isEmpty || line.hasPrefix("#") { continue }
            let noComment = line.components(separatedBy: " #").first ?? line
            let parts = noComment.split(separator: " ", maxSplits: 1, omittingEmptySubsequences: true)
            guard let key = parts.first else { continue }
            let value = parts.count > 1 ? String(parts[1]).trimmingCharacters(in: .whitespaces) : "yes"
            if let d = Double(value) {
                cfg.settings[String(key)] = .number(d)
            } else {
                cfg.settings[String(key)] = .string(value)
            }
        }
        lines = textLines
        cfg.text = lines.joined(separator: "\n")
        if cfg.text.hasSuffix("\n") { cfg.text.removeLast() }
        return cfg
    }
}

// MARK: - Minimal Lua parser (enough for conky.config / conky.text)

private enum LuaToken: Equatable {
    case ident(String)
    case string(String)
    case number(Double)
    case symbol(String)
}

private struct LuaLexer {
    let s: [Character]
    var i = 0

    init(_ src: String) { s = Array(src) }

    mutating func tokens() -> [LuaToken] {
        var out: [LuaToken] = []
        while let t = next() { out.append(t) }
        return out
    }

    private func peek(_ o: Int = 0) -> Character? { i + o < s.count ? s[i + o] : nil }

    /// Returns the level of a long bracket `[==[` starting at i, or nil.
    private func longBracketLevel(at pos: Int) -> Int? {
        guard pos < s.count, s[pos] == "[" else { return nil }
        var j = pos + 1
        var level = 0
        while j < s.count, s[j] == "=" { level += 1; j += 1 }
        return (j < s.count && s[j] == "[") ? level : nil
    }

    private mutating func readLong(level: Int) -> String {
        i += level + 2
        if peek() == "\r" { i += 1 }
        if peek() == "\n" { i += 1 }
        let close: [Character] = ["]"] + Array(repeating: "=", count: level) + ["]"]
        var out: [Character] = []
        while i < s.count {
            if s[i] == "]", i + close.count <= s.count, Array(s[i..<i + close.count]) == close {
                i += close.count
                return String(out)
            }
            out.append(s[i])
            i += 1
        }
        return String(out)
    }

    mutating func next() -> LuaToken? {
        while i < s.count {
            let c = s[i]
            if c.isWhitespace { i += 1; continue }
            if c == "-", peek(1) == "-" {
                i += 2
                if let lvl = longBracketLevel(at: i) { _ = readLong(level: lvl); continue }
                while i < s.count, s[i] != "\n" { i += 1 }
                continue
            }
            break
        }
        guard i < s.count else { return nil }
        let c = s[i]
        if let lvl = longBracketLevel(at: i) { return .string(readLong(level: lvl)) }
        if c == "\"" || c == "'" {
            i += 1
            var out = ""
            while i < s.count, s[i] != c {
                if s[i] == "\\", i + 1 < s.count {
                    i += 1
                    switch s[i] {
                    case "n": out.append("\n")
                    case "t": out.append("\t")
                    case "r": out.append("\r")
                    case "\n": out.append("\n")
                    default: out.append(s[i])
                    }
                } else {
                    out.append(s[i])
                }
                i += 1
            }
            i += 1
            return .string(out)
        }
        if c.isLetter || c == "_" {
            var out = ""
            while i < s.count, s[i].isLetter || s[i].isNumber || s[i] == "_" { out.append(s[i]); i += 1 }
            return .ident(out)
        }
        if c.isNumber || (c == "." && (peek(1)?.isNumber ?? false)) {
            var out = ""
            while i < s.count, s[i].isHexDigit || s[i] == "." || s[i] == "x" || s[i] == "X" ||
                ((s[i] == "-" || s[i] == "+") && (out.last == "e" || out.last == "E")) {
                out.append(s[i]); i += 1
            }
            if out.lowercased().hasPrefix("0x"), let v = Int(out.dropFirst(2), radix: 16) { return .number(Double(v)) }
            return .number(Double(out) ?? 0)
        }
        if c == ".", peek(1) == "." { i += 2; return .symbol("..") }
        if c == "=", peek(1) == "=" { i += 2; return .symbol("==") }
        i += 1
        return .symbol(String(c))
    }
}

private struct LuaConfigParser {
    let toks: [LuaToken]
    var p = 0

    init(_ src: String) {
        var lx = LuaLexer(src)
        toks = lx.tokens()
    }

    private func at(_ o: Int = 0) -> LuaToken? { p + o < toks.count ? toks[p + o] : nil }

    mutating func parse() -> ConkyConfig {
        let cfg = ConkyConfig()
        var vars: [String: String] = [:] // simple `local x = [[...]]` string variables
        while p < toks.count {
            // conky.config = { ... }
            if at() == .ident("conky"), at(1) == .symbol("."), case .ident(let field)? = at(2), at(3) == .symbol("=") {
                p += 4
                if field == "config" {
                    parseTable(into: &cfg.settings)
                } else if field == "text" {
                    cfg.text = parseStringExpr(vars) ?? ""
                    if cfg.text.hasSuffix("\n") { cfg.text.removeLast() }
                }
                continue
            }
            // local name = "string"
            if case .ident(let kw)? = at(), kw == "local", case .ident(let name)? = at(1), at(2) == .symbol("=") {
                p += 3
                if let s = parseStringExpr(vars) { vars[name] = s }
                continue
            }
            p += 1
        }
        return cfg
    }

    private mutating func parseStringExpr(_ vars: [String: String]) -> String? {
        var result: String?
        while true {
            switch at() {
            case .string(let s)?: result = (result ?? "") + s; p += 1
            case .ident(let n)? where vars[n] != nil: result = (result ?? "") + vars[n]!; p += 1
            default: return result
            }
            if at() == .symbol("..") { p += 1 } else { return result }
        }
    }

    private mutating func parseTable(into dict: inout [String: ConfigValue]) {
        guard at() == .symbol("{") else { return }
        p += 1
        while p < toks.count {
            if at() == .symbol("}") { p += 1; return }
            if at() == .symbol(",") || at() == .symbol(";") { p += 1; continue }
            var key: String?
            if case .ident(let k)? = at(), at(1) == .symbol("=") {
                key = k; p += 2
            } else if at() == .symbol("["), case .string(let k)? = at(1), at(2) == .symbol("]"), at(3) == .symbol("=") {
                key = k; p += 4
            }
            let value = parseValue()
            if let key, let value { dict[key] = value }
        }
    }

    private mutating func parseValue() -> ConfigValue? {
        guard let t = at() else { return nil }
        switch t {
        case .string:
            var s = ""
            while case .string(let part)? = at() {
                s += part; p += 1
                if at() == .symbol("..") { p += 1 } else { break }
            }
            return .string(s)
        case .number(let d): p += 1; return .number(d)
        case .symbol("-"):
            p += 1
            if case .number(let d)? = at() { p += 1; return .number(-d) }
            return nil
        case .ident("true"): p += 1; return .bool(true)
        case .ident("false"): p += 1; return .bool(false)
        case .ident("nil"): p += 1; return nil
        case .symbol("{"):
            var ignored: [String: ConfigValue] = [:]
            parseTable(into: &ignored)
            return nil
        default:
            p += 1
            return nil
        }
    }
}

// MARK: - Colors

let x11Colors: [String: UInt32] = [
    "white": 0xFFFFFF, "black": 0x000000, "red": 0xFF0000, "green": 0x00FF00, "blue": 0x0000FF,
    "yellow": 0xFFFF00, "cyan": 0x00FFFF, "magenta": 0xFF00FF, "gray": 0xBEBEBE, "grey": 0xBEBEBE,
    "orange": 0xFFA500, "purple": 0xA020F0, "pink": 0xFFC0CB, "brown": 0xA52A2A, "gold": 0xFFD700,
    "silver": 0xC0C0C0, "navy": 0x000080, "teal": 0x008080, "maroon": 0xB03060, "olive": 0x808000,
    "lime": 0x00FF00, "aqua": 0x00FFFF, "fuchsia": 0xFF00FF, "violet": 0xEE82EE, "tan": 0xD2B48C,
    "khaki": 0xF0E68C, "coral": 0xFF7F50, "salmon": 0xFA8072, "turquoise": 0x40E0D0, "skyblue": 0x87CEEB,
    "steelblue": 0x4682B4, "slategray": 0x708090, "slategrey": 0x708090, "dimgray": 0x696969, "dimgrey": 0x696969,
    "lightgray": 0xD3D3D3, "lightgrey": 0xD3D3D3, "darkgray": 0xA9A9A9, "darkgrey": 0xA9A9A9,
    "lightblue": 0xADD8E6, "darkblue": 0x00008B, "lightgreen": 0x90EE90, "darkgreen": 0x006400,
    "darkred": 0x8B0000, "darkorange": 0xFF8C00, "orangered": 0xFF4500, "tomato": 0xFF6347,
    "firebrick": 0xB22222, "crimson": 0xDC143C, "indianred": 0xCD5C5C, "chocolate": 0xD2691E,
    "goldenrod": 0xDAA520, "beige": 0xF5F5DC, "ivory": 0xFFFFF0, "wheat": 0xF5DEB3, "linen": 0xFAF0E6,
    "lavender": 0xE6E6FA, "plum": 0xDDA0DD, "orchid": 0xDA70D6, "indigo": 0x4B0082,
    "dodgerblue": 0x1E90FF, "deepskyblue": 0x00BFFF, "royalblue": 0x4169E1, "cornflowerblue": 0x6495ED,
    "cadetblue": 0x5F9EA0, "aquamarine": 0x7FFFD4, "seagreen": 0x2E8B57, "springgreen": 0x00FF7F,
    "forestgreen": 0x228B22, "limegreen": 0x32CD32, "yellowgreen": 0x9ACD32, "chartreuse": 0x7FFF00,
    "lawngreen": 0x7CFC00, "darkcyan": 0x008B8B, "lightcyan": 0xE0FFFF, "darkmagenta": 0x8B008B,
    "deeppink": 0xFF1493, "hotpink": 0xFF69B4, "lightpink": 0xFFB6C1, "lightyellow": 0xFFFFE0,
    "gainsboro": 0xDCDCDC, "whitesmoke": 0xF5F5F5, "snow": 0xFFFAFA, "honeydew": 0xF0FFF0,
    "mintcream": 0xF5FFFA, "azure": 0xF0FFFF, "aliceblue": 0xF0F8FF, "ghostwhite": 0xF8F8FF,
    "seashell": 0xFFF5EE, "oldlace": 0xFDF5E6, "lightslategray": 0x778899, "darkslategray": 0x2F4F4F,
    "darkslategrey": 0x2F4F4F, "midnightblue": 0x191970, "sienna": 0xA0522D, "peru": 0xCD853F,
    "rosybrown": 0xBC8F8F, "sandybrown": 0xF4A460, "burlywood": 0xDEB887, "moccasin": 0xFFE4B5,
]

/// Parses `#rrggbb`, `rrggbb`, `#rgb`, `#rrggbbaa` or an X11 color name (`grey50` style too).
func parseColor(_ raw: String) -> NSColor? {
    var s = raw.trimmingCharacters(in: .whitespaces).lowercased()
    if s.isEmpty { return nil }
    if let v = x11Colors[s.replacingOccurrences(of: " ", with: "")] { return NSColor(rgb: v) }
    if (s.hasPrefix("gray") || s.hasPrefix("grey")), let n = Int(s.dropFirst(4)), (0...100).contains(n) {
        let g = CGFloat(n) / 100
        return NSColor(srgbRed: g, green: g, blue: g, alpha: 1)
    }
    if s.hasPrefix("#") { s.removeFirst() }
    guard s.allSatisfy({ $0.isHexDigit }) else { return nil }
    if s.count == 3 { s = s.map { "\($0)\($0)" }.joined() }
    if s.count == 6, let v = UInt32(s, radix: 16) { return NSColor(rgb: v) }
    if s.count == 8, let v = UInt32(s, radix: 16) {
        return NSColor(rgb: v >> 8, alpha: CGFloat(v & 0xFF) / 255)
    }
    return nil
}

extension NSColor {
    convenience init(rgb: UInt32, alpha: CGFloat = 1) {
        self.init(srgbRed: CGFloat((rgb >> 16) & 0xFF) / 255,
                  green: CGFloat((rgb >> 8) & 0xFF) / 255,
                  blue: CGFloat(rgb & 0xFF) / 255,
                  alpha: alpha)
    }

    func blended(to other: NSColor, _ t: CGFloat) -> NSColor {
        let a = usingColorSpace(.sRGB) ?? self
        let b = other.usingColorSpace(.sRGB) ?? other
        let k = max(0, min(1, t))
        return NSColor(srgbRed: a.redComponent + (b.redComponent - a.redComponent) * k,
                       green: a.greenComponent + (b.greenComponent - a.greenComponent) * k,
                       blue: a.blueComponent + (b.blueComponent - a.blueComponent) * k,
                       alpha: a.alphaComponent + (b.alphaComponent - a.alphaComponent) * k)
    }
}

// MARK: - Fonts

/// Parses Xft-style font names: `DejaVu Sans Mono:size=10`, `Ubuntu:bold:size=12`, `Monaco:pixelsize=11`.
/// A font plus letter spacing (`kern=` / `spacing=` in the font spec).
struct TextFont {
    let font: NSFont
    let kern: CGFloat
}

func parseTextFont(_ spec: String, fallbackSize: CGFloat = 12) -> TextFont {
    var kern: CGFloat = 0
    for p in spec.split(separator: ":") {
        let lp = p.trimmingCharacters(in: .whitespaces).lowercased()
        if lp.hasPrefix("kern=") || lp.hasPrefix("spacing=") || lp.hasPrefix("tracking=") {
            kern = CGFloat(Double(lp.split(separator: "=").last ?? "") ?? 0)
        }
    }
    return TextFont(font: parseFont(spec, fallbackSize: fallbackSize), kern: kern)
}

private let weightNames: [String: NSFont.Weight] = [
    "ultralight": .ultraLight, "extralight": .ultraLight, "thin": .thin, "light": .light,
    "regular": .regular, "normal": .regular, "book": .regular, "medium": .medium,
    "semibold": .semibold, "demibold": .semibold, "bold": .bold, "heavy": .heavy,
    "extrabold": .heavy, "black": .black,
]

func parseFont(_ spec: String, fallbackSize: CGFloat = 12) -> NSFont {
    let parts = spec.split(separator: ":").map { $0.trimmingCharacters(in: .whitespaces) }
    var family = parts.first ?? ""
    var size = fallbackSize
    var bold = false
    var italic = false
    var weight: NSFont.Weight?
    for p in parts.dropFirst() {
        let lp = p.lowercased()
        let value = lp.split(separator: "=").last.map(String.init) ?? lp
        if lp.hasPrefix("size=") || lp.hasPrefix("pixelsize=") {
            if let v = Double(value) { size = CGFloat(v) }
        } else if lp.hasPrefix("weight=") || lp.hasPrefix("style=") || weightNames[lp] != nil {
            if let w = weightNames[value.replacingOccurrences(of: " ", with: "")] {
                weight = w
                if w.rawValue >= NSFont.Weight.semibold.rawValue { bold = true }
            }
            if value.contains("italic") || value.contains("oblique") { italic = true }
        } else if lp.contains("italic") || lp.contains("oblique") {
            italic = true
        }
    }
    // "DejaVu Sans Mono 10" style
    if let last = family.split(separator: " ").last, let v = Double(last), family.contains(" ") {
        size = CGFloat(v)
        family = family.split(separator: " ").dropLast().joined(separator: " ")
    }
    if family.isEmpty { family = "Menlo" }

    // macOS system fonts (San Francisco). Digits are tabular so changing numbers don't jitter.
    let lowerFamily = family.lowercased()
    let w = weight ?? (bold ? .bold : .regular)
    if ["system mono", "sf mono", "sfmono", "system-mono", "monospace"].contains(lowerFamily) {
        return italicized(NSFont.monospacedSystemFont(ofSize: size, weight: w), italic)
    }
    if ["system", "sf pro", "sf pro text", "sf pro display", "san francisco", "system-ui", "-apple-system"].contains(lowerFamily) {
        return italicized(NSFont.monospacedDigitSystemFont(ofSize: size, weight: w), italic)
    }
    if ["system rounded", "sf pro rounded", "rounded"].contains(lowerFamily) {
        let base = NSFont.monospacedDigitSystemFont(ofSize: size, weight: w)
        if let d = base.fontDescriptor.withDesign(.rounded), let f = NSFont(descriptor: d, size: size) { return italicized(f, italic) }
        return base
    }
    if ["system serif", "new york", "ui-serif"].contains(lowerFamily) {
        let base = NSFont.systemFont(ofSize: size, weight: w)
        if let d = base.fontDescriptor.withDesign(.serif), let f = NSFont(descriptor: d, size: size) { return italicized(f, italic) }
        return base
    }
    if let weight {
        // Named family with an explicit weight: pick the closest face.
        let fm = NSFontManager.shared
        let table: [(NSFont.Weight, Int)] = [(.ultraLight, 1), (.thin, 2), (.light, 3), (.regular, 5), (.medium, 6),
                                             (.semibold, 8), (.bold, 9), (.heavy, 11), (.black, 12)]
        let wIndex = table.min { abs($0.0.rawValue - weight.rawValue) < abs($1.0.rawValue - weight.rawValue) }!.1
        if let f = fm.font(withFamily: family, traits: italic ? .italicFontMask : [], weight: wIndex, size: size) {
            return f
        }
    }
    var traits: NSFontTraitMask = []
    if bold { traits.insert(.boldFontMask) }
    if italic { traits.insert(.italicFontMask) }

    let fm = NSFontManager.shared
    if let f = fm.font(withFamily: family, traits: traits, weight: 5, size: size) { return f }
    if let f = NSFont(name: family, size: size) { return f }
    // Common Linux font names mapped to macOS equivalents.
    let lower = family.lowercased()
    let mono = lower.contains("mono") || lower.contains("courier") || lower.contains("terminus") || lower.contains("fixed")
    let alias: String
    if mono {
        alias = "Menlo"
    } else if lower.contains("serif") && !lower.contains("sans") {
        alias = "Times New Roman"
    } else {
        alias = "Helvetica Neue"
    }
    if let f = fm.font(withFamily: alias, traits: traits, weight: 5, size: size) { return f }
    let base = mono ? NSFont.monospacedSystemFont(ofSize: size, weight: bold ? .bold : .regular)
                    : NSFont.systemFont(ofSize: size, weight: bold ? .bold : .regular)
    return base
}

private func italicized(_ f: NSFont, _ italic: Bool) -> NSFont {
    guard italic else { return f }
    return NSFontManager.shared.convert(f, toHaveTrait: .italicFontMask)
}
