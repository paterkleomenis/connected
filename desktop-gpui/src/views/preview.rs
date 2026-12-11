use std::sync::Arc;

use gpui::{
    AnyElement, Context, FontWeight, Image, ImageFormat, ImageSource, IntoElement, div, img,
    prelude::*, px,
};

use crate::app::App;
use crate::components::controls::{ButtonVariant, button};
use crate::components::icon::{IconName, icon};
use crate::controller::AppAction;
use crate::state::{self, LockOrRecover};
use crate::theme::Theme;

impl App {
    pub(crate) fn render_preview(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        let preview = state::get_preview_data().lock_or_recover().clone();
        let Some(preview) = preview else {
            return div().into_any_element();
        };

        let content: AnyElement = if preview.mime_type.starts_with("image/") {
            match ImageFormat::from_mime_type(&preview.mime_type) {
                Some(format) => {
                    let image = Image {
                        format,
                        bytes: preview.data.clone(),
                        id: hash_bytes(&preview.data),
                    };
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .max_h(px(520.0))
                        .child(
                            img(ImageSource::Image(Arc::new(image)))
                                .max_w(px(720.0))
                                .max_h(px(520.0)),
                        )
                        .into_any_element()
                }
                None => unsupported(theme),
            }
        } else if preview.mime_type.starts_with("text/")
            || preview.mime_type.contains("json")
            || preview.mime_type.contains("xml")
        {
            match String::from_utf8(preview.data.clone()) {
                Ok(text) => div()
                    .id("preview-text")
                    .max_h(px(480.0))
                    .overflow_y_scroll()
                    .p(px(14.0))
                    .rounded(px(10.0))
                    .bg(theme.bg_secondary)
                    .border_1()
                    .border_color(theme.border)
                    .text_size(px(theme.text_xs))
                    .text_color(theme.text_primary)
                    .child(text)
                    .into_any_element(),
                Err(_) => unsupported(theme),
            }
        } else {
            unsupported(theme)
        };

        div()
            .id("preview-modal")
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .size_full()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::hsla(0.0, 0.0, 0.0, 0.6))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w(px(760.0))
                    .max_h(gpui::relative(0.9))
                    .flex()
                    .flex_col()
                    .gap(px(14.0))
                    .p(px(22.0))
                    .rounded(px(theme.radius_2xl))
                    .bg(theme.bg_secondary)
                    .border_1()
                    .border_color(theme.border)
                    .shadow(vec![
                        gpui::BoxShadow::new(px(0.0), px(12.0), theme.shadow_strong)
                            .blur_radius(px(40.0)),
                    ])
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(icon(IconName::File, 16.0, theme.text_secondary))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(px(theme.text_sm))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.text_primary)
                                            .truncate()
                                            .child(preview.filename.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(theme.text_xs))
                                            .text_color(theme.text_tertiary)
                                            .child(preview.mime_type.clone()),
                                    ),
                            )
                            .child(
                                button(theme, "preview-close", "Close", ButtonVariant::Ghost)
                                    .on_click(cx.listener(|_this, _, _, cx| {
                                        state::send_action(AppAction::ClosePreview);
                                        *state::get_preview_data().lock_or_recover() = None;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(content),
            )
            .into_any_element()
    }
}

fn unsupported(theme: &Theme) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .p(px(40.0))
        .child(icon(IconName::File, 34.0, theme.text_tertiary))
        .child(
            div()
                .text_size(px(theme.text_sm))
                .text_color(theme.text_tertiary)
                .child("No preview available for this file type."),
        )
        .into_any_element()
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}
