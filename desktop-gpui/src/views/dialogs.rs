use gpui::{
    AnyElement, Context, FontWeight, IntoElement, MouseButton, Window, div, prelude::*, px,
};

use crate::app::{App, Dialog};
use crate::components::controls::{ButtonVariant, button};
use crate::components::icon::{IconName, icon};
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
            Dialog::SendFiles { device_id } => self.send_files_dialog_body(device_id, theme, cx),
            Dialog::SendClipboard { device_id } => {
                self.send_clipboard_dialog_body(device_id, theme, window, cx)
            }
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

    fn send_files_dialog_body(
        &mut self,
        device_id: &str,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let name = self
            .devices
            .iter()
            .find(|device| device.id == device_id)
            .map(|device| device.name.clone())
            .unwrap_or_else(|| "Unknown Device".to_string());
        let is_folder = self.send_dialog_folder;
        let paths = self.send_dialog_paths.clone();
        let has_files = !paths.is_empty();
        let title = if is_folder {
            "Send Folder"
        } else {
            "Send Files"
        };
        let button_text = if !has_files {
            if is_folder {
                "Select Folder".to_string()
            } else {
                "Select Files".to_string()
            }
        } else if is_folder {
            "Send Folder".to_string()
        } else if paths.len() > 1 {
            format!("Send {} Files", paths.len())
        } else {
            "Send File".to_string()
        };

        let send_id = device_id.to_string();

        // Show a file list only once something is selected. The empty dashed
        // "drop here" placeholder duplicated the Select button (external drag
        // and drop is not wired yet), so it was removed.
        let content: Option<AnyElement> = if has_files {
            let shown: Vec<String> = if paths.len() > 3 {
                vec![
                    paths[0].clone(),
                    paths[1].clone(),
                    format!("... and {} more", paths.len() - 2),
                ]
            } else {
                paths.clone()
            };
            Some(
                div()
                    .id("send-selection")
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(16.0))
                    .rounded(px(theme.radius_xl))
                    .bg(theme.bg_tertiary)
                    .border_1()
                    .border_color(theme.border)
                    .cursor_pointer()
                    .hover(|style| style.border_color(theme.accent))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.browse_send_files(is_folder, cx);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(icon(IconName::Check, 16.0, theme.success))
                            .child(
                                div()
                                    .text_size(px(theme.text_sm))
                                    .text_color(theme.text_secondary)
                                    .child(if paths.len() == 1 {
                                        "1 item selected".to_string()
                                    } else {
                                        format!("{} items selected", paths.len())
                                    }),
                            ),
                    )
                    .child(div().flex().flex_col().w_full().gap(px(6.0)).children(
                        shown.into_iter().map(|path| {
                            div()
                                .w_full()
                                .px(px(12.0))
                                .py(px(10.0))
                                .rounded(px(theme.radius_md))
                                .bg(theme.bg_secondary)
                                .font_family(crate::theme::mono_font())
                                .text_size(px(theme.text_sm))
                                .text_color(theme.text_primary)
                                .truncate()
                                .child(path)
                        }),
                    ))
                    .child(
                        div()
                            .id("send-clear")
                            .mt(px(4.0))
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_size(px(theme.text_xs))
                            .text_color(theme.text_secondary)
                            .cursor_pointer()
                            .hover(|style| style.text_color(theme.error))
                            .child(icon(IconName::Close, 12.0, theme.text_secondary))
                            .child("Remove All")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.send_dialog_paths.clear();
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            )
        } else {
            None
        };

        let mut send_button = div()
            .id("send-confirm")
            .h(px(40.0))
            .px(px(20.0))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .rounded(px(theme.radius_md))
            .bg(if has_files {
                theme.accent
            } else {
                theme.bg_tertiary
            })
            .border_1()
            .border_color(if has_files {
                theme.accent.into()
            } else {
                theme.border
            })
            .text_size(px(theme.text_sm))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(if has_files {
                theme.bg_primary
            } else {
                theme.text_secondary
            });
        if has_files {
            send_button = send_button
                .cursor_pointer()
                .hover(|style| style.opacity(0.9))
                .child(icon(IconName::Send, 14.0, theme.bg_primary))
                .child(button_text)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.confirm_send_files(send_id.clone(), cx);
                }));
        } else {
            send_button = send_button
                .cursor_pointer()
                .hover(|style| style.bg(theme.bg_hover).border_color(theme.accent))
                .child(button_text)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.browse_send_files(is_folder, cx);
                    cx.notify();
                }));
        }

        div()
            .w(gpui::relative(0.9))
            .max_w(px(440.0))
            .flex()
            .flex_col()
            .rounded(px(theme.radius_2xl))
            .bg(theme.bg_secondary)
            .border_1()
            .border_color(theme.border)
            .overflow_hidden()
            .shadow(vec![
                gpui::BoxShadow::new(px(0.0), px(12.0), theme.shadow_strong).blur_radius(px(40.0)),
            ])
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .px(px(20.0))
                    .py(px(20.0))
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(icon(IconName::Send, 18.0, theme.accent))
                            .child(
                                div()
                                    .text_size(px(theme.text_lg))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.text_primary)
                                    .child(title),
                            ),
                    )
                    .child(
                        div()
                            .id("send-close")
                            .size(px(32.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(theme.bg_tertiary)
                            .cursor_pointer()
                            .hover(|style| style.bg(theme.error))
                            .child(icon(IconName::Close, 16.0, theme.text_secondary))
                            .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .p(px(20.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .mb(px(20.0))
                            .text_size(px(theme.text_sm))
                            .text_color(theme.text_secondary)
                            .child("Send to:")
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.text_primary)
                                    .child(name),
                            ),
                    )
                    .when_some(content, |d, content| d.child(content))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(12.0))
                            .mt(px(20.0))
                            .child(
                                button(theme, "send-cancel", "Cancel", ButtonVariant::Secondary)
                                    .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                            )
                            .child(send_button),
                    ),
            )
            .into_any_element()
    }

    fn send_clipboard_dialog_body(
        &mut self,
        device_id: &str,
        theme: &Theme,
        _window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let send_id = device_id.to_string();

        Self::dialog_card(
            theme,
            "Send clipboard",
            "The text is sent directly to the selected device.",
        )
        .child(self.clipboard_input.clone())
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    button(
                        theme,
                        "clipboard-current",
                        "Use current clipboard",
                        ButtonVariant::Secondary,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        let current = crate::utils::get_system_clipboard();
                        this.clipboard_input
                            .update(cx, |input, cx| input.set_content(current, window, cx));
                        cx.notify();
                    })),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            button(theme, "clipboard-cancel", "Cancel", ButtonVariant::Ghost)
                                .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                        )
                        .child(
                            button(theme, "clipboard-send", "Send", ButtonVariant::Primary)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let text = this.clipboard_input.read(cx).content().to_string();
                                    if !text.is_empty() {
                                        this.send_clipboard_text(&send_id, text, cx);
                                    }
                                    this.close_dialog(cx);
                                })),
                        ),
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
