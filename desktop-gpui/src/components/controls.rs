use gpui::{AnyElement, ElementId, FontWeight, IntoElement, Rgba, Stateful, div, prelude::*, px};

use crate::components::icon::{IconName, icon};
use crate::theme::Theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonVariant {
    Primary,
    Secondary,
    Ghost,
    Danger,
}

pub fn button(
    theme: &Theme,
    id: impl Into<ElementId>,
    label: impl Into<gpui::SharedString>,
    variant: ButtonVariant,
) -> Stateful<gpui::Div> {
    let label = label.into();

    let (background, foreground, border): (gpui::Hsla, gpui::Hsla, gpui::Hsla) = match variant {
        ButtonVariant::Primary => (
            theme.accent.into(),
            theme.bg_primary.into(),
            theme.accent.into(),
        ),
        ButtonVariant::Secondary => (
            theme.bg_tertiary.into(),
            theme.text_primary.into(),
            theme.border,
        ),
        ButtonVariant::Ghost => (
            gpui::transparent_black(),
            theme.text_secondary.into(),
            theme.border_light,
        ),
        ButtonVariant::Danger => (
            theme.error_light,
            theme.error.into(),
            theme.error.opacity(0.35).into(),
        ),
    };

    div()
        .id(id)
        .h(px(40.0))
        .px(px(20.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(12.0))
        .bg(background)
        .border_1()
        .border_color(border)
        .text_size(px(theme.text_sm))
        .font_weight(
            if matches!(variant, ButtonVariant::Primary | ButtonVariant::Danger) {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            },
        )
        .text_color(foreground)
        .cursor_pointer()
        .hover(|style| style.opacity(0.85))
        .active(|style| style.opacity(0.7))
        .child(label)
}

pub fn icon_button(
    theme: &Theme,
    id: impl Into<ElementId>,
    name: IconName,
    label: &'static str,
) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(30.0))
        .px(px(9.0))
        .flex()
        .items_center()
        .gap(px(6.0))
        .rounded(px(8.0))
        .bg(theme.bg_tertiary)
        .text_size(px(12.0))
        .text_color(theme.text_secondary)
        .cursor_pointer()
        .hover(|style| style.bg(theme.bg_hover).text_color(theme.text_primary))
        .active(|style| style.opacity(0.75))
        .child(icon(name, 14.0, theme.text_secondary))
        .child(label)
}

pub fn round_icon_button(
    theme: &Theme,
    id: impl Into<ElementId>,
    name: IconName,
) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .size(px(32.0))
        .rounded(px(999.0))
        .bg(theme.bg_tertiary)
        .cursor_pointer()
        .hover(|style| style.bg(theme.bg_hover))
        .active(|style| style.opacity(0.75))
        .child(icon(name, 14.0, theme.text_secondary))
}

pub fn toggle(theme: &Theme, id: impl Into<ElementId>, on: bool) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .w(px(48.0))
        .h(px(28.0))
        .p(px(3.0))
        .rounded(px(999.0))
        .bg(if on { theme.success } else { theme.bg_hover })
        .cursor_pointer()
        .when(on, |d| d.justify_end())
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
}

pub fn progress_bar(theme: &Theme, percent: f32) -> impl IntoElement {
    let percent = if percent.is_finite() {
        percent.clamp(0.0, 100.0)
    } else {
        0.0
    };
    div()
        .w_full()
        .h(px(6.0))
        .rounded(px(999.0))
        .bg(theme.bg_hover)
        .child(
            div()
                .h(px(6.0))
                .rounded(px(999.0))
                .bg(theme.accent)
                .w(gpui::relative(percent / 100.0)),
        )
}

pub fn chip(theme: &Theme, label: impl Into<gpui::SharedString>) -> impl IntoElement {
    div()
        .h(px(26.0))
        .px(px(10.0))
        .flex()
        .items_center()
        .rounded(px(999.0))
        .bg(theme.bg_tertiary)
        .text_size(px(theme.text_xs))
        .text_color(theme.text_secondary)
        .child(label.into())
}

pub fn section_label(theme: &Theme, label: &'static str) -> impl IntoElement {
    div()
        .text_size(px(theme.text_xs))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.text_tertiary)
        .child(label.to_uppercase())
}

pub fn empty_state(
    theme: &Theme,
    name: IconName,
    title: impl Into<gpui::SharedString>,
    hint: impl Into<gpui::SharedString>,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .child(icon(name, 40.0, theme.text_tertiary))
        .child(
            div()
                .text_size(px(theme.text_lg))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_primary)
                .child(title.into()),
        )
        .child(
            div()
                .text_size(px(theme.text_sm))
                .text_color(theme.text_tertiary)
                .child(hint.into()),
        )
}

pub fn card(theme: &Theme) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .rounded(px(theme.radius_xl))
        .bg(theme.bg_card)
        .border_1()
        .border_color(theme.border)
        .shadow(theme.card_shadow())
}

pub fn status_dot(color: Rgba) -> AnyElement {
    div()
        .flex_none()
        .size(px(8.0))
        .rounded_full()
        .bg(color)
        .into_any_element()
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} {}", value as u64, UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

pub fn format_timestamp_ms(timestamp_ms: u64) -> String {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let diff_secs = now.saturating_sub(timestamp_ms) / 1000;

    if diff_secs < 60 {
        "Just now".to_string()
    } else if diff_secs < 3600 {
        format!("{}m ago", diff_secs / 60)
    } else if diff_secs < 86_400 {
        format!("{}h ago", diff_secs / 3600)
    } else if diff_secs < 604_800 {
        format!("{}d ago", diff_secs / 86_400)
    } else {
        let secs = timestamp_ms / 1000;
        let Some(datetime) = UNIX_EPOCH.checked_add(Duration::from_secs(secs)) else {
            return "Unknown".to_string();
        };
        let Ok(duration) = datetime.duration_since(UNIX_EPOCH) else {
            return "Unknown".to_string();
        };
        let days = duration.as_secs() / 86_400;
        let z = days as i64 + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = (z - era * 146_097) as u64;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe as i64 + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let years = if m <= 2 { y + 1 } else { y };
        format!("{}/{}/{}", m, d, years % 100)
    }
}
