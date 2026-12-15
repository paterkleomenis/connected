use gpui::{
    FontWeight, IntoElement, MouseButton, Rgba, Window, WindowControlArea, div, prelude::*, px,
    rgb, rgba,
};

use crate::app::App;
#[cfg(not(target_os = "macos"))]
use crate::components::controls::{ButtonIcon, ButtonStyle, ButtonVariant, button};
use crate::components::icon::{IconName, icon};
use crate::theme::Theme;

impl App {
    pub(crate) fn render_titlebar(
        &mut self,
        theme: &Theme,
        window: &mut Window,
    ) -> impl IntoElement {
        titlebar(theme, window.is_maximized())
    }
}

fn titlebar_text() -> Rgba {
    rgb(0xf5f5f7)
}

#[cfg(not(target_os = "macos"))]
fn titlebar_muted() -> Rgba {
    rgba(0xffffffa8)
}

#[cfg(not(target_os = "macos"))]
fn titlebar_hover() -> Rgba {
    rgba(0xffffff1f)
}

fn titlebar_border() -> Rgba {
    rgba(0xffffff14)
}

pub fn titlebar(theme: &Theme, is_maximized: bool) -> impl IntoElement {
    #[allow(unused_mut)]
    let mut bar = div()
        .flex_none()
        .flex()
        .items_center()
        .h(px(32.0))
        .w_full()
        .bg(theme.bg_sidebar_solid)
        .border_b_1()
        .border_color(titlebar_border())
        .child(
            div()
                .id("titlebar-drag")
                .flex()
                .flex_1()
                .items_center()
                .gap(px(8.0))
                .h_full()
                .px(px(12.0))
                .when(cfg!(target_os = "macos"), |d| d.pl(px(78.0)))
                .window_control_area(WindowControlArea::Drag)
                .when(!cfg!(target_os = "windows"), |d| {
                    d.on_mouse_down(MouseButton::Left, |event, window, _| {
                        if event.click_count == 2 {
                            window.zoom_window();
                            window.refresh();
                        } else {
                            window.start_window_move();
                        }
                    })
                })
                .child(icon(IconName::Logo, 16.0, titlebar_text()))
                .child(
                    div()
                        .text_size(px(theme.text_sm))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(titlebar_text())
                        .child("Connected"),
                ),
        );

    #[cfg(not(target_os = "macos"))]
    {
        let control_style = ButtonStyle::new(theme, ButtonVariant::Ghost)
            .width(36.0)
            .height(32.0)
            .padding_x(0.0)
            .gap(0.0)
            .radius(0.0)
            .background(gpui::transparent_black())
            .foreground(titlebar_muted())
            .no_border()
            .icon_size(11.0)
            .no_active();
        bar = bar.child(
            div()
                .flex()
                .items_center()
                .h_full()
                .child(
                    button(
                        theme,
                        "win-min",
                        "",
                        control_style
                            .hover_background(titlebar_hover())
                            .icon(ButtonIcon::Svg(MINIMIZE_SVG)),
                    )
                    .on_click(|_, window, _| window.minimize_window()),
                )
                .child(
                    button(
                        theme,
                        "win-max",
                        "",
                        control_style
                            .hover_background(titlebar_hover())
                            .icon(ButtonIcon::Svg(if is_maximized {
                                RESTORE_SVG
                            } else {
                                MAXIMIZE_SVG
                            })),
                    )
                    .on_click(|_, window, _| {
                        window.zoom_window();
                        window.refresh();
                    }),
                )
                .child(
                    button(
                        theme,
                        "win-close",
                        "",
                        control_style
                            .hover_background(theme.error)
                            .icon(ButtonIcon::Svg(CLOSE_SVG)),
                    )
                    .on_click(|_, window, _| {
                        crate::tray::close_window(window);
                    }),
                ),
        );
    }

    #[cfg(target_os = "macos")]
    let _ = is_maximized;

    bar
}

#[cfg(not(target_os = "macos"))]
const MINIMIZE_SVG: &[u8] = include_bytes!("../../assets/window/minimize.svg");
#[cfg(not(target_os = "macos"))]
const MAXIMIZE_SVG: &[u8] = include_bytes!("../../assets/window/maximize.svg");
#[cfg(not(target_os = "macos"))]
const RESTORE_SVG: &[u8] = include_bytes!("../../assets/window/restore.svg");
#[cfg(not(target_os = "macos"))]
const CLOSE_SVG: &[u8] = include_bytes!("../../assets/window/close.svg");
