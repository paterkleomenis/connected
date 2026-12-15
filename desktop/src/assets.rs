//! Embedded SVG icon assets.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

use crate::components::icon::IconName;

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(IconName::from_path(path).map(|icon| Cow::Borrowed(icon.bytes())))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let prefix = path.trim_end_matches('/');
        Ok(IconName::ALL
            .iter()
            .filter_map(|icon| {
                icon.path()
                    .strip_prefix(prefix)
                    .and_then(|rest| rest.strip_prefix('/'))
                    .map(SharedString::from)
            })
            .collect())
    }
}
