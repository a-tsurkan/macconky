//! Lays out render elements and draws them into an RGBA pixmap (desktop window and snapshots).

use crate::config::{parse_color, parse_font, Color, Config};
use crate::eval::{Elem, GraphData, ImageSpec};
use crate::fonts::{FontDb, TextFont};
use std::collections::HashMap;
use tiny_skia::{
    FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Mask, Paint, Path, PathBuilder, Pixmap, Point, Rect, Shader,
    SpreadMode, Stroke, StrokeDash, Transform,
};

/// Visual settings derived from `conky.config`. Windows-specific keys (`windows_*`) fall back to the
/// macOS ones (`macos_*`) so themes work on both.
#[derive(Clone)]
pub struct RenderStyle {
    pub font: crate::config::FontSpec,
    pub color: Color,
    pub shade_color: Color,
    pub outline_color: Color,
    pub draw_shades: bool,
    pub draw_outline: bool,
    pub draw_borders: bool,
    pub draw_graph_borders: bool,
    pub draw_bar_borders: bool,
    pub border_width: f32,
    pub inner_margin: f32,
    pub outer_margin: f32,
    pub stippled_borders: f32,
    pub uppercase: bool,
    pub minimum_width: f32,
    pub minimum_height: f32,
    pub maximum_width: f32,
    pub transparent: bool,
    pub background: Color,
    pub border_color: Option<Color>,
    pub corner_radius: f32,
    pub bar_radius: f32,
    pub bar_background: Option<Color>,
    pub graph_style: String,
    pub graph_step: f32,
    pub graph_background: Option<Color>,
    pub graph_radius: f32,
    pub blur: bool,
    pub blur_material: String,
    /// windows_font_smoothing: "system" (default), "cleartype" or "grayscale".
    pub font_smoothing: String,
}

fn k(name: &str) -> [String; 2] {
    [format!("windows_{name}"), format!("macos_{name}")]
}

impl RenderStyle {
    pub fn new(c: &Config) -> RenderStyle {
        let opt = |name: &str| {
            let keys = k(name);
            c.opt_any(&[keys[0].as_str(), keys[1].as_str()])
        };
        let dbl = |name: &str, def: f64| {
            let keys = k(name);
            c.double_any(&[keys[0].as_str(), keys[1].as_str()], def)
        };
        let min_size: Vec<f64> = c.opt("minimum_size").map(|s| s.split_whitespace().filter_map(|x| x.parse().ok()).collect()).unwrap_or_default();
        let argb = c.bool("own_window_argb_visual", false);
        let argb_value = c.int("own_window_argb_value", 255);
        let mut bg = c.color("own_window_colour", c.color("own_window_color", Color::BLACK));
        if argb {
            bg = bg.with_alpha(argb_value as f32 / 255.0);
        }
        let blur_keys = k("blur");
        RenderStyle {
            font: parse_font(&c.string("font", "Consolas:size=11"), 11.0),
            color: c.color("default_color", Color::WHITE),
            shade_color: c.color("default_shade_color", Color::BLACK),
            outline_color: c.color("default_outline_color", Color::BLACK),
            draw_shades: c.bool("draw_shades", true),
            draw_outline: c.bool("draw_outline", false),
            draw_borders: c.bool("draw_borders", false),
            draw_graph_borders: c.bool("draw_graph_borders", true),
            draw_bar_borders: c.bool("draw_bar_borders", true),
            border_width: c.double("border_width", 1.0) as f32,
            inner_margin: c.double("border_inner_margin", 3.0) as f32,
            outer_margin: c.double("border_outer_margin", 1.0) as f32,
            stippled_borders: c.double("stippled_borders", 0.0) as f32,
            uppercase: c.bool("uppercase", false),
            minimum_width: c.double("minimum_width", min_size.first().copied().unwrap_or(0.0)) as f32,
            minimum_height: c.double("minimum_height", min_size.get(1).copied().unwrap_or(0.0)) as f32,
            maximum_width: c.double("maximum_width", 0.0) as f32,
            transparent: c.bool("own_window_transparent", false) || (argb && argb_value == 0),
            background: bg,
            border_color: opt("border_color").and_then(|s| parse_color(&s)),
            corner_radius: dbl("corner_radius", 0.0) as f32,
            bar_radius: dbl("bar_radius", 0.0) as f32,
            bar_background: opt("bar_background").and_then(|s| parse_color(&s)),
            graph_style: opt("graph_style").unwrap_or_else(|| "bars".into()).to_lowercase(),
            graph_step: dbl("graph_step", 1.0).max(1.0) as f32,
            graph_background: opt("graph_background").and_then(|s| parse_color(&s)),
            graph_radius: dbl("graph_radius", 0.0) as f32,
            blur: c.bool_any(&[blur_keys[0].as_str(), blur_keys[1].as_str()], false),
            blur_material: opt("blur_material").unwrap_or_else(|| "blur".into()).to_lowercase(),
            font_smoothing: opt("font_smoothing").unwrap_or_else(|| "system".into()),
        }
    }

    pub fn pad(&self) -> f32 {
        self.outer_margin + if self.draw_borders { self.border_width } else { 0.0 } + self.inner_margin
    }
}

#[derive(Clone)]
enum Item {
    Text { s: String, font: TextFont, color: Color, shade: Color, outline: Color, bg: Option<Color> },
    Bar(f64, f32, f32, Color),
    Gauge(f64, f32, f32, Color),
    Graph(GraphData, Color),
    Hr(f32, bool, Color),
    Goto(f32),
    Offset(f32),
    AlignR,
    AlignC,
    Cell(f32, f32),
}

impl Item {
    fn is_alignment(&self) -> bool {
        matches!(self, Item::Goto(_) | Item::AlignR | Item::AlignC | Item::Cell(..))
    }
}

struct Line {
    items: Vec<Item>,
    voffset: f32,
    empty_font: TextFont,
}

#[derive(Clone)]
struct Placed {
    item: Item,
    frame: Rect,
    baseline: f32,
}

pub struct Renderer {
    pub style: RenderStyle,
    pub fonts: FontDb,
    placed: Vec<Placed>,
    images: Vec<ImageSpec>,
    image_cache: HashMap<String, Option<Pixmap>>,
    /// Layout size in logical pixels.
    pub width: f32,
    pub height: f32,
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::from_xywh(x, y, w.max(0.01), h.max(0.01)).unwrap_or(Rect::from_xywh(0.0, 0.0, 1.0, 1.0).unwrap())
}

fn rrect_path(r: Rect, radius: f32) -> Option<Path> {
    let rad = radius.min(r.width() / 2.0).min(r.height() / 2.0).max(0.0);
    if rad <= 0.01 {
        return Some(PathBuilder::from_rect(r));
    }
    let (x0, y0, x1, y1) = (r.left(), r.top(), r.right(), r.bottom());
    let c = rad * 0.447_715; // 1 - 0.552285 (cubic circle approximation)
    let mut pb = PathBuilder::new();
    pb.move_to(x0 + rad, y0);
    pb.line_to(x1 - rad, y0);
    pb.cubic_to(x1 - c, y0, x1, y0 + c, x1, y0 + rad);
    pb.line_to(x1, y1 - rad);
    pb.cubic_to(x1, y1 - c, x1 - c, y1, x1 - rad, y1);
    pb.line_to(x0 + rad, y1);
    pb.cubic_to(x0 + c, y1, x0, y1 - c, x0, y1 - rad);
    pb.line_to(x0, y0 + rad);
    pb.cubic_to(x0, y0 + c, x0 + c, y0, x0 + rad, y0);
    pb.close();
    pb.finish()
}

fn solid(c: Color) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(c.skia());
    p.anti_alias = true;
    p
}

fn arc_points(cx: f32, cy: f32, r: f32, from_deg: f32, to_deg: f32) -> Vec<Point> {
    let n = (((to_deg - from_deg).abs() / 6.0).ceil() as usize).max(2);
    (0..=n)
        .map(|i| {
            let a = (from_deg + (to_deg - from_deg) * i as f32 / n as f32).to_radians();
            Point::from_xy(cx + r * a.cos(), cy + r * a.sin())
        })
        .collect()
}

fn polyline(pts: &[Point]) -> Option<Path> {
    let mut pb = PathBuilder::new();
    pb.move_to(pts.first()?.x, pts[0].y);
    for p in &pts[1..] {
        pb.line_to(p.x, p.y);
    }
    pb.finish()
}

impl Renderer {
    pub fn new(style: RenderStyle) -> Renderer {
        let mut fonts = FontDb::new();
        fonts.set_smoothing(&style.font_smoothing);
        Renderer { style, fonts, placed: Vec::new(), images: Vec::new(), image_cache: HashMap::new(), width: 100.0, height: 20.0 }
    }

    fn text_width(&mut self, s: &str, f: &TextFont) -> f32 {
        self.fonts.text_width(f, s)
    }

    fn natural_width(&mut self, items: &[Item]) -> f32 {
        let mut x: f32 = 0.0;
        let mut max_x: f32 = 0.0;
        for it in items {
            match it {
                Item::Goto(gx) => x = *gx,
                Item::Offset(dx) => x += dx,
                Item::AlignR | Item::AlignC => {}
                Item::Cell(cx, cw) => {
                    x = *cx;
                    max_x = max_x.max(cx + cw);
                }
                Item::Text { s, font, .. } => x += self.text_width(s, font),
                Item::Bar(_, w, _, _) => x += w,
                Item::Gauge(_, w, h, _) => x += if *w > 0.0 { *w } else { h * 2.0 },
                Item::Graph(g, _) => x += g.width,
                Item::Hr(..) => {}
            }
            max_x = max_x.max(x);
        }
        max_x
    }

    pub fn layout(&mut self, elems: &[Elem]) {
        let base = self.fonts.font(&self.style.font);
        let mut font = base.clone();
        let mut color = self.style.color;
        let mut shade = self.style.shade_color;
        let mut outline = self.style.outline_color;
        let mut highlight: Option<Color> = None;
        let mut lines = vec![Line { items: Vec::new(), voffset: 0.0, empty_font: font.clone() }];
        let mut imgs = Vec::new();
        let upper = self.style.uppercase;

        for e in elems {
            let line = lines.last_mut().unwrap();
            match e {
                Elem::Text(s) => line.items.push(Item::Text {
                    s: if upper { s.to_uppercase() } else { s.clone() },
                    font: font.clone(),
                    color,
                    shade,
                    outline,
                    bg: highlight,
                }),
                Elem::Newline => lines.push(Line { items: Vec::new(), voffset: 0.0, empty_font: font.clone() }),
                Elem::Color(c) => color = c.unwrap_or(self.style.color),
                Elem::Font(f) => {
                    font = match f {
                        Some(spec) => self.fonts.font(spec),
                        None => base.clone(),
                    };
                    let line = lines.last_mut().unwrap();
                    if line.items.is_empty() {
                        line.empty_font = font.clone();
                    }
                }
                Elem::ShadeColor(c) => shade = c.unwrap_or(self.style.shade_color),
                Elem::OutlineColor(c) => outline = c.unwrap_or(self.style.outline_color),
                Elem::Goto(x) => line.items.push(Item::Goto(*x)),
                Elem::Offset(x) => line.items.push(Item::Offset(*x)),
                Elem::VOffset(y) => line.voffset += y,
                Elem::AlignR => line.items.push(Item::AlignR),
                Elem::AlignC => line.items.push(Item::AlignC),
                Elem::Cell(x, w) => line.items.push(Item::Cell(*x, *w)),
                Elem::Highlight(c) => highlight = *c,
                Elem::Hr(h, st) => line.items.push(Item::Hr(*h, *st, color)),
                Elem::Bar(f, w, h) => line.items.push(Item::Bar(*f, *w, *h, color)),
                Elem::Gauge(f, w, h) => line.items.push(Item::Gauge(*f, *w, *h, color)),
                Elem::Graph(g) => line.items.push(Item::Graph(g.clone(), color)),
                Elem::Image(spec) => imgs.push(spec.clone()),
            }
        }
        self.images = imgs;

        let pad = self.style.pad();
        let mut natural: f32 = 0.0;
        for line in &lines {
            let items = line.items.clone();
            natural = natural.max(self.natural_width(&items));
        }
        let mut content_w = natural.max(self.style.minimum_width - 2.0 * pad);
        if self.style.maximum_width > 0.0 {
            content_w = content_w.min(self.style.maximum_width - 2.0 * pad);
        }
        content_w = content_w.max(10.0);

        let mut result = Vec::new();
        let mut y: f32 = 0.0;
        let mut min_y: f32 = 0.0;
        for line in &lines {
            let (mut ascent, mut descent, mut other) = (0.0f32, 0.0f32, 0.0f32);
            let mut has_text = false;
            for it in &line.items {
                match it {
                    Item::Text { font, .. } => {
                        has_text = true;
                        ascent = ascent.max(font.ascent());
                        descent = descent.max(font.line_height() - font.ascent());
                    }
                    Item::Bar(_, _, h, _) | Item::Gauge(_, _, h, _) => other = other.max(*h),
                    Item::Graph(g, _) => other = other.max(g.height),
                    Item::Hr(h, _, _) => other = other.max(*h),
                    _ => {}
                }
            }
            if !has_text {
                ascent = line.empty_font.ascent();
                descent = line.empty_font.line_height() - ascent;
            }
            let text_h = (ascent + descent).ceil();
            let line_h = text_h.max(other.ceil());
            let top = y + line.voffset;
            let baseline = top + line_h - descent;

            let mut x: f32 = 0.0;
            for (i, it) in line.items.iter().enumerate() {
                let group = || -> Vec<Item> { line.items[i + 1..].iter().take_while(|x| !x.is_alignment()).cloned().collect() };
                match it {
                    Item::Goto(gx) => x = *gx,
                    Item::Offset(dx) => x += dx,
                    Item::AlignR | Item::AlignC => {
                        let g = group();
                        let gw = self.natural_width(&g);
                        x = if matches!(it, Item::AlignR) { x.max(content_w - gw) } else { x.max((content_w - gw) / 2.0) };
                    }
                    Item::Cell(cx, cw) => {
                        let g = group();
                        let gw = self.natural_width(&g);
                        x = cx + (cw - gw) / 2.0;
                    }
                    Item::Text { s, font, .. } => {
                        let w = self.text_width(s, font);
                        result.push(Placed {
                            item: it.clone(),
                            frame: rect(x, baseline - font.ascent(), w, font.ascent() - font.descent()),
                            baseline,
                        });
                        x += w;
                    }
                    Item::Bar(_, bw, bh, _) => {
                        let w = if *bw > 0.0 { *bw } else { (content_w - x).max(1.0) };
                        let mut by = (baseline - ascent / 2.0) - bh / 2.0;
                        if *bh >= text_h {
                            by = top + line_h - bh;
                        }
                        result.push(Placed { item: it.clone(), frame: rect(x, by.round(), w, *bh), baseline });
                        x += w;
                    }
                    Item::Gauge(_, gw, gh, _) => {
                        let w = if *gw > 0.0 { *gw } else { gh * 2.0 };
                        result.push(Placed { item: it.clone(), frame: rect(x, top + line_h - gh, w, *gh), baseline });
                        x += w;
                    }
                    Item::Graph(g, _) => {
                        let w = if g.width > 0.0 { g.width } else { (content_w - x).max(1.0) };
                        result.push(Placed { item: it.clone(), frame: rect(x, top + line_h - g.height, w, g.height), baseline });
                        x += w;
                    }
                    Item::Hr(h, _, _) => {
                        let w = (content_w - x).max(1.0);
                        let mid = if has_text { baseline - ascent / 2.0 } else { top + line_h / 2.0 };
                        result.push(Placed { item: it.clone(), frame: rect(x, (mid - h / 2.0).round(), w, *h), baseline });
                        x = content_w;
                    }
                }
            }
            min_y = min_y.min(top);
            y = top + line_h;
        }
        let shift = -min_y;
        self.placed = result
            .into_iter()
            .map(|mut p| {
                p.frame = rect(p.frame.x() + pad, p.frame.y() + pad + shift, p.frame.width(), p.frame.height());
                p.baseline += pad + shift;
                p
            })
            .collect();
        let h = (y + shift + 2.0 * pad).max(self.style.minimum_height);
        self.width = (content_w + 2.0 * pad).ceil();
        self.height = h.ceil();
    }

    /// Renders the laid-out widget at `scale` (device pixels per layout pixel).
    pub fn draw(&mut self, scale: f32, backdrop: Option<Color>) -> Pixmap {
        let w = (self.width * scale).ceil().max(1.0) as u32;
        let h = (self.height * scale).ceil().max(1.0) as u32;
        let mut pm = Pixmap::new(w, h).unwrap();
        let t = Transform::from_scale(scale, scale);
        let s = self.style.clone();
        let bounds = rect(0.0, 0.0, self.width, self.height);
        if let Some(bd) = backdrop {
            if let Some(p) = rrect_path(bounds, s.corner_radius) {
                pm.fill_path(&p, &solid(bd), FillRule::Winding, t, None);
            }
        }
        if !s.transparent {
            if let Some(p) = rrect_path(bounds, s.corner_radius) {
                pm.fill_path(&p, &solid(s.background), FillRule::Winding, t, None);
            }
        }
        if s.draw_borders {
            let inset = s.outer_margin + s.border_width / 2.0;
            let r = rect(inset, inset, self.width - 2.0 * inset, self.height - 2.0 * inset);
            if let Some(p) = rrect_path(r, (s.corner_radius - inset).max(0.0)) {
                let mut st = Stroke { width: s.border_width, ..Default::default() };
                if s.stippled_borders > 0.0 {
                    st.dash = StrokeDash::new(vec![s.stippled_borders, s.stippled_borders], 0.0);
                }
                pm.stroke_path(&p, &solid(s.border_color.unwrap_or(s.color)), &st, t, None);
            }
        }
        let images = self.images.clone();
        for img in &images {
            self.draw_image(&mut pm, img, scale);
        }
        let placed = self.placed.clone();
        for p in &placed {
            self.draw_item(&mut pm, p, scale, t);
        }
        pm
    }

    fn draw_image(&mut self, pm: &mut Pixmap, spec: &ImageSpec, scale: f32) {
        let img = self.image_cache.entry(spec.path.clone()).or_insert_with(|| Pixmap::load_png(&spec.path).ok());
        let Some(img) = img else { return };
        let w = spec.width.unwrap_or(img.width() as f32);
        let h = spec.height.unwrap_or(img.height() as f32);
        let t = Transform::from_scale(scale, scale)
            .pre_translate(spec.x, spec.y)
            .pre_scale(w / img.width() as f32, h / img.height() as f32);
        pm.draw_pixmap(0, 0, img.as_ref(), &tiny_skia::PixmapPaint { quality: tiny_skia::FilterQuality::Bicubic, ..Default::default() }, t, None);
    }

    fn draw_item(&mut self, pm: &mut Pixmap, p: &Placed, scale: f32, t: Transform) {
        let s = self.style.clone();
        match &p.item {
            Item::Text { s: text, font, color, shade, outline, bg } => {
                if let Some(bg) = bg {
                    // Pill (a circle for one or two characters) behind the text.
                    let h = (font.ascent() - font.descent()).ceil() + 3.0;
                    let w = (p.frame.width() + 8.0).max(h);
                    let mid_y = p.baseline - font.cap_height() / 2.0;
                    let cx = p.frame.x() + p.frame.width() / 2.0;
                    if let Some(path) = rrect_path(rect(cx - w / 2.0, mid_y - h / 2.0, w, h), h / 2.0) {
                        pm.fill_path(&path, &solid(*bg), FillRule::Winding, t, None);
                    }
                }
                let x = p.frame.x();
                if s.draw_outline {
                    for dx in [-1.0f32, 0.0, 1.0] {
                        for dy in [-1.0f32, 0.0, 1.0] {
                            if dx != 0.0 || dy != 0.0 {
                                self.fonts.draw_text(pm, font, text, x + dx, p.baseline + dy, *outline, scale);
                            }
                        }
                    }
                }
                if s.draw_shades && !s.draw_outline {
                    self.fonts.draw_text(pm, font, text, x + 1.0, p.baseline + 1.0, *shade, scale);
                }
                self.fonts.draw_text(pm, font, text, x, p.baseline, *color, scale);
            }
            Item::Bar(f, _, _, color) => self.draw_bar(pm, p.frame, clamp01(*f), *color, t),
            Item::Gauge(f, _, _, color) => self.draw_gauge(pm, p.frame, clamp01(*f), *color, t),
            Item::Graph(g, color) => self.draw_graph(pm, p.frame, g, *color, t),
            Item::Hr(h, stippled, color) => {
                let r = p.frame;
                if *stippled {
                    let mut x = r.left();
                    while x < r.right() {
                        pm.fill_rect(rect(x, r.top(), 2.0, *h), &solid(*color), t, None);
                        x += 4.0;
                    }
                } else {
                    if s.draw_shades {
                        pm.fill_rect(rect(r.x() + 1.0, r.y() + 1.0, r.width(), r.height()), &solid(s.shade_color), t, None);
                    }
                    pm.fill_rect(r, &solid(*color), t, None);
                }
            }
            _ => {}
        }
    }

    fn draw_bar(&self, pm: &mut Pixmap, r: Rect, f: f64, color: Color, t: Transform) {
        let s = &self.style;
        let radius = s.bar_radius.min(r.height() / 2.0);
        if let Some(track) = s.bar_background {
            if let Some(p) = rrect_path(r, radius) {
                pm.fill_path(&p, &solid(track), FillRule::Winding, t, None);
            }
        }
        let w = (r.width() * f as f32).round();
        if w > 0.0 {
            let fr = rect(r.x(), r.y(), w.max(radius * 2.0), r.height());
            if s.draw_shades && !s.draw_outline {
                if let Some(p) = rrect_path(rect(fr.x() + 1.0, fr.y() + 1.0, fr.width(), fr.height()), radius) {
                    pm.fill_path(&p, &solid(s.shade_color), FillRule::Winding, t, None);
                }
            }
            if let Some(p) = rrect_path(fr, radius) {
                pm.fill_path(&p, &solid(color), FillRule::Winding, t, None);
            }
        }
        if s.draw_bar_borders {
            if let Some(p) = rrect_path(rect(r.x() + 0.5, r.y() + 0.5, r.width() - 1.0, r.height() - 1.0), radius) {
                pm.stroke_path(&p, &solid(color), &Stroke { width: 1.0, ..Default::default() }, t, None);
            }
        }
    }

    fn draw_gauge(&self, pm: &mut Pixmap, r: Rect, f: f64, color: Color, t: Transform) {
        let radius = (r.width() / 2.0).min(r.height()) - 1.0;
        let (cx, cy) = (r.x() + r.width() / 2.0, r.bottom() - 1.0);
        // y grows downwards: 180°→360° is the upper half.
        if let Some(p) = polyline(&arc_points(cx, cy, radius, 180.0, 360.0)) {
            pm.stroke_path(&p, &solid(self.style.bar_background.unwrap_or(color)), &Stroke { width: 1.0, ..Default::default() }, t, None);
        }
        let angle = 180.0 + 180.0 * f as f32;
        if f > 0.0 {
            if let Some(p) = polyline(&arc_points(cx, cy, radius - 2.0, 180.0, angle)) {
                let st = Stroke { width: (radius / 4.0).max(2.0), line_cap: LineCap::Round, ..Default::default() };
                pm.stroke_path(&p, &solid(color.with_alpha(color.a * 0.6)), &st, t, None);
            }
        }
        let a = angle.to_radians();
        if let Some(p) = polyline(&[Point::from_xy(cx, cy), Point::from_xy(cx + a.cos() * radius, cy + a.sin() * radius)]) {
            let st = Stroke { width: 1.5, line_cap: LineCap::Round, ..Default::default() };
            pm.stroke_path(&p, &solid(color), &st, t, None);
        }
    }

    /// Vertical gradient shader, colors[0] at `top`.
    fn vertical(colors: &[Color], top: f32, bottom: f32) -> Option<Shader<'static>> {
        let n = colors.len().max(2) - 1;
        let stops: Vec<GradientStop> =
            colors.iter().enumerate().map(|(i, c)| GradientStop::new(i as f32 / n as f32, c.skia())).collect();
        LinearGradient::new(Point::from_xy(0.0, top), Point::from_xy(0.0, bottom.max(top + 0.5)), stops, SpreadMode::Pad, Transform::identity())
    }

    fn temperature_colors() -> Vec<Color> {
        // red, orange, yellow, green, cyan, blue
        [0xFF0000, 0xFF8000, 0xFFFF00, 0x00FF00, 0x00FFFF, 0x0000FF].iter().map(|c| Color::rgb(*c)).collect()
    }

    fn draw_graph(&self, pm: &mut Pixmap, r: Rect, g: &GraphData, color: Color, t: Transform) {
        let s = &self.style;
        let radius = s.graph_radius.min(r.height() / 2.0);
        let frame = rrect_path(r, radius);
        if let (Some(bg), Some(p)) = (s.graph_background, frame.as_ref()) {
            pm.fill_path(p, &solid(bg), FillRule::Winding, t, None);
        }
        let inner = if s.draw_graph_borders { rect(r.x() + 1.0, r.y() + 1.0, r.width() - 2.0, r.height() - 2.0) } else { r };
        let mut mask = Mask::new(pm.width(), pm.height());
        if let (Some(m), Some(p)) = (mask.as_mut(), frame.as_ref()) {
            m.fill_path(p, FillRule::Winding, true, t);
        }
        if s.graph_style == "area" || s.graph_style == "line" {
            self.draw_curve_graph(pm, inner, g, color, s.graph_style == "area", t, mask.as_ref());
        } else {
            self.draw_bar_graph(pm, inner, g, color, t, mask.as_ref());
        }
        if s.draw_graph_borders {
            if let Some(p) = rrect_path(rect(r.x() + 0.5, r.y() + 0.5, r.width() - 1.0, r.height() - 1.0), radius) {
                pm.stroke_path(&p, &solid(color), &Stroke { width: 1.0, ..Default::default() }, t, None);
            }
        }
    }

    fn fraction(v: f64, scale: f64, log: bool) -> f32 {
        let f = if log { (v.max(0.0) + 1.0).log10() / (scale + 1.0).log10() } else { v / scale };
        (if f.is_finite() { f } else { 0.0 }).clamp(0.0, 1.0) as f32
    }

    fn draw_bar_graph(&self, pm: &mut Pixmap, inner: Rect, g: &GraphData, color: Color, t: Transform, mask: Option<&Mask>) {
        let step = self.style.graph_step;
        let n = ((inner.width() / step) as usize).max(1);
        let vals = &g.values[g.values.len().saturating_sub(n)..];
        let mut scale = g.scale.unwrap_or_else(|| vals.iter().cloned().fold(0.0, f64::max));
        if scale <= 0.0 {
            scale = 1.0;
        }
        let start_x = inner.right() - vals.len() as f32 * step;
        let mut pb = PathBuilder::new();
        let mut any = false;
        for (i, v) in vals.iter().enumerate() {
            let h = inner.height() * Self::fraction(*v, scale, g.log);
            if h > 0.0 {
                let w = (step - if step > 2.0 { 1.0 } else { 0.0 }).max(1.0);
                if let Some(rr) = Rect::from_xywh(start_x + i as f32 * step, inner.bottom() - h, w, h) {
                    pb.push_rect(rr);
                    any = true;
                }
            }
        }
        if !any {
            return;
        }
        let Some(path) = pb.finish() else { return };
        let mut paint = solid(g.color1.unwrap_or(color));
        if g.temp_gradient {
            if let Some(sh) = Self::vertical(&Self::temperature_colors(), inner.top(), inner.bottom()) {
                paint.shader = sh;
            }
        } else if let (Some(c1), Some(c2)) = (g.color1, g.color2) {
            // conky: colour1 at the bottom, colour2 at the top
            if let Some(sh) = Self::vertical(&[c2, c1], inner.top(), inner.bottom()) {
                paint.shader = sh;
            }
        }
        pm.fill_path(&path, &paint, FillRule::Winding, t, mask);
    }

    /// Smooth area / line graph (Catmull-Rom spline through the samples).
    #[allow(clippy::too_many_arguments)]
    fn draw_curve_graph(&self, pm: &mut Pixmap, inner: Rect, g: &GraphData, color: Color, fill: bool, t: Transform, mask: Option<&Mask>) {
        let step = self.style.graph_step;
        let n = (inner.width() / step) as usize + 2;
        let vals = &g.values[g.values.len().saturating_sub(n)..];
        if vals.len() < 2 {
            return;
        }
        let mut scale = g.scale.unwrap_or_else(|| vals.iter().cloned().fold(0.0, f64::max) * 1.15);
        if scale <= 0.0 {
            scale = 1.0;
        }
        let lw = 1.5f32;
        let pts: Vec<Point> = vals
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let x = inner.right() - (vals.len() - 1 - i) as f32 * step;
                let y = inner.bottom() - lw / 2.0 - (inner.height() - lw) * Self::fraction(*v, scale, g.log);
                Point::from_xy(x, y)
            })
            .collect();
        let clamp_y = |y: f32| y.clamp(inner.top() + lw / 2.0, inner.bottom() - lw / 2.0);
        let build = |close: bool| -> Option<Path> {
            let mut pb = PathBuilder::new();
            pb.move_to(pts[0].x, pts[0].y);
            for i in 0..pts.len() - 1 {
                let p0 = pts[i.saturating_sub(1)];
                let p1 = pts[i];
                let p2 = pts[i + 1];
                let p3 = pts[(i + 2).min(pts.len() - 1)];
                let c1 = Point::from_xy(p1.x + (p2.x - p0.x) / 6.0, clamp_y(p1.y + (p2.y - p0.y) / 6.0));
                let c2 = Point::from_xy(p2.x - (p3.x - p1.x) / 6.0, clamp_y(p2.y - (p3.y - p1.y) / 6.0));
                pb.cubic_to(c1.x, c1.y, c2.x, c2.y, p2.x, p2.y);
            }
            if close {
                pb.line_to(pts.last().unwrap().x, inner.bottom());
                pb.line_to(pts[0].x, inner.bottom());
                pb.close();
            }
            pb.finish()
        };
        let top = if g.temp_gradient { Color::rgb(0xFF8000) } else { g.color2.or(g.color1).unwrap_or(color) };
        if fill {
            if let Some(area) = build(true) {
                // The gradient spans from the curve's highest point down, so low graphs still get a visible fill.
                let peak = pts.iter().map(|p| p.y).fold(inner.bottom(), f32::min);
                let mut paint = solid(top);
                let shader = if g.temp_gradient {
                    let cols: Vec<Color> = Self::temperature_colors().into_iter().map(|c| c.with_alpha(0.5)).collect();
                    Self::vertical(&cols, inner.top(), inner.bottom())
                } else {
                    let bottom = if g.color2.is_some() { g.color1.unwrap_or(top) } else { top };
                    Self::vertical(&[top.with_alpha(top.a * 0.55), bottom.with_alpha(bottom.a * 0.04)], peak, inner.bottom().max(peak + 1.0))
                };
                if let Some(sh) = shader {
                    paint.shader = sh;
                }
                pm.fill_path(&area, &paint, FillRule::Winding, t, mask);
            }
        }
        if let Some(curve) = build(false) {
            let st = Stroke { width: lw, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() };
            pm.stroke_path(&curve, &solid(top), &st, t, mask);
        }
    }
}

fn clamp01(f: f64) -> f64 {
    if f.is_finite() { f.clamp(0.0, 1.0) } else { 0.0 }
}
