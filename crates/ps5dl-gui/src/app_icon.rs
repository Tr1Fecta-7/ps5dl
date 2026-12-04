//! The icon of the running app follows light/dark mode: the white icon in
//! light mode, the dark one in dark mode. (The installed icon, shown by
//! Finder, Explorer and app menus, is always the dark one.)

#[cfg(any(target_os = "macos", target_os = "linux"))]
const DARK: &[u8] = include_bytes!("../../../packaging/icons/ps5dl-512.png");
#[cfg(any(target_os = "macos", target_os = "linux"))]
const LIGHT: &[u8] = include_bytes!("../../../packaging/icons/ps5dl-light-512.png");

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn png(dark: bool) -> &'static [u8] {
    if dark {
        DARK
    } else {
        LIGHT
    }
}

/// Sets the Dock icon. Call on the main thread.
#[cfg(target_os = "macos")]
pub fn apply(dark: bool) {
    use objc2::{AnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let data = NSData::with_bytes(png(dark));
    if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
        // SAFETY: on the main thread, with a valid image.
        unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(Some(&image)) };
    }
}

#[cfg(not(target_os = "macos"))]
pub fn apply(_dark: bool) {}

/// The window icon (Linux), picked when the window opens.
#[cfg(target_os = "linux")]
pub fn window_icon(dark: bool) -> Option<std::sync::Arc<image::RgbaImage>> {
    image::load_from_memory_with_format(png(dark), image::ImageFormat::Png)
        .ok()
        .map(|i| std::sync::Arc::new(i.into_rgba8()))
}

/// The window icon is picked before the window exists, so from the system setting.
#[cfg(target_os = "linux")]
pub fn is_dark(appearance: gpui_kit::WindowAppearance) -> bool {
    matches!(
        appearance,
        gpui_kit::WindowAppearance::Dark | gpui_kit::WindowAppearance::VibrantDark
    )
}
