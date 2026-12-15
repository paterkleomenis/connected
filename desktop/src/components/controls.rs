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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonIcon {
    Named(IconName),
    #[cfg(not(target_os = "macos"))]
    Svg(&'static [u8]),
}

impl From<IconName> for ButtonIcon {
    fn from(name: IconName) -> Self {
        Self::Named(name)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ButtonStyle {
    pub background: gpui::Hsla,
    pub foreground: gpui::Hsla,
    pub border: Option<gpui::Hsla>,
    pub hover_background: Option<gpui::Hsla>,
    pub hover_opacity: Option<f32>,
    pub active_opacity: Option<f32>,
    pub width: Option<f32>,
    pub height: f32,
    pub padding_x: f32,
    pub radius: f32,
    pub font_size: f32,
    pub font_weight: FontWeight,
    pub icon: Option<ButtonIcon>,
    pub icon_color: Option<gpui::Hsla>,
    pub icon_size: f32,
    pub gap: f32,
    pub cursor_pointer: bool,
}

impl ButtonStyle {
    pub fn new(theme: &Theme, variant: ButtonVariant) -> Self {
        let (background, foreground, border, font_weight) = match variant {
            ButtonVariant::Primary => (
                theme.accent.into(),
                theme.bg_primary.into(),
                Some(theme.accent.into()),
                FontWeight::SEMIBOLD,
            ),
            ButtonVariant::Secondary => (
                theme.bg_tertiary.into(),
                theme.text_primary.into(),
                Some(theme.border),
                FontWeight::MEDIUM,
            ),
            ButtonVariant::Ghost => (
                gpui::transparent_black(),
                theme.text_secondary.into(),
                Some(theme.border_light),
                FontWeight::MEDIUM,
            ),
            ButtonVariant::Danger => (
                theme.error_light,
                theme.error.into(),
                Some(theme.error.opacity(0.35).into()),
                FontWeight::SEMIBOLD,
            ),
        };
        Self {
            background,
            foreground,
            border,
            hover_background: None,
            hover_opacity: Some(0.85),
            active_opacity: Some(0.7),
            width: None,
            height: 40.0,
            padding_x: 20.0,
            radius: 12.0,
            font_size: theme.text_sm,
            font_weight,
            icon: None,
            icon_color: None,
            icon_size: 16.0,
            gap: 8.0,
            cursor_pointer: true,
        }
    }

    pub fn primary_action(theme: &Theme) -> Self {
        Self::new(theme, ButtonVariant::Primary)
            .height(30.0)
            .padding_x(14.0)
            .radius(8.0)
            .no_border()
            .font_size(theme.text_xs)
            .font_weight(FontWeight::MEDIUM)
            .no_active()
    }

    pub fn danger_action(theme: &Theme) -> Self {
        Self::new(theme, ButtonVariant::Danger)
            .height(30.0)
            .padding_x(14.0)
            .radius(8.0)
            .border(theme.error.opacity(0.4))
            .font_size(theme.text_xs)
            .font_weight(FontWeight::MEDIUM)
            .hover_background(theme.error.opacity(0.28))
            .no_active()
    }

    pub fn secondary_icon(theme: &Theme) -> Self {
        Self::new(theme, ButtonVariant::Secondary)
            .width(32.0)
            .height(32.0)
            .padding_x(0.0)
            .gap(0.0)
            .radius(8.0)
            .background(theme.bg_tertiary)
            .foreground(theme.text_secondary)
            .icon_size(14.0)
            .hover_background(theme.bg_hover)
            .no_active()
    }

    pub fn tertiary_action(theme: &Theme) -> Self {
        Self::new(theme, ButtonVariant::Secondary)
            .height(36.0)
            .padding_x(14.0)
            .gap(8.0)
            .radius(theme.radius_md)
            .background(theme.bg_tertiary)
            .foreground(theme.text_primary)
            .font_size(theme.text_sm)
            .font_weight(FontWeight::MEDIUM)
            .no_border()
            .icon_size(14.0)
            .hover_background(theme.accent_light)
            .active_opacity(0.85)
    }

    pub fn secondary_flat(theme: &Theme) -> Self {
        Self::new(theme, ButtonVariant::Secondary)
            .height(32.0)
            .padding_x(14.0)
            .radius(8.0)
            .background(theme.bg_tertiary)
            .foreground(theme.text_primary)
            .font_size(theme.text_sm)
            .font_weight(FontWeight::NORMAL)
            .no_border()
            .no_hover()
            .no_active()
    }

    pub fn secondary_small(theme: &Theme) -> Self {
        Self::new(theme, ButtonVariant::Secondary)
            .height(26.0)
            .padding_x(10.0)
            .radius(7.0)
            .background(theme.bg_tertiary)
            .foreground(theme.text_secondary)
            .font_size(theme.text_xs)
            .font_weight(FontWeight::NORMAL)
            .hover_background(theme.bg_hover)
            .no_active()
    }

    pub fn background(mut self, color: impl Into<gpui::Hsla>) -> Self {
        self.background = color.into();
        self
    }

    pub fn foreground(mut self, color: impl Into<gpui::Hsla>) -> Self {
        self.foreground = color.into();
        self
    }

    pub fn border(mut self, color: impl Into<gpui::Hsla>) -> Self {
        self.border = Some(color.into());
        self
    }

    pub fn no_border(mut self) -> Self {
        self.border = None;
        self
    }

    pub fn hover_background(mut self, color: impl Into<gpui::Hsla>) -> Self {
        self.hover_background = Some(color.into());
        self
    }

    pub fn hover_opacity(mut self, opacity: f32) -> Self {
        self.hover_background = None;
        self.hover_opacity = Some(opacity);
        self
    }

    pub fn no_hover(mut self) -> Self {
        self.hover_background = None;
        self.hover_opacity = None;
        self
    }

    pub fn active_opacity(mut self, opacity: f32) -> Self {
        self.active_opacity = Some(opacity);
        self
    }

    pub fn no_active(mut self) -> Self {
        self.active_opacity = None;
        self
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    pub fn height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }

    pub fn padding_x(mut self, padding_x: f32) -> Self {
        self.padding_x = padding_x;
        self
    }

    pub fn radius(mut self, radius: f32) -> Self {
        self.radius = radius;
        self
    }

    pub fn font_size(mut self, font_size: f32) -> Self {
        self.font_size = font_size;
        self
    }

    pub fn font_weight(mut self, font_weight: FontWeight) -> Self {
        self.font_weight = font_weight;
        self
    }

    pub fn icon(mut self, icon: impl Into<ButtonIcon>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    pub fn icon_color(mut self, color: impl Into<gpui::Hsla>) -> Self {
        self.icon_color = Some(color.into());
        self
    }

    pub fn icon_size(mut self, icon_size: f32) -> Self {
        self.icon_size = icon_size;
        self
    }

    pub fn gap(mut self, gap: f32) -> Self {
        self.gap = gap;
        self
    }

    pub fn cursor_pointer(mut self, cursor_pointer: bool) -> Self {
        self.cursor_pointer = cursor_pointer;
        self
    }
}

pub enum ButtonSpec {
    Variant(ButtonVariant),
    Style(ButtonStyle),
}

impl From<ButtonVariant> for ButtonSpec {
    fn from(variant: ButtonVariant) -> Self {
        Self::Variant(variant)
    }
}

impl From<ButtonStyle> for ButtonSpec {
    fn from(style: ButtonStyle) -> Self {
        Self::Style(style)
    }
}

pub fn button(
    theme: &Theme,
    id: impl Into<ElementId>,
    label: impl Into<gpui::SharedString>,
    spec: impl Into<ButtonSpec>,
) -> Stateful<gpui::Div> {
    let spec = spec.into();
    let style = match spec {
        ButtonSpec::Variant(variant) => ButtonStyle::new(theme, variant),
        ButtonSpec::Style(style) => style,
    };
    let label = label.into();
    let hover_opacity = style
        .hover_opacity
        .filter(|_| style.hover_background.is_none());
    let icon_color = style.icon_color.unwrap_or(style.foreground);

    div()
        .id(id)
        .h(px(style.height))
        .px(px(style.padding_x))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(style.gap))
        .rounded(px(style.radius))
        .bg(style.background)
        .text_size(px(style.font_size))
        .font_weight(style.font_weight)
        .text_color(style.foreground)
        .when_some(style.width, |el, width| el.w(px(width)))
        .when_some(style.border, |el, border| {
            el.border_1().border_color(border)
        })
        .when(style.cursor_pointer, |el| el.cursor_pointer())
        .when_some(style.hover_background, |el, background| {
            el.hover(move |s| s.bg(background))
        })
        .when_some(hover_opacity, |el, opacity| {
            el.hover(move |s| s.opacity(opacity))
        })
        .when_some(style.active_opacity, |el, opacity| {
            el.active(move |s| s.opacity(opacity))
        })
        .when_some(style.icon, |el, icon_spec| {
            let icon_element = match icon_spec {
                ButtonIcon::Named(name) => {
                    icon(name, style.icon_size, icon_color).into_any_element()
                }
                #[cfg(not(target_os = "macos"))]
                ButtonIcon::Svg(data) => gpui::svg()
                    .data(data)
                    .size(px(style.icon_size))
                    .text_color(icon_color)
                    .into_any_element(),
            };
            el.child(icon_element)
        })
        .when(!label.is_empty(), |el| el.child(label))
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

//Pending card refactor.
#[allow(dead_code)]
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

//Pending status dot refactor.
#[allow(dead_code)]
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
    if bytes == 0 {
        return "0 B".to_string();
    }
    let unit = ((bytes as f64).log(1024.0).floor() as usize).min(UNITS.len() - 1);
    let value = bytes as f64 / 1024f64.powi(unit as i32);
    let formatted = format!("{value:.1}");
    let formatted = formatted.strip_suffix(".0").unwrap_or(&formatted);
    format!("{formatted} {}", UNITS[unit])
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
