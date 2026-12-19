//! The app's own assets on top of the component library's icons: the logo.

use std::borrow::Cow;
use std::sync::Arc;

use gpui::{App, AssetSource, Result, SharedString};

/// Asset path of the logo, as drawn in the header.
pub const LOGO: &str = "logo/mousecraft.svg";

const LOGO_SVG: &str = include_str!("../../../assets/mousecraft.svg");

/// The logo rasterized `side` pixels wide: GPUI draws an image at the size the
/// SVG declares, and scaling 512 px down to a header icon looks rough.
fn logo_at(side: u32) -> Vec<u8> {
    LOGO_SVG
        .replacen(
            "<svg ",
            &format!("<svg width=\"{side}\" height=\"{side}\" "),
            1,
        )
        .into_bytes()
}

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == LOGO {
            return Ok(Some(logo_at(48).into()));
        }
        gpui_kit_assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut list = gpui_kit_assets::Assets.list(path)?;
        if LOGO.starts_with(path) {
            list.push(LOGO.into());
        }
        Ok(list)
    }
}

/// The logo for the window itself. Only X11 takes it from here; Wayland uses
/// the icon of the `.desktop` file named after the app id.
pub fn window_icon(cx: &App) -> Option<Arc<image::RgbaImage>> {
    // Rendered at twice the declared size.
    let rendered = cx
        .svg_renderer()
        .render_single_frame(&logo_at(64), 1.0)
        .ok()?;
    let size = rendered.size(0);
    let mut pixels = rendered.as_bytes(0)?.to_vec();
    // BGRA to RGBA.
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let (width, height) = (size.width.0 as u32, size.height.0 as u32);
    image::RgbaImage::from_raw(width, height, pixels).map(Arc::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serves_the_logo_and_the_library_icons() {
        let logo = Assets.load(LOGO).unwrap().unwrap();
        assert!(logo.starts_with(b"<svg width=\"48\""));
        assert!(Assets.load("icons/plus.svg").unwrap().is_some());
        assert!(Assets.load("icons/none.svg").is_err());
    }

    #[gpui::test]
    fn the_window_icon_renders(cx: &mut gpui::TestAppContext) {
        let icon = cx.update(|cx| window_icon(cx)).expect("icon");
        assert_eq!(icon.width(), icon.height());
        assert!(icon.width() >= 64);
    }
}
