import Foundation

/// Claude Code token usage, computed from the local session logs (~/.claude/projects/**/*.jsonl).
/// No credentials and no network: the logs record the token usage of every response.
/// Rate-limit windows are 5 hours long; like ccusage, a window starts at the hour of its first message.
final class ClaudeUsage {
    static let shared = ClaudeUsage()

    struct Entry {
        let time: Date
        let input: Int
        let output: Int
        let cacheCreate: Int
        let cacheRead: Int
        let model: String
        var total: Int { input + output + cacheCreate + cacheRead }

        /// What the entry costs against the plan limits, in Opus input-token equivalents. Plan limits are
        /// spent roughly like API dollars: output costs 5× input, cache writes 1.25×, cache reads 0.1×,
        /// and Sonnet / Haiku cost 3/5 and 1/5 of Opus.
        var weighted: Double {
            let m = model.lowercased()
            let factor = m.contains("haiku") ? 0.2 : m.contains("sonnet") ? 0.6 : 1.0
            return (Double(input) + 5 * Double(output) + 1.25 * Double(cacheCreate) + 0.1 * Double(cacheRead)) * factor
        }
    }

    struct Stats {
        var blockStart: Date?
        var blockEnd: Date?
        var blockTokens = 0
        var blockOutput = 0
        var blockMessages = 0
        var maxBlockTokens = 0
        var todayTokens = 0
        var todayMessages = 0
        var weekTokens = 0
        var weekMessages = 0
        // The same in weighted units (see Entry.weighted): what the percentages and bars use.
        var blockWeighted = 0.0
        var todayWeighted = 0.0
        var weekWeighted = 0.0
        var maxBlockWeighted = 0.0
        var maxDayWeighted = 0.0
        var maxWeekWeighted = 0.0
        /// Current week: from the last weekly reset (claude_week_reset), else today plus the six days before.
        var weekStart: Date?
        var weekEnd: Date?
        var lastModel = ""
        var burnPerMinute = 0.0
        var active: Bool { blockEnd.map { $0 > Date() } ?? false }
    }

    static let window: TimeInterval = 5 * 3600
    /// How far back the logs are read: enough to find the busiest week of the last month.
    static let historyDays = 35

    private let queue = DispatchQueue(label: "macconky.claude-usage", qos: .utility)
    private let lock = NSLock()
    private var entries: [String: Entry] = [:]
    private var offsets: [String: UInt64] = [:]
    private var stats = Stats()
    private var lastScan = Date.distantPast
    private var scanning = false
    var onUpdate: (() -> Void)?
    /// Weekly limit reset: weekday (1 = Sunday … 7 = Saturday), hour, minute — local time.
    private var weekReset: (weekday: Int, hour: Int, minute: Int)?

    /// `spec` is like "Wed 04:00" (claude_week_reset); nil or unparsable means a rolling 7-day week.
    func configure(weekReset spec: String?) {
        var parsed: (Int, Int, Int)?
        if let spec {
            let parts = spec.lowercased().split(whereSeparator: { $0 == " " || $0 == "," })
            let days = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"]
            if parts.count >= 1, let wd = days.firstIndex(where: { parts[0].hasPrefix($0) }) {
                let hm = (parts.count > 1 ? parts[1] : "0:00").split(separator: ":").compactMap { Int($0) }
                parsed = (wd + 1, hm.first ?? 0, hm.count > 1 ? hm[1] : 0)
            }
        }
        lock.lock()
        let changed = parsed.map { "\($0)" } != weekReset.map { "\($0)" }
        weekReset = parsed
        if changed && lastScan != .distantPast {
            let all = Array(entries.values)
            stats = Self.compute(all, weekReset: parsed)
        }
        lock.unlock()
    }

    private lazy var roots: [String] = {
        let home = NSHomeDirectory()
        var dirs: [String] = []
        if let env = ProcessInfo.processInfo.environment["CLAUDE_CONFIG_DIR"] {
            dirs += env.split(separator: ",").map { "\($0)/projects" }
        }
        dirs += ["\(home)/.claude/projects", "\(home)/.config/claude/projects"]
        return dirs.filter { FileManager.default.fileExists(atPath: $0) }
    }()

    /// Current statistics; triggers a background rescan at most every 30 s.
    func current() -> Stats {
        lock.lock()
        let s = stats
        let due = !scanning && Date().timeIntervalSince(lastScan) > 30
        if due { scanning = true }
        let first = lastScan == .distantPast
        lock.unlock()
        if due {
            let done = DispatchSemaphore(value: 0)
            queue.async { [weak self] in
                self?.scan()
                done.signal()
                if !first { DispatchQueue.main.async { self?.onUpdate?() } }
            }
            if first, done.wait(timeout: .now() + 0.3) == .success {
                lock.lock(); defer { lock.unlock() }
                return stats
            }
            if first { DispatchQueue.main.asyncAfter(deadline: .now() + 3) { [weak self] in self?.onUpdate?() } }
        }
        return s
    }

    var available: Bool { !roots.isEmpty }

    /// Blocks until the first scan has finished (used by snapshot mode).
    func waitForFirstScan(timeout: TimeInterval) {
        guard available else { return }
        _ = current()
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            lock.lock(); let done = lastScan != .distantPast; lock.unlock()
            if done { return }
            RunLoop.main.run(until: Date().addingTimeInterval(0.05))
        }
    }

    // MARK: Scanning

    private static let iso: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return f
    }()
    private static let isoNoFrac = ISO8601DateFormatter()

    private func scan() {
        let horizon = Date().addingTimeInterval(-Double(Self.historyDays + 1) * 86400)
        var found: [String: Entry] = [:]
        for root in roots {
            guard let en = FileManager.default.enumerator(at: URL(fileURLWithPath: root),
                                                          includingPropertiesForKeys: [.contentModificationDateKey, .fileSizeKey],
                                                          options: [.skipsHiddenFiles]) else { continue }
            for case let url as URL in en where url.pathExtension == "jsonl" {
                let vals = try? url.resourceValues(forKeys: [.contentModificationDateKey, .fileSizeKey])
                if let m = vals?.contentModificationDate, m < horizon { continue }
                readNew(url, size: UInt64(vals?.fileSize ?? 0), into: &found)
            }
        }
        lock.lock()
        for (k, v) in found { entries[k] = v }
        entries = entries.filter { $0.value.time >= horizon }
        let all = Array(entries.values)
        lock.unlock()

        lock.lock(); let reset = weekReset; lock.unlock()
        let s = Self.compute(all, weekReset: reset)
        lock.lock()
        stats = s
        lastScan = Date()
        scanning = false
        lock.unlock()
    }

    private func readNew(_ url: URL, size: UInt64, into found: inout [String: Entry]) {
        let path = url.path
        var offset = offsets[path] ?? 0
        if size < offset { offset = 0 }           // file was rewritten
        guard size > offset, let fh = try? FileHandle(forReadingFrom: url) else { return }
        defer { try? fh.close() }
        try? fh.seek(toOffset: offset)
        guard let data = try? fh.readToEnd(), !data.isEmpty else { return }
        // Only consume complete lines; a partially written last line is read next time.
        guard let lastNL = data.lastIndex(of: 0x0A) else { return }
        let chunk = data[data.startIndex...lastNL]
        offsets[path] = offset + UInt64(chunk.count)
        let needle = Array("\"usage\"".utf8)
        for line in chunk.split(separator: 0x0A) {
            guard line.count > 50, line.firstRange(of: needle) != nil,
                  let obj = try? JSONSerialization.jsonObject(with: Data(line)) as? [String: Any],
                  let msg = obj["message"] as? [String: Any],
                  let usage = msg["usage"] as? [String: Any],
                  let ts = obj["timestamp"] as? String,
                  let time = Self.iso.date(from: ts) ?? Self.isoNoFrac.date(from: ts) else { continue }
            let model = msg["model"] as? String ?? ""
            if model == "<synthetic>" { continue }
            func n(_ k: String) -> Int { (usage[k] as? NSNumber)?.intValue ?? 0 }
            let key = "\(msg["id"] as? String ?? UUID().uuidString):\(obj["requestId"] as? String ?? "")"
            found[key] = Entry(time: time, input: n("input_tokens"), output: n("output_tokens"),
                               cacheCreate: n("cache_creation_input_tokens"), cacheRead: n("cache_read_input_tokens"),
                               model: model)
        }
    }

    // MARK: Aggregation

    static func compute(_ list: [Entry], now: Date = Date(),
                        weekReset: (weekday: Int, hour: Int, minute: Int)? = nil) -> Stats {
        var s = Stats()
        let sorted = list.sorted { $0.time < $1.time }

        // 5-hour sessions start at the first message after the previous one has expired.
        var blocks: [(start: Date, end: Date, tokens: Int, weighted: Double, output: Int, count: Int)] = []
        for e in sorted {
            if var b = blocks.last, e.time < b.end {
                b.tokens += e.total
                b.weighted += e.weighted
                b.output += e.output
                b.count += 1
                blocks[blocks.count - 1] = b
            } else {
                blocks.append((e.time, e.time.addingTimeInterval(window), e.total, e.weighted, e.output, 1))
            }
        }
        s.maxBlockTokens = blocks.map(\.tokens).max() ?? 0
        s.maxBlockWeighted = blocks.map(\.weighted).max() ?? 0
        if let b = blocks.last, b.end > now {
            s.blockStart = b.start
            s.blockEnd = b.end
            s.blockTokens = b.tokens
            s.blockWeighted = b.weighted
            s.blockOutput = b.output
            s.blockMessages = b.count
            let minutes = max(1, now.timeIntervalSince(b.start) / 60)
            s.burnPerMinute = Double(b.tokens) / minutes
        }

        let local = Calendar.current
        let startOfDay = local.startOfDay(for: now)
        if let r = weekReset,
           let start = local.nextDate(after: now, matching: DateComponents(hour: r.hour, minute: r.minute, weekday: r.weekday),
                                      matchingPolicy: .nextTime, direction: .backward) {
            s.weekStart = start
            s.weekEnd = local.date(byAdding: .day, value: 7, to: start)
        } else {
            s.weekStart = local.date(byAdding: .day, value: -6, to: startOfDay)
        }
        let weekStart = s.weekStart ?? startOfDay
        var perDay: [Int: Double] = [:]       // days before today (0 = today)
        var perWeek: [Int: Double] = [:]      // weeks before the current one (0 = current)
        for e in sorted {
            if e.time >= startOfDay { s.todayTokens += e.total; s.todayWeighted += e.weighted; s.todayMessages += 1 }
            if e.time >= weekStart { s.weekTokens += e.total; s.weekWeighted += e.weighted; s.weekMessages += 1 }
            let ago = local.dateComponents([.day], from: local.startOfDay(for: e.time), to: startOfDay).day ?? 0
            if ago >= 0 && ago <= historyDays { perDay[ago, default: 0] += e.weighted }
            if weekReset != nil, e.time < now {
                let w = Int(ceil(weekStart.timeIntervalSince(e.time) / (7 * 86400)))
                perWeek[w, default: 0] += e.weighted
            }
        }
        s.maxDayWeighted = perDay.values.max() ?? 0
        if weekReset != nil {
            s.maxWeekWeighted = perWeek.values.max() ?? 0
        } else {
            for end in 0...historyDays {
                s.maxWeekWeighted = max(s.maxWeekWeighted, (end..<(end + 7)).reduce(0) { $0 + (perDay[$1] ?? 0) })
            }
        }
        s.lastModel = sorted.last?.model ?? ""
        return s
    }

    /// "claude-opus-5-5" → "Opus 5.5"
    static func prettyModel(_ id: String) -> String {
        var parts = id.replacingOccurrences(of: "claude-", with: "").split(separator: "-").map(String.init)
        guard let family = parts.first else { return id }
        parts.removeFirst()
        let version = parts.prefix { $0.count <= 2 && Int($0) != nil }.joined(separator: ".")
        return family.prefix(1).uppercased() + family.dropFirst() + (version.isEmpty ? "" : " " + version)
    }

    static func formatTokens(_ n: Int) -> String {
        let v = Double(n)
        switch v {
        case 1_000_000_000...: return String(format: "%.1fB", v / 1e9)
        case 10_000_000...: return String(format: "%.0fM", v / 1e6)
        case 1_000_000...: return String(format: "%.1fM", v / 1e6)
        case 10_000...: return String(format: "%.0fK", v / 1e3)
        case 1_000...: return String(format: "%.1fK", v / 1e3)
        default: return String(n)
        }
    }
}
