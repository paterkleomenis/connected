use gpui::{
    AnyElement, Context, FontWeight, IntoElement, MouseButton, Window, div, prelude::*, px,
};

use crate::app::{App, Dialog};
use crate::components::controls::{ButtonVariant, button};
#[cfg(target_os = "linux")]
use crate::state;
use crate::theme::Theme;

impl App {
    pub(crate) fn render_dialog(
        &mut self,
        dialog: &Dialog,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let body: AnyElement = match dialog {
            Dialog::None => return div().into_any_element(),
            Dialog::RenameDevice => self.rename_dialog_body(theme, window, cx),
            Dialog::SwitchToServer => self.switch_to_server_dialog_body(theme, cx),
        };

        div()
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .size_full()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::hsla(0.0, 0.0, 0.0, 0.6))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.close_dialog(cx);
                }),
            )
            .child(
                div()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(body),
            )
            .into_any_element()
    }

    fn dialog_card(theme: &Theme, title: &'static str, subtitle: &'static str) -> gpui::Div {
        div()
            .w(px(460.0))
            .flex()
            .flex_col()
            .gap(px(16.0))
            .p(px(24.0))
            .rounded(px(theme.radius_2xl))
            .bg(theme.bg_secondary)
            .border_1()
            .border_color(theme.border)
            .shadow(vec![
                gpui::BoxShadow::new(px(0.0), px(12.0), theme.shadow_strong).blur_radius(px(40.0)),
            ])
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(theme.text_xl))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.text_primary)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(theme.text_sm))
                            .text_color(theme.text_secondary)
                            .child(subtitle),
                    ),
            )
    }

    fn rename_dialog_body(
        &mut self,
        theme: &Theme,
        _window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        Self::dialog_card(
            theme,
            "Rename device",
            "The name other Connected devices will see.",
        )
        .child(self.rename_input.clone())
        .child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(
                    button(theme, "rename-cancel", "Cancel", ButtonVariant::Ghost)
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                )
                .child(
                    button(theme, "rename-save", "Save", ButtonVariant::Primary)
                        .on_click(cx.listener(|this, _, _, cx| this.commit_rename(cx))),
                ),
        )
        .into_any_element()
    }

    fn switch_to_server_dialog_body(
        &mut self,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        Self::dialog_card(
            theme,
            "Switch to Server mode?",
            "Connected Desktop will close, desktop autostart will be disabled, and this computer will run the headless server and CLI.",
        )
        .child(
            div()
                .text_size(px(theme.text_sm))
                .line_height(px(20.0))
                .text_color(theme.text_secondary)
                .child(
                    "Desktop and Server keep separate identities, pairings, grants, and history. \
                     They never run at the same time. You can switch back later from Connected Desktop \
                     or with `connected mode desktop --launch`.",
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(
                    button(theme, "mode-switch-cancel", "Cancel", ButtonVariant::Ghost)
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                )
                .child(
                    button(
                        theme,
                        "mode-switch-confirm",
                        "Switch to Server mode",
                        ButtonVariant::Primary,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.dialog = Dialog::None;
                        #[cfg(target_os = "linux")]
                        match crate::mode_switch::begin_switch_to_server() {
                            Ok(()) => {
                                state::add_notification(
                                    "Mode",
                                    "Switching to Server mode… Connected Desktop will close.",
                                    "",
                                );
                            }
                            Err(error) => {
                                state::add_notification(
                                    "Mode Switch Failed",
                                    &format!(
                                        "{error} Details are written to {}.",
                                        crate::mode_switch::mode_switch_log_hint()
                                    ),
                                    "",
                                );
                            }
                        }
                        cx.notify();
                    })),
                ),
        )
        .into_any_element()
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn render_firewall_prompt(
        &mut self,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        if !crate::windows_firewall::prompt_pending() {
            return div().into_any_element();
        }

        let card = Self::dialog_card(
            theme,
            "Allow Connected through Windows Firewall",
            "Connected needs to add Windows Firewall rules so phones and other devices can \
             find this PC and transfer files over your local network.",
        )
        .child(
            div()
                .text_size(px(theme.text_sm))
                .text_color(theme.text_secondary)
                .child(
                    "Windows will ask for administrator permission (UAC); Connected itself \
                     keeps running without administrator rights.",
                ),
        )
        .child(
            div()
                .text_size(px(theme.text_sm))
                .text_color(theme.text_tertiary)
                .child("If you skip this, devices may not be able to connect."),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(
                    button(theme, "firewall-decline", "Not now", ButtonVariant::Ghost).on_click(
                        cx.listener(|_, _, _, cx| {
                            crate::windows_firewall::decline_rules();
                            cx.notify();
                        }),
                    ),
                )
                .child(
                    button(
                        theme,
                        "firewall-continue",
                        "Continue",
                        ButtonVariant::Primary,
                    )
                    .on_click(cx.listener(|_, _, _, cx| {
                        crate::windows_firewall::install_rules();
                        cx.notify();
                    })),
                ),
        );

        div()
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .size_full()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::hsla(0.0, 0.0, 0.0, 0.6))
            .child(
                div()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(card),
            )
            .into_any_element()
    }
}
