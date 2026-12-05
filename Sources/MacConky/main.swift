import AppKit
import Foundation

// MARK: - Command line

struct Options {
    var configPath: String?
    var alignment: String?
    var gapX: Int?
    var gapY: Int?
    var text: String?
    var iterations: Int?
    var interval: Double?
    var pause: Double = 0
    var console = false
    var quiet = false
    var snapshot: String?
    var snapshotBackground: String?
    var snapshotSamples = 4
}

let usage = """
macconky \(appVersion) — a conky port for macOS

Usage: macconky [options]

  -c, --config FILE       config file (default: ~/.config/conky/conky.conf, then ~/.conkyrc)
  -a, --alignment ALIGN   top_left, top_right, top_middle, bottom_left, bottom_right,
                          bottom_middle, middle_left, middle_right, middle_middle, none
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
      --sensors           list temperature sensors and fans and exit
  -v, -V, --version       print version
  -h, --help              this help
"""

func parseOptions() -> Options {
    var o = Options()
    var args = Array(CommandLine.arguments.dropFirst())
    func value(_ flag: String) -> String {
        guard !args.isEmpty else {
            FileHandle.standardError.write("macconky: \(flag) needs a value\n".data(using: .utf8)!)
            exit(2)
        }
        return args.removeFirst()
    }
    while !args.isEmpty {
        let a = args.removeFirst()
        switch a {
        case "-c", "--config": o.configPath = (value(a) as NSString).expandingTildeInPath
        case "-a", "--alignment": o.alignment = value(a)
        case "-x": o.gapX = Int(value(a))
        case "-y": o.gapY = Int(value(a))
        case "-t", "--text": o.text = value(a)
        case "-u", "--interval": o.interval = Double(value(a))
        case "-i": o.iterations = Int(value(a))
        case "-p", "--pause": o.pause = Double(value(a)) ?? 0
        case "-q", "--quiet": o.quiet = true
        case "-o", "--console": o.console = true
        case "-s", "--snapshot": o.snapshot = (value(a) as NSString).expandingTildeInPath
        case "--snapshot-bg": o.snapshotBackground = value(a)
        case "--snapshot-samples": o.snapshotSamples = max(2, Int(value(a)) ?? 4)
        case "-d", "--daemonize", "-b", "--double-buffer", "-D", "--debug":
            break
        case "-C", "--print-config":
            print(defaultConfig)
            exit(0)
        case "--sensors":
            let m = SystemMonitor.shared
            print("Temperature sensors:")
            var seen = Set<String>()
            for t in m.temperatures().sorted(by: { $0.name < $1.name }) where !seen.contains(t.name) {
                seen.insert(t.name)
                print("  " + t.name.padding(toLength: 32, withPad: " ", startingAt: 0) + String(format: "%6.1f °C", t.value))
            }
            print("CPU temperature (${cputemp}): " + (m.cpuTemperature().map { String(format: "%.1f °C", $0) } ?? "N/A"))
            print("SMC temperature keys (usable as ${temp KEY}):")
            for (k, v) in m.smcTemperatureKeys() {
                print("  \(k)  " + String(format: "%6.1f °C", v))
            }
            print("GPU temperature (${gputemp}): " + (m.gpuTemperature().map { String(format: "%.1f °C", $0) } ?? "N/A"))
            let fans = m.fanCount()
            print("Fans: \(fans)")
            for i in 0..<fans {
                print("  fan \(i): \(m.fanRPM(i).map { String(Int($0)) } ?? "N/A") RPM (min \(m.fanMinRPM(i).map { String(Int($0)) } ?? "?"), max \(m.fanMaxRPM(i).map { String(Int($0)) } ?? "?"))")
            }
            exit(0)
        case "-v", "-V", "--version":
            print("macconky \(appVersion) (conky-compatible) on macOS \(ProcessInfo.processInfo.operatingSystemVersionString)")
            exit(0)
        case "-h", "--help":
            print(usage)
            exit(0)
        default:
            FileHandle.standardError.write("macconky: unknown option \(a)\n\n\(usage)\n".data(using: .utf8)!)
            exit(2)
        }
    }
    return o
}

func resolveConfigPath(_ explicit: String?) -> String? {
    if let explicit { return explicit }
    let home = NSHomeDirectory()
    let candidates = [
        ProcessInfo.processInfo.environment["XDG_CONFIG_HOME"].map { "\($0)/conky/conky.conf" },
        "\(home)/.config/conky/conky.conf",
        "\(home)/.conkyrc",
    ].compactMap { $0 }
    return candidates.first { FileManager.default.fileExists(atPath: $0) }
}

// MARK: - View

final class ConkyView: NSView {
    var renderer: ConkyRenderer?
    override var isFlipped: Bool { true }
    override func draw(_ dirtyRect: NSRect) {
        guard let renderer, let ctx = NSGraphicsContext.current else { return }
        ctx.cgContext.clear(bounds)
        renderer.draw(in: ctx, bounds: bounds)
    }
}

// MARK: - Controller

final class Controller: NSObject {
    let opts: Options
    var configPath: String?
    var config = ConkyConfig()
    var nodes: [TNode] = []
    var evaluator: Evaluator!
    var renderer: ConkyRenderer!
    var window: NSWindow?
    var view: ConkyView?
    var timer: Timer?
    var configMTime: Date?
    var statusItem: NSStatusItem?
    var updates = 0
    var maxUpdates = 0
    var outToX = true
    var outToConsole = false
    var redrawPending = false
    var hidden = false

    init(options: Options) {
        opts = options
        super.init()
    }

    func log(_ s: String) {
        if !opts.quiet { FileHandle.standardError.write("macconky: \(s)\n".data(using: .utf8)!) }
    }

    // MARK: Config

    func loadConfig() {
        configPath = resolveConfigPath(opts.configPath)
        if let path = configPath {
            do {
                config = try ConkyConfig.load(path: path)
                configMTime = modificationDate(path)
                log("loaded \(path)")
            } catch {
                log("can't read \(path): \(error.localizedDescription); using the default config")
                config = ConkyConfig.parse(source: defaultConfig)
            }
        } else {
            log("no config found, using the built-in default (macconky -C prints it)")
            config = ConkyConfig.parse(source: defaultConfig)
        }
        if let t = opts.text { config.text = t }
        if let i = opts.interval { config.settings["update_interval"] = .number(i) }
        if let a = opts.alignment { config.settings["alignment"] = .string(a) }
        if let x = opts.gapX { config.settings["gap_x"] = .number(Double(x)) }
        if let y = opts.gapY { config.settings["gap_y"] = .number(Double(y)) }

        let cfg = config
        nodes = TemplateParser.parse(cfg.text) { cfg.template($0) }
        evaluator = Evaluator(config: cfg)
        evaluator.onAsyncUpdate = { [weak self] in self?.scheduleRedraw() }
        SystemMonitor.shared.onAsyncUpdate = { [weak self] in self?.scheduleRedraw() }
        ClaudeUsage.shared.onUpdate = { [weak self] in self?.scheduleRedraw() }
        ClaudeUsage.shared.configure(weekReset: config.settings["claude_week_reset"] == nil ? nil : config.string("claude_week_reset", ""))
        renderer = ConkyRenderer(style: RenderStyle(config: cfg))
        view?.renderer = renderer
        maxUpdates = opts.iterations ?? cfg.int("total_run_times", 0)
        outToConsole = opts.console || cfg.bool("out_to_console", false)
        outToX = !opts.console && cfg.bool("out_to_x", true)
    }

    func modificationDate(_ path: String) -> Date? {
        (try? FileManager.default.attributesOfItem(atPath: path))?[.modificationDate] as? Date
    }

    // MARK: Lifecycle

    func start() {
        loadConfig()
        if outToX { createWindow() }
        if config.bool("macos_status_item", true) && outToX { createStatusItem() }
        NotificationCenter.default.addObserver(self, selector: #selector(screensChanged),
                                               name: NSApplication.didChangeScreenParametersNotification, object: nil)
        update()
        restartTimer()
    }

    func restartTimer() {
        timer?.invalidate()
        let t = Timer(timeInterval: evaluator.updateInterval, repeats: true) { [weak self] _ in self?.update() }
        t.tolerance = min(0.1, evaluator.updateInterval * 0.1)
        RunLoop.main.add(t, forMode: .common)
        timer = t
    }

    func reload() {
        log("reloading config")
        loadConfig()
        if outToX {
            if window == nil { createWindow() }
            applyWindowSettings()
        } else {
            window?.orderOut(nil)
            window = nil
            view = nil
        }
        if outToX && config.bool("macos_status_item", true) {
            if statusItem == nil { createStatusItem() }
        } else if let s = statusItem {
            NSStatusBar.system.removeStatusItem(s)
            statusItem = nil
        }
        update()
        restartTimer()
    }

    func update() {
        if let path = configPath, let m = modificationDate(path), m != configMTime {
            configMTime = m
            reload()
            return
        }
        SystemMonitor.shared.nextTick()
        updates += 1
        evaluator.currentUpdate = updates
        render()
        if maxUpdates > 0 && updates >= maxUpdates {
            NSApp.terminate(nil)
        }
    }

    func scheduleRedraw() {
        guard !redrawPending else { return }
        redrawPending = true
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.05) { [weak self] in
            self?.redrawPending = false
            self?.render(console: false)
        }
    }

    func render(console: Bool = true) {
        if !outToX && !(outToConsole && console) { return }
        let elems = evaluator.evaluate(nodes)
        if outToConsole && console {
            print(renderConsole(elems, uppercase: config.bool("uppercase", false)))
        }
        guard outToX, let window, let view else { return }
        renderer.layout(elems)
        let size = renderer.size
        if window.frame.size != size { position(size: size) }
        view.needsDisplay = true
    }

    // MARK: Window

    func createWindow() {
        let w = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 100, height: 100), styleMask: [.borderless],
                         backing: .buffered, defer: false)
        w.isOpaque = false
        w.backgroundColor = .clear
        w.hasShadow = false
        w.isReleasedWhenClosed = false
        w.title = "macconky"
        let v = ConkyView(frame: w.contentView!.bounds)
        v.autoresizingMask = [.width, .height]
        v.renderer = renderer
        window = w
        view = v
        applyWindowSettings()
        w.orderFrontRegardless()
    }

    /// Puts the widget view straight into the window, or on top of a blurred "glass" backdrop.
    func installContent() {
        guard let w = window, let v = view else { return }
        let style = renderer.style
        v.removeFromSuperview()
        if style.blur {
            let fx = NSVisualEffectView(frame: NSRect(origin: .zero, size: w.frame.size))
            fx.blendingMode = .behindWindow
            fx.state = .active
            let materials: [String: NSVisualEffectView.Material] = [
                "hud": .hudWindow, "dark": .hudWindow, "popover": .popover, "menu": .menu, "sidebar": .sidebar,
                "window": .windowBackground, "under": .underWindowBackground, "fullscreen": .fullScreenUI,
                "header": .headerView, "sheet": .sheet, "tooltip": .toolTip,
            ]
            fx.material = materials[style.blurMaterial] ?? .hudWindow
            fx.maskImage = roundedMask(radius: style.cornerRadius)
            v.frame = fx.bounds
            v.autoresizingMask = [.width, .height]
            fx.addSubview(v)
            w.contentView = fx
        } else {
            v.frame = NSRect(origin: .zero, size: w.frame.size)
            v.autoresizingMask = [.width, .height]
            w.contentView = v
        }
        switch style.appearance {
        case "light": w.appearance = NSAppearance(named: .aqua)
        case "auto", "system": w.appearance = nil
        default: w.appearance = NSAppearance(named: .darkAqua)
        }
    }

    func roundedMask(radius: CGFloat) -> NSImage? {
        guard radius > 0 else { return nil }
        let side = radius * 2 + 1
        let img = NSImage(size: NSSize(width: side, height: side), flipped: false) { rect in
            NSColor.black.setFill()
            NSBezierPath(roundedRect: rect, xRadius: radius, yRadius: radius).fill()
            return true
        }
        img.capInsets = NSEdgeInsets(top: radius, left: radius, bottom: radius, right: radius)
        img.resizingMode = .stretch
        return img
    }

    func applyWindowSettings() {
        guard let w = window else { return }
        installContent()
        let type = config.string("own_window_type", "desktop").lowercased()
        let hints = config.string("own_window_hints", "").lowercased()
        if hints.contains("above") || (["dock", "panel", "override"].contains(type) && !hints.contains("below")) {
            w.level = .floating
        } else {
            // Above the wallpaper, below desktop icons and every normal window.
            w.level = NSWindow.Level(rawValue: Int(CGWindowLevelForKey(.desktopWindow)) + 1)
        }
        var behavior: NSWindow.CollectionBehavior = [.stationary, .ignoresCycle, .fullScreenNone]
        if config.bool("macos_all_spaces", true) || hints.contains("sticky") { behavior.insert(.canJoinAllSpaces) }
        w.collectionBehavior = behavior
        let clickThrough = config.bool("macos_click_through", true)
        w.ignoresMouseEvents = clickThrough
        w.isMovableByWindowBackground = !clickThrough
        w.alphaValue = CGFloat(config.double("macos_window_alpha", 1))
        if hidden { w.orderOut(nil) } else { w.orderFrontRegardless() }
        position(size: renderer.size)
    }

    @objc func screensChanged() { position(size: renderer.size) }

    func position(size: CGSize) {
        guard let w = window else { return }
        let screens = NSScreen.screens
        guard !screens.isEmpty else { return }
        let head = config.int("xinerama_head", 0)
        let screen = head >= 0 && head < screens.count ? screens[head] : (NSScreen.main ?? screens[0])
        let area = config.bool("macos_ignore_dock_menubar", false) ? screen.frame : screen.visibleFrame
        let gx = CGFloat(config.double("gap_x", 5))
        let gy = CGFloat(config.double("gap_y", 60))
        var al = config.string("alignment", "top_left").lowercased()
        let short = ["tl": "top_left", "tr": "top_right", "tm": "top_middle", "bl": "bottom_left", "br": "bottom_right",
                     "bm": "bottom_middle", "ml": "middle_left", "mr": "middle_right", "mm": "middle_middle"]
        al = short[al] ?? al
        var x = area.minX + gx
        var y = area.maxY - gy - size.height
        if al != "none" {
            let parts = al.split(separator: "_").map(String.init)
            let v = parts.first ?? "top", h = parts.count > 1 ? parts[1] : "left"
            switch h {
            case "right": x = area.maxX - size.width - gx
            case "middle", "center": x = area.midX - size.width / 2 + gx
            default: x = area.minX + gx
            }
            switch v {
            case "bottom": y = area.minY + gy
            case "middle", "center": y = area.midY - size.height / 2 - gy
            default: y = area.maxY - gy - size.height
            }
        }
        w.setFrame(NSRect(x: x.rounded(), y: y.rounded(), width: size.width, height: size.height), display: true)
    }

    // MARK: Status item

    func createStatusItem() {
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        if let img = NSImage(systemSymbolName: "gauge.with.dots.needle.33percent", accessibilityDescription: "macconky") {
            img.isTemplate = true
            item.button?.image = img
        } else {
            item.button?.title = "◔"
        }
        let menu = NSMenu()
        let title = NSMenuItem(title: "macconky \(appVersion)", action: nil, keyEquivalent: "")
        title.isEnabled = false
        menu.addItem(title)
        let pi = NSMenuItem(title: configPath.map { ($0 as NSString).abbreviatingWithTildeInPath } ?? "built-in config",
                            action: nil, keyEquivalent: "")
        pi.isEnabled = false
        menu.addItem(pi)
        menu.addItem(.separator())
        menu.addItem(withTitle: "Show / Hide", action: #selector(toggleHidden), keyEquivalent: "h").target = self
        menu.addItem(withTitle: "Reload Config", action: #selector(reloadAction), keyEquivalent: "r").target = self
        menu.addItem(withTitle: "Edit Config…", action: #selector(editConfig), keyEquivalent: "e").target = self
        menu.addItem(withTitle: "Reveal Config in Finder", action: #selector(revealConfig), keyEquivalent: "").target = self
        menu.addItem(.separator())
        menu.addItem(withTitle: "Quit macconky", action: #selector(quit), keyEquivalent: "q").target = self
        item.menu = menu
        statusItem = item
    }

    @objc func toggleHidden() {
        hidden.toggle()
        if hidden { window?.orderOut(nil) } else { window?.orderFrontRegardless() }
    }

    @objc func reloadAction() { reload() }

    /// Creates ~/.config/conky/conky.conf from the default if there's no config yet.
    func ensureConfigFile() -> String {
        if let p = configPath { return p }
        let dir = "\(NSHomeDirectory())/.config/conky"
        let path = "\(dir)/conky.conf"
        try? FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
        if !FileManager.default.fileExists(atPath: path) {
            try? defaultConfig.write(toFile: path, atomically: true, encoding: .utf8)
        }
        configPath = path
        configMTime = modificationDate(path)
        return path
    }

    @objc func editConfig() {
        let url = URL(fileURLWithPath: ensureConfigFile())
        let editors = ["com.microsoft.VSCode", "com.sublimetext.4", "com.barebones.bbedit", "com.apple.TextEdit"]
        for id in editors {
            if let app = NSWorkspace.shared.urlForApplication(withBundleIdentifier: id) {
                NSWorkspace.shared.open([url], withApplicationAt: app, configuration: NSWorkspace.OpenConfiguration())
                return
            }
        }
        NSWorkspace.shared.open(url)
    }

    @objc func revealConfig() {
        NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: ensureConfigFile())])
    }

    @objc func quit() { NSApp.terminate(nil) }
}

// MARK: - Snapshot

func snapshot(_ c: Controller, to path: String, background: String?, samples: Int) -> Int32 {
    c.loadConfig()
    let mon = SystemMonitor.shared
    // Several samples so rates (CPU, network, disk, processes) have deltas.
    let pause = samples > 4 ? 0.35 : 0.8
    for i in 0..<(samples - 1) {
        mon.nextTick()
        c.evaluator.currentUpdate = i + 1
        _ = c.evaluator.evaluate(c.nodes)
        RunLoop.main.run(until: Date().addingTimeInterval(pause))
    }
    if c.config.text.contains("claude") { ClaudeUsage.shared.waitForFirstScan(timeout: 15) }
    mon.nextTick()
    c.evaluator.currentUpdate = samples
    let elems = c.evaluator.evaluate(c.nodes)
    c.renderer.layout(elems)
    let size = c.renderer.size
    let scale: CGFloat = 2
    guard let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(size.width * scale), pixelsHigh: Int(size.height * scale),
                                     bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                                     colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0),
          let bctx = NSGraphicsContext(bitmapImageRep: rep) else { return 1 }
    let cg = bctx.cgContext
    cg.scaleBy(x: scale, y: scale)
    cg.translateBy(x: 0, y: size.height)
    cg.scaleBy(x: 1, y: -1)
    let ctx = NSGraphicsContext(cgContext: cg, flipped: true)
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = ctx
    let bounds = CGRect(origin: .zero, size: size)
    if let bg = background.flatMap(parseColor) {
        bg.setFill()
        bounds.fill()
    }
    c.renderer.draw(in: ctx, bounds: bounds)
    NSGraphicsContext.restoreGraphicsState()
    guard let png = rep.representation(using: .png, properties: [:]) else { return 1 }
    do {
        try png.write(to: URL(fileURLWithPath: path))
        print("wrote \(path) (\(Int(size.width))x\(Int(size.height)) pt)")
        return 0
    } catch {
        FileHandle.standardError.write("macconky: \(error.localizedDescription)\n".data(using: .utf8)!)
        return 1
    }
}

// MARK: - Entry point

setvbuf(stdout, nil, _IOLBF, 0)
let options = parseOptions()
if options.pause > 0 { Thread.sleep(forTimeInterval: options.pause) }
let controller = Controller(options: options)

if let shot = options.snapshot {
    exit(snapshot(controller, to: shot, background: options.snapshotBackground, samples: options.snapshotSamples))
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
signal(SIGHUP, SIG_IGN)
let hupSource = DispatchSource.makeSignalSource(signal: SIGHUP, queue: .main)
hupSource.setEventHandler { controller.reload() }
hupSource.resume()
controller.start()
app.run()
