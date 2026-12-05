import AppKit
import Darwin
import Foundation

// MARK: - Render elements

struct GraphData {
    var values: [Double]
    var scale: Double?      // nil = autoscale
    var width: CGFloat      // 0 = fill to the right edge
    var height: CGFloat
    var color1: NSColor?
    var color2: NSColor?
    var tempGradient: Bool
    var log: Bool
}

struct ImageSpec {
    var path: String
    var x: CGFloat
    var y: CGFloat
    var width: CGFloat?
    var height: CGFloat?
}

enum Elem {
    case text(String)
    case newline
    case color(NSColor?)
    case font(TextFont?)
    case shadeColor(NSColor?)
    case outlineColor(NSColor?)
    case goto(CGFloat)
    case offset(CGFloat)
    case voffset(CGFloat)
    case alignr
    case alignc
    /// Centres the following run (until the next alignment) inside [x, x + width].
    case cell(x: CGFloat, width: CGFloat)
    /// Draws a pill behind following text (nil ends it).
    case highlight(NSColor?)
    case hr(height: CGFloat, stippled: Bool)
    case bar(fraction: Double, width: CGFloat, height: CGFloat)
    case gauge(fraction: Double, width: CGFloat, height: CGFloat)
    case graph(GraphData)
    case image(ImageSpec)
}

// MARK: - Per-variable state

final class GraphHistory {
    var values: [Double] = []
    func push(_ v: Double) {
        values.append(v.isFinite ? v : 0)
        if values.count > 2048 { values.removeFirst(values.count - 2048) }
    }
}

final class AsyncCommand {
    var command: String
    var interval: Double
    var output = ""
    var lastRun = Date.distantPast
    var running = false
    var hasRun = false
    var parsed: (source: String, nodes: [TNode])?
    let history = GraphHistory()

    init(command: String, interval: Double) {
        self.command = command
        self.interval = interval
    }
}

final class ScrollState {
    var position = 0
    var lastUpdate = -1
    var direction = 1
}

final class VolumeTemplates {
    var parsed: [String: [TNode]] = [:]
}

final class CurlState {
    var text = ""
    var lastFetch = Date.distantPast
    var fetching = false
}

// MARK: - Evaluator

/// Turns the parsed template into a flat list of render elements, sampling the system as needed.
final class Evaluator {
    let cfg: ConkyConfig
    let mon = SystemMonitor.shared
    var onAsyncUpdate: () -> Void = {}
    var currentUpdate = 0

    let updateInterval: Double
    let shortUnits: Bool
    let padPercents: Int
    let topNameWidth: Int
    let barHeight: CGFloat
    let barWidth: CGFloat
    let graphHeight: CGFloat
    let graphWidth: CGFloat
    let gaugeHeight: CGFloat
    let gaugeWidth: CGFloat
    let ifUpStrictness: String
    let humanReadable: Bool
    let defaultTimeFormat = "%F %T"

    init(config: ConkyConfig) {
        cfg = config
        updateInterval = max(0.1, config.double("update_interval", 3))
        shortUnits = config.bool("short_units", false)
        padPercents = config.int("pad_percents", 0)
        topNameWidth = config.int("top_name_width", 15)
        barHeight = CGFloat(config.double("default_bar_height", 6))
        barWidth = CGFloat(config.double("default_bar_width", 0))
        graphHeight = CGFloat(config.double("default_graph_height", 25))
        graphWidth = CGFloat(config.double("default_graph_width", 0))
        gaugeHeight = CGFloat(config.double("default_gauge_height", 25))
        gaugeWidth = CGFloat(config.double("default_gauge_width", 40))
        ifUpStrictness = config.string("if_up_strictness", "up")
        humanReadable = config.bool("format_human_readable", true)
        mon.cpuAvgSamples = config.int("cpu_avg_samples", 2)
        mon.netAvgSamples = config.int("net_avg_samples", 2)
        mon.diskioAvgSamples = config.int("diskio_avg_samples", 2)
        mon.topCpuSeparate = config.bool("top_cpu_separate", false)
        if let u = config.optionalString("public_ip_url") { mon.publicIPURLs.v4 = u }
        if let u = config.optionalString("public_ip6_url") { mon.publicIPURLs.v6 = u }
    }

    func evaluate(_ nodes: [TNode]) -> [Elem] {
        var out: [Elem] = []
        eval(nodes, &out)
        return out
    }

    private func eval(_ nodes: [TNode], _ out: inout [Elem]) {
        for n in nodes {
            switch n {
            case .text(let s): emitText(s, &out)
            case .variable(let v): evalVar(v, &out)
            case .conditional(let c):
                eval(condition(c.condition) ? c.thenBranch : c.elseBranch, &out)
            }
        }
    }

    private func emitText(_ s: String, _ out: inout [Elem]) {
        guard !s.isEmpty else { return }
        let parts = s.components(separatedBy: "\n")
        for (i, p) in parts.enumerated() {
            if i > 0 { out.append(.newline) }
            if !p.isEmpty { out.append(.text(p)) }
        }
    }

    /// Plain-text value of a node list (used for nested variables inside arguments).
    func plainText(_ nodes: [TNode]) -> String {
        var s = ""
        for e in evaluate(nodes) {
            switch e {
            case .text(let t): s += t
            case .newline: s += "\n"
            default: break
            }
        }
        return s
    }

    /// Arguments with nested `${…}` variables expanded.
    private func expandedArgs(_ v: VarNode) -> String {
        guard v.args.contains("$") else { return v.args }
        if v.argNodes == nil { v.argNodes = TemplateParser.parse(v.args) }
        return plainText(v.argNodes!)
    }

    // MARK: Formatting

    func human(_ value: Double) -> String {
        guard humanReadable else { return String(Int64(value)) }
        let units = shortUnits ? ["B", "K", "M", "G", "T", "P"] : ["B", "KiB", "MiB", "GiB", "TiB", "PiB"]
        var v = value
        var i = 0
        if abs(v) < 1024 { return "\(Int64(v))\(units[0])" }
        while abs(v) >= 1024 && i < units.count - 1 { v /= 1024; i += 1 }
        let s: String
        if abs(v) < 10 { s = String(format: "%.2f", v) } else if abs(v) < 100 { s = String(format: "%.1f", v) } else { s = String(format: "%.0f", v) }
        return s + units[i]
    }

    func percent(_ v: Double) -> String {
        let n = Int(max(0, v).rounded())
        let s = String(n)
        guard padPercents > 0, s.count < padPercents else { return s }
        return String(repeating: " ", count: padPercents - s.count) + s
    }

    func duration(_ seconds: Double, short: Bool) -> String {
        let t = Int(max(0, seconds))
        let d = t / 86400, h = (t % 86400) / 3600, m = (t % 3600) / 60, s = t % 60
        if short {
            if d > 0 { return "\(d)d \(h)h" }
            if h > 0 { return "\(h)h \(m)m" }
            return "\(m)m \(s)s"
        }
        if d > 0 { return "\(d)d \(h)h \(m)m \(s)s" }
        if h > 0 { return "\(h)h \(m)m \(s)s" }
        return "\(m)m \(s)s"
    }

    func strftime(_ format: String, _ date: Date = Date(), timeZone: String? = nil) -> String {
        var t = time_t(date.timeIntervalSince1970)
        var tmv = tm()
        let savedTZ = getenv("TZ").map { String(cString: $0) }
        if let tz = timeZone {
            setenv("TZ", tz, 1); tzset()
        }
        localtime_r(&t, &tmv)
        var buf = [CChar](repeating: 0, count: 512)
        let fmt = format.isEmpty ? defaultTimeFormat : format
        let n = Darwin.strftime(&buf, buf.count, fmt, &tmv)
        if timeZone != nil {
            if let savedTZ { setenv("TZ", savedTZ, 1) } else { unsetenv("TZ") }
            tzset()
        }
        return n > 0 ? String(cString: buf) : ""
    }

    // MARK: Argument helpers

    private static let sizeRegex = try! NSRegularExpression(pattern: #"^\d+(\.\d+)?(,\d+(\.\d+)?)?$"#)

    func isSize(_ s: String) -> Bool {
        Self.sizeRegex.firstMatch(in: s, range: NSRange(location: 0, length: (s as NSString).length)) != nil
    }

    func parseSize(_ s: String, defH: CGFloat, defW: CGFloat) -> (h: CGFloat, w: CGFloat) {
        let parts = s.split(separator: ",").compactMap { Double($0) }
        let h = parts.count > 0 ? CGFloat(parts[0]) : defH
        let w = parts.count > 1 ? CGFloat(parts[1]) : defW
        return (h, w)
    }

    private func isColorToken(_ t: String) -> Bool {
        let l = t.lowercased()
        if x11Colors[l] != nil { return true }
        let hex = l.hasPrefix("#") ? String(l.dropFirst()) : l
        return (hex.count == 6 || hex.count == 8) && hex.allSatisfy { $0.isHexDigit } && (l.hasPrefix("#") || Double(l) == nil || hex.count == 6)
    }

    func tokens(_ s: String) -> [String] {
        // Splits on whitespace, honouring "double quotes".
        var out: [String] = []
        var cur = ""
        var quoted = false
        for c in s {
            if c == "\"" { quoted.toggle(); continue }
            if (c == " " || c == "\t") && !quoted {
                if !cur.isEmpty { out.append(cur); cur = "" }
                continue
            }
            cur.append(c)
        }
        if !cur.isEmpty { out.append(cur) }
        return out
    }

    struct GraphArgs {
        var device: String?
        var h: CGFloat
        var w: CGFloat
        var c1: NSColor?
        var c2: NSColor?
        var scale: Double?
        var temp = false
        var log = false
        var rest: [String] = []
    }

    /// Parses `[device] [h,w] [color1 color2] [scale] [-t] [-l]`.
    func graphArgs(_ args: String, defH: CGFloat, defW: CGFloat, isDevice: (String) -> Bool) -> GraphArgs {
        var g = GraphArgs(h: defH, w: defW)
        var toks = tokens(args)
        if let f = toks.first, !f.hasPrefix("-"), !isSize(f), isDevice(f) {
            g.device = f
            toks.removeFirst()
        }
        var colors: [NSColor] = []
        for t in toks {
            if t == "-t" { g.temp = true } else if t == "-l" { g.log = true } else if isSize(t) && colors.isEmpty && g.scale == nil {
                (g.h, g.w) = parseSize(t, defH: defH, defW: defW)
            } else if isColorToken(t), let c = parseColor(t) {
                colors.append(c)
            } else if let d = Double(t) {
                g.scale = d
            } else {
                g.rest.append(t)
            }
        }
        if colors.count > 0 { g.c1 = colors[0] }
        if colors.count > 1 { g.c2 = colors[1] }
        return g
    }

    private func history(_ v: VarNode) -> GraphHistory {
        if let h = v.state as? GraphHistory { return h }
        let h = GraphHistory()
        v.state = h
        return h
    }

    /// Samples once per update (a graph evaluated twice in the same tick won't double-push).
    private func graph(_ v: VarNode, value: Double, args: GraphArgs, scale: Double?) -> Elem {
        let h = history(v)
        if lastPushed[ObjectIdentifier(v)] != currentUpdate {
            h.push(value)
            lastPushed[ObjectIdentifier(v)] = currentUpdate
        }
        return .graph(GraphData(values: h.values, scale: args.scale ?? scale, width: args.w, height: args.h,
                                color1: args.c1, color2: args.c2, tempGradient: args.temp, log: args.log))
    }

    private var lastPushed: [ObjectIdentifier: Int] = [:]

    // MARK: Device helpers

    private func cpuIndex(_ s: String?) -> Int {
        guard let s, s.hasPrefix("cpu"), let n = Int(s.dropFirst(3)) else { return 0 }
        return n
    }

    private func cpuValue(_ dev: String?) -> Double {
        let u = mon.cpuUsage()
        let i = cpuIndex(dev)
        return i < u.count ? u[i] : 0
    }

    private func iface(_ s: String?) -> String {
        guard let s, !s.isEmpty else { return mon.defaultInterface() }
        return s
    }

    private func diskKey(_ s: String?) -> String {
        guard var s, !s.isEmpty else { return "" }
        if s.hasPrefix("/dev/") { s.removeFirst(5) }
        if s.hasPrefix("r") && s.dropFirst().hasPrefix("disk") { s.removeFirst() }
        // disk3s1 → disk3 (statistics are per whole disk)
        if let r = s.range(of: #"^disk\d+"#, options: .regularExpression) { return String(s[r]) }
        return s
    }

    // MARK: Exec

    private func command(_ v: VarNode, cmd: String, interval: Double, threaded: Bool) -> AsyncCommand {
        let ac: AsyncCommand
        if let s = v.state as? AsyncCommand, s.command == cmd {
            ac = s
        } else {
            ac = AsyncCommand(command: cmd, interval: interval)
            v.state = ac
        }
        let now = Date()
        if !ac.running && now.timeIntervalSince(ac.lastRun) >= ac.interval - 0.05 {
            ac.lastRun = now
            if !ac.hasRun && !threaded {
                ac.output = Self.clean(runShell(cmd, timeout: 3) ?? "")
                ac.hasRun = true
            } else {
                ac.running = true
                DispatchQueue.global(qos: .utility).async { [weak self] in
                    let out = Self.clean(runShell(cmd, timeout: max(10, interval * 2)) ?? "")
                    DispatchQueue.main.async {
                        let changed = out != ac.output
                        ac.output = out
                        ac.running = false
                        ac.hasRun = true
                        if changed { self?.onAsyncUpdate() }
                    }
                }
            }
        }
        return ac
    }

    private static func clean(_ s: String) -> String {
        var s = s
        while s.hasSuffix("\n") || s.hasSuffix("\r") { s.removeLast() }
        return s
    }

    /// Splits `interval command…`.
    private func intervalAndRest(_ args: String) -> (Double, String) {
        let t = args.trimmingCharacters(in: .whitespaces)
        guard let sp = t.firstIndex(of: " "), let iv = Double(t[..<sp]) else { return (updateInterval, t) }
        return (iv, String(t[sp...]).trimmingCharacters(in: .whitespaces))
    }

    /// Splits an optional leading `h,w` size from the command.
    private func sizeAndRest(_ s: String, defH: CGFloat, defW: CGFloat) -> (CGFloat, CGFloat, String) {
        let t = s.trimmingCharacters(in: .whitespaces)
        if let sp = t.firstIndex(of: " "), isSize(String(t[..<sp])) {
            let (h, w) = parseSize(String(t[..<sp]), defH: defH, defW: defW)
            return (h, w, String(t[sp...]).trimmingCharacters(in: .whitespaces))
        }
        return (defH, defW, t)
    }

    private func execGraphArgs(_ s: String) -> (GraphArgs, String) {
        // `execgraph "command" h,w c1 c2 scale -t -l`  or  `execgraph (-t) (-l) command`
        let t = s.trimmingCharacters(in: .whitespaces)
        if t.hasPrefix("\""), let end = t.dropFirst().firstIndex(of: "\"") {
            let cmd = String(t[t.index(after: t.startIndex)..<end])
            let rest = String(t[t.index(after: end)...])
            return (graphArgs(rest, defH: graphHeight, defW: graphWidth) { _ in false }, cmd)
        }
        var g = GraphArgs(h: graphHeight, w: graphWidth)
        var toks = t.split(separator: " ", omittingEmptySubsequences: true).map(String.init)
        while let f = toks.first, f == "-t" || f == "-l" || isSize(f) {
            if f == "-t" { g.temp = true } else if f == "-l" { g.log = true } else { (g.h, g.w) = parseSize(f, defH: graphHeight, defW: graphWidth) }
            toks.removeFirst()
        }
        return (g, toks.joined(separator: " "))
    }

    // MARK: Files

    private func readFile(_ path: String) -> String? {
        try? String(contentsOfFile: (path as NSString).expandingTildeInPath, encoding: .utf8)
    }

    // MARK: Conditions

    func condition(_ v: VarNode) -> Bool {
        let args = expandedArgs(v)
        switch v.name {
        case "if_up":
            let n = mon.interfaces()[iface(args)]
            guard let n else { return false }
            switch ifUpStrictness {
            case "link": return n.up && n.running
            case "address": return n.up && n.running && !(n.ipv4.isEmpty && n.ipv6.isEmpty)
            default: return n.up
            }
        case "if_existing":
            let t = tokens(args)
            guard let path = t.first else { return false }
            let p = (path as NSString).expandingTildeInPath
            guard FileManager.default.fileExists(atPath: p) else { return false }
            if t.count > 1 { return readFile(p)?.contains(t.dropFirst().joined(separator: " ")) ?? false }
            return true
        case "if_running":
            let name = args.trimmingCharacters(in: .whitespaces)
            let procs = mon.processes()
            if procs.isEmpty {
                return (runShell("/usr/bin/pgrep -x \(shellQuote(name)) >/dev/null && echo y", timeout: 2) ?? "").contains("y")
            }
            return procs.contains { $0.name == name || $0.name.hasPrefix(name) && name.count >= 15 }
        case "if_match":
            return evalMatch(args)
        case "if_empty":
            return args.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        case "if_mounted":
            return mon.mountPoints().contains(args.trimmingCharacters(in: .whitespaces))
        case "if_gw":
            return mon.gateway() != nil
        case "if_updatenr":
            guard let n = Int(args.trimmingCharacters(in: .whitespaces)), n > 0 else { return true }
            return (currentUpdate % n) == n - 1
        case "if_battery", "if_smapi_bat_installed":
            return mon.battery().present
        case "if_awdl":
            return mon.linkStatus("awdl0") != "off" && mon.linkStatus("awdl0") != "N/A"
        case "if_link":
            return mon.linkStatus(iface(args)) == "active"
        case "if_fan":
            return (mon.fanRPM(Int(args.trimmingCharacters(in: .whitespaces)) ?? 0) ?? 0) > 0
        case "if_public_ip":
            return !mon.publicIP(v6: false, interval: 600).isEmpty
        case "if_holiday":
            return nextHoliday(includeToday: true)?.days == 0
        case "if_holiday_soon":
            let n = Int(args.trimmingCharacters(in: .whitespaces)) ?? 7
            return (nextHoliday()?.days ?? Int.max) <= n
        case "if_claude_active":
            return ClaudeUsage.shared.current().active
        case "if_claude":
            return ClaudeUsage.shared.available
        case "if_charging":
            return mon.battery().charging
        default:
            return false
        }
    }

    private func evalMatch(_ expr: String) -> Bool {
        for op in ["==", "!=", "<=", ">=", "<", ">"] {
            guard let r = rangeOutsideQuotes(op, in: expr) else { continue }
            let l = unquote(String(expr[..<r.lowerBound]))
            let rr = unquote(String(expr[r.upperBound...]))
            if let a = Double(l), let b = Double(rr) {
                switch op {
                case "==": return a == b
                case "!=": return a != b
                case "<=": return a <= b
                case ">=": return a >= b
                case "<": return a < b
                default: return a > b
                }
            }
            switch op {
            case "==": return l == rr
            case "!=": return l != rr
            case "<=": return l <= rr
            case ">=": return l >= rr
            case "<": return l < rr
            default: return l > rr
            }
        }
        let v = unquote(expr)
        if let d = Double(v) { return d != 0 }
        return !v.isEmpty
    }

    private func rangeOutsideQuotes(_ op: String, in s: String) -> Range<String.Index>? {
        var quoted = false
        var i = s.startIndex
        while i < s.endIndex {
            if s[i] == "\"" { quoted.toggle() }
            if !quoted, s[i...].hasPrefix(op) { return i..<s.index(i, offsetBy: op.count) }
            i = s.index(after: i)
        }
        return nil
    }

    private func unquote(_ s: String) -> String {
        var t = s.trimmingCharacters(in: .whitespaces)
        if t.count >= 2, t.hasPrefix("\""), t.hasSuffix("\"") { t = String(t.dropFirst().dropLast()) }
        return t
    }

    // MARK: Variables

    // swiftlint:disable:next cyclomatic_complexity function_body_length
    private func evalVar(_ v: VarNode, _ out: inout [Elem]) {
        let name = v.name
        func text(_ s: String) { emitText(s, &out) }

        // Colors color0…color9
        if name.count == 6, name.hasPrefix("color"), let n = Int(name.dropFirst(5)) {
            out.append(.color(cfg.color("color\(n)", .white)))
            return
        }
        if name.count == 5, name.hasPrefix("font"), let n = Int(name.dropFirst(4)) {
            out.append(.font(cfg.optionalString("font\(n)").map { parseTextFont($0) }))
            return
        }

        switch name {
        // ---- layout / style
        case "color":
            let a = expandedArgs(v)
            out.append(.color(a.isEmpty ? nil : parseColor(a)))
        case "font":
            let a = expandedArgs(v)
            out.append(.font(a.isEmpty ? nil : parseTextFont(a)))
        case "shadecolor":
            out.append(.shadeColor(v.args.isEmpty ? nil : parseColor(v.args)))
        case "outlinecolor":
            out.append(.outlineColor(v.args.isEmpty ? nil : parseColor(v.args)))
        case "goto":
            out.append(.goto(CGFloat(Double(v.args) ?? 0)))
        case "offset":
            out.append(.offset(CGFloat(Double(v.args) ?? 0)))
        case "voffset":
            out.append(.voffset(CGFloat(Double(v.args) ?? 0)))
        case "tab":
            let t = tokens(v.args)
            out.append(.offset(CGFloat(Double(t.first ?? "") ?? 10)))
        case "alignr":
            out.append(.alignr)
        case "alignc":
            out.append(.alignc)
        case "hr":
            out.append(.hr(height: CGFloat(Double(v.args) ?? 1), stippled: false))
        case "stippled_hr":
            let t = tokens(v.args)
            out.append(.hr(height: CGFloat(Double(t.dropFirst().first ?? "") ?? 1), stippled: true))
        case "image":
            out.append(.image(imageSpec(v.args)))
        case "nothing":
            break

        case "cell":
            let t = tokens(v.args).compactMap { Double($0) }
            if t.count >= 2 { out.append(.cell(x: CGFloat(t[0]), width: CGFloat(t[1]))) }
        case "highlight":
            out.append(.highlight(v.args.isEmpty ? nil : parseColor(v.args)))
        case "calendar":
            calendar(v.args, &out)
        case "holiday_today":
            text(nextHoliday(includeToday: true).flatMap { $0.days == 0 ? $0.holiday.name(holidayLanguage) : nil } ?? "")
        case "holiday_next":
            text(nextHoliday()?.holiday.name(holidayLanguage) ?? "")
        case "holiday_next_date":
            guard let n = nextHoliday() else { return }
            let f = DateFormatter()
            f.locale = calendarLocale
            f.dateFormat = v.args.isEmpty ? "d MMMM" : v.args
            text(f.string(from: n.date))
        case "holiday_next_days":
            text(nextHoliday().map { String($0.days) } ?? "")
        case "calendar_title":
            // ${calendar_title [-u] [-l locale]} — "Декабрь 2026" in the calendar's language.
            let t = tokens(v.args)
            let loc = t.firstIndex(of: "-l").flatMap { $0 + 1 < t.count ? t[$0 + 1] : nil } ?? cfg.optionalString("calendar_locale")
            let f = DateFormatter()
            f.locale = loc.map { Locale(identifier: $0) } ?? Locale.current
            let c = Calendar.current.dateComponents([.year, .month], from: Date())
            var title = f.standaloneMonthSymbols[(c.month ?? 1) - 1] + " \(c.year ?? 0)"
            title = title.prefix(1).uppercased() + title.dropFirst()
            text(t.contains("-u") ? title.uppercased() : title)
        case "ldate":
            // ${ldate [ICU pattern]} — localized date/time, e.g. ${ldate EEEE, d MMMM} → "суббота, 5 декабря".
            let f = DateFormatter()
            f.locale = cfg.optionalString("calendar_locale").map { Locale(identifier: $0) } ?? Locale.current
            if v.args.isEmpty { f.dateStyle = .full } else { f.dateFormat = v.args }
            text(f.string(from: Date()))

        // ---- time & system info
        case "time":
            text(strftime(v.args))
        case "utime":
            text(strftime(v.args, timeZone: "UTC"))
        case "tztime":
            let t = v.args.trimmingCharacters(in: .whitespaces)
            if let sp = t.firstIndex(of: " ") {
                text(strftime(String(t[sp...]).trimmingCharacters(in: .whitespaces), timeZone: String(t[..<sp])))
            } else {
                text(strftime("", timeZone: t.isEmpty ? nil : t))
            }
        case "uptime":
            text(duration(mon.uptimeSeconds(), short: false))
        case "uptime_short":
            text(duration(mon.uptimeSeconds(), short: true))
        case "nodename":
            text(hostName())
        case "nodename_short":
            text(hostName().components(separatedBy: ".").first ?? "")
        case "sysname":
            text(uname().sysname)
        case "kernel":
            text(uname().release)
        case "machine":
            text(uname().machine)
        case "conky_version":
            text(appVersion)
        case "conky_build_arch":
            text(uname().machine)
        case "conky_build_date":
            text(buildDate)
        case "macos_version", "distribution":
            let v = ProcessInfo.processInfo.operatingSystemVersion
            text("macOS \(v.majorVersion).\(v.minorVersion)" + (v.patchVersion > 0 ? ".\(v.patchVersion)" : ""))
        case "user_names":
            text(loggedInUsers().joined(separator: " "))
        case "user_number":
            text(String(loggedInUsers().count))
        case "user":
            text(NSUserName())

        // ---- load / processes
        case "loadavg":
            let l = mon.loadAverage()
            if let n = Int(v.args), (1...3).contains(n) {
                text(String(format: "%.2f", l[n - 1]))
            } else {
                text(l.map { String(format: "%.2f", $0) }.joined(separator: " "))
            }
        case "loadgraph":
            let g = graphArgs(v.args, defH: graphHeight, defW: graphWidth) { _ in false }
            out.append(graph(v, value: mon.loadAverage()[0], args: g, scale: nil))
        case "processes":
            text(String(mon.processCount()))
        case "running_processes":
            let n = mon.processes().filter { $0.state.hasPrefix("R") }.count
            text(String(max(n, 1)))
        case "threads":
            text(String(mon.taskAndThreadCount()?.threads ?? 0))
        case "running_threads":
            text(String(mon.processes().filter { $0.state.hasPrefix("R") }.count))

        // ---- CPU
        case "cpu":
            text(percent(cpuValue(v.args.isEmpty ? nil : v.args)))
        case "cpubar":
            let g = graphArgs(v.args, defH: barHeight, defW: barWidth) { $0.hasPrefix("cpu") }
            out.append(.bar(fraction: cpuValue(g.device) / 100, width: g.w, height: g.h))
        case "cpugauge":
            let g = graphArgs(v.args, defH: gaugeHeight, defW: gaugeWidth) { $0.hasPrefix("cpu") }
            out.append(.gauge(fraction: cpuValue(g.device) / 100, width: g.w, height: g.h))
        case "cpugraph":
            let g = graphArgs(v.args, defH: graphHeight, defW: graphWidth) { $0.hasPrefix("cpu") }
            out.append(graph(v, value: cpuValue(g.device), args: g, scale: 100))
        case "cpu_count", "cpu_cores":
            text(String(mon.cpuCount))
        case "cpu_model", "model":
            text(mon.cpuModel)
        case "freq":
            text(mon.cpuFrequencyMHz().map { String(Int($0)) } ?? "N/A")
        case "freq_g":
            text(mon.cpuFrequencyMHz().map { String(format: "%.2f", $0 / 1000) } ?? "N/A")

        // ---- temperatures & fans
        case "cputemp", "acpitemp", "hwmon", "platform", "ibm_temps":
            text(mon.cpuTemperature(max: v.args.trimmingCharacters(in: .whitespaces) == "max").map { String(Int($0.rounded())) } ?? "N/A")
        case "cputemp_max":
            text(mon.cpuTemperature(max: true).map { String(Int($0.rounded())) } ?? "N/A")
        case "gputemp":
            text(mon.gpuTemperature(max: v.args.trimmingCharacters(in: .whitespaces) == "max").map { String(Int($0.rounded())) } ?? "N/A")
        case "gputemp_max":
            text(mon.gpuTemperature(max: true).map { String(Int($0.rounded())) } ?? "N/A")
        case "cputempbar", "gputempbar":
            let g = graphArgs(v.args, defH: barHeight, defW: barWidth) { _ in false }
            let t = name == "cputempbar" ? mon.cpuTemperature() : mon.gpuTemperature()
            out.append(.bar(fraction: (t ?? 0) / 100, width: g.w, height: g.h))
        case "cputempgraph", "gputempgraph":
            let g = graphArgs(v.args, defH: graphHeight, defW: graphWidth) { _ in false }
            let t = name == "cputempgraph" ? mon.cpuTemperature() : mon.gpuTemperature()
            out.append(graph(v, value: t ?? 0, args: g, scale: 100))
        case "temp":
            let a = expandedArgs(v)
            let val = a.isEmpty ? mon.cpuTemperature() : mon.temperature(matching: a)
            text(val.map { String(Int($0.rounded())) } ?? "N/A")
        case "tempbar":
            let g = graphArgs(v.args, defH: barHeight, defW: barWidth) { !isSize($0) }
            let val = g.device == nil ? mon.cpuTemperature() : mon.temperature(matching: g.device!)
            out.append(.bar(fraction: (val ?? 0) / 100, width: g.w, height: g.h))
        case "tempgraph":
            let g = graphArgs(v.args, defH: graphHeight, defW: graphWidth) { !isSize($0) && !$0.hasPrefix("-") }
            let val = g.device == nil ? mon.cpuTemperature() : mon.temperature(matching: g.device!)
            out.append(graph(v, value: val ?? 0, args: g, scale: 100))
        case "fan", "acpifan", "ibm_fan":
            let idx = Int(v.args.trimmingCharacters(in: .whitespaces)) ?? 0
            if mon.fanCount() == 0 { text("N/A") } else { text(mon.fanRPM(idx).map { String(Int($0)) } ?? "N/A") }
        case "fan_count":
            text(String(mon.fanCount()))
        case "fan_max", "fan_min":
            let idx = Int(v.args.trimmingCharacters(in: .whitespaces)) ?? 0
            let val = name == "fan_max" ? mon.fanMaxRPM(idx) : mon.fanMinRPM(idx)
            text(val.map { String(Int($0)) } ?? "N/A")
        case "fan_perc":
            let idx = Int(v.args.trimmingCharacters(in: .whitespaces)) ?? 0
            if let rpm = mon.fanRPM(idx), let mx = mon.fanMaxRPM(idx), mx > 0 { text(percent(rpm / mx * 100)) } else { text("N/A") }
        case "fanbar":
            let (h, w, rest) = sizeAndRest(v.args, defH: barHeight, defW: barWidth)
            let idx = Int(rest) ?? 0
            let frac = (mon.fanRPM(idx) ?? 0) / max(1, mon.fanMaxRPM(idx) ?? 6000)
            out.append(.bar(fraction: frac, width: w, height: h))

        // ---- public address
        case "public_ip", "external_ip", "public_ip6":
            // ${public_ip [minutes]} — fetched over HTTPS, cached, refreshed on network change.
            let minutes = Double(v.args.trimmingCharacters(in: .whitespaces)) ?? 10
            let ip = mon.publicIP(v6: name == "public_ip6", interval: max(1, minutes) * 60)
            text(ip.isEmpty ? "…" : ip)

        // ---- GPU
        case "gpu", "gpu_util":
            text(mon.gpu().map { percent($0.util) } ?? "N/A")
        case "gpubar":
            let g = graphArgs(v.args, defH: barHeight, defW: barWidth) { _ in false }
            out.append(.bar(fraction: (mon.gpu()?.util ?? 0) / 100, width: g.w, height: g.h))
        case "gpugauge":
            let g = graphArgs(v.args, defH: gaugeHeight, defW: gaugeWidth) { _ in false }
            out.append(.gauge(fraction: (mon.gpu()?.util ?? 0) / 100, width: g.w, height: g.h))
        case "gpugraph":
            let g = graphArgs(v.args, defH: graphHeight, defW: graphWidth) { _ in false }
            out.append(graph(v, value: mon.gpu()?.util ?? 0, args: g, scale: 100))
        case "gpu_mem":
            text(mon.gpu().map { human($0.memUsed) } ?? "N/A")

        // ---- memory
        case "mem", "memwithbuffers":
            text(human(mon.memory().used))
        case "memmax":
            text(human(mon.memory().total))
        case "memfree":
            text(human(mon.memory().free))
        case "memeasyfree":
            text(human(mon.memory().easyFree))
        case "memperc":
            text(percent(mon.memory().percent))
        case "membar", "memwithbuffersbar":
            let g = graphArgs(v.args, defH: barHeight, defW: barWidth) { _ in false }
            out.append(.bar(fraction: mon.memory().percent / 100, width: g.w, height: g.h))
        case "memgauge":
            let g = graphArgs(v.args, defH: gaugeHeight, defW: gaugeWidth) { _ in false }
            out.append(.gauge(fraction: mon.memory().percent / 100, width: g.w, height: g.h))
        case "memgraph":
            let g = graphArgs(v.args, defH: graphHeight, defW: graphWidth) { _ in false }
            out.append(graph(v, value: mon.memory().percent, args: g, scale: 100))
        case "cached":
            text(human(mon.memory().cached))
        case "buffers", "memdirty", "shmem":
            text(human(0))
        case "memactive":
            text(human(mon.memory().active))
        case "meminactive":
            text(human(mon.memory().inactive))
        case "memwired":
            text(human(mon.memory().wired))
        case "memcompressed":
            text(human(mon.memory().compressed))
        case "memapp":
            text(human(mon.memory().app))
        case "swap":
            text(human(mon.memory().swapUsed))
        case "swapmax":
            text(human(mon.memory().swapTotal))
        case "swapfree":
            text(human(mon.memory().swapFree))
        case "swapperc":
            let m = mon.memory()
            text(m.swapTotal > 0 ? percent(m.swapPercent) : "No swap")
        case "swapbar":
            let g = graphArgs(v.args, defH: barHeight, defW: barWidth) { _ in false }
            out.append(.bar(fraction: mon.memory().swapPercent / 100, width: g.w, height: g.h))

        // ---- filesystems
        case "fs_used", "fs_size", "fs_free", "fs_used_perc", "fs_free_perc", "fs_type":
            let path = v.args.isEmpty ? "/" : v.args
            guard let fs = mon.fileSystem(path) else { text("N/A"); return }
            switch name {
            case "fs_used": text(human(fs.used))
            case "fs_size": text(human(fs.size))
            case "fs_free": text(human(fs.free))
            case "fs_used_perc": text(percent(fs.size > 0 ? fs.used / fs.size * 100 : 0))
            case "fs_free_perc": text(percent(fs.size > 0 ? fs.free / fs.size * 100 : 0))
            default: text(fs.type)
            }
        case "fs_bar", "fs_bar_free":
            var t = tokens(v.args)
            var (h, w) = (barHeight, barWidth)
            if let f = t.first, isSize(f) { (h, w) = parseSize(f, defH: barHeight, defW: barWidth); t.removeFirst() }
            let path = t.first ?? "/"
            let fs = mon.fileSystem(path)
            var frac = fs.map { $0.size > 0 ? $0.used / $0.size : 0 } ?? 0
            if name == "fs_bar_free" { frac = 1 - frac }
            out.append(.bar(fraction: frac, width: w, height: h))

        // ---- all volumes (macOS)
        case "volumes":
            // ${volumes N [internal,external,network,image]} repeats templateN per volume:
            // \1 = mount path, \2 = name, \3 = kind.
            let t = tokens(v.args)
            guard let n = Int(t.first ?? ""), let tpl = cfg.template(n) else {
                text("${volumes needs a template number}")
                return
            }
            let kinds = t.count > 1 ? Set(t[1].split(separator: ",").map(String.init)) : nil
            let cache = (v.state as? VolumeTemplates) ?? VolumeTemplates()
            v.state = cache
            let vols = mon.volumes().filter { kinds?.contains($0.kind) ?? true }
            for (i, vol) in vols.enumerated() {
                if i > 0 { out.append(.newline) }
                let body = tpl.replacingOccurrences(of: "\\1", with: vol.path)
                    .replacingOccurrences(of: "\\2", with: vol.name)
                    .replacingOccurrences(of: "\\3", with: vol.kind)
                if cache.parsed[body] == nil {
                    cache.parsed[body] = TemplateParser.parse(body) { self.cfg.template($0) }
                }
                eval(cache.parsed[body]!, &out)
            }
        case "volume_count":
            text(String(mon.volumes().count))
        case "vol_name", "vol_free", "vol_size", "vol_used", "vol_perc", "vol_free_perc", "vol_kind", "vol_type":
            let path = v.args.isEmpty ? "/" : expandedArgs(v)
            guard let vol = mon.volume(path) else { text("N/A"); return }
            let unknown = vol.size <= 0 && !["vol_name", "vol_kind", "vol_type"].contains(name)
            if unknown { text("n/a"); return }
            switch name {
            case "vol_name": text(vol.name)
            case "vol_free": text(human(vol.free))
            case "vol_size": text(human(vol.size))
            case "vol_used": text(human(vol.used))
            case "vol_perc": text(percent(vol.usedPercent))
            case "vol_free_perc": text(percent(100 - vol.usedPercent))
            case "vol_kind": text(vol.kind)
            default: text(vol.type)
            }
        case "vol_bar":
            let (h, w, rest) = sizeAndRest(v.args, defH: barHeight, defW: barWidth)
            let vol = mon.volume(rest.isEmpty ? "/" : rest)
            out.append(.bar(fraction: (vol?.usedPercent ?? 0) / 100, width: w, height: h))

        // ---- link status / AWDL (AirDrop, Sidecar, Continuity)
        case "awdl_status":
            text(mon.linkStatus("awdl0"))
        case "link_status":
            text(mon.linkStatus(iface(v.args)))

        // ---- disk I/O
        case "diskio", "diskio_read", "diskio_write":
            let d = mon.diskIO()[diskKey(v.args)] ?? DiskIO()
            let val = name == "diskio" ? d.readSpeed + d.writeSpeed : (name == "diskio_read" ? d.readSpeed : d.writeSpeed)
            text(human(val))
        case "diskiograph", "diskiograph_read", "diskiograph_write":
            let g = graphArgs(v.args, defH: graphHeight, defW: graphWidth) { $0.hasPrefix("/dev") || $0.hasPrefix("disk") }
            let d = mon.diskIO()[diskKey(g.device)] ?? DiskIO()
            let val = name == "diskiograph" ? d.readSpeed + d.writeSpeed : (name == "diskiograph_read" ? d.readSpeed : d.writeSpeed)
            out.append(graph(v, value: val / 1024, args: g, scale: nil))

        // ---- network
        case "downspeed", "upspeed", "downspeedf", "upspeedf", "totaldown", "totalup":
            let n = mon.interfaces()[iface(v.args)] ?? NetInterface(name: "")
            switch name {
            case "downspeed": text(human(n.rxSpeed))
            case "upspeed": text(human(n.txSpeed))
            case "downspeedf": text(String(format: "%.1f", n.rxSpeed / 1024))
            case "upspeedf": text(String(format: "%.1f", n.txSpeed / 1024))
            case "totaldown": text(human(n.rxTotal))
            default: text(human(n.txTotal))
            }
        case "downspeedgraph", "upspeedgraph":
            let g = graphArgs(v.args, defH: graphHeight, defW: graphWidth) { !isColorToken($0) && Double($0) == nil }
            let n = mon.interfaces()[iface(g.device)] ?? NetInterface(name: "")
            out.append(graph(v, value: (name == "downspeedgraph" ? n.rxSpeed : n.txSpeed) / 1024, args: g, scale: nil))
        case "addr":
            text(mon.interfaces()[iface(v.args)]?.ipv4.first ?? "No Address")
        case "addrs":
            let a = mon.interfaces()[iface(v.args)]?.ipv4 ?? []
            text(a.isEmpty ? "No Address" : a.joined(separator: ", "))
        case "v6addrs":
            let a = mon.interfaces()[iface(v.args)]?.ipv6 ?? []
            text(a.isEmpty ? "No Address" : a.joined(separator: ", "))
        case "gw_ip":
            text(mon.gateway()?.ip ?? "multiple")
        case "gw_iface":
            text(mon.gateway()?.iface ?? "multiple")
        case "wireless_essid":
            text(mon.wifi(iface(v.args))?.ssid() ?? "N/A")
        case "wireless_ap":
            text(mon.wifi(iface(v.args))?.bssid() ?? "N/A")
        case "wireless_bitrate":
            let r = mon.wifiLink(iface(v.args)).rate
            text(r > 0 ? "\(Int(r))Mb/s" : "N/A")
        case "wireless_channel":
            text(mon.wifi(iface(v.args))?.wlanChannel().map { String($0.channelNumber) } ?? "N/A")
        case "wireless_mode":
            text(mon.wifi(iface(v.args)).map { $0.interfaceMode() == .hostAP ? "Master" : "Managed" } ?? "N/A")
        case "wireless_link_qual", "wireless_link_qual_perc":
            let rssi = mon.wifiLink(iface(v.args)).rssi
            text(rssi == 0 ? "N/A" : percent(rssiToPercent(rssi)))
        case "wireless_link_qual_max":
            text("100")
        case "wireless_link_bar":
            let g = graphArgs(v.args, defH: barHeight, defW: barWidth) { !isSize($0) }
            let rssi = mon.wifiLink(iface(g.device)).rssi
            out.append(.bar(fraction: rssi == 0 ? 0 : rssiToPercent(rssi) / 100, width: g.w, height: g.h))
        case "wireless_rssi":
            let rssi = mon.wifiLink(iface(v.args)).rssi
            text(rssi == 0 ? "N/A" : "\(rssi) dBm")

        // ---- battery
        case "battery", "battery_short", "battery_percent", "battery_time", "battery_status":
            let b = mon.battery()
            guard b.present else { text(name == "battery_percent" ? "0" : "AC"); return }
            let pct = percent(b.percent)
            let status = b.charging ? "charging" : (b.onAC ? (b.charged || b.percent >= 99 ? "charged" : "not charging") : "discharging")
            switch name {
            case "battery": text("\(status) \(pct)%")
            case "battery_short":
                let code = b.charging ? "C" : (b.onAC ? "F" : "D")
                text(code == "F" ? "F" : "\(code) \(pct)%")
            case "battery_percent": text(pct)
            case "battery_status": text(status)
            default:
                let mins = b.charging ? b.minutesToFull : (b.onAC ? -1 : b.minutesToEmpty)
                text(mins > 0 ? duration(Double(mins * 60), short: true) : (b.onAC ? "AC" : "calculating"))
            }
        case "battery_bar":
            let g = graphArgs(v.args, defH: barHeight, defW: barWidth) { !isSize($0) }
            out.append(.bar(fraction: mon.battery().percent / 100, width: g.w, height: g.h))
        case "battery_health", "battery_cycles", "battery_cycles_max", "battery_condition", "battery_capacity",
             "battery_design_capacity", "battery_temp":
            guard let h = mon.batteryHealth() else { text("N/A"); return }
            switch name {
            case "battery_health": text(percent(h.healthPercent))
            case "battery_cycles": text(String(h.cycles))
            case "battery_cycles_max": text(String(h.designCycles))
            case "battery_condition": text(h.condition)
            case "battery_capacity": text(String(h.maxCapacity))
            case "battery_design_capacity": text(String(h.designCapacity))
            default: text(h.temperature.map { String(Int($0.rounded())) } ?? "N/A")
            }
        case "battery_health_bar":
            let g = graphArgs(v.args, defH: barHeight, defW: barWidth) { _ in false }
            out.append(.bar(fraction: (mon.batteryHealth()?.healthPercent ?? 0) / 100, width: g.w, height: g.h))

        // ---- SSD health (NVMe SMART), optional argument: drive index (0 = internal)
        case "ssd_health", "ssd_wear", "ssd_spare", "ssd_temp", "ssd_written", "ssd_read", "ssd_power_on",
             "ssd_power_on_hours", "ssd_power_cycles", "ssd_unsafe_shutdowns", "ssd_media_errors", "ssd_model", "ssd_status":
            let idx = Int(v.args.trimmingCharacters(in: .whitespaces)) ?? 0
            guard let d = mon.ssdHealth(idx) else { text("N/A"); return }
            switch name {
            case "ssd_health": text(percent(Double(100 - min(100, Int(d.percentUsed)))))
            case "ssd_wear": text(percent(Double(d.percentUsed)))
            case "ssd_spare": text(percent(Double(d.availableSpare)))
            case "ssd_temp": text(d.temperature.isNaN ? "N/A" : String(Int(d.temperature.rounded())))
            case "ssd_written": text(human(d.bytesWritten))
            case "ssd_read": text(human(d.bytesRead))
            case "ssd_power_on":
                let hrs = Int(d.powerOnHours)
                text(hrs >= 48 ? "\(hrs / 24)d" : "\(hrs)h")
            case "ssd_power_on_hours": text(String(Int(d.powerOnHours)))
            case "ssd_power_cycles": text(String(Int(d.powerCycles)))
            case "ssd_unsafe_shutdowns": text(String(Int(d.unsafeShutdowns)))
            case "ssd_media_errors": text(String(Int(d.mediaErrors)))
            case "ssd_model": text(withUnsafeBytes(of: d.model) { String(cString: $0.bindMemory(to: CChar.self).baseAddress!) })
            default:
                let bad = d.criticalWarning != 0 || d.mediaErrors > 0 || d.availableSpare < d.spareThreshold
                text(bad ? "Warning" : "OK")
            }
        case "ssd_health_bar":
            let (h, w, rest) = sizeAndRest(v.args, defH: barHeight, defW: barWidth)
            let used = Double(mon.ssdHealth(Int(rest) ?? 0)?.percentUsed ?? 100)
            out.append(.bar(fraction: max(0, 100 - used) / 100, width: w, height: h))

        case "acpiacadapter":
            text(mon.battery().onAC ? "on-line" : "off-line")

        // ---- Claude Code usage (from local session logs)
        case "claude_block_tokens", "claude_block_output", "claude_block_messages", "claude_block_perc", "claude_block_reset",
             "claude_block_reset_time", "claude_burn_rate", "claude_today_tokens", "claude_today_messages", "claude_week_tokens",
             "claude_week_messages", "claude_model", "claude_block_max",
             "claude_today_perc", "claude_today_max", "claude_today_reset", "claude_week_perc", "claude_week_max",
             "claude_week_reset", "claude_week_reset_time",
             "claude_session_tokens", "claude_session_perc", "claude_session_reset", "claude_session_reset_time", "claude_session_max":
            let st = ClaudeUsage.shared.current()
            let key = name.replacingOccurrences(of: "claude_session_", with: "claude_block_")
            switch key {
            case "claude_block_tokens": text(ClaudeUsage.formatTokens(st.blockTokens))
            case "claude_block_output": text(ClaudeUsage.formatTokens(st.blockOutput))
            case "claude_block_messages": text(String(st.blockMessages))
            case "claude_block_max": text(ClaudeUsage.formatTokens(Int(claudeLimit("block", st))))
            case "claude_block_perc": text(percent(claudeFraction("block", st) * 100))
            case "claude_block_reset":
                if let end = st.blockEnd, st.active { text(duration(end.timeIntervalSinceNow, short: true)) } else { text("—") }
            case "claude_block_reset_time":
                if let end = st.blockEnd, st.active { text(strftime(v.args.isEmpty ? "%H:%M" : v.args, end)) } else { text("—") }
            case "claude_burn_rate": text(ClaudeUsage.formatTokens(Int(st.burnPerMinute)) + "/min")
            case "claude_today_tokens": text(ClaudeUsage.formatTokens(st.todayTokens))
            case "claude_today_messages": text(String(st.todayMessages))
            case "claude_week_tokens": text(ClaudeUsage.formatTokens(st.weekTokens))
            case "claude_week_messages": text(String(st.weekMessages))
            case "claude_today_perc": text(percent(claudeFraction("today", st) * 100))
            case "claude_week_perc": text(percent(claudeFraction("week", st) * 100))
            case "claude_today_max": text(ClaudeUsage.formatTokens(Int(claudeLimit("today", st))))
            case "claude_week_max": text(ClaudeUsage.formatTokens(Int(claudeLimit("week", st))))
            case "claude_today_reset":
                let midnight = Calendar.current.date(byAdding: .day, value: 1, to: Calendar.current.startOfDay(for: Date()))!
                text(duration(midnight.timeIntervalSinceNow, short: true))
            case "claude_week_reset":
                if let end = st.weekEnd { text(duration(end.timeIntervalSinceNow, short: true)) } else { text("—") }
            case "claude_week_reset_time":
                if let end = st.weekEnd { text(strftime(v.args.isEmpty ? "%a %H:%M" : v.args, end)) } else { text("—") }
            default: text(ClaudeUsage.prettyModel(st.lastModel))
            }
        case "claude_block_bar", "claude_session_bar", "claude_today_bar", "claude_week_bar":
            let g = graphArgs(v.args, defH: barHeight, defW: barWidth) { _ in false }
            let st = ClaudeUsage.shared.current()
            let which = name == "claude_today_bar" ? "today" : name == "claude_week_bar" ? "week" : "block"
            out.append(.bar(fraction: min(1, claudeFraction(which, st)), width: g.w, height: g.h))

        // ---- top
        case "top", "top_mem", "top_time", "top_io":
            text(top(v.args, sort: name))

        // ---- exec family
        case "exec":
            text(command(v, cmd: v.args, interval: updateInterval, threaded: false).output)
        case "execi", "texeci":
            let (iv, cmd) = intervalAndRest(v.args)
            text(command(v, cmd: cmd, interval: iv, threaded: name == "texeci").output)
        case "execp", "execpi", "texecpi":
            let (iv, cmd) = name == "execp" ? (updateInterval, v.args) : intervalAndRest(v.args)
            let ac = command(v, cmd: cmd, interval: iv, threaded: name == "texecpi")
            if ac.parsed?.source != ac.output {
                ac.parsed = (ac.output, TemplateParser.parse(ac.output) { self.cfg.template($0) })
            }
            eval(ac.parsed!.nodes, &out)
        case "execbar", "execibar":
            let (iv, rest) = name == "execibar" ? intervalAndRest(v.args) : (updateInterval, v.args)
            let (h, w, cmd) = sizeAndRest(rest, defH: barHeight, defW: barWidth)
            let val = Double(command(v, cmd: cmd, interval: iv, threaded: false).output.trimmingCharacters(in: .whitespaces)) ?? 0
            out.append(.bar(fraction: val / 100, width: w, height: h))
        case "execgauge", "execigauge":
            let (iv, rest) = name == "execigauge" ? intervalAndRest(v.args) : (updateInterval, v.args)
            let (h, w, cmd) = sizeAndRest(rest, defH: gaugeHeight, defW: gaugeWidth)
            let val = Double(command(v, cmd: cmd, interval: iv, threaded: false).output.trimmingCharacters(in: .whitespaces)) ?? 0
            out.append(.gauge(fraction: val / 100, width: w, height: h))
        case "execgraph", "execigraph":
            let (iv, rest) = name == "execigraph" ? intervalAndRest(v.args) : (updateInterval, v.args)
            let (g, cmd) = execGraphArgs(rest)
            let ac = command(v, cmd: cmd, interval: iv, threaded: false)
            if ac.history.values.isEmpty || lastPushed[ObjectIdentifier(v)] != currentUpdate {
                ac.history.push(Double(ac.output.trimmingCharacters(in: .whitespaces)) ?? 0)
                lastPushed[ObjectIdentifier(v)] = currentUpdate
            }
            out.append(.graph(GraphData(values: ac.history.values, scale: g.scale ?? 100, width: g.w, height: g.h,
                                        color1: g.c1, color2: g.c2, tempGradient: g.temp, log: g.log)))
        case "pre_exec":
            if v.state == nil { v.state = AsyncCommand(command: v.args, interval: .infinity) }
            let ac = v.state as! AsyncCommand
            if !ac.hasRun { ac.output = Self.clean(runShell(v.args, timeout: 5) ?? ""); ac.hasRun = true }
            text(ac.output)

        // ---- files
        case "cat":
            text(Self.clean(readFile(expandedArgs(v)) ?? ""))
        case "catp":
            let content = Self.clean(readFile(expandedArgs(v)) ?? "")
            eval(TemplateParser.parse(content), &out)
        case "head", "tail":
            let t = tokens(v.args)
            guard let path = t.first, let content = readFile(path) else { return }
            let n = Int(t.dropFirst().first ?? "") ?? 10
            var lines = content.components(separatedBy: "\n")
            if lines.last == "" { lines.removeLast() }
            text((name == "head" ? Array(lines.prefix(n)) : Array(lines.suffix(n))).joined(separator: "\n"))
        case "lines":
            let c = readFile(v.args) ?? ""
            text(String(c.split(separator: "\n", omittingEmptySubsequences: false).count - (c.hasSuffix("\n") ? 1 : 0)))
        case "words":
            text(String((readFile(v.args) ?? "").split(whereSeparator: { $0.isWhitespace }).count))

        // ---- text helpers
        case "scroll":
            text(scroll(v))
        case "lowercase":
            text(expandedArgs(v).lowercased())
        case "uppercase":
            text(expandedArgs(v).uppercased())
        case "format_time":
            let t = tokens(v.args)
            text(formatTime(Double(t.first ?? "") ?? 0, t.dropFirst().joined(separator: " ")))
        case "curl":
            text(curl(v))
        case "lua", "lua_parse", "lua_bar", "lua_graph", "lua_gauge":
            break

        default:
            text("${\(name)\(v.args.isEmpty ? "" : " " + v.args)}")
        }
    }

    // MARK: Holidays

    private var holidayCache: [Int: [Holiday]] = [:]

    func holidays(year: Int) -> [Holiday] {
        if let h = holidayCache[year] { return h }
        let h = Holidays.list(countries: cfg.optionalString("calendar_holidays"),
                              file: cfg.optionalString("calendar_holidays_file"), year: year)
        holidayCache[year] = h
        return h
    }

    private var calendarLocale: Locale {
        cfg.optionalString("calendar_locale").map { Locale(identifier: $0) } ?? Locale.current
    }

    private var holidayLanguage: String { calendarLocale.languageCode ?? "en" }

    /// Next holiday strictly after today (or today's with `includeToday`).
    func nextHoliday(includeToday: Bool = false) -> (holiday: Holiday, date: Date, days: Int)? {
        let cal = Calendar.current
        let today = cal.startOfDay(for: Date())
        let year = cal.component(.year, from: today)
        var best: (Holiday, Date, Int)?
        for y in [year, year + 1] {
            for h in holidays(year: y) {
                guard let d = cal.date(from: DateComponents(year: y, month: h.month, day: h.day)) else { continue }
                let days = cal.dateComponents([.day], from: today, to: d).day ?? 0
                if days < 0 || (days == 0 && !includeToday) { continue }
                if best == nil || days < best!.2 || (days == best!.2 && !h.partial && best!.0.partial) { best = (h, d, days) }
            }
        }
        return best
    }

    // MARK: Calendar

    /// `${calendar [-t] [-l locale] [-w width]}`: the current month as a grid, today highlighted.
    /// Colours: calendar_header_color, calendar_weekend_color, calendar_today_color, calendar_today_background.
    private func calendar(_ args: String, _ out: inout [Elem]) {
        var t = tokens(args)
        var showTitle = false
        var localeID = cfg.optionalString("calendar_locale")
        var width: CGFloat?
        while !t.isEmpty {
            let a = t.removeFirst()
            if a == "-t" { showTitle = true }
            else if a == "-l", !t.isEmpty { localeID = t.removeFirst() }
            else if a == "-w", !t.isEmpty { width = CGFloat(Double(t.removeFirst()) ?? 0) }
        }
        let locale = localeID.map { Locale(identifier: $0) } ?? Locale.current
        var cal = Calendar(identifier: .gregorian)
        cal.locale = locale
        if let fw = cfg.optionalString("calendar_first_weekday").flatMap(Int.init) { cal.firstWeekday = fw }

        if width == nil || width! <= 0 {
            let total = cfg.double("maximum_width", cfg.double("minimum_width", 0))
            let pad = cfg.double("border_inner_margin", 3) + cfg.double("border_outer_margin", 1) +
                (cfg.bool("draw_borders", false) ? cfg.double("border_width", 1) : 0)
            width = total > 0 ? CGFloat(total - 2 * pad) : 210
        }
        let colW = width! / 7
        let header = cfg.optionalString("calendar_header_color").flatMap(parseColor)
        let weekend = cfg.optionalString("calendar_weekend_color").flatMap(parseColor)
        let todayFg = cfg.optionalString("calendar_today_color").flatMap(parseColor)
        let todayBg = cfg.optionalString("calendar_today_background").flatMap(parseColor) ?? NSColor(rgb: 0x7AA2F7)
        let holidayColor = cfg.optionalString("calendar_holiday_color").flatMap(parseColor) ?? NSColor(rgb: 0xF7768E)
        let partialColor = cfg.optionalString("calendar_partial_holiday_color").flatMap(parseColor) ?? NSColor(rgb: 0xE0AF68)

        let now = Date()
        let comps = cal.dateComponents([.year, .month, .day], from: now)
        guard let first = cal.date(from: DateComponents(year: comps.year, month: comps.month, day: 1)),
              let days = cal.range(of: .day, in: .month, for: first)?.count else { return }

        let fmt = DateFormatter()
        fmt.locale = locale
        if showTitle {
            let month = fmt.standaloneMonthSymbols[(comps.month ?? 1) - 1]
            emitText(month.prefix(1).uppercased() + month.dropFirst() + " \(comps.year ?? 0)", &out)
            out.append(.newline)
        }
        // Weekday header in the calendar's order.
        let symbols = fmt.shortStandaloneWeekdaySymbols ?? fmt.shortWeekdaySymbols ?? []
        out.append(.color(header))
        for col in 0..<7 {
            let wd = (cal.firstWeekday - 1 + col) % 7   // 0 = Sunday
            var sym = symbols.count == 7 ? symbols[wd] : "?"
            sym = String(sym.prefix(2)).replacingOccurrences(of: ".", with: "")
            sym = sym.prefix(1).uppercased() + sym.dropFirst()
            out.append(.cell(x: colW * CGFloat(col), width: colW))
            out.append(.text(sym))
        }
        out.append(.color(nil))

        var monthHolidays: [Int: Holiday] = [:]
        for h in holidays(year: comps.year ?? 2000) where h.month == comps.month { monthHolidays[h.day] = h }
        let firstWD = cal.component(.weekday, from: first)       // 1 = Sunday
        var col = (firstWD - cal.firstWeekday + 7) % 7
        let rowSpacing = CGFloat(cfg.double("calendar_row_spacing", 0))
        out.append(.newline)
        if rowSpacing != 0 { out.append(.voffset(rowSpacing)) }
        for day in 1...days {
            let wd = (cal.firstWeekday - 1 + col) % 7
            let isWeekend = wd == 0 || wd == 6
            out.append(.cell(x: colW * CGFloat(col), width: colW))
            if day == comps.day {
                out.append(.highlight(todayBg))
                out.append(.color(todayFg))
                out.append(.text(String(day)))
                out.append(.highlight(nil))
            } else if let h = monthHolidays[day] {
                out.append(.color(h.partial ? partialColor : holidayColor))
                out.append(.text(String(day)))
            } else {
                out.append(.color(isWeekend ? weekend : nil))
                out.append(.text(String(day)))
            }
            col += 1
            if col == 7 && day < days {
                col = 0
                out.append(.newline)
                if rowSpacing != 0 { out.append(.voffset(rowSpacing)) }
            }
        }
        out.append(.color(nil))
    }

    // MARK: Variable implementations
    // MARK: Variable implementations

    private func rssiToPercent(_ rssi: Int) -> Double {
        // -90 dBm → 0 %, -30 dBm → 100 %
        max(0, min(100, Double(rssi + 90) / 60 * 100))
    }

    /// Reference for a Claude usage percentage, in weighted tokens (see ClaudeUsage.Entry.weighted):
    /// claude_session_limit (or claude_block_limit), claude_day_limit, claude_week_limit from the config,
    /// otherwise the busiest session / day / week in the history.
    private func claudeLimit(_ which: String, _ st: ClaudeUsage.Stats) -> Double {
        let limit: Int
        let peak: Double
        switch which {
        case "today": limit = cfg.int("claude_day_limit", 0); peak = st.maxDayWeighted
        case "week": limit = cfg.int("claude_week_limit", 0); peak = st.maxWeekWeighted
        default: limit = cfg.int("claude_session_limit", cfg.int("claude_block_limit", 0)); peak = st.maxBlockWeighted
        }
        return limit > 0 ? Double(limit) : peak
    }

    private func claudeFraction(_ which: String, _ st: ClaudeUsage.Stats) -> Double {
        let used = which == "today" ? st.todayWeighted : which == "week" ? st.weekWeighted
                 : (st.active ? st.blockWeighted : 0)
        return used / max(claudeLimit(which, st), 1)
    }

    /// One sort per update and order, shared by every ${top …} on the page.
    private var topCache: [String: (gen: Int, list: [ProcessInfoEntry])] = [:]
    private func sortedProcesses(_ sort: String) -> [ProcessInfoEntry] {
        let gen = mon.procGeneration
        var procs = mon.processes()          // always called: it schedules the next refresh
        if let c = topCache[sort], c.gen == gen { return c.list }
        switch sort {
        case "top_mem": procs.sort { $0.rss > $1.rss }
        case "top_time": procs.sort { $0.cpuTime > $1.cpuTime }
        default: procs.sort { $0.cpu != $1.cpu ? $0.cpu > $1.cpu : $0.rss > $1.rss }
        }
        topCache[sort] = (gen, procs)
        return procs
    }

    private func top(_ args: String, sort: String) -> String {
        let t = tokens(args)
        guard t.count >= 2, let n = Int(t[1]), n >= 1 else { return "" }
        let field = t[0]
        let procs = sortedProcesses(sort)
        guard n <= procs.count else { return "" }
        let p = procs[n - 1]
        switch field {
        case "name":
            let name = String(p.name.prefix(topNameWidth))
            return name.padding(toLength: topNameWidth, withPad: " ", startingAt: 0)
        case "pid": return String(format: "%5d", p.pid)
        case "cpu": return String(format: "%6.2f", p.cpu)
        case "mem": return String(format: "%6.2f", p.mem)
        case "mem_res": return human(p.rss)
        case "mem_vsize": return human(p.vsz)
        case "time":
            let total = p.cpuTime
            return String(format: "%d:%05.2f", Int(total) / 60, total.truncatingRemainder(dividingBy: 60))
        case "uid": return String(p.uid)
        case "user": return p.user
        case "io_perc", "io_read", "io_write": return "0"
        default: return ""
        }
    }

    private func scroll(_ v: VarNode) -> String {
        // ${scroll (direction) length (step) (interval) text}
        var t = v.args.trimmingCharacters(in: .whitespaces)
        var direction = "left"
        for d in ["left", "right", "wait"] where t.hasPrefix(d + " ") {
            direction = d
            t = String(t.dropFirst(d.count)).trimmingCharacters(in: .whitespaces)
        }
        func takeInt() -> Int? {
            guard let sp = t.firstIndex(of: " "), let n = Int(t[..<sp]) else { return nil }
            t = String(t[sp...]).trimmingCharacters(in: .whitespaces)
            return n
        }
        let length = takeInt() ?? 20
        let step = takeInt() ?? 1
        if v.argNodes == nil { v.argNodes = TemplateParser.parse(t) }
        let content = plainText(v.argNodes!).replacingOccurrences(of: "\n", with: " ")
        let st: ScrollState
        if let s = v.state as? ScrollState { st = s } else { st = ScrollState(); v.state = st }
        let chars = Array(content)
        guard chars.count > length else { return content.padding(toLength: length, withPad: " ", startingAt: 0) }
        let loop = chars + Array("   ")
        var res = ""
        for i in 0..<length { res.append(loop[(st.position + i) % loop.count]) }
        guard st.lastUpdate != currentUpdate else { return res }
        st.lastUpdate = currentUpdate
        switch direction {
        case "right":
            st.position = (st.position - step + loop.count * 4) % loop.count
        case "wait":
            if st.position + length >= loop.count - 1 { st.position = 0 } else { st.position += step }
        default:
            st.position = (st.position + step) % loop.count
        }
        return res
    }

    private func formatTime(_ seconds: Double, _ fmt: String) -> String {
        var f = fmt.trimmingCharacters(in: .whitespaces)
        if f.hasPrefix("\""), f.hasSuffix("\""), f.count >= 2 { f = String(f.dropFirst().dropLast()) }
        if f.isEmpty { return duration(seconds, short: false) }
        let t = Int(seconds)
        return f.replacingOccurrences(of: "\\d", with: String(t / 86400))
            .replacingOccurrences(of: "\\h", with: String((t % 86400) / 3600))
            .replacingOccurrences(of: "\\m", with: String((t % 3600) / 60))
            .replacingOccurrences(of: "\\s", with: String(t % 60))
            .replacingOccurrences(of: "\\S", with: String(format: "%.3f", seconds.truncatingRemainder(dividingBy: 60)))
    }

    private func curl(_ v: VarNode) -> String {
        let t = tokens(v.args)
        guard let urlStr = t.first, let url = URL(string: urlStr) else { return "" }
        let interval = (Double(t.dropFirst().first ?? "") ?? 15) * 60
        let st: CurlState
        if let s = v.state as? CurlState { st = s } else { st = CurlState(); v.state = st }
        if !st.fetching && Date().timeIntervalSince(st.lastFetch) >= interval {
            st.fetching = true
            st.lastFetch = Date()
            URLSession.shared.dataTask(with: url) { data, _, _ in
                let s = data.map { String(decoding: $0, as: UTF8.self) } ?? ""
                DispatchQueue.main.async {
                    st.text = Self.clean(s)
                    st.fetching = false
                    self.onAsyncUpdate()
                }
            }.resume()
        }
        return st.text
    }

    private func imageSpec(_ args: String) -> ImageSpec {
        var t = tokens(args)
        var spec = ImageSpec(path: "", x: 0, y: 0)
        var pathParts: [String] = []
        while !t.isEmpty {
            let f = t.removeFirst()
            if f == "-p", let p = t.first {
                t.removeFirst()
                let xy = p.split(separator: ",").compactMap { Double($0) }
                if xy.count == 2 { spec.x = CGFloat(xy[0]); spec.y = CGFloat(xy[1]) }
            } else if f == "-s", let s = t.first {
                t.removeFirst()
                let wh = s.lowercased().split(separator: "x").compactMap { Double($0) }
                if wh.count == 2 { spec.width = CGFloat(wh[0]); spec.height = CGFloat(wh[1]) }
            } else if f == "-n" {
                continue
            } else if f == "-f" {
                if !t.isEmpty { t.removeFirst() }
            } else {
                pathParts.append(f)
            }
        }
        spec.path = (pathParts.joined(separator: " ") as NSString).expandingTildeInPath
        return spec
    }

    // MARK: Misc system info

    private lazy var cachedHostName: String = {
        var buf = [CChar](repeating: 0, count: 256)
        gethostname(&buf, buf.count)
        return String(cString: buf)
    }()

    private func hostName() -> String { cachedHostName }

    private lazy var unameInfo: (sysname: String, release: String, machine: String) = {
        var u = utsname()
        Darwin.uname(&u)
        func s<T>(_ v: T) -> String {
            withUnsafeBytes(of: v) { String(cString: $0.bindMemory(to: CChar.self).baseAddress!) }
        }
        return (s(u.sysname), s(u.release), s(u.machine))
    }()

    private func uname() -> (sysname: String, release: String, machine: String) { unameInfo }

    private func loggedInUsers() -> [String] {
        var names: [String] = []
        setutxent()
        while let e = getutxent() {
            if e.pointee.ut_type == USER_PROCESS {
                let n = withUnsafeBytes(of: e.pointee.ut_user) { String(cString: $0.bindMemory(to: CChar.self).baseAddress!) }
                if !names.contains(n) { names.append(n) }
            }
        }
        endutxent()
        return names
    }
}

func shellQuote(_ s: String) -> String {
    "'" + s.replacingOccurrences(of: "'", with: "'\\''") + "'"
}
