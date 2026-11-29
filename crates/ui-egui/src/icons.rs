//! The interface icons: line icons drawn in the text colour of their context. See
//! `ATTRIBUTION.md` for the licence.
//!
//! Every icon comes twice, drawn for two pixel grids: Nucleo Core on a 24 grid and Nucleo
//! Classic on a 16 grid. A line icon is only sharp when its strokes land on whole pixels, which
//! happens at its own grid size and whole multiples of it; scaled to anything else its lines
//! smear across two pixels. So each size is rasterised from the grid that fits it best, at
//! exactly the number of pixels it covers, and painted on whole pixels.
//!
//! The SVGs are white; each is rasterised once per size and tinted when painted. App icons
//! (the programs' own, colourful ones) live here too, as textures made from what Windows returns.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use egui::{Color32, ColorImage, Context, Pos2, Rect, TextureHandle, TextureOptions, Ui, Vec2, pos2};
use goosesplit_winsys::apps::Rgba;

macro_rules! icons {
    ($($variant:ident => $file:literal),* $(,)?) => {
        /// An interface icon.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Icon { $($variant),* }

        impl Icon {
            /// Every icon, for tests.
            pub const ALL: &'static [Icon] = &[$(Icon::$variant),*];

            /// The drawing for the 24 grid (Nucleo Core).
            fn svg(self) -> &'static [u8] {
                match self { $(Icon::$variant => include_bytes!(concat!("../assets/icons/", $file, ".svg"))),* }
            }

            /// The drawing for the 16 grid (Nucleo Classic).
            fn svg_16(self) -> &'static [u8] {
                match self { $(Icon::$variant => include_bytes!(concat!("../assets/icons/16/", $file, ".svg"))),* }
            }
        }
    };
}

icons! {
    Window => "window", WindowPlus => "window-plus", File => "file", Folder => "folder", Shop => "shop", Trash => "trash",
    Gear => "gear", Sun => "sun", Moon => "moon", Magnifier => "magnifier", Info => "circle-info", Warning => "triangle-warning",
    CircleCheck => "circle-check", Refresh => "refresh", Copy => "copy", Download => "download", Split => "split",
    Layers => "layers", Gauge => "gauge-2", ExternalLink => "external-link",
}

/// The icon textures made so far.
#[derive(Default)]
struct Cache {
    /// By icon and pixel size.
    glyphs: HashMap<(Icon, u32), TextureHandle>,
    /// By program path and pixel size. `None`: asked for, not here yet, or the program has no icon.
    apps: HashMap<(PathBuf, u32), Option<TextureHandle>>,
}

fn cache(ctx: &Context) -> Arc<Mutex<Cache>> {
    ctx.data_mut(|data| data.get_temp_mut_or_default::<Arc<Mutex<Cache>>>(egui::Id::NULL).clone())
}

/// The whole-pixel square for an icon `size` points wide centred on `center`, and how many
/// pixels wide it is. Painting into it maps one texel to one pixel, so nothing is resampled.
pub fn pixel_square(ctx: &Context, center: Pos2, size: f32) -> (Rect, u32) {
    square_at(ctx.pixels_per_point(), center, size)
}

fn square_at(ppp: f32, center: Pos2, size: f32) -> (Rect, u32) {
    let pixels = (size * ppp).round().clamp(8.0, 256.0) as u32;
    let side = pixels as f32 / ppp;
    let corner = |at: f32| ((at - side / 2.0) * ppp).round() / ppp;
    (Rect::from_min_size(pos2(corner(center.x), corner(center.y)), Vec2::splat(side)), pixels)
}

/// Whether an icon `pixels` wide is drawn from the 16 grid rather than the 24 grid: at sizes up
/// to 20 pixels, and at whole multiples of 16 that are not multiples of 24 (32, 64).
fn from_16_grid(pixels: u32) -> bool {
    pixels <= 20 || (pixels.is_multiple_of(16) && !pixels.is_multiple_of(24))
}

/// The icon as a white-on-transparent image `pixels` wide and high.
fn rasterize(icon: Icon, pixels: u32) -> Option<ColorImage> {
    rasterize_svg(if from_16_grid(pixels) { icon.svg_16() } else { icon.svg() }, pixels)
}

fn rasterize_svg(svg: &[u8], pixels: u32) -> Option<ColorImage> {
    let tree = resvg::usvg::Tree::from_data(svg, &resvg::usvg::Options::default()).ok()?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(pixels, pixels)?;
    let scale = pixels as f32 / tree.size().width().max(1.0);
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    Some(ColorImage::from_rgba_premultiplied([pixels as usize, pixels as usize], pixmap.data()))
}

/// Paints `icon` centred on `center`, about `size` points wide, in `tint`.
pub fn paint(ui: &Ui, icon: Icon, center: Pos2, size: f32, tint: Color32) {
    let (rect, pixels) = pixel_square(ui.ctx(), center, size);
    let cache = cache(ui.ctx());
    let texture = {
        let mut cache = cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if !cache.glyphs.contains_key(&(icon, pixels))
            && let Some(image) = rasterize(icon, pixels)
        {
            let name = format!("icon-{icon:?}-{pixels}");
            cache.glyphs.insert((icon, pixels), ui.ctx().load_texture(name, image, TextureOptions::NEAREST));
        }
        cache.glyphs.get(&(icon, pixels)).map(TextureHandle::id)
    };
    if let Some(texture) = texture {
        ui.painter().image(texture, rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), tint);
    }
}

/// The app's own icon as straight (not premultiplied) RGBA, `pixels` wide and high: the "split"
/// glyph in white on a rounded square in the accent colour. Used for the window, the
/// notification area and the `.ico` file of the executable.
pub fn app_icon_rgba(pixels: u32) -> Option<Vec<u8>> {
    /// The accent that carries text (`accent.strong`), as the icon's ground.
    const GROUND: &str = "#1b77d7";
    let glyph = std::str::from_utf8(Icon::Split.svg()).ok()?;
    // The glyph's shapes, without their own <svg> wrapper.
    let shapes = glyph.split_once('>')?.1.rsplit_once("</svg>")?.0;
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 48 48"><rect x="2" y="2" width="44" height="44" rx="10" fill="{GROUND}"/><g transform="translate(9 9) scale(1.25)">{shapes}</g></svg>"#
    );
    let tree = resvg::usvg::Tree::from_data(svg.as_bytes(), &resvg::usvg::Options::default()).ok()?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(pixels, pixels)?;
    let scale = pixels as f32 / 48.0;
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    Some(
        pixmap
            .pixels()
            .iter()
            .flat_map(|pixel| {
                let color = pixel.demultiply();
                [color.red(), color.green(), color.blue(), color.alpha()]
            })
            .collect(),
    )
}

/// The app icon as the bytes of a Windows `.ico` file with one image per size.
pub fn app_icon_ico(sizes: &[u32]) -> Option<Vec<u8>> {
    let mut images = Vec::new();
    for size in sizes.iter().copied().filter(|size| (1..=256).contains(size)) {
        let rgba = app_icon_rgba(size)?;
        // A device-independent bitmap: 40-byte header (height doubled for the mask), BGRA rows
        // from the bottom up, then a 1-bit mask (all zero: the alpha channel does the work).
        let mut image = Vec::new();
        image.extend_from_slice(&40u32.to_le_bytes());
        image.extend_from_slice(&(size as i32).to_le_bytes());
        image.extend_from_slice(&(2 * size as i32).to_le_bytes());
        image.extend_from_slice(&1u16.to_le_bytes());
        image.extend_from_slice(&32u16.to_le_bytes());
        image.extend_from_slice(&[0u8; 24]);
        for row in rgba.chunks_exact((4 * size) as usize).rev() {
            for pixel in row.as_chunks::<4>().0 {
                image.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
            }
        }
        let mask_row = (size as usize).div_ceil(32) * 4;
        image.resize(image.len() + mask_row * size as usize, 0);
        images.push((size, image));
    }
    let mut ico = Vec::new();
    ico.extend_from_slice(&[0, 0, 1, 0]);
    ico.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len();
    for (size, image) in &images {
        // A width or height of 256 is written as 0.
        ico.extend_from_slice(&[*size as u8, *size as u8, 0, 0]);
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&32u16.to_le_bytes());
        ico.extend_from_slice(&(image.len() as u32).to_le_bytes());
        ico.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += image.len();
    }
    for (_, image) in images {
        ico.extend(image);
    }
    Some(ico)
}

/// What the window knows about a program's own icon.
pub enum AppIcon {
    /// Nobody asked yet: ask the backend, then call [`requested`].
    Unknown,
    /// Asked for; or the program has none.
    Missing,
    Ready(egui::TextureId),
}

/// The icon of `exe`, `pixels` wide (see [`pixel_square`]).
pub fn app_icon(ctx: &Context, exe: &Path, pixels: u32) -> AppIcon {
    let cache = cache(ctx);
    let cache = cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    match cache.apps.get(&(exe.to_owned(), pixels)) {
        None => AppIcon::Unknown,
        Some(None) => AppIcon::Missing,
        Some(Some(texture)) => AppIcon::Ready(texture.id()),
    }
}

/// Remembers that the icon of `exe` was asked for at this size, so it is asked for once.
pub fn requested(ctx: &Context, exe: &Path, pixels: u32) {
    let cache = cache(ctx);
    cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).apps.entry((exe.to_owned(), pixels)).or_insert(None);
}

/// Stores a program's icon as Windows returned it for a size of `pixels`.
pub fn store_app_icon(ctx: &Context, exe: &Path, pixels: u32, icon: Option<&Rgba>) {
    let texture = icon.filter(|icon| icon.width > 0 && icon.pixels.len() == (icon.width * icon.height * 4) as usize).map(|icon| {
        let image = ColorImage::from_rgba_unmultiplied([icon.width as usize, icon.height as usize], &icon.pixels);
        // Windows draws the icon at the size asked for; only an odd one is resampled.
        let filter = if icon.width == pixels && icon.height == pixels { TextureOptions::NEAREST } else { TextureOptions::LINEAR };
        ctx.load_texture(format!("app-{}-{pixels}", exe.display()), image, filter)
    });
    let cache = cache(ctx);
    cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).apps.insert((exe.to_owned(), pixels), texture);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes the executable's icon file. Run after changing the app icon:
    /// `cargo test -p goosesplit-ui-egui --lib app_icon_file -- --ignored`
    #[test]
    #[ignore = "writes assets/app-icon/goosesplit.ico"]
    fn app_icon_file() {
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/app-icon");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("goosesplit.ico"), app_icon_ico(&[16, 20, 24, 32, 40, 48, 64, 256]).unwrap()).unwrap();
    }

    #[test]
    fn the_app_icon_has_a_coloured_ground_a_white_glyph_and_clear_corners() {
        let rgba = app_icon_rgba(64).unwrap();
        let pixel = |x: usize, y: usize| &rgba[4 * (y * 64 + x)..4 * (y * 64 + x) + 4];
        assert_eq!(pixel(0, 0)[3], 0, "the corner is not transparent");
        assert!(pixel(32, 8)[3] == 255 && pixel(32, 8)[2] > pixel(32, 8)[0], "the ground is not the blue accent");
        assert!(rgba.as_chunks::<4>().0.iter().any(|pixel| pixel.iter().all(|channel| *channel > 240)), "no white glyph");
        let ico = app_icon_ico(&[16, 32]).unwrap();
        assert_eq!(&ico[..6], &[0, 0, 1, 0, 2, 0]);
    }

    #[test]
    fn every_icon_rasterizes_to_something_visible_from_both_grids() {
        for icon in Icon::ALL.iter().copied() {
            for pixels in [16, 24] {
                let image = rasterize(icon, pixels).unwrap();
                assert!(image.pixels.iter().any(|pixel| pixel.a() > 0), "{icon:?} is empty at {pixels} pixels");
            }
        }
    }

    #[test]
    fn an_icon_at_its_grid_size_has_sharp_strokes() {
        // Found as "the icons are blurry": the 24-grid drawings at 16 pixels have no pixel
        // that a stroke covers fully. From the 16 grid most stroke pixels are solid.
        let solid_share = |svg: &[u8], pixels: u32| {
            let image = rasterize_svg(svg, pixels).unwrap();
            let inked: Vec<u8> = image.pixels.iter().map(|pixel| pixel.a()).filter(|alpha| *alpha > 0).collect();
            inked.iter().filter(|alpha| **alpha > 230).count() as f32 / inked.len() as f32
        };
        assert!(from_16_grid(16) && !from_16_grid(24) && from_16_grid(32) && !from_16_grid(48));
        let window = Icon::Window;
        let (scaled, own_16, own_24) = (solid_share(window.svg(), 16), solid_share(window.svg_16(), 16), solid_share(window.svg(), 24));
        let shares = format!("24 grid at 16: {scaled}, 16 grid at 16: {own_16}, 24 grid at 24: {own_24}");
        assert!(own_16 > scaled + 0.25 && own_24 > scaled + 0.25, "{shares}");
    }

    #[test]
    fn icon_squares_cover_whole_pixels_wherever_they_are_centred() {
        for ppp in [1.0, 1.25, 1.5, 2.0] {
            for center in [pos2(10.0, 10.0), pos2(10.3, 7.5), pos2(101.75, 33.1)] {
                let (rect, pixels) = square_at(ppp, center, 16.0);
                let whole = |value: f32| ((value * ppp) - (value * ppp).round()).abs() < 1e-3;
                assert!(whole(rect.min.x) && whole(rect.min.y), "{rect:?} at {ppp}");
                assert!(((rect.width() * ppp) - pixels as f32).abs() < 1e-3);
                let moved = rect.center() - center;
                assert!(moved.x.abs() <= 0.5 / ppp + 1e-3 && moved.y.abs() <= 0.5 / ppp + 1e-3, "{moved:?} at {ppp}");
            }
        }
    }
}
