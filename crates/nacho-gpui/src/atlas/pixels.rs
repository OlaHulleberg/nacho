use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::{ImageReader, Pixel as _, RgbaImage};
use nacho_contracts::ui::{ImageFit, ImagePatchAtlas, ImagePatchFrame};
use std::io::Cursor;

pub(super) struct Layers {
    still: RgbaImage,
    patches: RgbaImage,
}

impl Layers {
    pub(super) fn decode(bytes: &[u8], spec: &ImagePatchAtlas) -> Option<Self> {
        let source = (u32::from(spec.source_width), u32::from(spec.source_height));
        let atlas = (u32::from(spec.atlas_width), u32::from(spec.atlas_height));
        let pixels = |(w, h): (u32, u32)| u64::from(w) * u64::from(h);
        if pixels(source) + pixels(atlas) > 1024 * 1024 || spec.rgba_base64.len() > 256 * 1024 {
            return None;
        }
        let reader = || {
            ImageReader::new(Cursor::new(bytes))
                .with_guessed_format()
                .ok()
        };
        if reader()?.into_dimensions().ok()? != source || !valid_rects(spec) {
            return None;
        }
        let rgba = STANDARD.decode(&spec.rgba_base64).ok()?;
        if rgba.len() as u64 != pixels(atlas) * 4 {
            return None;
        }
        let patches = RgbaImage::from_raw(atlas.0, atlas.1, rgba)?;
        let still = reader()?.decode().ok()?.into_rgba8();
        (still.dimensions() == source).then_some(Self { still, patches })
    }

    pub(super) fn render(
        &self,
        frame: Option<&ImagePatchFrame>,
        fit: ImageFit,
        target: (u32, u32),
    ) -> RgbaImage {
        let mut source = self.still.clone();
        if let Some(f) = frame {
            for dy in 0..f.height {
                for dx in 0..f.width {
                    let patch = self
                        .patches
                        .get_pixel((f.atlas_x + dx).into(), (f.atlas_y + dy).into());
                    if patch[3] != 0 {
                        source
                            .get_pixel_mut((f.x + dx).into(), (f.y + dy).into())
                            .blend(patch);
                    }
                }
            }
        }
        for pixel in source.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        sample(&source, fit, target)
    }
}

pub(super) fn valid_rects(spec: &ImagePatchAtlas) -> bool {
    let fits = |x: u16, w: u16, end| w != 0 && x.checked_add(w).is_some_and(|v| v <= end);
    (1..=16).contains(&spec.frames.len())
        && spec.frames.iter().all(|f| {
            fits(f.x, f.width, spec.source_width)
                && fits(f.y, f.height, spec.source_height)
                && fits(f.atlas_x, f.width, spec.atlas_width)
                && fits(f.atlas_y, f.height, spec.atlas_height)
        })
}

fn sample(source: &RgbaImage, fit: ImageFit, (w, h): (u32, u32)) -> RgbaImage {
    let sx = f64::from(w) / f64::from(source.width());
    let sy = f64::from(h) / f64::from(source.height());
    let scale = match fit {
        ImageFit::Cover => sx.max(sy),
        ImageFit::Contain => sx.min(sy),
        ImageFit::ScaleDown => sx.min(sy).min(1.),
        ImageFit::Fill => {
            return image::imageops::resize(source, w, h, image::imageops::FilterType::Nearest);
        }
    };
    let axis = |out: u32, src: u32| {
        let offset = (f64::from(out) - scale * f64::from(src)) * 0.5;
        (0..out)
            .map(|v| ((f64::from(v) + 0.5 - offset) / scale).floor() as i32)
            .collect::<Vec<_>>()
    };
    let xs = axis(w, source.width());
    let ys = axis(h, source.height());
    RgbaImage::from_fn(w, h, |x, y| {
        let x = xs[x as usize] as u32;
        let y = ys[y as usize] as u32;
        source
            .get_pixel_checked(x, y)
            .copied()
            .unwrap_or(image::Rgba([0; 4]))
    })
}
