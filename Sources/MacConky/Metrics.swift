import AppKit
import CoreWLAN
import CSensors
import Darwin
import Foundation
import IOKit
import IOKit.ps

// MARK: - sysctl helpers

func sysctlString(_ name: String) -> String? {
    var size = 0
    guard sysctlbyname(name, nil, &size, nil, 0) == 0, size > 0 else { return nil }
    var buf = [CChar](repeating: 0, count: size)
    guard sysctlbyname(name, &buf, &size, nil, 0) == 0 else { return nil }
    return String(cString: buf)
}

func sysctlInt(_ name: String) -> Int64? {
    var size = 0
    guard sysctlbyname(name, nil, &size, nil, 0) == 0 else { return nil }
    if size == 4 {
        var v: Int32 = 0
        guard sysctlbyname(name, &v, &size, nil, 0) == 0 else { return nil }
        return Int64(v)
    }
    var v: Int64 = 0
    size = 8
    guard sysctlbyname(name, &v, &size, nil, 0) == 0 else { return nil }
    return v
}

// MARK: - Data types

struct MemoryInfo {
    var total: Double = 0
    var used: Double = 0
    var free: Double = 0
    var easyFree: Double = 0
    var cached: Double = 0
    var wired: Double = 0
    var compressed: Double = 0
    var app: Double = 0
    var active: Double = 0
    var inactive: Double = 0
    var swapTotal: Double = 0
    var swapUsed: Double = 0
    var swapFree: Double { swapTotal - swapUsed }
    var percent: Double { total > 0 ? used / total * 100 : 0 }
    var swapPercent: Double { swapTotal > 0 ? swapUsed / swapTotal * 100 : 0 }
}

struct NetInterface {
    var name: String
    var rxTotal: Double = 0
    var txTotal: Double = 0
    var rxSpeed: Double = 0
    var txSpeed: Double = 0
    var up = false
    var running = false
    var ipv4: [String] = []
    var ipv6: [String] = []
}

struct DiskIO {
    var read: Double = 0
    var write: Double = 0
    var readSpeed: Double = 0
    var writeSpeed: Double = 0
}

struct BatteryInfo {
    var present = false
    var percent: Double = 0
    var charging = false
    var charged = false
    var onAC = true
    var minutesToEmpty: Int = -1
    var minutesToFull: Int = -1
    var name = "BAT0"
}

struct VolumeInfo {
    var path: String
    var name: String
    var kind: String      // internal, external, network, image
    var size: Double
    var free: Double      // Finder's "available" (includes purgeable space)
    var type: String
    var used: Double { max(0, size - free) }
    var usedPercent: Double { size > 0 ? used / size * 100 : 0 }
}

struct ProcessInfoEntry {
    var pid: Int32
    var uid: UInt32
    var user: String
    var name: String
    var cpu: Double       // percent
    var mem: Double       // percent of physical memory
    var rss: Double       // bytes
    var vsz: Double       // bytes
    var cpuTime: Double   // seconds
    var state: String
}

// MARK: - SystemMonitor

/// Collects system statistics. Every getter is lazy: a subsystem is sampled at most once per tick,
/// and only when the template actually uses it.
final class SystemMonitor {
    static let shared = SystemMonitor()

    private(set) var tick = 0
    var cpuAvgSamples = 2
    var netAvgSamples = 2
    var diskioAvgSamples = 2
    var topCpuSeparate = false

    let pageSize: Double = {
        var ps: vm_size_t = 0
        host_page_size(mach_host_self(), &ps)
        return Double(ps)
    }()

    let physicalMemory = Double(ProcessInfo.processInfo.physicalMemory)
    let cpuCount = ProcessInfo.processInfo.activeProcessorCount

    func nextTick() { tick += 1 }

    // MARK: CPU

    private var prevTicks: [[UInt64]] = []
    private var cpuHistory: [[Double]] = []
    private var cpuTick = -1
    private var cpuCache: [Double] = []

    /// Index 0 is the total, 1…n are individual cores (like conky's cpu0, cpu1…).
    func cpuUsage() -> [Double] {
        if cpuTick == tick { return cpuCache }
        cpuTick = tick
        var numCPU: natural_t = 0
        var info: processor_info_array_t?
        var numInfo: mach_msg_type_number_t = 0
        guard host_processor_info(mach_host_self(), PROCESSOR_CPU_LOAD_INFO, &numCPU, &info, &numInfo) == KERN_SUCCESS,
              let info else { return cpuCache }
        defer {
            vm_deallocate(mach_task_self_, vm_address_t(bitPattern: info),
                          vm_size_t(Int(numInfo) * MemoryLayout<integer_t>.stride))
        }
        var current: [[UInt64]] = []
        for i in 0..<Int(numCPU) {
            let base = Int(CPU_STATE_MAX) * i
            let user = UInt64(UInt32(bitPattern: info[base + Int(CPU_STATE_USER)]))
            let sys = UInt64(UInt32(bitPattern: info[base + Int(CPU_STATE_SYSTEM)]))
            let idle = UInt64(UInt32(bitPattern: info[base + Int(CPU_STATE_IDLE)]))
            let nice = UInt64(UInt32(bitPattern: info[base + Int(CPU_STATE_NICE)]))
            current.append([user, sys, idle, nice])
        }
        var usage = [Double](repeating: 0, count: Int(numCPU) + 1)
        if prevTicks.count == current.count {
            var totalBusy = 0.0, totalAll = 0.0
            for i in 0..<current.count {
                let d = (0..<4).map { Double(current[i][$0] &- prevTicks[i][$0]) }
                let busy = d[0] + d[1] + d[3]
                let all = busy + d[2]
                usage[i + 1] = all > 0 ? busy / all * 100 : 0
                totalBusy += busy
                totalAll += all
            }
            usage[0] = totalAll > 0 ? totalBusy / totalAll * 100 : 0
        }
        prevTicks = current
        cpuHistory.append(usage)
        if cpuHistory.count > max(1, cpuAvgSamples) { cpuHistory.removeFirst(cpuHistory.count - max(1, cpuAvgSamples)) }
        var avg = [Double](repeating: 0, count: usage.count)
        for h in cpuHistory where h.count == avg.count {
            for i in 0..<avg.count { avg[i] += h[i] / Double(cpuHistory.count) }
        }
        cpuCache = avg
        return avg
    }

    lazy var cpuModel: String = sysctlString("machdep.cpu.brand_string") ?? sysctlString("hw.model") ?? "Unknown CPU"

    /// CPU frequency in MHz. Intel: hw.cpufrequency. Apple Silicon has no unprivileged current-frequency
    /// counter, so this is the performance cluster's maximum frequency from the power manager's DVFS table.
    func cpuFrequencyMHz() -> Double? {
        if let hz = sysctlInt("hw.cpufrequency"), hz > 0 { return Double(hz) / 1_000_000 }
        return appleSiliconMaxMHz
    }

    lazy var appleSiliconMaxMHz: Double? = {
        let svc = IOServiceGetMatchingService(kIOMainPortDefault, IOServiceNameMatching("pmgr"))
        guard svc != 0 else { return nil }
        defer { IOObjectRelease(svc) }
        var best: Double?
        for key in ["voltage-states5-sram", "voltage-states1-sram"] {
            guard let data = IORegistryEntryCreateCFProperty(svc, key as CFString, kCFAllocatorDefault, 0)?
                .takeRetainedValue() as? Data, data.count >= 8 else { continue }
            let words = data.withUnsafeBytes { raw in
                (0..<(data.count / 4)).map { raw.loadUnaligned(fromByteOffset: $0 * 4, as: UInt32.self) }
            }
            let freqs = stride(from: 0, to: words.count, by: 2).map { Double(words[$0]) }
            guard let maxF = freqs.max(), maxF > 0 else { continue }
            // Older chips store Hz, M4 and newer store kHz.
            let mhz = maxF > 100_000_000 ? maxF / 1_000_000 : maxF / 1000
            best = max(best ?? 0, mhz)
        }
        return best
    }()

    // MARK: Memory

    private var memTick = -1
    private var memCache = MemoryInfo()

    func memory() -> MemoryInfo {
        if memTick == tick { return memCache }
        memTick = tick
        var m = MemoryInfo()
        m.total = physicalMemory
        var stats = vm_statistics64()
        var count = mach_msg_type_number_t(MemoryLayout<vm_statistics64>.size / MemoryLayout<integer_t>.size)
        let kr = withUnsafeMutablePointer(to: &stats) {
            $0.withMemoryRebound(to: integer_t.self, capacity: Int(count)) {
                host_statistics64(mach_host_self(), HOST_VM_INFO64, $0, &count)
            }
        }
        if kr == KERN_SUCCESS {
            let ps = pageSize
            m.wired = Double(stats.wire_count) * ps
            m.compressed = Double(stats.compressor_page_count) * ps
            m.app = Double(Int64(stats.internal_page_count) - Int64(stats.purgeable_count)) * ps
            m.cached = Double(UInt64(stats.external_page_count) + UInt64(stats.purgeable_count)) * ps
            m.active = Double(stats.active_count) * ps
            m.inactive = Double(stats.inactive_count) * ps
            m.used = m.app + m.wired + m.compressed
            m.free = Double(UInt64(stats.free_count) + UInt64(stats.speculative_count)) * ps
            m.easyFree = max(0, m.total - m.used)
        }
        var swap = xsw_usage()
        var size = MemoryLayout<xsw_usage>.size
        if sysctlbyname("vm.swapusage", &swap, &size, nil, 0) == 0 {
            m.swapTotal = Double(swap.xsu_total)
            m.swapUsed = Double(swap.xsu_used)
        }
        memCache = m
        return m
    }

    // MARK: Load / uptime / processes count

    func loadAverage() -> [Double] {
        var l = [Double](repeating: 0, count: 3)
        getloadavg(&l, 3)
        return l
    }

    func uptimeSeconds() -> Double {
        var tv = timeval()
        var size = MemoryLayout<timeval>.size
        var mib: [Int32] = [CTL_KERN, KERN_BOOTTIME]
        guard sysctl(&mib, 2, &tv, &size, nil, 0) == 0 else { return ProcessInfo.processInfo.systemUptime }
        return Date().timeIntervalSince1970 - Double(tv.tv_sec) - Double(tv.tv_usec) / 1e6
    }

    func taskAndThreadCount() -> (tasks: Int, threads: Int)? {
        var pset: processor_set_name_t = 0
        guard processor_set_default(mach_host_self(), &pset) == KERN_SUCCESS else { return nil }
        var info = processor_set_load_info()
        var count = mach_msg_type_number_t(MemoryLayout<processor_set_load_info>.size / MemoryLayout<integer_t>.size)
        let kr = withUnsafeMutablePointer(to: &info) {
            $0.withMemoryRebound(to: integer_t.self, capacity: Int(count)) {
                processor_set_statistics(pset, PROCESSOR_SET_LOAD_INFO, $0, &count)
            }
        }
        guard kr == KERN_SUCCESS else { return nil }
        return (Int(info.task_count), Int(info.thread_count))
    }

    func processCount() -> Int {
        if let t = taskAndThreadCount() { return t.tasks }
        return Int(proc_listallpids(nil, 0))
    }

    // MARK: Processes (top)

    private let procLock = NSLock()
    private var procList: [ProcessInfoEntry] = []
    private var procPrevTimes: [Int32: Double] = [:]
    private var procPrevSample: Date?
    private var procRefreshing = false
    private var procLastRequest = Date.distantPast
    private var userNames: [UInt32: String] = [:]
    var onAsyncUpdate: (() -> Void)?

    /// Returns the most recent process table. Refreshes asynchronously through `/bin/ps`
    /// (setuid root, so it can see every process, unlike proc_pidinfo).
    /// Bumped every time a new process list arrives.
    private var procGen = 0
    var procGeneration: Int { procLock.lock(); defer { procLock.unlock() }; return procGen }

    func processes() -> [ProcessInfoEntry] {
        procLock.lock()
        let list = procList
        let refreshing = procRefreshing
        procLock.unlock()
        let now = Date()
        if !refreshing && now.timeIntervalSince(procLastRequest) > 1.9 {
            procLastRequest = now
            procLock.lock(); procRefreshing = true; procLock.unlock()
            DispatchQueue.global(qos: .utility).async { [weak self] in self?.refreshProcesses() }
        }
        return list
    }

    private func userName(_ uid: UInt32) -> String {
        if let n = userNames[uid] { return n }
        var name = String(uid)
        if let pw = getpwuid(uid) { name = String(cString: pw.pointee.pw_name) }
        userNames[uid] = name
        return name
    }

    private static func parseCpuTime(_ s: Substring) -> Double {
        var days = 0.0
        var rest = s
        if let dash = s.firstIndex(of: "-") {
            days = Double(s[s.startIndex..<dash]) ?? 0
            rest = s[s.index(after: dash)...]
        }
        var total = 0.0
        for part in rest.split(separator: ":") { total = total * 60 + (Double(part) ?? 0) }
        return days * 86400 + total
    }

    private func refreshProcesses() {
        let out = runShell("/bin/ps -axo pid=,uid=,rss=,vsz=,time=,state=,comm=", timeout: 5) ?? ""
        let now = Date()
        procLock.lock()
        let prevTimes = procPrevTimes
        let prevSample = procPrevSample
        procLock.unlock()
        let dt = prevSample.map { now.timeIntervalSince($0) } ?? 0
        var list: [ProcessInfoEntry] = []
        var times: [Int32: Double] = [:]
        let mem = physicalMemory
        for line in out.split(separator: "\n") {
            let f = line.split(separator: " ", maxSplits: 6, omittingEmptySubsequences: true)
            guard f.count == 7, let pid = Int32(f[0]), let uid = UInt32(f[1]) else { continue }
            let rss = (Double(f[2]) ?? 0) * 1024
            let vsz = (Double(f[3]) ?? 0) * 1024
            let t = Self.parseCpuTime(f[4])
            times[pid] = t
            var cpu = 0.0
            if dt > 0, let pt = prevTimes[pid] { cpu = max(0, (t - pt) / dt * 100) }
            if !topCpuSeparate { cpu /= Double(cpuCount) }
            let comm = String(f[6])
            let name = (comm as NSString).lastPathComponent
            list.append(ProcessInfoEntry(pid: pid, uid: uid, user: userName(uid), name: name, cpu: cpu,
                                         mem: rss / mem * 100, rss: rss, vsz: vsz, cpuTime: t, state: String(f[5])))
        }
        procLock.lock()
        procList = list
        procGen += 1
        procPrevTimes = times
        procPrevSample = now
        procRefreshing = false
        procLock.unlock()
        if prevSample == nil {
            // First sample has no CPU deltas yet: take a second one shortly.
            DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + 0.5) { [weak self] in
                self?.procLock.lock(); self?.procRefreshing = true; self?.procLock.unlock()
                self?.refreshProcesses()
            }
        }
        DispatchQueue.main.async { [weak self] in self?.onAsyncUpdate?() }
    }

    // MARK: Network

    private var netTick = -1
    /// if_indextoname() runs a sysctl per call: cache index → name, refreshed every 30 s.
    private var ifNames: [UInt16: String] = [:]
    private var ifNamesTime = Date.distantPast
    private func ifName(_ index: UInt16) -> String? {
        if Date().timeIntervalSince(ifNamesTime) > 30 { ifNames.removeAll(); ifNamesTime = Date() }
        if let n = ifNames[index] { return n }
        var buf = [CChar](repeating: 0, count: Int(IF_NAMESIZE) + 1)
        guard if_indextoname(UInt32(index), &buf) != nil else { return nil }
        let n = String(cString: buf)
        ifNames[index] = n
        return n
    }
    private var netCache: [String: NetInterface] = [:]
    private var netPrev: [String: (rx: Double, tx: Double)] = [:]
    private var netPrevTime: Date?
    private var netSpeedHistory: [String: [(Double, Double)]] = [:]

    func interfaces() -> [String: NetInterface] {
        if netTick == tick { return netCache }
        netTick = tick
        var result: [String: NetInterface] = [:]

        // Byte counters (64-bit) via NET_RT_IFLIST2.
        var mib: [Int32] = [CTL_NET, PF_ROUTE, 0, 0, NET_RT_IFLIST2, 0]
        var len = 0
        if sysctl(&mib, 6, nil, &len, nil, 0) == 0, len > 0 {
            var buf = [UInt8](repeating: 0, count: len)
            if sysctl(&mib, 6, &buf, &len, nil, 0) == 0 {
                buf.withUnsafeBytes { raw in
                    var off = 0
                    while off + MemoryLayout<if_msghdr>.size <= len {
                        let hdr = raw.loadUnaligned(fromByteOffset: off, as: if_msghdr.self)
                        if hdr.ifm_msglen == 0 { break }
                        if Int32(hdr.ifm_type) == RTM_IFINFO2, off + MemoryLayout<if_msghdr2>.size <= len {
                            let m = raw.loadUnaligned(fromByteOffset: off, as: if_msghdr2.self)
                            if let name = self.ifName(m.ifm_index) {
                                var ni = NetInterface(name: name)
                                ni.rxTotal = Double(m.ifm_data.ifi_ibytes)
                                ni.txTotal = Double(m.ifm_data.ifi_obytes)
                                ni.up = (m.ifm_flags & IFF_UP) != 0
                                ni.running = (m.ifm_flags & IFF_RUNNING) != 0
                                result[name] = ni
                            }
                        }
                        off += Int(hdr.ifm_msglen)
                    }
                }
            }
        }

        // Addresses.
        var ifap: UnsafeMutablePointer<ifaddrs>?
        if getifaddrs(&ifap) == 0, let first = ifap {
            var p: UnsafeMutablePointer<ifaddrs>? = first
            while let cur = p {
                defer { p = cur.pointee.ifa_next }
                guard let sa = cur.pointee.ifa_addr else { continue }
                let name = String(cString: cur.pointee.ifa_name)
                let family = Int32(sa.pointee.sa_family)
                guard family == AF_INET || family == AF_INET6 else { continue }
                var host = [CChar](repeating: 0, count: Int(NI_MAXHOST))
                let saLen = socklen_t(sa.pointee.sa_len)
                if getnameinfo(sa, saLen, &host, socklen_t(host.count), nil, 0, NI_NUMERICHOST) == 0 {
                    var addr = String(cString: host)
                    if let pct = addr.firstIndex(of: "%") { addr = String(addr[..<pct]) }
                    if result[name] == nil { result[name] = NetInterface(name: name) }
                    if family == AF_INET { result[name]!.ipv4.append(addr) } else { result[name]!.ipv6.append(addr) }
                }
            }
            freeifaddrs(first)
        }

        // Speeds.
        let now = Date()
        if let pt = netPrevTime {
            let dt = max(0.001, now.timeIntervalSince(pt))
            for (name, ni) in result {
                guard let prev = netPrev[name] else { continue }
                let rx = max(0, ni.rxTotal - prev.rx) / dt
                let tx = max(0, ni.txTotal - prev.tx) / dt
                var h = netSpeedHistory[name] ?? []
                h.append((rx, tx))
                if h.count > max(1, netAvgSamples) { h.removeFirst(h.count - max(1, netAvgSamples)) }
                netSpeedHistory[name] = h
                result[name]!.rxSpeed = h.map { $0.0 }.reduce(0, +) / Double(h.count)
                result[name]!.txSpeed = h.map { $0.1 }.reduce(0, +) / Double(h.count)
            }
        }
        netPrev = result.mapValues { ($0.rxTotal, $0.txTotal) }
        netPrevTime = now
        netCache = result
        return result
    }

    /// Picks a sensible default interface (the one carrying the default route, else en0).
    func defaultInterface() -> String {
        if let gw = gateway(), !gw.iface.isEmpty { return gw.iface }
        return "en0"
    }

    // MARK: Gateway

    private var gwCache: (ip: String, iface: String)?
    private var gwTime = Date.distantPast
    private var gwRefreshing = false

    func gateway() -> (ip: String, iface: String)? {
        if Date().timeIntervalSince(gwTime) > 30 && !gwRefreshing {
            gwRefreshing = true
            DispatchQueue.global(qos: .utility).async {
                let out = runShell("/sbin/route -n get default", timeout: 3) ?? ""
                var ip = "", iface = ""
                for line in out.split(separator: "\n") {
                    let parts = line.split(separator: ":", maxSplits: 1).map { $0.trimmingCharacters(in: .whitespaces) }
                    guard parts.count == 2 else { continue }
                    if parts[0] == "gateway" { ip = parts[1] }
                    if parts[0] == "interface" { iface = parts[1] }
                }
                DispatchQueue.main.async {
                    self.gwCache = ip.isEmpty && iface.isEmpty ? nil : (ip, iface)
                    self.gwTime = Date()
                    self.gwRefreshing = false
                }
            }
        }
        return gwCache
    }

    // MARK: Wireless

    func wifi(_ iface: String) -> CWInterface? {
        CWWiFiClient.shared().interface(withName: iface) ?? CWWiFiClient.shared().interface()
    }

    /// RSSI and transmit rate go through an XPC round trip to the Wi-Fi daemon: cache them for 3 s.
    private var wifiLinkCache: [String: (time: Date, rssi: Int, rate: Double)] = [:]
    func wifiLink(_ iface: String) -> (rssi: Int, rate: Double) {
        if let c = wifiLinkCache[iface], Date().timeIntervalSince(c.time) < 3 { return (c.rssi, c.rate) }
        let w = wifi(iface)
        let v = (rssi: w?.rssiValue() ?? 0, rate: w?.transmitRate() ?? 0)
        wifiLinkCache[iface] = (Date(), v.rssi, v.rate)
        return v
    }

    // MARK: Disk I/O

    private var dioTick = -1
    private var dioCache: [String: DiskIO] = [:]
    private var dioPrev: [String: (Double, Double)] = [:]
    private var dioPrevTime: Date?
    private var dioHistory: [String: [(Double, Double)]] = [:]

    /// Key "" is the sum over all physical disks; other keys are BSD names (disk0…).
    func diskIO() -> [String: DiskIO] {
        if dioTick == tick { return dioCache }
        dioTick = tick
        var result: [String: DiskIO] = [:]
        var iter: io_iterator_t = 0
        guard IOServiceGetMatchingServices(kIOMainPortDefault, IOServiceMatching("IOBlockStorageDriver"), &iter) == KERN_SUCCESS else {
            return dioCache
        }
        var total = DiskIO()
        while true {
            let svc = IOIteratorNext(iter)
            if svc == 0 { break }
            defer { IOObjectRelease(svc) }
            var props: Unmanaged<CFMutableDictionary>?
            guard IORegistryEntryCreateCFProperties(svc, &props, kCFAllocatorDefault, 0) == KERN_SUCCESS,
                  let dict = props?.takeRetainedValue() as? [String: Any],
                  let stats = dict["Statistics"] as? [String: Any] else { continue }
            let r = (stats["Bytes (Read)"] as? NSNumber)?.doubleValue ?? 0
            let w = (stats["Bytes (Write)"] as? NSNumber)?.doubleValue ?? 0
            var name = "disk?"
            var child: io_registry_entry_t = 0
            if IORegistryEntryGetChildEntry(svc, kIOServicePlane, &child) == KERN_SUCCESS {
                if let bsd = IORegistryEntryCreateCFProperty(child, "BSD Name" as CFString, kCFAllocatorDefault, 0)?
                    .takeRetainedValue() as? String {
                    name = bsd
                }
                IOObjectRelease(child)
            }
            result[name] = DiskIO(read: r, write: w)
            total.read += r
            total.write += w
        }
        IOObjectRelease(iter)
        result[""] = total
        let now = Date()
        if let pt = dioPrevTime {
            let dt = max(0.001, now.timeIntervalSince(pt))
            for (k, v) in result {
                guard let p = dioPrev[k] else { continue }
                var h = dioHistory[k] ?? []
                h.append((max(0, v.read - p.0) / dt, max(0, v.write - p.1) / dt))
                if h.count > max(1, diskioAvgSamples) { h.removeFirst(h.count - max(1, diskioAvgSamples)) }
                dioHistory[k] = h
                result[k]!.readSpeed = h.map { $0.0 }.reduce(0, +) / Double(h.count)
                result[k]!.writeSpeed = h.map { $0.1 }.reduce(0, +) / Double(h.count)
            }
        }
        dioPrev = result.mapValues { ($0.read, $0.write) }
        dioPrevTime = now
        dioCache = result
        return result
    }

    // MARK: Battery

    private var batTick = -1
    private var batCache = BatteryInfo()

    func battery() -> BatteryInfo {
        if batTick == tick { return batCache }
        batTick = tick
        var b = BatteryInfo()
        guard let info = IOPSCopyPowerSourcesInfo()?.takeRetainedValue(),
              let list = IOPSCopyPowerSourcesList(info)?.takeRetainedValue() as? [CFTypeRef] else {
            batCache = b
            return b
        }
        for ps in list {
            guard let d = IOPSGetPowerSourceDescription(info, ps)?.takeUnretainedValue() as? [String: Any] else { continue }
            guard (d[kIOPSTypeKey] as? String) == kIOPSInternalBatteryType else { continue }
            b.present = true
            let cur = (d[kIOPSCurrentCapacityKey] as? NSNumber)?.doubleValue ?? 0
            let maxC = (d[kIOPSMaxCapacityKey] as? NSNumber)?.doubleValue ?? 100
            b.percent = maxC > 0 ? cur / maxC * 100 : 0
            b.charging = (d[kIOPSIsChargingKey] as? Bool) ?? false
            b.charged = (d[kIOPSIsChargedKey] as? Bool) ?? false
            b.onAC = (d[kIOPSPowerSourceStateKey] as? String) == kIOPSACPowerValue
            b.minutesToEmpty = (d[kIOPSTimeToEmptyKey] as? NSNumber)?.intValue ?? -1
            b.minutesToFull = (d[kIOPSTimeToFullChargeKey] as? NSNumber)?.intValue ?? -1
            if let n = d[kIOPSNameKey] as? String { b.name = n }
            break
        }
        batCache = b
        return b
    }

    // MARK: Battery health

    struct BatteryHealth {
        var cycles = 0
        var designCycles = 0
        var designCapacity = 0     // mAh
        var maxCapacity = 0        // mAh, current full-charge capacity
        var condition = "Normal"
        var temperature: Double?
        var healthPercent: Double { designCapacity > 0 ? min(100, Double(maxCapacity) / Double(designCapacity) * 100) : 0 }
    }

    private var bhCache: (time: Date, value: BatteryHealth?)?

    func batteryHealth() -> BatteryHealth? {
        if let c = bhCache, Date().timeIntervalSince(c.time) < 60 { return c.value }
        var h: BatteryHealth?
        let svc = IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching("AppleSmartBattery"))
        if svc != 0 {
            var props: Unmanaged<CFMutableDictionary>?
            if IORegistryEntryCreateCFProperties(svc, &props, kCFAllocatorDefault, 0) == KERN_SUCCESS,
               let d = props?.takeRetainedValue() as? [String: Any] {
                let data = d["BatteryData"] as? [String: Any] ?? [:]
                func int(_ keys: [String], _ dicts: [[String: Any]]) -> Int? {
                    for dict in dicts { for k in keys { if let n = dict[k] as? NSNumber { return n.intValue } } }
                    return nil
                }
                var b = BatteryHealth()
                b.cycles = int(["CycleCount"], [d, data]) ?? 0
                b.designCycles = int(["DesignCycleCount9C", "DesignCycleCount"], [d, data]) ?? 1000
                b.designCapacity = int(["DesignCapacity"], [d, data]) ?? 0
                b.maxCapacity = int(["NominalChargeCapacity", "AppleRawMaxCapacity"], [data, d]) ?? 0
                if b.maxCapacity == 0, let mc = int(["MaxCapacity"], [d]), mc > 100 { b.maxCapacity = mc }
                if let t = int(["Temperature", "VirtualTemperature"], [d, data]), t > 0 { b.temperature = Double(t) / 100 }
                if (d["PermanentFailureStatus"] as? NSNumber)?.intValue ?? 0 != 0 { b.condition = "Service Recommended" }
                h = b
            }
            IOObjectRelease(svc)
        }
        // The power-source API carries Apple's own verdict ("Check Battery", …).
        if h != nil, let info = IOPSCopyPowerSourcesInfo()?.takeRetainedValue(),
           let list = IOPSCopyPowerSourcesList(info)?.takeRetainedValue() as? [CFTypeRef] {
            for ps in list {
                guard let d = IOPSGetPowerSourceDescription(info, ps)?.takeUnretainedValue() as? [String: Any],
                      (d[kIOPSTypeKey] as? String) == kIOPSInternalBatteryType else { continue }
                if let cond = d["BatteryHealthCondition"] as? String, !cond.isEmpty {
                    h!.condition = cond == "Check Battery" ? "Service Recommended" : cond
                }
            }
        }
        bhCache = (Date(), h)
        return h
    }

    // MARK: SSD health (NVMe SMART)

    private var ssdCache: [Int: (time: Date, value: MCSSDHealth?)] = [:]

    func ssdHealth(_ index: Int = 0) -> MCSSDHealth? {
        if let c = ssdCache[index], Date().timeIntervalSince(c.time) < 60 { return c.value }
        var h = MCSSDHealth()
        let v: MCSSDHealth? = mc_ssd_health(Int32(index), &h) != 0 ? h : nil
        ssdCache[index] = (Date(), v)
        return v
    }

    // MARK: GPU

    private var gpuTick = -1
    private var gpuCache: (util: Double, memUsed: Double)?

    func gpu() -> (util: Double, memUsed: Double)? {
        if gpuTick == tick { return gpuCache }
        gpuTick = tick
        var iter: io_iterator_t = 0
        guard IOServiceGetMatchingServices(kIOMainPortDefault, IOServiceMatching("IOAccelerator"), &iter) == KERN_SUCCESS else {
            return nil
        }
        var best: (Double, Double)?
        while true {
            let svc = IOIteratorNext(iter)
            if svc == 0 { break }
            defer { IOObjectRelease(svc) }
            guard let stats = IORegistryEntryCreateCFProperty(svc, "PerformanceStatistics" as CFString, kCFAllocatorDefault, 0)?
                .takeRetainedValue() as? [String: Any] else { continue }
            let util = (stats["Device Utilization %"] as? NSNumber ?? stats["GPU Activity(%)"] as? NSNumber)?.doubleValue
            let mem = (stats["In use system memory"] as? NSNumber ?? stats["vramUsedBytes"] as? NSNumber)?.doubleValue ?? 0
            if let util { best = (max(util, best?.0 ?? 0), mem) }
        }
        IOObjectRelease(iter)
        gpuCache = best
        return best
    }

    // MARK: Sensors

    private var tempTick = -1

    func temperatures() -> [(name: String, value: Double)] {
        if tempTick != tick {
            tempTick = tick
            mc_temps_refresh()
        }
        return (0..<Int(mc_temp_count())).map { (String(cString: mc_temp_name(Int32($0))), mc_temp_value(Int32($0))) }
    }

    // SMC temperature groups (Apple Silicon): Tp* = performance cores, Te* = efficiency cores, Tg* = GPU.
    // Only the keys of the requested groups are read, at most every 3 s (temperatures change slowly,
    // and each SMC read is two kernel calls).
    private var smcGroupValues: [String: (time: Date, values: [Double])] = [:]

    private func smcGroup(_ prefixes: [String]) -> [Double] {
        if smcKeysCache == nil { _ = smcTemperatureKeys() }
        var out: [Double] = []
        for p in prefixes {
            if let c = smcGroupValues[p], Date().timeIntervalSince(c.time) < 5 { out += c.values; continue }
            let vals = (smcKeysCache ?? []).filter { $0.hasPrefix(p) }.compactMap { smcValueTemp($0) }
            smcGroupValues[p] = (Date(), vals)
            out += vals
        }
        return out
    }

    /// CPU temperature: average (or hottest) of the core sensors; falls back to HID die sensors and Intel SMC keys.
    func cpuTemperature(max useMax: Bool = false) -> Double? {
        let cores = smcGroup(["Tp", "Te"])
        if !cores.isEmpty { return useMax ? cores.max() : cores.reduce(0, +) / Double(cores.count) }
        for key in ["TC0P", "TC0D", "TC0E", "TC0F"] {
            if let v = smcValueTemp(key) { return v }
        }
        let temps = temperatures()
        for pat in ["tdie", "pacc", "eacc", "cpu", "soc"] {
            let vals = temps.filter { $0.name.lowercased().contains(pat) }.map { $0.value }
            if !vals.isEmpty { return useMax ? vals.max() : vals.reduce(0, +) / Double(vals.count) }
        }
        return temps.map { $0.value }.max()
    }

    /// GPU temperature: Apple Silicon Tg* sensors, Intel TG0P/TG0D, or a HID sensor named "GPU".
    func gpuTemperature(max useMax: Bool = false) -> Double? {
        let gpu = smcGroup(["Tg"])
        if !gpu.isEmpty { return useMax ? gpu.max() : gpu.reduce(0, +) / Double(gpu.count) }
        for key in ["TG0P", "TG0D", "TG0H", "TGDD"] {
            if let v = smcValueTemp(key) { return v }
        }
        let vals = temperatures().filter { $0.name.lowercased().contains("gpu") }.map { $0.value }
        if vals.isEmpty { return nil }
        return useMax ? vals.max() : vals.reduce(0, +) / Double(vals.count)
    }

    private func smcValueTemp(_ key: String) -> Double? {
        let v = mc_smc_read(key)
        return (!v.isNaN && v > 5 && v < 130) ? v : nil
    }

    func temperature(matching name: String) -> Double? {
        let lower = name.lowercased()
        let temps = temperatures()
        if let exact = temps.first(where: { $0.name.lowercased() == lower }) { return exact.value }
        let vals = temps.filter { $0.name.lowercased().contains(lower) }.map { $0.value }
        if !vals.isEmpty { return vals.reduce(0, +) / Double(vals.count) }
        if name.count == 4 {
            let v = mc_smc_read(name)
            if !v.isNaN { return v }
        }
        return nil
    }

    func fanRPM(_ index: Int) -> Double? {
        let v = mc_fan_rpm(Int32(index))
        return v.isNaN ? nil : v
    }

    func fanCount() -> Int { Int(mc_fan_count()) }

    func fanMaxRPM(_ i: Int) -> Double? { smcValue("F\(i)Mx") }
    func fanMinRPM(_ i: Int) -> Double? { smcValue("F\(i)Mn") }

    private func smcValue(_ key: String) -> Double? {
        let v = mc_smc_read(key)
        return v.isNaN ? nil : v
    }

    /// All SMC temperature keys (T…) with a plausible reading. Cached: enumeration takes ~1000 SMC calls.
    private var smcKeysCache: [String]?

    func smcTemperatureKeys() -> [(String, Double)] {
        if smcKeysCache == nil {
            var keys: [String] = []
            let n = Int(mc_smc_key_count())
            var buf = [CChar](repeating: 0, count: 5)
            for i in 0..<n where mc_smc_key_at(Int32(i), &buf) != 0 {
                let k = String(cString: buf)
                if k.hasPrefix("T") { keys.append(k) }
            }
            smcKeysCache = keys
        }
        return smcKeysCache!.compactMap { k in
            guard let v = smcValue(k), v > 5, v < 130 else { return nil }
            return (k, v)
        }
    }

    // MARK: Public IP

    private struct PublicIP {
        var value = ""
        var fetched = Date.distantPast
        var fetching = false
        var networkKey = ""
    }
    private var publicIPs: [Bool: PublicIP] = [:]
    var publicIPURLs = (v4: "https://api.ipify.org", v6: "https://api6.ipify.org")

    /// External address as seen from the internet. Re-fetched every `interval` seconds and whenever
    /// the local address changes (new network). Empty until the first answer arrives.
    func publicIP(v6: Bool, interval: TimeInterval) -> String {
        var st = publicIPs[v6] ?? PublicIP()
        let ifc = defaultInterface()
        let key = ifc + "|" + (interfaces()[ifc]?.ipv4.first ?? "")
        let due = Date().timeIntervalSince(st.fetched) >= interval || key != st.networkKey
        if due && !st.fetching, let url = URL(string: v6 ? publicIPURLs.v6 : publicIPURLs.v4) {
            st.fetching = true
            st.networkKey = key
            var req = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 8)
            req.setValue("macconky", forHTTPHeaderField: "User-Agent")
            URLSession.shared.dataTask(with: req) { data, resp, _ in
                let ok = (resp as? HTTPURLResponse)?.statusCode == 200
                let text = data.map { String(decoding: $0, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines) } ?? ""
                let valid = ok && !text.isEmpty && text.count <= 45 && text.allSatisfy { $0.isHexDigit || $0 == "." || $0 == ":" }
                DispatchQueue.main.async {
                    var cur = self.publicIPs[v6] ?? PublicIP()
                    cur.fetching = false
                    if valid {
                        cur.value = text
                        cur.fetched = Date()
                    } else {
                        cur.value = ""
                        cur.fetched = Date().addingTimeInterval(-max(0, interval - 30)) // retry in 30 s
                    }
                    self.publicIPs[v6] = cur
                    self.onAsyncUpdate?()
                }
            }.resume()
        }
        publicIPs[v6] = st
        return st.value
    }

    // MARK: Filesystems

    func fileSystem(_ path: String) -> (size: Double, free: Double, used: Double, type: String)? {
        var st = statfs()
        guard statfs((path as NSString).expandingTildeInPath, &st) == 0 else { return nil }
        let size = Double(st.f_blocks) * Double(st.f_bsize)
        let free = Double(st.f_bavail) * Double(st.f_bsize)
        let type = withUnsafeBytes(of: st.f_fstypename) { raw -> String in
            String(cString: raw.bindMemory(to: CChar.self).baseAddress!)
        }
        // On APFS, free space is shared within the container; "used" is what's not available.
        return (size, free, max(0, size - free), type)
    }

    // MARK: Volumes (all drives)

    private let volLock = NSLock()
    private var volCache: [VolumeInfo] = []
    private var volTime = Date.distantPast
    private var volRefreshing = false

    /// Every user-visible mounted volume (internal, external, disk images, network shares) with
    /// Finder-style free space. Enumerated on a background queue: an unreachable network share
    /// can block for a long time and must never freeze the widget.
    private lazy var volObservers: [NSObjectProtocol] = {
        let nc = NSWorkspace.shared.notificationCenter
        return [NSWorkspace.didMountNotification, NSWorkspace.didUnmountNotification, NSWorkspace.didRenameVolumeNotification].map {
            nc.addObserver(forName: $0, object: nil, queue: .main) { [weak self] _ in
                guard let self else { return }
                self.volLock.lock(); self.volTime = Date(timeIntervalSince1970: 1); self.volLock.unlock()
                self.onAsyncUpdate?()
            }
        }
    }()

    func volumes() -> [VolumeInfo] {
        _ = volObservers
        volLock.lock()
        let cached = volCache
        let stale = Date().timeIntervalSince(volTime) > 30 && !volRefreshing
        if stale { volRefreshing = true }
        let first = volTime == .distantPast
        volLock.unlock()
        if stale {
            let done = DispatchSemaphore(value: 0)
            DispatchQueue.global(qos: .utility).async { [weak self] in
                let list = Self.enumerateVolumes()
                self?.volLock.lock()
                self?.volCache = list
                self?.volTime = Date()
                self?.volRefreshing = false
                self?.volLock.unlock()
                done.signal()
                if !first { DispatchQueue.main.async { self?.onAsyncUpdate?() } }
            }
            if first, done.wait(timeout: .now() + 1.5) == .success {
                volLock.lock(); defer { volLock.unlock() }
                return volCache
            }
        }
        return cached
    }

    func volume(_ path: String) -> VolumeInfo? {
        let p = (path as NSString).expandingTildeInPath
        let vols = volumes()
        if let v = vols.first(where: { $0.path == p || $0.name == path }) { return v }
        // Not a mount point: fall back to statfs for any path.
        guard let fs = fileSystem(p) else { return nil }
        return VolumeInfo(path: p, name: (p as NSString).lastPathComponent, kind: "internal",
                          size: fs.size, free: fs.free, type: fs.type)
    }

    private static func enumerateVolumes() -> [VolumeInfo] {
        let keys: [URLResourceKey] = [.volumeLocalizedNameKey, .volumeIsLocalKey, .volumeIsInternalKey,
                                      .volumeIsRemovableKey, .volumeIsEjectableKey, .volumeTotalCapacityKey,
                                      .volumeAvailableCapacityKey, .volumeAvailableCapacityForImportantUsageKey,
                                      .volumeIsReadOnlyKey]
        let urls = FileManager.default.mountedVolumeURLs(includingResourceValuesForKeys: keys, options: [.skipHiddenVolumes]) ?? []
        var out: [VolumeInfo] = []
        for u in urls {
            guard let v = try? u.resourceValues(forKeys: Set(keys)) else { continue }
            // Some network/WebDAV mounts report no capacity; keep them (shown as n/a).
            let size = Double(v.volumeTotalCapacity ?? 0)
            var free = Double(v.volumeAvailableCapacityForImportantUsage ?? 0)
            if free <= 0 { free = Double(v.volumeAvailableCapacity ?? 0) }
            let kind: String
            if v.volumeIsLocal == false {
                kind = "network"
            } else if v.volumeIsInternal == true {
                kind = "internal"
            } else if v.volumeIsReadOnly == true && v.volumeIsEjectable == true {
                kind = "image"
            } else {
                kind = "external"
            }
            var st = statfs()
            var type = ""
            if statfs(u.path, &st) == 0 {
                type = withUnsafeBytes(of: st.f_fstypename) { String(cString: $0.bindMemory(to: CChar.self).baseAddress!) }
            }
            out.append(VolumeInfo(path: u.path, name: v.volumeLocalizedName ?? u.lastPathComponent, kind: kind,
                                  size: size, free: min(free, size), type: type))
        }
        return out
    }

    // MARK: Link status

    /// "off" (interface down), "inactive" (up, no link) or "active".
    func linkStatus(_ iface: String) -> String {
        switch mc_link_status(iface) {
        case 0: return "off"
        case 1: return "inactive"
        case 2: return "active"
        default: return "N/A"
        }
    }

    func mountPoints() -> [String] {
        var mnt: UnsafeMutablePointer<statfs>?
        let n = getmntinfo(&mnt, MNT_NOWAIT)
        guard n > 0, let mnt else { return [] }
        return (0..<Int(n)).map { i in
            withUnsafeBytes(of: mnt[i].f_mntonname) { raw in String(cString: raw.bindMemory(to: CChar.self).baseAddress!) }
        }
    }
}

// MARK: - Shell

/// Runs a command through /bin/sh and returns stdout (nil on failure or timeout).
func runShell(_ command: String, timeout: TimeInterval = 30) -> String? {
    let task = Process()
    task.executableURL = URL(fileURLWithPath: "/bin/sh")
    task.arguments = ["-c", command]
    let pipe = Pipe()
    task.standardOutput = pipe
    task.standardError = FileHandle.nullDevice
    task.standardInput = FileHandle.nullDevice
    do { try task.run() } catch { return nil }
    let timer = DispatchWorkItem { if task.isRunning { task.terminate() } }
    DispatchQueue.global().asyncAfter(deadline: .now() + timeout, execute: timer)
    let data = pipe.fileHandleForReading.readDataToEndOfFile()
    task.waitUntilExit()
    timer.cancel()
    return String(decoding: data, as: UTF8.self)
}
