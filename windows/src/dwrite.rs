//! Glyph rasterization with DirectWrite, on Windows: the same grayscale antialiasing and hinting
//! (grid fitting) as Windows' own text, which ab_glyph, having no hinter, cannot match at desktop
//! sizes. Same font file, same glyph ids; only the coverage mask comes from DirectWrite.

use std::collections::HashMap;
use std::path::Path;

use windows::core::{Interface, PCWSTR};
use windows::Win32::Graphics::DirectWrite::*;

use crate::fonts::Bitmap;

/// How glyph edges are smoothed.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Smoothing {
    Grayscale,
    /// ClearType: coverage per subpixel; `bgr` for panels whose subpixels run blue-green-red.
    ClearType { bgr: bool },
}

impl Smoothing {
    /// The user's Windows setting: ClearType when "Adjust ClearType text" has it on.
    pub fn system() -> Smoothing {
        use windows::Win32::UI::WindowsAndMessaging::*;
        let get = |action: SYSTEM_PARAMETERS_INFO_ACTION| -> u32 {
            let mut v = 0u32;
            let ok = unsafe { SystemParametersInfoW(action, 0, Some(&mut v as *mut u32 as *mut std::ffi::c_void), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) };
            if ok.is_ok() { v } else { 0 }
        };
        let on = get(SPI_GETFONTSMOOTHING) != 0;
        let cleartype = get(SPI_GETFONTSMOOTHINGTYPE) == 2; // FE_FONTSMOOTHINGCLEARTYPE
        if on && cleartype {
            Smoothing::ClearType { bgr: get(SPI_GETFONTSMOOTHINGORIENTATION) == 0 } // FE_FONTSMOOTHINGORIENTATIONBGR
        } else {
            Smoothing::Grayscale
        }
    }

    /// `windows_font_smoothing`: "cleartype", "grayscale", or anything else for the system setting.
    pub fn from_config(s: &str) -> Smoothing {
        match s.trim().to_lowercase().as_str() {
            "grayscale" | "greyscale" | "gray" | "grey" => Smoothing::Grayscale,
            "cleartype" | "subpixel" | "rgb" => Smoothing::ClearType { bgr: false },
            "bgr" => Smoothing::ClearType { bgr: true },
            _ => Smoothing::system(),
        }
    }
}

pub struct Rasterizer {
    factory: Option<IDWriteFactory2>,
    faces: HashMap<usize, Option<IDWriteFontFace>>,
    pub smoothing: Smoothing,
}

impl Rasterizer {
    pub fn new() -> Rasterizer {
        let factory = unsafe { DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) }.ok().and_then(|f| f.cast::<IDWriteFactory2>().ok());
        Rasterizer { factory, faces: HashMap::new(), smoothing: Smoothing::system() }
    }

    fn face(&mut self, id: usize, path: &Path, index: u32) -> Option<IDWriteFontFace> {
        if let Some(f) = self.faces.get(&id) {
            return f.clone();
        }
        let f = self.factory.as_ref().and_then(|factory| unsafe {
            let w = crate::util::wide(&path.to_string_lossy());
            let file = factory.CreateFontFileReference(PCWSTR(w.as_ptr()), None).ok()?;
            let mut supported = windows::core::BOOL(0);
            let mut file_type = DWRITE_FONT_FILE_TYPE::default();
            let mut face_type = DWRITE_FONT_FACE_TYPE::default();
            let mut faces = 0u32;
            file.Analyze(&mut supported, &mut file_type, Some(&mut face_type), &mut faces).ok()?;
            if !supported.as_bool() {
                return None;
            }
            factory.CreateFontFace(face_type, &[Some(file)], index, DWRITE_FONT_SIMULATIONS_NONE).ok()
        });
        self.faces.insert(id, f.clone());
        f
    }

    /// Coverage of one glyph at `em` pixels per em, its origin `x_offset` pixels right of the
    /// pixel grid (subpixel positioning). Bounds are relative to the pen on the baseline.
    pub fn raster(&mut self, id: usize, path: &Path, index: u32, glyph: u16, em: f32, x_offset: f32) -> Option<Bitmap> {
        let face = self.face(id, path, index)?;
        let factory = self.factory.as_ref()?;
        let indices = [glyph];
        let advances = [0f32];
        let run = DWRITE_GLYPH_RUN {
            fontFace: std::mem::ManuallyDrop::new(Some(face)),
            fontEmSize: em,
            glyphCount: 1,
            glyphIndices: indices.as_ptr(),
            glyphAdvances: advances.as_ptr(),
            glyphOffsets: std::ptr::null(),
            isSideways: false.into(),
            bidiLevel: 0,
        };
        let (aa, texture) = match self.smoothing {
            Smoothing::Grayscale => (DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE, DWRITE_TEXTURE_ALIASED_1x1),
            Smoothing::ClearType { .. } => (DWRITE_TEXT_ANTIALIAS_MODE_CLEARTYPE, DWRITE_TEXTURE_CLEARTYPE_3x1),
        };
        let bgr = matches!(self.smoothing, Smoothing::ClearType { bgr: true });
        let result = unsafe {
            factory
                .CreateGlyphRunAnalysis(
                    &run,
                    None,
                    DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
                    DWRITE_MEASURING_MODE_NATURAL,
                    DWRITE_GRID_FIT_MODE_ENABLED,
                    aa,
                    x_offset,
                    0.0,
                )
                .ok()
                .and_then(|a| {
                    let r = a.GetAlphaTextureBounds(texture).ok()?;
                    let (w, h) = ((r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32);
                    if w == 0 || h == 0 {
                        // Spaces and other empty glyphs.
                        return Some(Bitmap { left: 0, top: 0, w: 0, h: 0, cov: Vec::new(), rgb: false });
                    }
                    let rgb = texture == DWRITE_TEXTURE_CLEARTYPE_3x1;
                    let mut cov = vec![0u8; (w * h) as usize * if rgb { 3 } else { 1 }];
                    a.CreateAlphaTexture(texture, &r, &mut cov).ok()?;
                    if bgr {
                        for px in cov.chunks_exact_mut(3) {
                            px.swap(0, 2);
                        }
                    }
                    Some(Bitmap { left: r.left, top: r.top, w, h, cov, rgb })
                })
        };
        // The run borrowed the face reference: release it.
        let _ = std::mem::ManuallyDrop::into_inner(run.fontFace);
        result
    }
}
