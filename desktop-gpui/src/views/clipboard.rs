use gpui::{
    AnyElement, Context, Entity, FontWeight, Hsla, IntoElement, Stateful, div, prelude::*, px,
};

use crate::app::App;
use crate::components::icon::{IconName, icon};
use crate::components::input::TextInput;
use crate::controller::AppAction;
use crate::state;
use crate::theme::Theme;

impl App {
    pub(crate) fn render_clipboard(
        &mut self,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> impl IntoElement {
        let sync_enabled = state::get_clipboard_sync_enabled();
        let device = self.selected_device_info().cloned();
        let device_name = device
            .as_ref()
            .map(|device| device.name.clone())
            .unwrap_or_else(|| "this device".to_string());
        let endpoint = self.selected_endpoint();
        let can_send = endpoint.is_some();
        let area_input = self.clipboard_area_input.clone();

        div()
            .flex()
            .flex_col()
            .size_full()
            .gap(px(16.0))
            .p(px(20.0))
            .child(sync_bar(theme, sync_enabled, cx))
            .child(manual_clipboard(
                theme,
                &device_name,
                endpoint,
                can_send,
                area_input,
                cx,
            ))
    }
}

fn sync_bar(theme: &Theme, enabled: bool, cx: &mut Context<'_, App>) -> AnyElement {
    let border: Hsla = if enabled {
        theme.accent.into()
    } else {
        theme.border
    };
    div()
        .flex()
        .items_center()
        .gap(px(16.0))
        .p(px(20.0))
        .rounded(px(theme.radius_xl))
        .border_1()
        .border_color(border)
        .bg(if enabled {
            gpui::linear_gradient(
                135.0,
                gpui::linear_color_stop(gpui::rgba(0x007aff14), 0.0),
                gpui::linear_color_stop(gpui::rgba(0x5856d614), 1.0),
            )
        } else {
            theme.bg_card.into()
        })
        .child(
            div()
                .flex_none()
                .when(!enabled, |d| d.opacity(0.3))
                .child(icon(
                    if enabled {
                        IconName::Sync
                    } else {
                        IconName::NavClipboard
                    },
                    40.0,
                    if enabled {
                        theme.accent
                    } else {
                        theme.text_tertiary
                    },
                )),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(theme.text_md))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if enabled {
                            theme.text_primary
                        } else {
                            theme.text_tertiary
                        })
                        .child("Universal Clipboard"),
                )
                .child(
                    div()
                        .text_size(px(theme.text_sm))
                        .text_color(theme.text_tertiary)
                        .child("Sync with all trusted devices"),
                ),
        )
        .child(
            div()
                .id("clipboard-sync-toggle")
                .flex()
                .items_center()
                .w(px(48.0))
                .h(px(28.0))
                .p(px(3.0))
                .rounded(px(999.0))
                .bg(if enabled {
                    theme.success
                } else if theme.glass {
                    gpui::rgba(0x00000070)
                } else {
                    theme.bg_hover
                })
                .cursor_pointer()
                .when(enabled, |d| d.justify_end())
                .child(
                    div()
                        .size(px(22.0))
                        .rounded(px(999.0))
                        .bg(gpui::white())
                        .shadow(vec![
                            gpui::BoxShadow::new(px(0.0), px(1.0), gpui::hsla(0.0, 0.0, 0.0, 0.25))
                                .blur_radius(px(2.0)),
                        ]),
                )
                .on_click(cx.listener(|_this, _, _, cx| {
                    let next = !state::get_clipboard_sync_enabled();
                    state::set_clipboard_sync_enabled(next);
                    state::send_action(AppAction::SetClipboardSync(next));
                    cx.notify();
                })),
        )
        .into_any_element()
}

fn manual_clipboard(
    theme: &Theme,
    device_name: &str,
    endpoint: Option<(String, u16)>,
    can_send: bool,
    area_input: Entity<TextInput>,
    cx: &mut Context<'_, App>,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .gap(px(16.0))
        .p(px(20.0))
        .rounded(px(theme.radius_xl))
        .bg(theme.bg_card)
        .border_1()
        .border_color(theme.border)
        .child(
            div()
                .text_size(px(theme.text_lg))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_primary)
                .child(format!("Send to {device_name}")),
        )
        .child(div().flex().flex_1().min_h_0().child(area_input))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(16.0))
                .child(
                    secondary_button(
                        theme,
                        "clipboard-paste",
                        IconName::Paste,
                        "Paste from Clipboard",
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        let Some(text) = App::read_clipboard_text(cx) else {
                            return;
                        };
                        this.clipboard_area_input
                            .update(cx, |input, cx| input.set_content(text, window, cx));
                        cx.notify();
                    })),
                )
                .child(
                    primary_button(theme, "clipboard-send", IconName::Send, "Send")
                        .when(!can_send, |d| d.opacity(0.5))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let Some((ip, port)) = endpoint.clone() else {
                                return;
                            };
                            let text = this.clipboard_area_input.read(cx).content().to_string();
                            if text.is_empty() {
                                return;
                            }
                            state::send_action(AppAction::SendClipboard { ip, port, text });
                            cx.notify();
                        })),
                ),
        )
        .into_any_element()
}

fn secondary_button(
    theme: &Theme,
    id: &'static str,
    icon_name: IconName,
    label: &'static str,
) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(40.0))
        .px(px(20.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .rounded(px(12.0))
        .bg(theme.bg_tertiary)
        .border_1()
        .border_color(theme.border)
        .text_size(px(theme.text_sm))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.text_primary)
        .cursor_pointer()
        .hover(|style| style.bg(theme.bg_hover))
        .child(icon(icon_name, 14.0, theme.text_primary))
        .child(label)
}

fn primary_button(
    theme: &Theme,
    id: &'static str,
    icon_name: IconName,
    label: &'static str,
) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(40.0))
        .px(px(20.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .rounded(px(12.0))
        .bg(theme.accent)
        .text_size(px(theme.text_sm))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.bg_primary)
        .cursor_pointer()
        .hover(|style| style.opacity(0.85))
        .child(icon(icon_name, 14.0, theme.bg_primary))
        .child(label)
}
