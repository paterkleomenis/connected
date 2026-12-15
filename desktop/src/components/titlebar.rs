use gpui::{
    FontWeight, IntoElement, MouseButton, Rgba, Window, WindowControlArea, div, prelude::*, px,
    rgb, rgba,
};

use crate::app::App;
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
        bar = bar.child(
            div()
                .flex()
                .items_center()
                .h_full()
                .child(control_button(
                    "win-min",
                    titlebar_hover(),
                    window_glyph(MINIMIZE_SVG, theme),
                    |window| window.minimize_window(),
                ))
                .child(control_button(
                    "win-max",
                    titlebar_hover(),
                    if is_maximized {
                        restore_glyph(theme)
                    } else {
                        maximize_glyph(theme)
                    },
                    |window| {
                        window.zoom_window();
                        window.refresh();
                    },
                ))
                .child(control_button(
                    "win-close",
                    theme.error,
                    window_glyph(CLOSE_SVG, theme),
                    |window| {
                        crate::tray::close_window(window);
                    },
                )),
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

#[cfg(not(target_os = "macos"))]
fn window_glyph(data: &'static [u8], _theme: &Theme) -> gpui::AnyElement {
    gpui::svg()
        .data(data)
        .size(px(11.0))
        .text_color(titlebar_muted())
        .into_any_element()
}

#[cfg(not(target_os = "macos"))]
fn maximize_glyph(theme: &Theme) -> gpui::AnyElement {
    window_glyph(MAXIMIZE_SVG, theme)
}

#[cfg(not(target_os = "macos"))]
fn restore_glyph(theme: &Theme) -> gpui::AnyElement {
    window_glyph(RESTORE_SVG, theme)
}

#[cfg(not(target_os = "macos"))]
fn control_button(
    id: &'static str,
    hover_bg: Rgba,
    content: impl IntoElement,
    on_click: impl Fn(&mut Window) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .w(px(36.0))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |style| style.bg(hover_bg))
        .child(content)
        .on_click(move |_, window, _| on_click(window))
}
