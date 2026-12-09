//! Font lookup (installed fonts by family, weight and style), text measurement and glyph rasterization.
//! Pure Rust (ab_glyph + ttf-parser), so the renderer works the same on every platform.

use crate::config::{Color, FontSpec};
use ab_glyph::{Font, FontVec, GlyphId, PxScale, VariableFont, point};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

pub struct Face {
    pub id: usize,
    pub font: FontVec,
    path: PathBuf,
    index: u32,
    /// A variable font at a chosen weight: DirectWrite would need the axis values, so these
    /// stay with ab_glyph.
    variable: bool,
    upem: f32,
    height_u: f32,
    ascent_u: f32,
    descent_u: f32,
    line_gap_u: f32,
}

impl Face {
    fn scale(&self, size: f32) -> PxScale {
        PxScale::from(size * self.height_u / self.upem)
    }
    fn per_unit(&self, size: f32) -> f32 {
        size / self.upem
    }
}

/// A resolved font: the face plus the requested size and tracking.
#[derive(Clone)]
pub struct TextFont {
    pub spec: FontSpec,
    pub face: Rc<Face>,
}

impl TextFont {
    pub fn ascent(&self) -> f32 {
        self.face.ascent_u * self.face.per_unit(self.spec.size)
    }
    /// Negative, like NSFont.descender.
    pub fn descent(&self) -> f32 {
        self.face.descent_u * self.face.per_unit(self.spec.size)
    }
    pub fn line_height(&self) -> f32 {
        (self.face.ascent_u - self.face.descent_u + self.face.line_gap_u.max(0.0)) * self.face.per_unit(self.spec.size)
    }
    /// Approximate cap height (for centering pills on text).
    pub fn cap_height(&self) -> f32 {
        self.ascent() * 0.72
    }
}

pub struct Bitmap {
    pub left: i32,
    pub top: i32,
    pub w: u32,
    pub h: u32,
    /// Coverage: one byte per pixel, or three (red, green, blue subpixels) when `rgb`.
    pub cov: Vec<u8>,
    pub rgb: bool,
}

struct Candidate {
    hint: String,
    path: PathBuf,
}

const STYLE_WORDS: &[&str] = &[
    "thin", "hairline", "extralight", "ultralight", "light", "semilight", "regular", "normal", "book", "roman", "medium",
    "semibold", "demibold", "demi", "bold", "extrabold", "ultrabold", "heavy", "black", "italic", "oblique",
];

fn squash(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

pub struct FontDb {
    candidates: Vec<Candidate>,
    files: HashMap<PathBuf, Rc<Vec<u8>>>,
    faces: HashMap<(PathBuf, u32, u16), Rc<Face>>,
    resolved: HashMap<(String, u16, bool), Option<Rc<Face>>>,
    fallback_names: Vec<&'static str>,
    fallbacks: Option<Vec<Rc<Face>>>,
    next_id: usize,
    glyphs: RefCell<HashMap<(usize, u16, u32, u8), Rc<Bitmap>>>,
    widths: RefCell<HashMap<String, f32>>,
    #[cfg(windows)]
    dw: RefCell<crate::dwrite::Rasterizer>,
}

impl FontDb {
    pub fn new() -> FontDb {
        FontDb {
            candidates: list_candidates(),
            files: HashMap::new(),
            faces: HashMap::new(),
            resolved: HashMap::new(),
            fallback_names: if cfg!(windows) {
                vec!["Segoe UI", "Segoe UI Symbol", "Segoe UI Emoji", "Cascadia Mono", "Consolas", "Arial", "Microsoft YaHei", "Malgun Gothic"]
            } else {
                vec!["SFNS", "Apple Symbols", "Menlo", "Arial Unicode"]
            },
            fallbacks: None,
            next_id: 1,
            glyphs: RefCell::new(HashMap::new()),
            widths: RefCell::new(HashMap::new()),
            #[cfg(windows)]
            dw: RefCell::new(crate::dwrite::Rasterizer::new()),
        }
    }

    /// Family aliases: macOS / Linux names map to the closest Windows font.
    fn aliases(family: &str) -> Vec<String> {
        let f = family.trim().to_lowercase();
        let sans = ["system", "system font", "sf pro", "sf pro text", "sf pro display", "-apple-system", "helvetica", "helvetica neue",
            "sans", "sans-serif", "dejavu sans", "ubuntu", "noto sans", "inter", "roboto"];
        let mono = ["mono", "monospace", "menlo", "monaco", "sf mono", "dejavu sans mono", "ubuntu mono", "liberation mono",
            "noto sans mono", "courier", "courier new", "jetbrains mono", "fira code", "fira mono"];
        let mut out = vec![family.trim().to_string()];
        if cfg!(windows) {
            if sans.contains(&f.as_str()) {
                out.push("Segoe UI".into());
            }
            if mono.contains(&f.as_str()) {
                out.push("Cascadia Mono".into());
                out.push("Consolas".into());
            }
            out.push("Segoe UI".into());
        } else {
            if sans.contains(&f.as_str()) || f.starts_with("segoe") {
                out.push("SFNS".into());
            }
            if mono.contains(&f.as_str()) || f.starts_with("cascadia") || f == "consolas" {
                out.push("SFNSMono".into());
                out.push("Menlo".into());
            }
            out.push("SFNS".into());
        }
        out
    }

    pub fn font(&mut self, spec: &FontSpec) -> TextFont {
        let key = (spec.family.to_lowercase(), spec.weight, spec.italic);
        if let Some(Some(face)) = self.resolved.get(&key) {
            return TextFont { spec: spec.clone(), face: face.clone() };
        }
        let mut face = None;
        for fam in Self::aliases(&spec.family) {
            if let Some(f) = self.find(&fam, spec.weight, spec.italic) {
                face = Some(f);
                break;
            }
        }
        let face = face.or_else(|| self.any_face()).expect("no usable font found");
        self.resolved.insert(key, Some(face.clone()));
        TextFont { spec: spec.clone(), face }
    }

    fn any_face(&mut self) -> Option<Rc<Face>> {
        let paths: Vec<PathBuf> = self.candidates.iter().map(|c| c.path.clone()).collect();
        for p in paths {
            if let Some(f) = self.load(&p, 0, None) {
                return Some(f);
            }
        }
        None
    }

    fn file(&mut self, path: &PathBuf) -> Option<Rc<Vec<u8>>> {
        if let Some(d) = self.files.get(path) {
            return Some(d.clone());
        }
        let data = Rc::new(std::fs::read(path).ok()?);
        self.files.insert(path.clone(), data.clone());
        Some(data)
    }

    fn load(&mut self, path: &PathBuf, index: u32, wght: Option<u16>) -> Option<Rc<Face>> {
        let key = (path.clone(), index, wght.unwrap_or(0));
        if let Some(f) = self.faces.get(&key) {
            return Some(f.clone());
        }
        let data = self.file(path)?;
        let mut font = FontVec::try_from_vec_and_index(data.as_ref().clone(), index).ok()?;
        if let Some(w) = wght {
            font.set_variation(b"wght", w as f32);
        }
        let upem = font.units_per_em().unwrap_or(1000.0);
        let face = Rc::new(Face {
            id: self.next_id,
            upem,
            height_u: font.height_unscaled(),
            ascent_u: font.ascent_unscaled(),
            descent_u: font.descent_unscaled(),
            line_gap_u: font.line_gap_unscaled(),
            font,
            path: path.clone(),
            index,
            variable: wght.is_some(),
        });
        self.next_id += 1;
        self.faces.insert(key, face.clone());
        Some(face)
    }

    /// Best face of `family` for the weight / style, among installed fonts.
    fn find(&mut self, family: &str, weight: u16, italic: bool) -> Option<Rc<Face>> {
        let want = squash(family);
        if want.is_empty() {
            return None;
        }
        let paths: Vec<PathBuf> =
            self.candidates.iter().filter(|c| c.hint.starts_with(&want)).map(|c| c.path.clone()).collect();
        // (score, path, index, variable weight)
        let mut best: Option<(u32, PathBuf, u32, Option<u16>)> = None;
        for p in paths {
            let Some(data) = self.file(&p) else { continue };
            let count = ttf_parser::fonts_in_collection(&data).unwrap_or(1);
            for idx in 0..count {
                let Ok(face) = ttf_parser::Face::parse(&data, idx) else { continue };
                let (typo, fam) = family_names(&face);
                let matches = |n: &Option<String>| n.as_ref().is_some_and(|n| squash(n) == want);
                let file_match = !cfg!(windows) && squash(p.file_stem().map(|s| s.to_string_lossy()).unwrap_or_default().as_ref()) == want;
                let style_match = fam.as_ref().is_some_and(|n| {
                    let sq = squash(n);
                    sq.starts_with(&want) && {
                        let rest = n.to_lowercase();
                        let fam_words: Vec<&str> = family.split_whitespace().collect();
                        rest.split_whitespace().skip(fam_words.len()).all(|w| STYLE_WORDS.contains(&w))
                    }
                });
                if !(matches(&typo) || matches(&fam) || style_match || file_match) {
                    continue;
                }
                let mut w = face.weight().to_number();
                let mut var_w = None;
                if let Some(axis) = face.variation_axes().into_iter().find(|a| a.tag == ttf_parser::Tag::from_bytes(b"wght")) {
                    let target = (weight as f32).clamp(axis.min_value, axis.max_value);
                    var_w = Some(target as u16);
                    w = target as u16;
                }
                let italic_face = face.is_italic() || face.is_oblique();
                let score = (italic_face != italic) as u32 * 10_000 + (w as i32 - weight as i32).unsigned_abs();
                if best.as_ref().is_none_or(|b| score < b.0) {
                    best = Some((score, p.clone(), idx, var_w));
                }
            }
        }
        let (_, p, idx, w) = best?;
        self.load(&p, idx, w)
    }

    fn fallback_faces(&mut self) -> Vec<Rc<Face>> {
        if self.fallbacks.is_none() {
            let names = self.fallback_names.clone();
            let list = names.iter().filter_map(|n| self.find(n, 400, false)).collect();
            self.fallbacks = Some(list);
        }
        self.fallbacks.clone().unwrap()
    }

    /// Face and glyph for each character (falls back to symbol / emoji fonts for missing glyphs).
    pub fn glyphs(&mut self, tf: &TextFont, s: &str) -> Vec<(Rc<Face>, GlyphId)> {
        let mut out = Vec::with_capacity(s.len());
        for c in s.chars() {
            let g = tf.face.font.glyph_id(c);
            if g.0 != 0 || c.is_control() {
                out.push((tf.face.clone(), g));
                continue;
            }
            let mut found = None;
            for f in self.fallback_faces() {
                let fg = f.font.glyph_id(c);
                if fg.0 != 0 {
                    found = Some((f.clone(), fg));
                    break;
                }
            }
            out.push(found.unwrap_or((tf.face.clone(), g)));
        }
        out
    }

    fn advance(face: &Face, g: GlyphId, size: f32) -> f32 {
        face.font.h_advance_unscaled(g) * face.per_unit(size)
    }

    fn kern(a: &(Rc<Face>, GlyphId), b: &(Rc<Face>, GlyphId), size: f32) -> f32 {
        if a.0.id == b.0.id { a.0.font.kern_unscaled(a.1, b.1) * a.0.per_unit(size) } else { 0.0 }
    }

    /// Advance width in layout units; tracking (kern=) is not added after the last character.
    pub fn text_width(&mut self, tf: &TextFont, s: &str) -> f32 {
        let key = format!("{}|{}|{}|{}|{}", tf.face.id, tf.spec.size, tf.spec.kern, tf.spec.weight, s);
        if let Some(w) = self.widths.borrow().get(&key) {
            return *w;
        }
        let gl = self.glyphs(tf, s);
        let size = tf.spec.size;
        let mut w = 0.0;
        for (i, g) in gl.iter().enumerate() {
            w += Self::advance(&g.0, g.1, size);
            if i + 1 < gl.len() {
                w += Self::kern(g, &gl[i + 1], size) + tf.spec.kern;
            }
        }
        let w = w.ceil();
        let mut cache = self.widths.borrow_mut();
        if cache.len() > 4000 {
            cache.clear();
        }
        cache.insert(key, w);
        w
    }

    fn raster(&self, face: &Face, g: GlyphId, px: f32, frac: u8) -> Option<Rc<Bitmap>> {
        let key = (face.id, g.0, px.to_bits(), frac);
        if let Some(b) = self.glyphs.borrow().get(&key) {
            return Some(b.clone());
        }
        // Windows: the system's own rasterizer, hinted like the rest of the desktop's text.
        #[cfg(windows)]
        let native = if face.variable {
            None
        } else {
            self.dw.borrow_mut().raster(face.id, &face.path, face.index, g.0, px, frac as f32 / 4.0)
        };
        #[cfg(not(windows))]
        let native: Option<Bitmap> = None;
        let glyph = g.with_scale_and_position(face.scale(px), point(frac as f32 / 4.0, 0.0));
        let bmp = if let Some(b) = native {
            b
        } else {
            match face.font.outline_glyph(glyph) {
            Some(og) => {
                let b = og.px_bounds();
                let w = b.width().max(0.0) as u32;
                let h = b.height().max(0.0) as u32;
                let mut cov = vec![0u8; (w * h) as usize];
                og.draw(|x, y, c| {
                    if x < w && y < h {
                        // Slight gamma boost: thin light-on-dark text otherwise looks washed out.
                        cov[(y * w + x) as usize] = (c.clamp(0.0, 1.0).powf(0.85) * 255.0 + 0.5) as u8;
                    }
                });
                Bitmap { left: b.min.x as i32, top: b.min.y as i32, w, h, cov, rgb: false }
            }
            None => Bitmap { left: 0, top: 0, w: 0, h: 0, cov: Vec::new(), rgb: false },
            }
        };
        let rc = Rc::new(bmp);
        let mut cache = self.glyphs.borrow_mut();
        if cache.len() > 6000 {
            cache.clear();
        }
        cache.insert(key, rc.clone());
        Some(rc)
    }

    /// Glyph smoothing on Windows (`windows_font_smoothing`): "cleartype", "grayscale" or "system".
    pub fn set_smoothing(&mut self, mode: &str) {
        #[cfg(windows)]
        {
            let m = crate::dwrite::Smoothing::from_config(mode);
            let mut dw = self.dw.borrow_mut();
            if dw.smoothing != m {
                dw.smoothing = m;
                self.glyphs.borrow_mut().clear();
            }
        }
        #[cfg(not(windows))]
        let _ = mode;
    }

    /// Draws `s` with its baseline at (x, baseline) in layout units, scaled by `scale` to pixels.
    pub fn draw_text(&mut self, pm: &mut tiny_skia::Pixmap, tf: &TextFont, s: &str, x: f32, baseline: f32, color: Color, scale: f32) {
        let gl = self.glyphs(tf, s);
        let size = tf.spec.size;
        let px = size * scale;
        let mut pen = x;
        let by = (baseline * scale).round() as i32;
        let lut = coverage_lut(color);
        for (i, g) in gl.iter().enumerate() {
            let gx = pen * scale;
            let base = gx.floor();
            let frac = ((gx - base) * 4.0).round().min(3.0) as u8;
            if let Some(b) = self.raster(&g.0, g.1, px, frac) {
                blit(pm, &b, base as i32 + b.left, by + b.top, color, &lut);
            }
            pen += Self::advance(&g.0, g.1, size);
            if i + 1 < gl.len() {
                pen += Self::kern(g, &gl[i + 1], size) + tf.spec.kern;
            }
        }
    }
}

fn family_names(face: &ttf_parser::Face) -> (Option<String>, Option<String>) {
    let mut typo = None;
    let mut fam = None;
    for n in face.names() {
        let id = n.name_id;
        if id != ttf_parser::name_id::TYPOGRAPHIC_FAMILY && id != ttf_parser::name_id::FAMILY {
            continue;
        }
        let Some(s) = n.to_string() else { continue };
        let english = n.language_id == 0x0409 || n.platform_id == ttf_parser::PlatformId::Macintosh;
        let slot = if id == ttf_parser::name_id::TYPOGRAPHIC_FAMILY { &mut typo } else { &mut fam };
        if slot.is_none() || english {
            *slot = Some(s);
        }
    }
    (typo, fam)
}

/// Coverage → alpha, the way DirectWrite's grayscale antialiasing treats it. Blending coverage
/// linearly in sRGB makes light text on a dark panel thin and ragged (the edge pixels come out
/// too dark), so coverage is gamma-corrected by the text's luminance and given DirectWrite's
/// "enhanced contrast"; dark text gets only the contrast.
fn coverage_lut(color: Color) -> [f32; 256] {
    let lum = (0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b).clamp(0.0, 1.0);
    let inv_gamma = 1.0 / (1.0 + 0.45 * lum);
    const K: f32 = 0.3;
    let mut lut = [0f32; 256];
    for (i, v) in lut.iter_mut().enumerate() {
        let a = (i as f32 / 255.0).powf(inv_gamma);
        *v = (a * (K + 1.0) / (a * K + 1.0)).min(1.0);
    }
    lut
}

/// Source-over of a coverage mask in `color` onto premultiplied RGBA.
fn blit(pm: &mut tiny_skia::Pixmap, b: &Bitmap, left: i32, top: i32, color: Color, lut: &[f32; 256]) {
    let (pw, ph) = (pm.width() as i32, pm.height() as i32);
    let data = pm.data_mut();
    let (cr, cg, cb) = (color.r.clamp(0.0, 1.0), color.g.clamp(0.0, 1.0), color.b.clamp(0.0, 1.0));
    let ca = color.a.clamp(0.0, 1.0);
    for y in 0..b.h as i32 {
        let py = top + y;
        if py < 0 || py >= ph {
            continue;
        }
        for x in 0..b.w as i32 {
            let px = left + x;
            if px < 0 || px >= pw {
                continue;
            }
            let i = ((py * pw + px) * 4) as usize;
            if b.rgb {
                // ClearType: each subpixel blends with its own coverage; the pixel's alpha takes
                // the strongest, so the panel stays opaque where the text is.
                let k = ((y * b.w as i32 + x) * 3) as usize;
                let (r, g, bl) = (b.cov[k], b.cov[k + 1], b.cov[k + 2]);
                if r == 0 && g == 0 && bl == 0 {
                    continue;
                }
                let (ar, ag, ab) = (lut[r as usize] * ca, lut[g as usize] * ca, lut[bl as usize] * ca);
                let am = ar.max(ag).max(ab);
                data[i] = (cr * ar * 255.0 + data[i] as f32 * (1.0 - ar) + 0.5) as u8;
                data[i + 1] = (cg * ag * 255.0 + data[i + 1] as f32 * (1.0 - ag) + 0.5) as u8;
                data[i + 2] = (cb * ab * 255.0 + data[i + 2] as f32 * (1.0 - ab) + 0.5) as u8;
                data[i + 3] = (am * 255.0 + data[i + 3] as f32 * (1.0 - am) + 0.5) as u8;
                // Premultiplied: a channel can not exceed the alpha.
                for c in 0..3 {
                    data[i + c] = data[i + c].min(data[i + 3]);
                }
                continue;
            }
            let c = b.cov[(y * b.w as i32 + x) as usize];
            if c == 0 {
                continue;
            }
            let a = lut[c as usize] * ca;
            let inv = 1.0 - a;
            data[i] = (cr * a * 255.0 + data[i] as f32 * inv + 0.5) as u8;
            data[i + 1] = (cg * a * 255.0 + data[i + 1] as f32 * inv + 0.5) as u8;
            data[i + 2] = (cb * a * 255.0 + data[i + 2] as f32 * inv + 0.5) as u8;
            data[i + 3] = (a * 255.0 + data[i + 3] as f32 * inv + 0.5) as u8;
        }
    }
}

#[cfg(windows)]
fn list_candidates() -> Vec<Candidate> {
    crate::metrics::win::font_files()
        .into_iter()
        .map(|(name, path)| {
            let n = name.replace("(TrueType)", "").replace("(OpenType)", "").replace("(All res)", "");
            Candidate { hint: squash(&n), path }
        })
        .collect()
}

#[cfg(not(windows))]
fn list_candidates() -> Vec<Candidate> {
    let mut dirs = vec![
        PathBuf::from("/System/Library/Fonts"),
        PathBuf::from("/System/Library/Fonts/Supplemental"),
        PathBuf::from("/Library/Fonts"),
        PathBuf::from("/usr/share/fonts"),
    ];
    dirs.push(crate::util::home_dir().join("Library/Fonts"));
    let mut out = Vec::new();
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let ext = p.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
            if ["ttf", "otf", "ttc"].contains(&ext.as_str()) {
                let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                out.push(Candidate { hint: squash(&stem), path: p });
            }
        }
    }
    out
}

/// `--report`: whether DirectWrite rasterizes here, and how smooth its output is (an antialiased
/// glyph has many coverage levels; an aliased one, two).
#[cfg(windows)]
pub fn rasterizer_report() -> String {
    let dir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let path = PathBuf::from(dir).join("Fonts").join("segoeui.ttf");
    let Ok(data) = std::fs::read(&path) else { return format!("Text: cannot read {}", path.display()) };
    let Some(gid) = ttf_parser::Face::parse(&data, 0).ok().and_then(|f| f.glyph_index('a')) else {
        return "Text: no glyph 'a' in Segoe UI".into();
    };
    let mut r = crate::dwrite::Rasterizer::new();
    match r.raster(usize::MAX, &path, 0, gid.0, 14.0, 0.0) {
        Some(b) => {
            let levels: std::collections::HashSet<u8> = b.cov.iter().copied().collect();
            format!("Text: DirectWrite {:?}, 'a' at 14 px = {}x{} px, {} coverage levels", r.smoothing, b.w, b.h, levels.len())
        }
        None => "Text: DirectWrite unavailable, ab_glyph fallback".into(),
    }
}
