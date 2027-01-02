use gpui::{Context, FontWeight, IntoElement, Rgba, div, prelude::*, px, rgb, rgba};

use crate::app::{App, View};
use crate::components::icon::{IconName, icon};
use crate::state::{self, LockOrRecover};
use crate::theme::{self, Theme};

fn sidebar_text() -> Rgba {
    rgb(0xf5f5f7)
}

fn sidebar_text_secondary() -> Rgba {
    rgb(0xa8a8ad)
}

fn sidebar_text_muted() -> Rgba {
    rgb(0x6e6e73)
}

fn sidebar_border() -> Rgba {
    rgba(0xffffff14)
}

fn sidebar_active_bg() -> Rgba {
    rgba(0xffffff1f)
}

fn sidebar_hover_bg() -> Rgba {
    rgba(0xffffff14)
}

impl App {
    pub(crate) fn render_sidebar(
        &mut self,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> impl IntoElement {
        let selected_device = self.selected_device_info().cloned();
        let has_selection = selected_device.is_some();
        let online_devices = self
            .devices
            .iter()
            .filter(|device| !device.ip.is_empty() && device.ip != "0.0.0.0")
            .count();
        let discovery_active = self.discovery_active;
        let pending_transfers = state::get_file_transfer_requests().lock_or_recover().len();
        let unread_messages: u32 = state::get_phone_conversations()
            .lock_or_recover()
            .iter()
            .map(|conversation| conversation.unread_count)
            .sum();

        let devices_badge = (online_devices > 0).then(|| online_devices.to_string());
        let mut nav = div().flex().flex_col().gap(px(4.0)).child(self.nav_item(
            theme,
            View::Devices,
            true,
            devices_badge,
            cx,
        ));

        if let Some(device) = selected_device {
            use connected_core::DeviceCapability;
            nav = nav
                .child(divider())
                .child(device_name_label(device.name.clone()));
            if device.supports(DeviceCapability::Clipboard) {
                nav = nav.child(self.nav_item(theme, View::Clipboard, true, None, cx));
            }
            nav = nav.child(self.nav_item(
                theme,
                View::Transfers,
                true,
                (pending_transfers > 0).then(|| pending_transfers.to_string()),
                cx,
            ));
            if device.supports(DeviceCapability::SharesRead)
                || device.supports(DeviceCapability::InboxRead)
            {
                nav = nav.child(self.nav_item(theme, View::Files, true, None, cx));
            }
            if device.supports(DeviceCapability::Media) {
                nav = nav.child(self.nav_item(theme, View::Media, true, None, cx));
            }
            if device.supports(DeviceCapability::Telephony) {
                nav = nav.child(self.nav_item(
                    theme,
                    View::Phone,
                    true,
                    (unread_messages > 0).then(|| unread_messages.to_string()),
                    cx,
                ));
            }
        }

        if has_selection {
            nav = nav.child(divider());
        }
        nav = nav.child(self.nav_item(theme, View::Settings, true, None, cx));

        div()
            .flex_none()
            .w(px(theme.sidebar_width))
            .h_full()
            .bg(theme.sidebar_bg())
            .border_r_1()
            .border_color(sidebar_border())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .gap(px(12.0))
                    .p(px(16.0))
                    .child(sidebar_header())
                    .child(local_device_card(theme, discovery_active))
                    .child(nav),
            )
    }

    fn nav_item(
        &self,
        _theme: &Theme,
        view: View,
        enabled: bool,
        badge: Option<String>,
        cx: &mut Context<'_, Self>,
    ) -> impl IntoElement {
        let active = self.view == view;
        let fg = if active {
            sidebar_text()
        } else if enabled {
            sidebar_text_secondary()
        } else {
            sidebar_text_muted()
        };

        let mut item = div()
            .id(view.label())
            .relative()
            .h(px(44.0))
            .px(px(16.0))
            .flex()
            .items_center()
            .gap(px(12.0))
            .rounded(px(12.0))
            .text_size(px(14.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(fg)
            .when(active, |d| {
                d.bg(sidebar_active_bg()).child(
                    div()
                        .absolute()
                        .left(px(0.0))
                        .top(px(12.0))
                        .w(px(3.0))
                        .h(px(20.0))
                        .rounded_r(px(2.0))
                        .bg(sidebar_text()),
                )
            })
            .when(enabled && !active, |d| {
                d.cursor_pointer()
                    .hover(|style| style.bg(sidebar_hover_bg()))
            })
            .child(icon(view.icon(), 18.0, fg))
            .child(view.label());

        if let Some(badge) = badge {
            item = item.child(
                div()
                    .ml_auto()
                    .min_w(px(24.0))
                    .h(px(20.0))
                    .px(px(7.0))
                    .rounded(px(999.0))
                    .bg(sidebar_text())
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0x1c1c1e))
                    .child(badge),
            );
        }

        if enabled {
            item = item.on_click(cx.listener(move |this, _, _, cx| {
                this.set_view(view, cx);
            }));
        }

        item
    }
}

fn sidebar_header() -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .py(px(8.0))
        .child(
            div()
                .flex_none()
                .size(px(36.0))
                .rounded(px(10.0))
                .bg(rgba(0xffffff12))
                .border_1()
                .border_color(rgba(0xffffff3d))
                .shadow(vec![
                    gpui::BoxShadow::new(px(0.0), px(1.0), rgba(0x00000040).into())
                        .blur_radius(px(8.0)),
                ])
                .flex()
                .items_center()
                .justify_center()
                .child(icon(IconName::Logo, 24.0, sidebar_text())),
        )
        .child(
            div()
                .text_size(px(18.0))
                .font_weight(FontWeight::BOLD)
                .text_color(sidebar_text())
                .child("Connected"),
        )
}

fn local_device_card(theme: &Theme, discovery_active: bool) -> impl IntoElement {
    let hostname = crate::state::get_device_name_setting().unwrap_or_else(local_hostname);
    let ip = connected_core::client::get_local_ip()
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "No network".to_string());

    div()
        .flex()
        .items_center()
        .gap(px(12.0))
        .p(px(16.0))
        .rounded(px(theme.radius_lg))
        .bg(rgba(0xffffff0f))
        .border_1()
        .border_color(rgba(0xffffff14))
        .hover(|style| style.bg(rgba(0xffffff1a)))
        .child(
            div()
                .flex_none()
                .size(px(28.0))
                .rounded(px(8.0))
                .bg(rgba(0xffffff10))
                .border_1()
                .border_color(rgba(0xffffff2e))
                .flex()
                .items_center()
                .justify_center()
                .child(icon(local_device_icon(), 18.0, sidebar_text())),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .flex_1()
                .gap(px(1.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(sidebar_text())
                        .truncate()
                        .child(hostname),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_family(theme::mono_font())
                        .text_color(rgba(0xffffff80))
                        .truncate()
                        .child(ip),
                ),
        )
        .child(
            div()
                .flex_none()
                .size(px(10.0))
                .rounded_full()
                .bg(if discovery_active {
                    rgb(0x30d158)
                } else {
                    rgb(0x6e6e73)
                })
                .when(discovery_active, |d| {
                    d.shadow(vec![
                        gpui::BoxShadow::new(px(0.0), px(0.0), rgba(0x30d15880).into())
                            .blur_radius(px(10.0)),
                    ])
                }),
        )
}

fn device_name_label(name: String) -> impl IntoElement {
    div()
        .px(px(16.0))
        .py(px(8.0))
        .text_size(px(11.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(sidebar_text_muted())
        .truncate()
        .child(name.to_uppercase())
}

fn divider() -> impl IntoElement {
    div()
        .my(px(12.0))
        .mx(px(16.0))
        .h(px(1.0))
        .bg(sidebar_border())
}

fn local_device_icon() -> IconName {
    if cfg!(target_os = "windows") {
        IconName::Windows
    } else if cfg!(target_os = "macos") {
        IconName::Macos
    } else {
        IconName::Linux
    }
}

fn local_hostname() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_else(|| "This Device".to_string())
}
