//! The interface icons: one line-icon set (Nucleo Core, outline, 24 grid), drawn in the text
//! colour of their context. See `ATTRIBUTION.md` for the licence.
//!
//! The SVGs are white; each is rasterised once per size and tinted when painted. App icons
//! (the programs' own, colourful ones) live here too, as textures made from what Windows returns.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use egui::{Color32, ColorImage, Context, Pos2, Rect, TextureHandle, TextureOptions, Ui, Vec2};
use goosesplit_winsys::apps::Rgba;

macro_rules! icons {
    ($($variant:ident => $file:literal),* $(,)?) => {
        /// An interface icon.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Icon { $($variant),* }

        impl Icon {
            /// Every icon, for tests.
            pub const ALL: &'static [Icon] = &[$(Icon::$variant),*];

            fn svg(self) -> &'static [u8] {
                match self { $(Icon::$variant => include_bytes!(concat!("../assets/icons/", $file, ".svg"))),* }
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
    /// By program path. `None`: asked for, not here yet, or the program has no icon.
    apps: HashMap<PathBuf, Option<TextureHandle>>,
}

fn cache(ctx: &Context) -> Arc<Mutex<Cache>> {
    ctx.data_mut(|data| data.get_temp_mut_or_default::<Arc<Mutex<Cache>>>(egui::Id::NULL).clone())
}

/// The SVG as a white-on-transparent image `pixels` wide and high.
fn rasterize(icon: Icon, pixels: u32) -> Option<ColorImage> {
    let tree = resvg::usvg::Tree::from_data(icon.svg(), &resvg::usvg::Options::default()).ok()?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(pixels, pixels)?;
    let scale = pixels as f32 / tree.size().width().max(1.0);
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    Some(ColorImage::from_rgba_premultiplied([pixels as usize, pixels as usize], pixmap.data()))
}

/// Paints `icon` centred on `center`, `size` points wide, in `tint`.
pub fn paint(ui: &Ui, icon: Icon, center: Pos2, size: f32, tint: Color32) {
    let pixels = (size * ui.ctx().pixels_per_point()).round().clamp(8.0, 256.0) as u32;
    let cache = cache(ui.ctx());
    let texture = {
        let mut cache = cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if !cache.glyphs.contains_key(&(icon, pixels))
            && let Some(image) = rasterize(icon, pixels)
        {
            let name = format!("icon-{icon:?}-{pixels}");
            cache.glyphs.insert((icon, pixels), ui.ctx().load_texture(name, image, TextureOptions::LINEAR));
        }
        cache.glyphs.get(&(icon, pixels)).map(TextureHandle::id)
    };
    if let Some(texture) = texture {
        let rect = Rect::from_center_size(center, Vec2::splat(size));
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

pub fn app_icon(ctx: &Context, exe: &Path) -> AppIcon {
    let cache = cache(ctx);
    let cache = cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    match cache.apps.get(exe) {
        None => AppIcon::Unknown,
        Some(None) => AppIcon::Missing,
        Some(Some(texture)) => AppIcon::Ready(texture.id()),
    }
}

/// Remembers that the icon of `exe` was asked for, so it is asked for once.
pub fn requested(ctx: &Context, exe: &Path) {
    let cache = cache(ctx);
    cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).apps.entry(exe.to_owned()).or_insert(None);
}

/// Stores a program's icon as Windows returned it.
pub fn store_app_icon(ctx: &Context, exe: &Path, icon: Option<&Rgba>) {
    let texture = icon.filter(|icon| icon.width > 0 && icon.pixels.len() == (icon.width * icon.height * 4) as usize).map(|icon| {
        let image = ColorImage::from_rgba_unmultiplied([icon.width as usize, icon.height as usize], &icon.pixels);
        ctx.load_texture(format!("app-{}", exe.display()), image, TextureOptions::LINEAR)
    });
    let cache = cache(ctx);
    cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).apps.insert(exe.to_owned(), texture);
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
    fn every_icon_rasterizes_to_something_visible() {
        for icon in Icon::ALL.iter().copied() {
            let image = rasterize(icon, 32).unwrap();
            assert!(image.pixels.iter().any(|pixel| pixel.a() > 0), "{icon:?} is empty");
        }
    }
}
