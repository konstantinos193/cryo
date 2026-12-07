//! Content zoom: how many window logical pixels one page CSS pixel
//! covers.
//!
//! WebKitGTK scales every page by the font DPI GTK reports
//! (`gtk-xft-dpi`, in 1/1024ths of a dot per inch, over the 96 DPI
//! baseline) on top of the integer window scale tao and wry see. On a
//! KDE session at 130% that is ~1.29: a view sized for a 76 px chrome
//! strip draws its rows 1.29× taller and the bottom row disappears
//! under the content view. The app lays out in CSS pixels by dividing
//! by this factor; views are placed by multiplying it back, so both
//! sides read one number from one place.
//!
//! WebView2 and WKWebView follow the window scale alone, so elsewhere
//! the factor is 1.

use wry::dpi::{LogicalPosition, LogicalSize, Position, Size};
use wry::Rect as WryRect;

use crate::engine::Rect;

/// The factor WebKitGTK applies on top of the window scale.
#[cfg(target_os = "linux")]
pub(super) fn content_zoom() -> f64 {
    use gtk::prelude::GtkSettingsExt as _;
    let dpi = gtk::Settings::default().map_or(-1, |s| s.gtk_xft_dpi());
    zoom_for_xft_dpi(dpi)
}

/// The factor WebKitGTK applies on top of the window scale.
#[cfg(not(target_os = "linux"))]
pub(super) fn content_zoom() -> f64 {
    1.0
}

/// A rect in CSS pixels as wry's logical window pixels.
pub(super) fn to_wry_rect(r: Rect) -> WryRect {
    let z = content_zoom();
    WryRect {
        position: Position::Logical(LogicalPosition::new(r.x * z, r.y * z)),
        size: Size::Logical(LogicalSize::new(r.w * z, r.h * z)),
    }
}

/// Put a view's widget at `r` (CSS pixels) inside the `gtk::Layout` the
/// engine builds views into. Returns false for a view with no such parent.
///
/// The Layout itself is the reason: a `gtk::Fixed`, wry's suggestion,
/// takes its children's size requests as its own minimum, so a window
/// whose content view filled it could never be made smaller again. A
/// Layout asks for nothing and gives each child its size request at the
/// position it holds, so both are set here and survive GTK's next
/// allocation pass, which a one-off `size_allocate` would not.
#[cfg(target_os = "linux")]
pub(super) fn place(webview: &webkit2gtk::WebView, r: Rect) -> bool {
    use gtk::prelude::*;
    let Some(layout) = webview
        .parent()
        .and_then(|p| p.downcast::<gtk::Layout>().ok())
    else {
        return false;
    };
    let z = content_zoom();
    let px = |v: f64| (v * z).round() as i32;
    layout.move_(webview, px(r.x), px(r.y));
    webview.set_size_request(px(r.w).max(1), px(r.h).max(1));
    true
}

/// `gtk-xft-dpi` is DPI × 1024; GTK reports -1 when nothing set it,
/// which WebKitGTK reads as the 96 DPI baseline.
#[cfg(any(target_os = "linux", test))]
fn zoom_for_xft_dpi(xft_dpi: i32) -> f64 {
    if xft_dpi <= 0 {
        return 1.0;
    }
    f64::from(xft_dpi) / 1024.0 / 96.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_dpi_is_no_zoom() {
        assert_eq!(zoom_for_xft_dpi(-1), 1.0);
        assert_eq!(zoom_for_xft_dpi(0), 1.0);
    }

    #[test]
    fn baseline_dpi_is_no_zoom() {
        assert_eq!(zoom_for_xft_dpi(96 * 1024), 1.0);
    }

    #[test]
    fn kde_130_percent_zooms_by_dpi_ratio() {
        let z = zoom_for_xft_dpi(124 * 1024);
        assert!((z - 124.0 / 96.0).abs() < 1e-9);
    }
}
