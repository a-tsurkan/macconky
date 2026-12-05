import AppKit

/// Visual settings derived from `conky.config`.
struct RenderStyle {
    var font: TextFont
    var color: NSColor
    var shadeColor: NSColor
    var outlineColor: NSColor
    var drawShades: Bool
    var drawOutline: Bool
    var drawBorders: Bool
    var drawGraphBorders: Bool
    var drawBarBorders: Bool
    var borderWidth: CGFloat
    var innerMargin: CGFloat
    var outerMargin: CGFloat
    var stippledBorders: CGFloat
    var uppercase: Bool
    var minimumWidth: CGFloat
    var minimumHeight: CGFloat
    var maximumWidth: CGFloat
    var transparent: Bool
    var backgroundColor: NSColor
    var borderColor: NSColor?
    // macOS extras
    var cornerRadius: CGFloat
    var barRadius: CGFloat
    var barBackground: NSColor?
    var graphStyle: String        // bars | area | line
    var graphStep: CGFloat
    var graphBackground: NSColor?
    var graphRadius: CGFloat
    var blur: Bool
    var blurMaterial: String
    var appearance: String

    init(config c: ConkyConfig) {
        font = parseTextFont(c.string("font", "Menlo:size=11"), fallbackSize: 11)
        color = c.color("default_color", .white)
        shadeColor = c.color("default_shade_color", .black)
        outlineColor = c.color("default_outline_color", .black)
        drawShades = c.bool("draw_shades", true)
        drawOutline = c.bool("draw_outline", false)
        drawBorders = c.bool("draw_borders", false)
        drawGraphBorders = c.bool("draw_graph_borders", true)
        drawBarBorders = c.bool("draw_bar_borders", true)
        borderWidth = CGFloat(c.double("border_width", 1))
        innerMargin = CGFloat(c.double("border_inner_margin", 3))
        outerMargin = CGFloat(c.double("border_outer_margin", 1))
        stippledBorders = CGFloat(c.double("stippled_borders", 0))
        uppercase = c.bool("uppercase", false)
        let minSize = c.optionalString("minimum_size")?.split(separator: " ").compactMap { Double($0) } ?? []
        minimumWidth = CGFloat(c.double("minimum_width", minSize.first ?? 0))
        minimumHeight = CGFloat(c.double("minimum_height", minSize.count > 1 ? minSize[1] : 0))
        maximumWidth = CGFloat(c.double("maximum_width", 0))
        let argb = c.bool("own_window_argb_visual", false)
        transparent = c.bool("own_window_transparent", false) || (argb && c.int("own_window_argb_value", 255) == 0)
        var bg = c.color("own_window_colour", c.color("own_window_color", .black))
        if argb { bg = bg.withAlphaComponent(CGFloat(c.int("own_window_argb_value", 255)) / 255) }
        backgroundColor = bg
        borderColor = c.optionalString("macos_border_color").flatMap(parseColor)
        cornerRadius = CGFloat(c.double("macos_corner_radius", 0))
        barRadius = CGFloat(c.double("macos_bar_radius", 0))
        barBackground = c.optionalString("macos_bar_background").flatMap(parseColor)
        graphStyle = c.string("macos_graph_style", "bars").lowercased()
        graphStep = CGFloat(max(1, c.double("macos_graph_step", 1)))
        graphBackground = c.optionalString("macos_graph_background").flatMap(parseColor)
        graphRadius = CGFloat(c.double("macos_graph_radius", 0))
        blur = c.bool("macos_blur", false)
        blurMaterial = c.string("macos_blur_material", "hud").lowercased()
        appearance = c.string("macos_appearance", "dark").lowercased()
    }

    var pad: CGFloat { outerMargin + (drawBorders ? borderWidth : 0) + innerMargin }
}

/// A laid-out drawable thing.
private enum Item {
    case text(String, TextFont, NSColor, shade: NSColor, outline: NSColor, bg: NSColor?)
    case bar(Double, w: CGFloat, h: CGFloat, NSColor)
    case gauge(Double, w: CGFloat, h: CGFloat, NSColor)
    case graph(GraphData, NSColor)
    case hr(CGFloat, stippled: Bool, NSColor)
    case goto(CGFloat)
    case offset(CGFloat)
    case alignr
    case alignc
    case cell(CGFloat, CGFloat)

    var isAlignment: Bool {
        switch self {
        case .goto, .alignr, .alignc, .cell: return true
        default: return false
        }
    }
}

private struct Line {
    var items: [Item] = []
    var voffset: CGFloat = 0
    var emptyFont: TextFont
}

private struct Placed {
    var item: Item
    var frame: CGRect
    var baseline: CGFloat
}

/// Lays out render elements and draws them. Used both by the desktop window and by snapshots.
final class ConkyRenderer {
    var style: RenderStyle
    private var placed: [Placed] = []
    private var images: [ImageSpec] = []
    private var imageCache: [String: NSImage] = [:]
    private(set) var size = CGSize(width: 100, height: 20)

    init(style: RenderStyle) { self.style = style }

    // MARK: Layout

    func layout(_ elems: [Elem]) {
        var font = style.font
        var color = style.color
        var shade = style.shadeColor
        var outline = style.outlineColor
        var highlight: NSColor?
        var lines: [Line] = [Line(emptyFont: font)]
        var imgs: [ImageSpec] = []

        for e in elems {
            switch e {
            case .text(let s):
                let str = style.uppercase ? s.uppercased() : s
                lines[lines.count - 1].items.append(.text(str, font, color, shade: shade, outline: outline, bg: highlight))
            case .newline:
                lines.append(Line(emptyFont: font))
            case .color(let c): color = c ?? style.color
            case .font(let f):
                font = f ?? style.font
                if lines[lines.count - 1].items.isEmpty { lines[lines.count - 1].emptyFont = font }
            case .shadeColor(let c): shade = c ?? style.shadeColor
            case .outlineColor(let c): outline = c ?? style.outlineColor
            case .goto(let x): lines[lines.count - 1].items.append(.goto(x))
            case .offset(let x): lines[lines.count - 1].items.append(.offset(x))
            case .voffset(let y): lines[lines.count - 1].voffset += y
            case .alignr: lines[lines.count - 1].items.append(.alignr)
            case .alignc: lines[lines.count - 1].items.append(.alignc)
            case .cell(let x, let w): lines[lines.count - 1].items.append(.cell(x, w))
            case .highlight(let c): highlight = c
            case .hr(let h, let st): lines[lines.count - 1].items.append(.hr(h, stippled: st, color))
            case .bar(let f, let w, let h): lines[lines.count - 1].items.append(.bar(f, w: w, h: h, color))
            case .gauge(let f, let w, let h): lines[lines.count - 1].items.append(.gauge(f, w: w, h: h, color))
            case .graph(let g): lines[lines.count - 1].items.append(.graph(g, color))
            case .image(let spec): imgs.append(spec)
            }
        }
        images = imgs

        // Natural width.
        var natural: CGFloat = 0
        for line in lines { natural = max(natural, naturalWidth(line.items)) }
        var contentW = max(natural, style.minimumWidth - 2 * style.pad)
        if style.maximumWidth > 0 { contentW = min(contentW, style.maximumWidth - 2 * style.pad) }
        contentW = max(contentW, 10)

        // Position.
        var result: [Placed] = []
        var y: CGFloat = 0
        var minY: CGFloat = 0
        for line in lines {
            var ascent: CGFloat = 0, descent: CGFloat = 0, other: CGFloat = 0
            var hasText = false
            for it in line.items {
                switch it {
                case .text(_, let tf, _, _, _, _):
                    hasText = true
                    ascent = max(ascent, tf.font.ascender)
                    descent = max(descent, lineHeight(tf.font) - tf.font.ascender)
                case .bar(_, _, let h, _), .gauge(_, _, let h, _):
                    other = max(other, h)
                case .graph(let g, _):
                    other = max(other, g.height)
                case .hr(let h, _, _):
                    other = max(other, h)
                default: break
                }
            }
            if !hasText {
                let f = line.emptyFont.font
                ascent = f.ascender
                descent = lineHeight(f) - f.ascender
            }
            let textH = ceil(ascent + descent)
            let lineH = max(textH, ceil(other))
            let top = y + line.voffset
            let baseline = top + lineH - descent

            var x: CGFloat = 0
            for (i, it) in line.items.enumerated() {
                switch it {
                case .goto(let gx): x = gx
                case .offset(let dx): x += dx
                case .alignr, .alignc:
                    let groupW = naturalWidth(Array(line.items[(i + 1)...].prefix { !$0.isAlignment }))
                    if case .alignr = it { x = max(x, contentW - groupW) } else { x = max(x, (contentW - groupW) / 2) }
                case .cell(let cx, let cw):
                    let groupW = naturalWidth(Array(line.items[(i + 1)...].prefix { !$0.isAlignment }))
                    x = cx + (cw - groupW) / 2
                case .text(let s, let tf, _, _, _, _):
                    let w = textWidth(s, tf)
                    let f = tf.font
                    result.append(Placed(item: it, frame: CGRect(x: x, y: baseline - f.ascender, width: w, height: f.ascender - f.descender),
                                         baseline: baseline))
                    x += w
                case .bar(_, let bw, let bh, _):
                    let w = bw > 0 ? bw : max(1, contentW - x)
                    var by = (baseline - ascent / 2) - bh / 2
                    if bh >= textH { by = top + lineH - bh }
                    result.append(Placed(item: it, frame: CGRect(x: x, y: by.rounded(), width: w, height: bh), baseline: baseline))
                    x += w
                case .gauge(_, let gw, let gh, _):
                    let w = gw > 0 ? gw : gh * 2
                    result.append(Placed(item: it, frame: CGRect(x: x, y: top + lineH - gh, width: w, height: gh), baseline: baseline))
                    x += w
                case .graph(let g, _):
                    let w = g.width > 0 ? g.width : max(1, contentW - x)
                    result.append(Placed(item: it, frame: CGRect(x: x, y: top + lineH - g.height, width: w, height: g.height), baseline: baseline))
                    x += w
                case .hr(let h, _, _):
                    let w = max(1, contentW - x)
                    let mid = hasText ? baseline - ascent / 2 : top + lineH / 2
                    result.append(Placed(item: it, frame: CGRect(x: x, y: (mid - h / 2).rounded(), width: w, height: h), baseline: baseline))
                    x = contentW
                }
            }
            minY = min(minY, top)
            y = top + lineH
        }
        let pad = style.pad
        let shift = -minY
        placed = result.map {
            var p = $0
            p.frame = p.frame.offsetBy(dx: pad, dy: pad + shift)
            p.baseline += pad + shift
            return p
        }
        var h = y + shift + 2 * pad
        h = max(h, style.minimumHeight)
        size = CGSize(width: ceil(contentW + 2 * pad), height: ceil(h))
    }

    private let layoutManager = NSLayoutManager()

    private func lineHeight(_ f: NSFont) -> CGFloat {
        max(f.ascender - f.descender, layoutManager.defaultLineHeight(for: f))
    }

    private func attrs(_ tf: TextFont, _ color: NSColor) -> [NSAttributedString.Key: Any] {
        var a: [NSAttributedString.Key: Any] = [.font: tf.font, .foregroundColor: color]
        if tf.kern != 0 { a[.kern] = tf.kern }
        return a
    }

    /// Most text is identical from one update to the next: memoise measurements.
    private var widthCache: [String: CGFloat] = [:]
    private func textWidth(_ s: String, _ tf: TextFont) -> CGFloat {
        let key = "\(tf.font.fontName)|\(tf.font.pointSize)|\(tf.kern)|\(s)"
        if let w = widthCache[key] { return w }
        var w = (s as NSString).size(withAttributes: attrs(tf, .white)).width
        // Kerning is added after every character, including the last one: don't count it.
        if tf.kern != 0 && !s.isEmpty { w -= tf.kern }
        w = ceil(w)
        if widthCache.count > 4000 { widthCache.removeAll(keepingCapacity: true) }
        widthCache[key] = w
        return w
    }

    private func naturalWidth(_ items: [Item]) -> CGFloat {
        var x: CGFloat = 0
        var maxX: CGFloat = 0
        for it in items {
            switch it {
            case .goto(let gx): x = gx
            case .offset(let dx): x += dx
            case .alignr, .alignc: break
            case .cell(let cx, let cw):
                x = cx
                maxX = max(maxX, cx + cw)
            case .text(let s, let f, _, _, _, _): x += textWidth(s, f)
            case .bar(_, let w, _, _): x += w
            case .gauge(_, let w, let h, _): x += w > 0 ? w : h * 2
            case .graph(let g, _): x += g.width
            case .hr: break
            }
            maxX = max(maxX, x)
        }
        return maxX
    }

    // MARK: Drawing

    func draw(in ctx: NSGraphicsContext, bounds: CGRect) {
        let s = style
        if !s.transparent {
            let path = NSBezierPath(roundedRect: bounds, xRadius: s.cornerRadius, yRadius: s.cornerRadius)
            s.backgroundColor.setFill()
            path.fill()
        }
        if s.drawBorders {
            let inset = s.outerMargin + s.borderWidth / 2
            let r = bounds.insetBy(dx: inset, dy: inset)
            let radius = max(0, s.cornerRadius - inset)
            let path = NSBezierPath(roundedRect: r, xRadius: radius, yRadius: radius)
            path.lineWidth = s.borderWidth
            if s.stippledBorders > 0 { path.setLineDash([s.stippledBorders, s.stippledBorders], count: 2, phase: 0) }
            (s.borderColor ?? s.color).setStroke()
            path.stroke()
        }
        for img in images { drawImage(img) }
        for p in placed { drawItem(p) }
    }

    private func drawImage(_ spec: ImageSpec) {
        let img: NSImage
        if let cached = imageCache[spec.path] {
            img = cached
        } else {
            guard let loaded = NSImage(contentsOfFile: spec.path) else { return }
            imageCache[spec.path] = loaded
            img = loaded
        }
        let w = spec.width ?? img.size.width
        let h = spec.height ?? img.size.height
        img.draw(in: CGRect(x: spec.x, y: spec.y, width: w, height: h), from: .zero, operation: .sourceOver,
                 fraction: 1, respectFlipped: true, hints: nil)
    }

    private func drawItem(_ p: Placed) {
        let s = style
        switch p.item {
        case .text(let str, let tf, let color, let shade, let outline, let bg):
            let origin = p.frame.origin
            let ns = str as NSString
            if let bg {
                // Pill (a circle for one or two characters) behind the text.
                let f = tf.font
                let h = ceil(f.ascender - f.descender) + 3
                let w = max(p.frame.width + 8, h)
                let midY = p.baseline - f.capHeight / 2
                let r = CGRect(x: p.frame.midX - w / 2, y: midY - h / 2, width: w, height: h)
                bg.setFill()
                NSBezierPath(roundedRect: r, xRadius: h / 2, yRadius: h / 2).fill()
            }
            if s.drawOutline {
                let a = attrs(tf, outline)
                for dx in [-1, 0, 1] as [CGFloat] {
                    for dy in [-1, 0, 1] as [CGFloat] where dx != 0 || dy != 0 {
                        ns.draw(at: CGPoint(x: origin.x + dx, y: origin.y + dy), withAttributes: a)
                    }
                }
            }
            if s.drawShades && !s.drawOutline {
                ns.draw(at: CGPoint(x: origin.x + 1, y: origin.y + 1), withAttributes: attrs(tf, shade))
            }
            ns.draw(at: origin, withAttributes: attrs(tf, color))

        case .bar(let frac, _, _, let color):
            drawBar(p.frame, max(0, min(1, frac.isFinite ? frac : 0)), color)

        case .gauge(let frac, _, _, let color):
            drawGauge(p.frame, max(0, min(1, frac.isFinite ? frac : 0)), color)

        case .graph(let g, let color):
            drawGraph(p.frame, g, color)

        case .hr(let h, let stippled, let color):
            color.setFill()
            if stippled {
                var x = p.frame.minX
                while x < p.frame.maxX {
                    CGRect(x: x, y: p.frame.minY, width: 2, height: h).fill()
                    x += 4
                }
            } else {
                if s.drawShades {
                    s.shadeColor.setFill()
                    p.frame.offsetBy(dx: 1, dy: 1).fill()
                    color.setFill()
                }
                p.frame.fill()
            }
        default:
            break
        }
    }

    private func drawBar(_ r: CGRect, _ f: Double, _ color: NSColor) {
        let s = style
        let radius = min(s.barRadius, r.height / 2)
        if let track = s.barBackground {
            track.setFill()
            NSBezierPath(roundedRect: r, xRadius: radius, yRadius: radius).fill()
        }
        let w = (r.width * CGFloat(f)).rounded()
        if w > 0 {
            let fillRect = CGRect(x: r.minX, y: r.minY, width: max(w, radius * 2), height: r.height)
            if s.drawShades && !s.drawOutline {
                s.shadeColor.setFill()
                NSBezierPath(roundedRect: fillRect.offsetBy(dx: 1, dy: 1), xRadius: radius, yRadius: radius).fill()
            }
            color.setFill()
            NSBezierPath(roundedRect: fillRect, xRadius: radius, yRadius: radius).fill()
        }
        if s.drawBarBorders {
            color.setStroke()
            let path = NSBezierPath(roundedRect: r.insetBy(dx: 0.5, dy: 0.5), xRadius: radius, yRadius: radius)
            path.lineWidth = 1
            path.stroke()
        }
    }

    private func drawGauge(_ r: CGRect, _ f: Double, _ color: NSColor) {
        let radius = min(r.width / 2, r.height) - 1
        let center = CGPoint(x: r.midX, y: r.maxY - 1)
        let arc = NSBezierPath()
        // Flipped view: 180→360 is the upper half.
        arc.appendArc(withCenter: center, radius: radius, startAngle: 180, endAngle: 360, clockwise: false)
        arc.lineWidth = 1
        (style.barBackground ?? color).setStroke()
        arc.stroke()
        let fill = NSBezierPath()
        let angle = 180 + 180 * f
        fill.appendArc(withCenter: center, radius: radius - 2, startAngle: 180, endAngle: CGFloat(angle), clockwise: false)
        fill.lineWidth = max(2, radius / 4)
        fill.lineCapStyle = .round
        color.withAlphaComponent(0.6).setStroke()
        fill.stroke()
        let rad = CGFloat(angle) * .pi / 180
        let needle = NSBezierPath()
        needle.move(to: center)
        needle.line(to: CGPoint(x: center.x + cos(rad) * radius, y: center.y + sin(rad) * radius))
        needle.lineWidth = 1.5
        needle.lineCapStyle = .round
        color.setStroke()
        needle.stroke()
    }

    /// Fills `path` with a vertical gradient; `colors[0]` at the top of `rect`.
    private func fillVertical(_ path: NSBezierPath, _ colors: [NSColor], _ rect: CGRect) {
        guard let ctx = NSGraphicsContext.current?.cgContext else { return }
        let cs = CGColorSpace(name: CGColorSpace.sRGB)!
        let cg = colors.map { ($0.usingColorSpace(.sRGB) ?? $0).cgColor }
        guard let grad = CGGradient(colorsSpace: cs, colors: cg as CFArray, locations: nil) else { return }
        NSGraphicsContext.saveGraphicsState()
        path.addClip()
        ctx.drawLinearGradient(grad, start: CGPoint(x: rect.minX, y: rect.minY), end: CGPoint(x: rect.minX, y: rect.maxY),
                               options: [.drawsBeforeStartLocation, .drawsAfterEndLocation])
        NSGraphicsContext.restoreGraphicsState()
    }

    private static let temperatureColors: [NSColor] = [.red, .orange, .yellow, .green, .cyan, .blue]

    private func drawGraph(_ r: CGRect, _ g: GraphData, _ color: NSColor) {
        let s = style
        let radius = min(s.graphRadius, r.height / 2)
        let framePath = NSBezierPath(roundedRect: r, xRadius: radius, yRadius: radius)
        if let bg = s.graphBackground {
            bg.setFill()
            framePath.fill()
        }
        let inner = s.drawGraphBorders ? r.insetBy(dx: 1, dy: 1) : r
        NSGraphicsContext.saveGraphicsState()
        framePath.addClip()
        if s.graphStyle == "area" || s.graphStyle == "line" {
            drawCurveGraph(inner, g, color, fill: s.graphStyle == "area")
        } else {
            drawBarGraph(inner, g, color)
        }
        NSGraphicsContext.restoreGraphicsState()
        if s.drawGraphBorders {
            color.setStroke()
            let b = NSBezierPath(roundedRect: r.insetBy(dx: 0.5, dy: 0.5), xRadius: radius, yRadius: radius)
            b.lineWidth = 1
            b.stroke()
        }
    }

    private func fraction(_ v: Double, _ scale: Double, _ log: Bool) -> CGFloat {
        let f = log ? log10(max(0, v) + 1) / log10(scale + 1) : v / scale
        return CGFloat(max(0, min(1, f.isFinite ? f : 0)))
    }

    private func drawBarGraph(_ inner: CGRect, _ g: GraphData, _ color: NSColor) {
        let step = style.graphStep
        let n = max(1, Int(inner.width / step))
        let vals = Array(g.values.suffix(n))
        var scale = g.scale ?? (vals.max() ?? 1)
        if scale <= 0 { scale = 1 }
        let path = NSBezierPath()
        let startX = inner.maxX - CGFloat(vals.count) * step
        for (i, v) in vals.enumerated() {
            let h = inner.height * fraction(v, scale, g.log)
            if h > 0 {
                path.appendRect(CGRect(x: startX + CGFloat(i) * step, y: inner.maxY - h, width: max(1, step - (step > 2 ? 1 : 0)), height: h))
            }
        }
        if g.tempGradient {
            fillVertical(path, Self.temperatureColors, inner)
        } else if let c1 = g.color1, let c2 = g.color2 {
            fillVertical(path, [c2, c1], inner)   // conky: colour1 at the bottom, colour2 at the top
        } else {
            NSGraphicsContext.saveGraphicsState()
            path.addClip()
            (g.color1 ?? color).setFill()
            inner.fill()
            NSGraphicsContext.restoreGraphicsState()
        }
    }

    /// Smooth area/line graph (Catmull-Rom spline through the samples).
    private func drawCurveGraph(_ inner: CGRect, _ g: GraphData, _ color: NSColor, fill: Bool) {
        let step = style.graphStep
        let n = Int(inner.width / step) + 2
        let vals = Array(g.values.suffix(n))
        guard vals.count >= 2 else { return }
        var scale = g.scale ?? ((vals.max() ?? 1) * 1.15)
        if scale <= 0 { scale = 1 }
        let lineW: CGFloat = 1.5
        let pts: [CGPoint] = vals.enumerated().map { i, v in
            let x = inner.maxX - CGFloat(vals.count - 1 - i) * step
            let y = inner.maxY - lineW / 2 - (inner.height - lineW) * fraction(v, scale, g.log)
            return CGPoint(x: x, y: y)
        }
        let curve = NSBezierPath()
        curve.move(to: pts[0])
        for i in 0..<(pts.count - 1) {
            let p0 = pts[max(0, i - 1)], p1 = pts[i], p2 = pts[i + 1], p3 = pts[min(pts.count - 1, i + 2)]
            func clampY(_ y: CGFloat) -> CGFloat { min(inner.maxY - lineW / 2, max(inner.minY + lineW / 2, y)) }
            let c1 = CGPoint(x: p1.x + (p2.x - p0.x) / 6, y: clampY(p1.y + (p2.y - p0.y) / 6))
            let c2 = CGPoint(x: p2.x - (p3.x - p1.x) / 6, y: clampY(p2.y - (p3.y - p1.y) / 6))
            curve.curve(to: p2, controlPoint1: c1, controlPoint2: c2)
        }
        let top = g.tempGradient ? NSColor.orange : (g.color2 ?? g.color1 ?? color)
        if fill {
            let area = curve.copy() as! NSBezierPath
            area.line(to: CGPoint(x: pts.last!.x, y: inner.maxY))
            area.line(to: CGPoint(x: pts[0].x, y: inner.maxY))
            area.close()
            // Gradient spans from the highest point of the curve down, so low graphs still get a visible fill.
            let peak = pts.map(\.y).min() ?? inner.minY
            let fillRect = CGRect(x: inner.minX, y: peak, width: inner.width, height: max(1, inner.maxY - peak))
            if g.tempGradient {
                fillVertical(area, Self.temperatureColors.map { $0.withAlphaComponent(0.5) }, inner)
            } else {
                let bottom = (g.color2 != nil ? (g.color1 ?? top) : top)
                fillVertical(area, [top.withAlphaComponent(0.55), bottom.withAlphaComponent(0.04)], fillRect)
            }
        }
        curve.lineWidth = lineW
        curve.lineJoinStyle = .round
        curve.lineCapStyle = .round
        top.setStroke()
        curve.stroke()
    }
}

/// Plain-text rendering for `out_to_console`.
func renderConsole(_ elems: [Elem], uppercase: Bool) -> String {
    var s = ""
    for e in elems {
        switch e {
        case .text(let t): s += uppercase ? t.uppercased() : t
        case .newline: s += "\n"
        case .bar(let f, _, _), .gauge(let f, _, _):
            let n = Int((max(0, min(1, f)) * 10).rounded())
            s += String(repeating: "#", count: n) + String(repeating: "_", count: 10 - n)
        case .hr: s += "------------------------------"
        case .alignr, .alignc: s += " "
        case .cell(let x, let w):
            // Fixed 4-character columns in the console.
            let lineStart = s.lastIndex(of: "\n").map { s.index(after: $0) } ?? s.startIndex
            let target = Int((x / max(1, w)).rounded()) * 4
            let have = s.distance(from: lineStart, to: s.endIndex)
            if have < target { s += String(repeating: " ", count: target - have) }
        default: break
        }
    }
    return s
}
