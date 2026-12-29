//! The interface icons: line icons drawn in the text colour of their context. See
//! `ATTRIBUTION.md` for the licence.
//!
//! Every icon comes twice, drawn for two pixel grids: Nucleo Core on a 24 grid and Nucleo
//! Classic on a 16 grid. Being SVG is not enough for sharpness: a line icon is only sharp when
//! its strokes land on whole pixels, which happens at its own grid size and whole multiples of
//! it. Scaled by anything else (16 points at 125 % are 20 pixels) its lines smear across two
//! pixels. So an icon is drawn at the nearest pixel size that is a whole multiple of a grid
//! (16, 24, 32, 48, 64 …), up to a fifth smaller or larger than asked, rasterised from that grid
//! at exactly that many pixels, and painted on whole pixels.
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
    CircleCheck => "circle-check", Refresh => "refresh", Copy => "copy-2", Download => "download", Split => "split",
    Layers => "layers", Gauge => "gauge-2", ExternalLink => "external-link", Contrast => "adjust-contrast-2",
}

/// The icon textures made so far.
#[derive(Default)]
struct Cache {
    /// By icon and pixel size.
    glyphs: HashMap<(Icon, u32), TextureHandle>,
    /// By program path and pixel size.
    apps: HashMap<(PathBuf, u32), AppTexture>,
}

enum AppTexture {
    /// Asked for, not here yet.
    Asked,
    /// Windows gave none: the program has no icon, or could not be read.
    Absent,
    Ready(TextureHandle),
}

fn cache(ctx: &Context) -> Arc<Mutex<Cache>> {
    ctx.data_mut(|data| data.get_temp_mut_or_default::<Arc<Mutex<Cache>>>(egui::Id::NULL).clone())
}

/// The whole-pixel square for an image `size` points wide centred on `center`, and how many
/// pixels wide it is. Painting into it maps one texel to one pixel, so nothing is resampled.
/// For program icons, which Windows draws at any size; interface icons use [`glyph_pixels`].
pub fn pixel_square(ctx: &Context, center: Pos2, size: f32) -> (Rect, u32) {
    let ppp = ctx.pixels_per_point();
    square_at(ppp, center, (size * ppp).round().clamp(8.0, 256.0) as u32)
}

fn square_at(ppp: f32, center: Pos2, pixels: u32) -> (Rect, u32) {
    let side = pixels as f32 / ppp;
    let corner = |at: f32| ((at - side / 2.0) * ppp).round() / ppp;
    (Rect::from_min_size(pos2(corner(center.x), corner(center.y)), Vec2::splat(side)), pixels)
}

/// The pixel size an interface icon `size` points wide is drawn at with `ppp` pixels per point:
/// the whole multiple of 16 or 24 nearest to its true size, the smaller one on a tie.
fn glyph_pixels(ppp: f32, size: f32) -> u32 {
    let wanted = (size * ppp).clamp(16.0, 256.0);
    (16..=256u32)
        .filter(|pixels| pixels.is_multiple_of(16) || pixels.is_multiple_of(24))
        .min_by(|a, b| (*a as f32 - wanted).abs().total_cmp(&(*b as f32 - wanted).abs()).then(a.cmp(b)))
        .unwrap_or(16)
}

/// Whether an icon `pixels` wide is drawn from the 16 grid rather than the 24 grid: at sizes
/// that are not whole multiples of 24 (16, 32, 64, 80). The 24 grid has more detail, so it
/// wins where both fit (48, 96).
fn from_16_grid(pixels: u32) -> bool {
    !pixels.is_multiple_of(24)
}

/// The icon as a white-on-transparent image `pixels` wide and high.
fn rasterize(icon: Icon, pixels: u32) -> Option<ColorImage> {
    rasterize_svg(if from_16_grid(pixels) { icon.svg_16() } else { icon.svg() }, pixels)
}

fn rasterize_svg(svg: &[u8], pixels: u32) -> Option<ColorImage> {
    let tree = resvg::usvg::Tree::from_data(svg, &resvg::usvg::Options::default(), &resvg::usvg::Resolvers::default()).ok()?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(pixels, pixels)?;
    let scale = pixels as f32 / tree.size().width().max(1.0);
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    Some(ColorImage::from_rgba_premultiplied([pixels as usize, pixels as usize], pixmap.data()))
}

/// Paints `icon` centred on `center`, about `size` points wide (see [`glyph_pixels`]), in `tint`.
pub fn paint(ui: &Ui, icon: Icon, center: Pos2, size: f32, tint: Color32) {
    let ppp = ui.ctx().pixels_per_point();
    let (rect, pixels) = square_at(ppp, center, glyph_pixels(ppp, size));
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
    let tree = resvg::usvg::Tree::from_data(svg.as_bytes(), &resvg::usvg::Options::default(), &resvg::usvg::Resolvers::default()).ok()?;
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
        Some(AppTexture::Asked | AppTexture::Absent) => AppIcon::Missing,
        Some(AppTexture::Ready(texture)) => AppIcon::Ready(texture.id()),
    }
}

/// Remembers that the icon of `exe` was asked for at this size, so it is asked for once.
pub fn requested(ctx: &Context, exe: &Path, pixels: u32) {
    let cache = cache(ctx);
    cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).apps.entry((exe.to_owned(), pixels)).or_insert(AppTexture::Asked);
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
    let texture = texture.map_or(AppTexture::Absent, AppTexture::Ready);
    cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).apps.insert((exe.to_owned(), pixels), texture);
}

/// Forgets which programs gave no icon, so they are asked again: their drive may be there now.
pub fn forget_absent(ctx: &Context) {
    let cache = cache(ctx);
    cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).apps.retain(|_, texture| !matches!(texture, AppTexture::Absent));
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
                assert!(image.pixels().iter().any(|pixel| pixel.a() > 0), "{icon:?} is empty at {pixels} pixels");
            }
        }
    }

    #[test]
    fn an_icon_at_its_grid_size_has_sharp_strokes() {
        // Found as "the icons are blurry": the 24-grid drawings at 16 pixels have no pixel
        // that a stroke covers fully. From the 16 grid most stroke pixels are solid.
        let solid_share = |svg: &[u8], pixels: u32| {
            let image = rasterize_svg(svg, pixels).unwrap();
            let inked: Vec<u8> = image.pixels().iter().map(|pixel| pixel.a()).filter(|alpha| *alpha > 0).collect();
            inked.iter().filter(|alpha| **alpha > 230).count() as f32 / inked.len() as f32
        };
        assert!(from_16_grid(16) && !from_16_grid(24) && from_16_grid(32) && !from_16_grid(48));
        let window = Icon::Window;
        let (scaled, own_16, own_24) = (solid_share(window.svg(), 16), solid_share(window.svg_16(), 16), solid_share(window.svg(), 24));
        let shares = format!("24 grid at 16: {scaled}, 16 grid at 16: {own_16}, 24 grid at 24: {own_24}");
        assert!(own_16 > scaled + 0.25 && own_24 > scaled + 0.25, "{shares}");
    }

    /// Windows' display scalings.
    const SCALINGS: [f32; 9] = [1.0, 1.25, 1.5, 1.75, 2.0, 2.25, 2.5, 3.0, 3.5];

    #[test]
    fn at_every_display_scaling_icons_are_drawn_at_a_whole_multiple_of_their_grid() {
        for ppp in SCALINGS {
            for size in [16.0, 24.0, 48.0] {
                let pixels = glyph_pixels(ppp, size);
                let grid = if from_16_grid(pixels) { 16 } else { 24 };
                assert!(pixels.is_multiple_of(grid), "{size} points at {ppp}: {pixels} pixels from the {grid} grid");
                let off = (pixels as f32 / (size * ppp) - 1.0).abs();
                assert!(off <= 0.2 + 1e-3, "{size} points at {ppp}: {pixels} pixels is {off} off");
            }
        }
    }

    #[test]
    fn at_150_percent_an_icon_is_sharper_snapped_than_at_its_exact_size() {
        // The question "would SVG not stay sharp at 150 %?": 24 points are 36 pixels there, and
        // the 24 grid scaled by 1.5 puts half its strokes between two pixels.
        let solid_share = |image: ColorImage| {
            let inked: Vec<u8> = image.pixels().iter().map(|pixel| pixel.a()).filter(|alpha| *alpha > 0).collect();
            inked.iter().filter(|alpha| **alpha > 230).count() as f32 / inked.len() as f32
        };
        let pixels = glyph_pixels(1.5, 24.0);
        let (exact, snapped) = (solid_share(rasterize_svg(Icon::Window.svg(), 36).unwrap()), solid_share(rasterize(Icon::Window, pixels).unwrap()));
        assert!(snapped > exact + 0.15, "36 pixels from the 24 grid: {exact}, {pixels} pixels snapped: {snapped}");
    }

    #[test]
    fn icon_squares_cover_whole_pixels_wherever_they_are_centred() {
        for ppp in SCALINGS {
            for center in [pos2(10.0, 10.0), pos2(10.3, 7.5), pos2(101.75, 33.1)] {
                let (rect, pixels) = square_at(ppp, center, glyph_pixels(ppp, 16.0));
                let whole = |value: f32| ((value * ppp) - (value * ppp).round()).abs() < 1e-3;
                assert!(whole(rect.min.x) && whole(rect.min.y), "{rect:?} at {ppp}");
                assert!(((rect.width() * ppp) - pixels as f32).abs() < 1e-3);
                let moved = rect.center() - center;
                assert!(moved.x.abs() <= 0.5 / ppp + 1e-3 && moved.y.abs() <= 0.5 / ppp + 1e-3, "{moved:?} at {ppp}");
            }
        }
    }
}
