//! Icons (the component library's default set plus the few extra ones we use)
//! and the two-tone wordmark.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

gpui_kit::assets::icon_assets!(
    pub ExtraIcons,
    [
        Download,
        ArrowDownToLine,
        Link,
        Trash,
        SkipForward,
        ClipboardPaste,
        LayoutGrid,
        TextAlignStart,
        X,
    ]
);

/// "ps5" and "dl" as separate outlines, so each half gets its own color.
pub const WORDMARK_PS5_PATH: &str = "brand/wordmark-ps5.svg";
pub const WORDMARK_DL_PATH: &str = "brand/wordmark-dl.svg";
const WORDMARK_PS5: &[u8] = include_bytes!("../assets/brand/wordmark-ps5.svg");
const WORDMARK_DL: &[u8] = include_bytes!("../assets/brand/wordmark-dl.svg");

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match path {
            WORDMARK_PS5_PATH => return Ok(Some(Cow::Borrowed(WORDMARK_PS5))),
            WORDMARK_DL_PATH => return Ok(Some(Cow::Borrowed(WORDMARK_DL))),
            _ => {}
        }
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}
