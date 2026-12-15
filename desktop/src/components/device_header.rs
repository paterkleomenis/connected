use gpui::{AnyElement, Context, IntoElement, div, prelude::*, px};

use crate::app::{App, View};
use crate::components::controls::{ButtonStyle, ButtonVariant, button};
use crate::components::icon::IconName;
use crate::state;
use crate::theme::{self, Theme};

impl App {
    pub(crate) fn render_device_header(
        &mut self,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let Some(device) = self.selected_device_info().cloned() else {
            return div().into_any_element();
        };
        let online = !device.ip.is_empty() && device.ip != "0.0.0.0";
        let unpair_id = device.id.clone();

        div()
            .flex_none()
            .w_full()
            .h(px(44.0))
            .px(px(12.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .bg(theme.bg_secondary)
            .border_b_1()
            .border_color(theme.border)
            .when(online, |d| {
                d.child(
                    div()
                        .text_size(px(theme.text_sm))
                        .font_family(theme::mono_font())
                        .text_color(theme.text_tertiary)
                        .child(format!("{}:{}", device.ip, device.port)),
                )
            })
            .child(
                div()
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .bg(theme.bg_tertiary)
                    .text_size(px(theme.text_xs))
                    .text_color(theme.text_tertiary)
                    .child(device.device_type.as_str()),
            )
            .child(div().flex_1())
            .child(
                button(
                    theme,
                    "device-unpair",
                    "Unpair",
                    ButtonStyle::new(theme, ButtonVariant::Ghost)
                        .height(28.0)
                        .padding_x(12.0)
                        .gap(6.0)
                        .radius(8.0)
                        .border(theme.border)
                        .background(gpui::transparent_black())
                        .foreground(theme.error)
                        .font_size(theme.text_xs)
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .icon(IconName::Unpair)
                        .icon_size(14.0)
                        .hover_background(theme.error_light)
                        .no_active(),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    state::send_action(crate::controller::AppAction::UnpairDevice {
                        device_id: unpair_id.clone(),
                    });
                    this.set_view(View::Devices, cx);
                })),
            )
            .into_any_element()
    }
}
