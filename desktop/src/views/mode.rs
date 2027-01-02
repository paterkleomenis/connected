use gpui::{Context, Div, FontWeight, IntoElement, Window, div, prelude::*, px};

use crate::app::App;
use crate::components::controls::{ButtonVariant, button};
use crate::components::icon::{IconName, icon};
use crate::theme::{self, Theme};

impl App {
    pub(crate) fn render_mode_screen(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        blocked_reason: Option<&str>,
    ) -> Div {
        let titlebar = (!cfg!(target_os = "macos")
            || (!window.is_fullscreen() && !window.is_simple_fullscreen()))
        .then(|| self.render_titlebar(theme, window).into_any_element());

        let title = if blocked_reason.is_some() {
            "Connected Server is already running"
        } else {
            "Connected is in Server mode"
        };
        let subtitle = if blocked_reason.is_some() {
            "Connected Desktop cannot start while the headless server holds this computer's Connected node."
        } else {
            "This computer is set up as a headless Connected server. Desktop and Server keep separate identities, pairings, and history, and never run at the same time."
        };

        let command_lines = [
            "connected setup",
            "connected pair",
            "connected status",
            "connected logs",
        ];

        let mut card = div()
            .flex()
            .flex_col()
            .gap(px(18.0))
            .w_full()
            .max_w(px(620.0))
            .p(px(32.0))
            .rounded(px(theme.radius_2xl))
            .bg(theme.bg_card)
            .border_1()
            .border_color(theme.border)
            .shadow(vec![
                gpui::BoxShadow::new(px(0.0), px(12.0), theme.shadow_strong).blur_radius(px(40.0)),
            ])
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .child(icon(IconName::Logo, 28.0, theme.accent))
                    .child(
                        div()
                            .text_size(px(theme.text_xl))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.text_primary)
                            .child(title),
                    ),
            )
            .child(
                div()
                    .text_size(px(theme.text_md))
                    .line_height(px(22.0))
                    .text_color(theme.text_secondary)
                    .child(subtitle),
            );

        if let Some(reason) = blocked_reason {
            card = card.child(
                div()
                    .p(px(12.0))
                    .rounded(px(theme.radius_sm))
                    .bg(theme.bg_tertiary)
                    .text_size(px(theme.text_sm))
                    .text_color(theme.text_secondary)
                    .child(reason.to_string()),
            );
        }

        card = card.child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .p(px(16.0))
                .rounded(px(theme.radius_lg))
                .bg(theme.bg_tertiary)
                .child(
                    div()
                        .text_size(px(theme.text_sm))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary)
                        .child("Use Connected from a terminal:"),
                )
                .children(command_lines.into_iter().map(|line| {
                    div()
                        .font_family(theme::mono_font())
                        .text_size(px(theme.text_sm))
                        .text_color(theme.text_secondary)
                        .child(line)
                })),
        );

        if let Some(error) = &self.mode_error {
            card = card.child(
                div()
                    .text_size(px(theme.text_sm))
                    .text_color(theme.error)
                    .child(error.clone()),
            );
        }

        let can_switch = crate::mode_switch::supported();
        card = card.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(16.0))
                .child(
                    div()
                        .text_size(px(theme.text_xs))
                        .line_height(px(17.0))
                        .text_color(theme.text_tertiary)
                        .child(if can_switch {
                            "Switching to Desktop stops the server service, starts the graphical app, and keeps both modes' pairings separate."
                        } else {
                            "Mode switching requires the full Connected Linux package (Desktop + Server & CLI)."
                        }),
                )
                .when(can_switch, |d| {
                    d.child(
                        button(
                            theme,
                            "mode-switch-desktop",
                            "Switch to Desktop mode",
                            ButtonVariant::Primary,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            match crate::mode_switch::begin_switch_to_desktop() {
                                Ok(()) => {
                                    this.mode_error = Some(
                                        "Switching to Desktop mode… Connected will reopen."
                                            .to_string(),
                                    );
                                }
                                Err(error) => {
                                    this.mode_error = Some(format!(
                                        "{error} Details are written to {}.",
                                        crate::mode_switch::mode_switch_log_hint()
                                    ));
                                }
                            }
                            cx.notify();
                        })),
                    )
                }),
        );

        let mut frame = div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.app_bg)
            .font_family(theme::ui_font())
            .text_color(theme.text_primary);
        if let Some(titlebar) = titlebar {
            frame = frame.child(titlebar);
        }
        frame.child(
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .p(px(32.0))
                .child(card),
        )
    }
}
