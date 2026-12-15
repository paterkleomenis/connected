use gpui::{AnyElement, Context, FontWeight, IntoElement, div, prelude::*, px};

use crate::app::App;
use crate::components::controls::{ButtonStyle, ButtonVariant, button};
use crate::components::icon::{IconName, icon};
use crate::controller::AppAction;
use crate::state::{self, LockOrRecover};
use crate::theme::Theme;
use connected_core::MediaCommand;

impl App {
    pub(crate) fn render_media(
        &mut self,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> impl IntoElement {
        let media = state::get_current_media().lock_or_recover().clone();
        let device_name = self
            .selected_device_info()
            .map(|device| device.name.clone())
            .unwrap_or_else(|| "this device".to_string());
        let endpoint = self.selected_endpoint();
        let control_style = ButtonStyle::new(theme, ButtonVariant::Secondary)
            .padding_x(0.0)
            .gap(0.0)
            .radius(999.0)
            .background(theme.bg_tertiary)
            .foreground(theme.text_primary)
            .hover_background(theme.bg_hover)
            .no_active();

        let playing = media
            .as_ref()
            .map(|media| media.state.playing)
            .unwrap_or(false);

        let info: AnyElement = if let Some(media) = media {
            let title = media
                .state
                .title
                .clone()
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "Unknown track".to_string());
            let artist = media
                .state
                .artist
                .clone()
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "Unknown artist".to_string());
            let album = media.state.album.clone().unwrap_or_default();
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(theme.text_xl))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary)
                        .truncate()
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(theme.text_sm))
                        .text_color(theme.text_secondary)
                        .truncate()
                        .child(artist),
                )
                .when(!album.is_empty(), |d| {
                    d.child(
                        div()
                            .text_size(px(theme.text_xs))
                            .text_color(theme.text_tertiary)
                            .truncate()
                            .child(album),
                    )
                })
                .into_any_element()
        } else {
            div()
                .text_size(px(theme.text_md))
                .text_color(theme.text_tertiary)
                .child("No media playing on this device")
                .into_any_element()
        };

        div().flex().flex_col().size_full().p(px(20.0)).child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap(px(20.0))
                .p(px(24.0))
                .rounded(px(theme.radius_xl))
                .bg(theme.bg_card)
                .border_1()
                .border_color(theme.border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(icon(IconName::Music, 20.0, theme.accent))
                        .child(
                            div()
                                .text_size(px(theme.text_lg))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text_primary)
                                .child(format!("Control {device_name}")),
                        ),
                )
                .child(
                    div()
                        .p(px(20.0))
                        .min_h(px(80.0))
                        .rounded(px(theme.radius_lg))
                        .bg(theme.bg_tertiary)
                        .border_1()
                        .border_color(theme.border_light)
                        .child(info),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(20.0))
                        .child(
                            button(
                                theme,
                                "media-prev",
                                "",
                                control_style
                                    .width(64.0)
                                    .height(64.0)
                                    .icon(IconName::Previous)
                                    .icon_size(64.0 * 0.42),
                            )
                            .when_some(
                                endpoint.clone(),
                                |el, (ip, port)| {
                                    el.on_click(cx.listener(move |_this, _, _, cx| {
                                        state::send_action(AppAction::SendMediaCommand {
                                            ip: ip.clone(),
                                            port,
                                            command: MediaCommand::Previous,
                                        });
                                        cx.notify();
                                    }))
                                },
                            ),
                        )
                        .child(
                            button(
                                theme,
                                "media-play",
                                "",
                                control_style
                                    .width(64.0)
                                    .height(64.0)
                                    .icon(if playing {
                                        IconName::Pause
                                    } else {
                                        IconName::Play
                                    })
                                    .icon_size(64.0 * 0.42),
                            )
                            .when_some(
                                endpoint.clone(),
                                |el, (ip, port)| {
                                    el.on_click(cx.listener(move |_this, _, _, cx| {
                                        state::send_action(AppAction::SendMediaCommand {
                                            ip: ip.clone(),
                                            port,
                                            command: MediaCommand::PlayPause,
                                        });
                                        cx.notify();
                                    }))
                                },
                            ),
                        )
                        .child(
                            button(
                                theme,
                                "media-next",
                                "",
                                control_style
                                    .width(64.0)
                                    .height(64.0)
                                    .icon(IconName::Next)
                                    .icon_size(64.0 * 0.42),
                            )
                            .when_some(
                                endpoint.clone(),
                                |el, (ip, port)| {
                                    el.on_click(cx.listener(move |_this, _, _, cx| {
                                        state::send_action(AppAction::SendMediaCommand {
                                            ip: ip.clone(),
                                            port,
                                            command: MediaCommand::Next,
                                        });
                                        cx.notify();
                                    }))
                                },
                            ),
                        ),
                )
                .child(div().h(px(1.0)).w_full().my(px(4.0)).bg(theme.border_light))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(16.0))
                        .child(
                            button(
                                theme,
                                "media-vol-down",
                                "",
                                control_style
                                    .width(56.0)
                                    .height(56.0)
                                    .icon(IconName::VolumeDown)
                                    .icon_size(56.0 * 0.42),
                            )
                            .when_some(
                                endpoint.clone(),
                                |el, (ip, port)| {
                                    el.on_click(cx.listener(move |_this, _, _, cx| {
                                        state::send_action(AppAction::SendMediaCommand {
                                            ip: ip.clone(),
                                            port,
                                            command: MediaCommand::VolumeDown,
                                        });
                                        cx.notify();
                                    }))
                                },
                            ),
                        )
                        .child(
                            button(
                                theme,
                                "media-vol-up",
                                "",
                                control_style
                                    .width(56.0)
                                    .height(56.0)
                                    .icon(IconName::VolumeUp)
                                    .icon_size(56.0 * 0.42),
                            )
                            .when_some(endpoint, |el, (ip, port)| {
                                el.on_click(cx.listener(move |_this, _, _, cx| {
                                    state::send_action(AppAction::SendMediaCommand {
                                        ip: ip.clone(),
                                        port,
                                        command: MediaCommand::VolumeUp,
                                    });
                                    cx.notify();
                                }))
                            }),
                        ),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(icon(IconName::Warning, 16.0, theme.text_tertiary))
                        .child(
                            div()
                                .text_size(px(theme.text_xs))
                                .text_color(theme.text_tertiary)
                                .child(
                                    "Control media playback on your Android device. Make sure a \
                                         media app is playing on the device.",
                                ),
                        ),
                ),
        )
    }
}
