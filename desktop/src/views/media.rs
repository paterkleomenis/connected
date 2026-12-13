use gpui::{AnyElement, Context, FontWeight, IntoElement, Stateful, div, prelude::*, px};

use crate::app::App;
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
                        .child(control_circle(
                            theme,
                            "media-prev",
                            IconName::Previous,
                            64.0,
                            MediaCommand::Previous,
                            endpoint.clone(),
                            cx,
                        ))
                        .child(control_circle(
                            theme,
                            "media-play",
                            if playing {
                                IconName::Pause
                            } else {
                                IconName::Play
                            },
                            64.0,
                            MediaCommand::PlayPause,
                            endpoint.clone(),
                            cx,
                        ))
                        .child(control_circle(
                            theme,
                            "media-next",
                            IconName::Next,
                            64.0,
                            MediaCommand::Next,
                            endpoint.clone(),
                            cx,
                        )),
                )
                .child(div().h(px(1.0)).w_full().my(px(4.0)).bg(theme.border_light))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(16.0))
                        .child(control_circle(
                            theme,
                            "media-vol-down",
                            IconName::VolumeDown,
                            56.0,
                            MediaCommand::VolumeDown,
                            endpoint.clone(),
                            cx,
                        ))
                        .child(control_circle(
                            theme,
                            "media-vol-up",
                            IconName::VolumeUp,
                            56.0,
                            MediaCommand::VolumeUp,
                            endpoint,
                            cx,
                        )),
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

fn control_circle(
    theme: &Theme,
    id: &'static str,
    icon_name: IconName,
    size: f32,
    command: MediaCommand,
    endpoint: Option<(String, u16)>,
    cx: &mut Context<'_, App>,
) -> Stateful<gpui::Div> {
    let mut element = div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded(px(999.0))
        .bg(theme.bg_tertiary)
        .border_1()
        .border_color(theme.border)
        .cursor_pointer()
        .hover(|style| style.bg(theme.bg_hover))
        .child(icon(icon_name, size * 0.42, theme.text_primary));

    if let Some((ip, port)) = endpoint {
        element = element.on_click(cx.listener(move |_this, _, _, cx| {
            state::send_action(AppAction::SendMediaCommand {
                ip: ip.clone(),
                port,
                command: command.clone(),
            });
            cx.notify();
        }));
    }

    element
}
