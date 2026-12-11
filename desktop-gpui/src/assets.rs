//! Embedded assets. Icons are generated from the Dioxus `IconType` set by
//! `tools/extract_icons.py`; the app logo is shared with the current desktop app.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

use crate::icons_data;

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(icons_data::ICONS
            .iter()
            .find(|(candidate, _)| *candidate == path)
            .map(|(_, data)| Cow::Borrowed(*data)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let prefix = path.trim_end_matches('/');
        Ok(icons_data::ICONS
            .iter()
            .filter_map(|(candidate, _)| {
                candidate
                    .strip_prefix(prefix)
                    .and_then(|rest| rest.strip_prefix('/'))
                    .map(SharedString::from)
            })
            .collect())
    }
}
