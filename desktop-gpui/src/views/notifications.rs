use gpui::{AnyElement, FontWeight, IntoElement, div, prelude::*, px};

use crate::app::App;
use crate::components::icon::{IconName, icon};
use crate::state::{self, LockOrRecover};
use crate::theme::Theme;

impl App {
    pub(crate) fn render_notifications(&self, theme: &Theme) -> AnyElement {
        // Dioxus only renders the in-app notification panel on macOS. On Linux
        // and Windows notifications are delivered through the system service, so
        // duplicate in-app toasts are not shown.
        #[cfg(not(target_os = "macos"))]
        {
            let _ = theme;
            return div().into_any_element();
        }

        #[allow(unreachable_code)]
        let now = std::time::Instant::now();
        let notifications: Vec<_> = state::get_notifications()
            .lock_or_recover()
            .iter()
            .filter(|notification| now.duration_since(notification.timestamp).as_secs() < 8)
            .rev()
            .take(3)
            .cloned()
            .collect();

        if notifications.is_empty() {
            return div().into_any_element();
        }

        div()
            .absolute()
            .bottom(px(24.0))
            .right(px(24.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .children(notifications.into_iter().map(|notification| {
                div()
                    .w(px(320.0))
                    .flex()
                    .items_start()
                    .gap(px(10.0))
                    .p(px(14.0))
                    .rounded(px(theme.radius_lg))
                    .bg(theme.bg_secondary)
                    .border_1()
                    .border_color(theme.border)
                    .shadow(vec![
                        gpui::BoxShadow::new(px(0.0), px(8.0), theme.shadow_strong)
                            .blur_radius(px(24.0)),
                    ])
                    .child(icon(IconName::Bell, 16.0, theme.info))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(theme.text_sm))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.text_primary)
                                    .truncate()
                                    .child(notification.title),
                            )
                            .child(
                                div()
                                    .text_size(px(theme.text_xs))
                                    .text_color(theme.text_secondary)
                                    .child(notification.message),
                            ),
                    )
            }))
            .into_any_element()
    }
}
