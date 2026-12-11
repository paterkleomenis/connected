use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, Context, FontWeight, IntoElement, Stateful, Window,
    div, prelude::*, px, rgba,
};

use crate::app::App;
use crate::components::icon::{IconName, icon};
use crate::state::{self, DeviceInfo};
use crate::theme::{self, Theme};

impl App {
    pub(crate) fn render_devices(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> impl IntoElement {
        let devices: Vec<DeviceInfo> = self
            .devices
            .iter()
            .filter(|device| !device.ip.is_empty() && device.ip != "0.0.0.0")
            .cloned()
            .collect();
        let selected = self.selected_device.clone();
        let hovered = self.hovered_device.clone();
        let online_count = devices
            .iter()
            .filter(|device| !device.ip.is_empty() && device.ip != "0.0.0.0")
            .count();

        let available_width: f32 =
            (window.window_bounds().get_bounds().size.width - px(theme.sidebar_width) - px(64.0))
                .into();
        let columns = ((available_width / 300.0).floor() as u16).clamp(1, 4);

        let cards: Vec<AnyElement> = devices
            .iter()
            .map(|device| {
                let is_selected = selected.as_deref() == Some(device.id.as_str());
                let is_hovered = hovered.as_deref() == Some(device.id.as_str());
                device_card(theme, device, is_selected, is_hovered, cx).into_any_element()
            })
            .collect();

        let body: AnyElement = if devices.is_empty() {
            empty_devices_state(theme).into_any_element()
        } else {
            div()
                .id("devices-scroll")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(
                    div()
                        .grid()
                        .grid_cols(columns)
                        .gap(px(24.0))
                        .pt(px(4.0))
                        .children(cards),
                )
                .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .gap(px(24.0))
            .p(px(32.0))
            .child(header(theme, online_count, cx))
            .child(body)
    }
}

fn header(theme: &Theme, online_count: usize, cx: &mut Context<'_, App>) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(theme.text_3xl))
                        .font_weight(FontWeight::BOLD)
                        .line_height(px(34.0))
                        .text_color(theme.text_primary)
                        .child("Nearby Devices"),
                )
                .child(
                    header_action_button(theme, "refresh-devices", IconName::Refresh).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.refresh_devices(cx);
                        }),
                    ),
                ),
        )
        .child(
            div()
                .text_size(px(theme.text_md))
                .line_height(px(21.0))
                .text_color(theme.text_secondary)
                .child(if online_count == 1 {
                    "1 device(s) found".to_string()
                } else {
                    format!("{online_count} device(s) found")
                }),
        )
}

fn header_action_button(theme: &Theme, id: &'static str, name: IconName) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .size(px(28.0))
        .rounded(px(8.0))
        .bg(theme.bg_tertiary)
        .border_1()
        .border_color(theme.border)
        .cursor_pointer()
        .hover(|style| style.bg(theme.bg_hover))
        .child(icon(name, 14.0, theme.text_secondary))
}

fn empty_devices_state(theme: &Theme) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .items_center()
        .justify_center()
        .gap(px(12.0))
        .child(
            div()
                .opacity(0.7)
                .child(icon(IconName::Searching, 64.0, theme.text_tertiary)),
        )
        .child(
            div()
                .text_size(px(theme.text_xl))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_primary)
                .child("Looking for Devices"),
        )
        .child(
            div()
                .text_size(px(theme.text_md))
                .text_color(theme.text_secondary)
                .child("Make sure other devices are on the same network."),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .mt(px(10.0))
                .child(dot(theme, "searching-dot-1", 0.32 / 1.4))
                .child(dot(theme, "searching-dot-2", 0.16 / 1.4))
                .child(dot(theme, "searching-dot-3", 0.0)),
        )
}

fn dot(theme: &Theme, id: &'static str, offset: f32) -> impl IntoElement {
    let accent = theme.accent;
    div()
        .size(px(10.0))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div().rounded(px(999.0)).bg(accent).with_animation(
                id,
                Animation::new(Duration::from_millis(1400))
                    .repeat_synced()
                    .with_max_fps(30.0),
                move |el, t| {
                    // Mirrors the CSS bounce-dot keyframes (0/80/100% at
                    // scale 0.6, 40% at scale 1) with a negative per-dot
                    // delay so the three dots bounce in sequence.
                    let phase = (t + offset) % 1.0;
                    let smooth = |k: f32| k * k * (3.0 - 2.0 * k);
                    let (scale, opacity) = if phase <= 0.4 {
                        let k = smooth(phase / 0.4);
                        (0.6 + 0.4 * k, 0.4 + 0.6 * k)
                    } else if phase <= 0.8 {
                        let k = smooth((phase - 0.4) / 0.4);
                        (1.0 - 0.4 * k, 1.0 - 0.6 * k)
                    } else {
                        (0.6, 0.4)
                    };
                    el.size(px(10.0 * scale)).opacity(opacity)
                },
            ),
        )
}

impl App {
    pub(crate) fn render_pairing_modal(
        &mut self,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let requests = self.pairing_requests.clone();
        if requests.is_empty() {
            return div().into_any_element();
        }

        let mut rows: Vec<AnyElement> = Vec::new();
        for request in requests {
            let accept = request.clone();
            let reject = request.clone();
            rows.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(24.0))
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_size(px(theme.text_md))
                            .text_color(theme.text_primary)
                            .child(format!("Device: {}", request.device_name)),
                    )
                    .child(
                        div()
                            .w_full()
                            .px(px(10.0))
                            .py(px(8.0))
                            .rounded(px(theme.radius_sm))
                            .bg(theme.bg_tertiary)
                            .font_family(crate::theme::mono_font())
                            .text_size(px(theme.text_sm))
                            .text_color(theme.text_secondary)
                            .child(format!("ID: {}", request.fingerprint)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(12.0))
                            .mt(px(8.0))
                            .child(
                                crate::components::controls::button(
                                    theme,
                                    "pairing-reject",
                                    "Reject",
                                    crate::components::controls::ButtonVariant::Secondary,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.reject_pairing(&reject, cx);
                                    },
                                )),
                            )
                            .child(
                                crate::components::controls::button(
                                    theme,
                                    "pairing-trust",
                                    "Trust",
                                    crate::components::controls::ButtonVariant::Primary,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.accept_pairing(&accept, cx);
                                    },
                                )),
                            ),
                    )
                    .into_any_element(),
            );
        }

        div()
            .id("pairing-modal")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::hsla(0.0, 0.0, 0.0, 0.6))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w(gpui::relative(0.9))
                    .max_w(px(440.0))
                    .flex()
                    .flex_col()
                    .rounded(px(theme.radius_2xl))
                    .bg(theme.bg_card)
                    .border_1()
                    .border_color(theme.border)
                    .overflow_hidden()
                    .shadow(vec![
                        gpui::BoxShadow::new(px(0.0), px(12.0), theme.shadow_strong)
                            .blur_radius(px(40.0)),
                    ])
                    .child(
                        div()
                            .px(px(24.0))
                            .py(px(24.0))
                            .text_size(px(theme.text_xl))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text_primary)
                            .child("Pairing Request"),
                    )
                    .children(rows),
            )
            .into_any_element()
    }
}

fn device_card(
    theme: &Theme,
    device: &DeviceInfo,
    selected: bool,
    hovered: bool,
    cx: &mut Context<'_, App>,
) -> impl IntoElement {
    let icon_name = device_visual(device).0;
    let online = !device.ip.is_empty() && device.ip != "0.0.0.0";
    let status_color = if device.is_trusted {
        theme.success
    } else {
        theme.text_tertiary
    };

    let hover_id = device.id.clone();
    let select_id = device.id.clone();
    let open_id = device.id.clone();
    let can_select = device.is_trusted;

    let mut actions: Vec<AnyElement> = Vec::new();
    if device.is_trusted {
        if online {
            let send_id = device.id.clone();
            actions.push(
                action_icon_button(theme, format!("send-{}", device.id), IconName::Send, false)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.open_send_files_dialog(send_id.clone(), false, cx);
                    }))
                    .into_any_element(),
            );
            actions.push(
                action_icon_button(
                    theme,
                    format!("open-{}", device.id),
                    IconName::ArrowRight,
                    false,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.select_device(open_id.clone(), cx);
                }))
                .into_any_element(),
            );
        }
    } else if device.is_pending {
        let cancel_id = device.id.clone();
        actions.push(
            action_icon_button(
                theme,
                format!("cancel-{}", device.id),
                IconName::Close,
                true,
            )
            .on_click(cx.listener(move |_this, _, _, cx| {
                cx.stop_propagation();
                state::send_action(crate::controller::AppAction::CancelPairing {
                    device_id: cancel_id.clone(),
                });
                cx.notify();
            }))
            .into_any_element(),
        );
        actions.push(waiting_button(theme, format!("waiting-{}", device.id)).into_any_element());
    } else {
        let send_id = device.id.clone();
        let pair_id = device.id.clone();
        actions.push(
            action_button(theme, format!("send-{}", device.id), IconName::Send, "Send")
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.open_send_files_dialog(send_id.clone(), false, cx);
                }))
                .into_any_element(),
        );
        actions.push(
            action_button(theme, format!("pair-{}", device.id), IconName::Pair, "Pair")
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.pair_device(&pair_id, cx);
                }))
                .into_any_element(),
        );
    }

    let unpair_id = device.id.clone();

    div()
        .id(device.id.clone())
        .relative()
        .flex()
        .items_start()
        .gap(px(20.0))
        .p(px(24.0))
        .min_h(px(120.0))
        .rounded(px(theme.radius_xl))
        .bg(theme.bg_card)
        .border_1()
        .border_color(if selected {
            theme.accent.into()
        } else {
            theme.border
        })
        .shadow(if selected {
            vec![
                gpui::BoxShadow::new(px(0.0), px(0.0), theme.accent.opacity(0.16).into())
                    .blur_radius(px(22.0)),
                gpui::BoxShadow::new(px(0.0), px(2.0), theme.shadow_color).blur_radius(px(8.0)),
            ]
        } else {
            theme.card_shadow()
        })
        .when(can_select, |d| d.cursor_pointer())
        .when(!online, |d| d.opacity(0.6))
        .hover(|style| {
            style
                .border_color(theme.accent)
                .shadow(theme.card_hover_shadow())
        })
        .child(
            div()
                .relative()
                .flex_none()
                .child(
                    div()
                        .size(px(52.0))
                        .rounded(px(16.0))
                        .bg(rgba(0xffffff0f))
                        .border_1()
                        .border_color(rgba(0xffffff2e))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon(icon_name, 24.0, theme.text_primary)),
                )
                .when(!device.is_trusted, |d| {
                    d.child(
                        div()
                            .absolute()
                            .top(px(-4.0))
                            .right(px(-4.0))
                            .size(px(22.0))
                            .rounded_full()
                            .bg(theme.warning)
                            .border_2()
                            .border_color(theme.bg_card)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon(IconName::Warning, 12.0, theme.bg_card)),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(8.0))
                .pt(px(4.0))
                .child(
                    div()
                        .text_size(px(theme.text_lg))
                        .font_weight(FontWeight::SEMIBOLD)
                        .line_height(px(22.0))
                        .text_color(theme.text_primary)
                        .truncate()
                        .child(device.name.clone()),
                )
                .child(
                    div()
                        .text_size(px(theme.text_sm))
                        .font_family(theme::mono_font())
                        .text_color(theme.text_tertiary)
                        .truncate()
                        .child(if online {
                            format!("{}:{}", device.ip, device.port)
                        } else {
                            "Offline".to_string()
                        }),
                )
                .when(device.device_type.as_str() != "unknown", |d| {
                    d.child(
                        div()
                            .text_size(px(theme.text_xs))
                            .text_color(theme.text_secondary)
                            .child(device.device_type.as_str()),
                    )
                })
                .child(
                    div()
                        .mt(px(4.0))
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .child(icon(
                            if device.is_trusted {
                                IconName::Check
                            } else {
                                IconName::Untrusted
                            },
                            12.0,
                            status_color,
                        ))
                        .child(
                            div()
                                .text_size(px(theme.text_xs))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(status_color)
                                .child(if device.is_trusted {
                                    "Trusted"
                                } else {
                                    "Not paired"
                                }),
                        ),
                ),
        )
        .when(device.is_trusted && hovered, |d| {
            d.child(
                div().absolute().bottom(px(12.0)).left(px(24.0)).child(
                    action_icon_button(
                        theme,
                        format!("unpair-{}", device.id),
                        IconName::Unpair,
                        true,
                    )
                    .on_click(cx.listener(move |_this, _, _, cx| {
                        cx.stop_propagation();
                        state::send_action(crate::controller::AppAction::UnpairDevice {
                            device_id: unpair_id.clone(),
                        });
                        cx.notify();
                    })),
                ),
            )
        })
        .when(!actions.is_empty() && hovered, |d| {
            d.child(
                div()
                    .absolute()
                    .bottom(px(16.0))
                    .right(px(16.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .children(actions),
            )
        })
        .on_hover(cx.listener(move |this, is_hovered, _, cx| {
            let next = if *is_hovered {
                Some(hover_id.clone())
            } else if this.hovered_device.as_deref() == Some(hover_id.as_str()) {
                None
            } else {
                this.hovered_device.clone()
            };
            if this.hovered_device != next {
                this.hovered_device = next;
                cx.notify();
            }
        }))
        .on_click(cx.listener(move |this, _, _, cx| {
            if can_select {
                this.select_device(select_id.clone(), cx);
            }
        }))
}
fn action_icon_button(
    theme: &Theme,
    id: String,
    icon_name: IconName,
    danger: bool,
) -> Stateful<gpui::Div> {
    let color = if danger {
        theme.error
    } else {
        theme.text_primary
    };
    div()
        .id(id)
        .h(px(36.0))
        .px(px(14.0))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .rounded(px(theme.radius_md))
        .bg(theme.bg_tertiary)
        .text_color(color)
        .cursor_pointer()
        .hover(move |style| {
            style.bg(if danger {
                theme.error_light
            } else {
                theme.accent_light
            })
        })
        .active(|style| style.opacity(0.85))
        .child(icon(icon_name, 14.0, color))
}

fn waiting_button(theme: &Theme, id: String) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(36.0))
        .px(px(14.0))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .rounded(px(theme.radius_md))
        .bg(theme.accent_light)
        .opacity(0.6)
        .child(icon(IconName::Sync, 14.0, theme.text_secondary))
        .child(
            div()
                .text_size(px(theme.text_sm))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text_secondary)
                .child("Waiting..."),
        )
}

fn action_button(
    theme: &Theme,
    id: String,
    icon_name: IconName,
    label: &'static str,
) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(36.0))
        .px(px(14.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .rounded(px(12.0))
        .bg(theme.bg_tertiary)
        .text_size(px(theme.text_sm))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.text_primary)
        .cursor_pointer()
        .hover(|style| style.bg(theme.accent_light))
        .active(|style| style.opacity(0.8))
        .child(icon(icon_name, 15.0, theme.text_primary))
        .child(label)
}

pub(crate) fn device_visual(device: &DeviceInfo) -> (IconName, u32) {
    use connected_core::DeviceType;

    match device.device_type {
        DeviceType::Android => (IconName::Android, 0x3ddc84),
        DeviceType::IOS => (IconName::Ios, 0x007aff),
        DeviceType::Linux => (IconName::Linux, 0xf5a623),
        DeviceType::Windows => (IconName::Windows, 0x00a4ef),
        DeviceType::MacOS => (IconName::Macos, 0xa2aaad),
        DeviceType::Unknown => (IconName::DeviceUnknown, 0xa1a1a6),
    }
}

fn short_fingerprint(fingerprint: &str) -> String {
    let trimmed: String = fingerprint.chars().take(16).collect();
    format!("Fingerprint {}", trimmed)
}
