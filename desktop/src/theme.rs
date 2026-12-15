//! Theme design tokens and resolution.
//!
//! GPUI has no CSS cascade, so the palette, spacing scale, radii and type scale
//! live here as a `Global` that views read during render.

use gpui::{
    App, Background, BoxShadow, Global, Hsla, Rgba, Window, WindowAppearance, hsla,
    linear_gradient, px, rgb, rgba,
};

fn with_alpha(hex: u32, alpha: f32) -> Rgba {
    Rgba {
        a: alpha.clamp(0.0, 1.0),
        ..rgb(hex)
    }
}

/// Glass opacity for the sidebar and base surfaces.
/// Light glass sits over the fixed dark acrylic tint, so it needs to stay much
/// more opaque than dark glass to remain readable.
fn glass_alpha(strength: u8, dark: bool) -> f32 {
    let strength = f32::from(strength.min(100));
    if dark {
        (0.62 - 0.0044 * strength).clamp(0.12, 0.95)
    } else {
        (0.90 - 0.0050 * strength).clamp(0.35, 0.95)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    System,
    Dark,
    Light,
}

impl From<crate::state::ThemeModeSetting> for ThemeMode {
    fn from(value: crate::state::ThemeModeSetting) -> Self {
        match value {
            crate::state::ThemeModeSetting::System => ThemeMode::System,
            crate::state::ThemeModeSetting::Light => ThemeMode::Light,
            crate::state::ThemeModeSetting::Dark => ThemeMode::Dark,
        }
    }
}

impl From<ThemeMode> for crate::state::ThemeModeSetting {
    fn from(value: ThemeMode) -> Self {
        match value {
            ThemeMode::System => crate::state::ThemeModeSetting::System,
            ThemeMode::Light => crate::state::ThemeModeSetting::Light,
            ThemeMode::Dark => crate::state::ThemeModeSetting::Dark,
        }
    }
}

impl ThemeMode {
    pub const ALL: [ThemeMode; 3] = [ThemeMode::System, ThemeMode::Dark, ThemeMode::Light];

    pub fn label(self) -> &'static str {
        match self {
            ThemeMode::System => "System",
            ThemeMode::Dark => "Dark",
            ThemeMode::Light => "Light",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Theme {
    //Pending theme changes.
    #[allow(dead_code)]
    pub mode: ThemeMode,
    pub dark: bool,
    /// Frosted-glass surfaces (dark theme + compositor blur enabled).
    pub glass: bool,

    // Surfaces
    pub app_bg: Rgba,
    pub bg_primary: Rgba,
    pub bg_secondary: Rgba,
    pub bg_tertiary: Rgba,
    pub bg_hover: Rgba,
    pub bg_card: Rgba,
    pub bg_sidebar_solid: Rgba,

    // Text
    pub text_primary: Rgba,
    pub text_secondary: Rgba,
    pub text_tertiary: Rgba,
    pub text_muted: Rgba,
    pub text_inverse: Rgba,

    // Accents
    pub accent: Rgba,
    //Pending theme changes.
    #[allow(dead_code)]
    pub accent_hover: Rgba,
    pub accent_light: Hsla,
    pub success: Rgba,
    //Pending theme changes.
    #[allow(dead_code)]
    pub success_light: Hsla,
    pub warning: Rgba,
    pub error: Rgba,
    pub error_light: Hsla,
    pub info: Rgba,

    // Lines
    pub border: Hsla,
    pub border_strong: Hsla,
    pub border_light: Hsla,

    // Shadows
    pub shadow_color: Hsla,
    pub shadow_strong: Hsla,

    // Scale
    //Pending theme changes.
    #[allow(dead_code)]
    pub radius_xs: f32,
    pub radius_sm: f32,
    pub radius_md: f32,
    pub radius_lg: f32,
    pub radius_xl: f32,
    pub radius_2xl: f32,
    pub sidebar_width: f32,

    pub text_xs: f32,
    pub text_sm: f32,
    pub text_base: f32,
    pub text_md: f32,
    pub text_lg: f32,
    pub text_xl: f32,
    //Pending theme changes.
    #[allow(dead_code)]
    pub text_2xl: f32,
    pub text_3xl: f32,

    // Device brands
    //Pending theme changes.
    #[allow(dead_code)]
    pub device_android: Rgba,
    //Pending theme changes.
    #[allow(dead_code)]
    pub device_ios: Rgba,
    //Pending theme changes.
    #[allow(dead_code)]
    pub device_linux: Rgba,
    //Pending theme changes.
    #[allow(dead_code)]
    pub device_windows: Rgba,
    //Pending theme changes.
    #[allow(dead_code)]
    pub device_macos: Rgba,
}

impl Global for Theme {}

impl Theme {
    pub fn resolve(mode: ThemeMode, window: &Window) -> Self {
        let dark = match mode {
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
            ThemeMode::System => matches!(
                window.appearance(),
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            ),
        };

        if dark {
            Self::dark(mode)
        } else {
            Self::light(mode)
        }
    }

    pub fn dark(mode: ThemeMode) -> Self {
        Self {
            mode,
            dark: true,
            glass: false,

            app_bg: rgb(0x000000),
            bg_primary: rgb(0x000000),
            bg_secondary: rgb(0x1c1c1e),
            bg_tertiary: rgb(0x2c2c2e),
            bg_hover: rgb(0x3a3a3c),
            bg_card: rgb(0x1c1c1e),
            bg_sidebar_solid: rgb(0x1c1c1e),

            text_primary: rgb(0xf5f5f7),
            text_secondary: rgb(0xa1a1a6),
            text_tertiary: rgb(0x6e6e73),
            text_muted: rgb(0x48484a),
            text_inverse: rgb(0xffffff),

            accent: rgb(0xffffff),
            accent_hover: rgb(0xd1d1d6),
            accent_light: hsla(0.0, 0.0, 1.0, 0.15),
            success: rgb(0x30d158),
            success_light: hsla(135.0 / 360.0, 0.59, 0.52, 0.20),
            warning: rgb(0xff9f0a),
            error: rgb(0xff453a),
            error_light: hsla(3.0 / 360.0, 1.0, 0.67, 0.20),
            info: rgb(0x64d2ff),

            border: hsla(0.0, 0.0, 1.0, 0.10),
            border_strong: hsla(0.0, 0.0, 1.0, 0.15),
            border_light: hsla(0.0, 0.0, 1.0, 0.08),

            shadow_color: hsla(0.0, 0.0, 0.0, 0.30),
            shadow_strong: hsla(0.0, 0.0, 0.0, 0.50),

            radius_xs: 4.0,
            radius_sm: 8.0,
            radius_md: 12.0,
            radius_lg: 16.0,
            radius_xl: 20.0,
            radius_2xl: 24.0,
            sidebar_width: 260.0,

            text_xs: 11.0,
            text_sm: 13.0,
            text_base: 14.0,
            text_md: 15.0,
            text_lg: 16.0,
            text_xl: 18.0,
            text_2xl: 22.0,
            text_3xl: 28.0,

            device_android: rgb(0x3ddc84),
            device_ios: rgb(0x007aff),
            device_linux: rgb(0xf5a623),
            device_windows: rgb(0x00a4ef),
            device_macos: rgb(0xa2aaad),
        }
    }

    pub fn light(mode: ThemeMode) -> Self {
        Self {
            mode,
            dark: false,
            glass: false,

            app_bg: rgb(0xf5f5f7),
            bg_primary: rgb(0xf5f5f7),
            bg_secondary: rgb(0xffffff),
            bg_tertiary: rgb(0xe8e8ed),
            bg_hover: rgb(0xf0f0f2),
            bg_card: rgb(0xffffff),
            bg_sidebar_solid: rgb(0x2c2c2e),

            text_primary: rgb(0x1d1d1f),
            text_secondary: rgb(0x6e6e73),
            text_tertiary: rgb(0xa1a1a6),
            text_muted: rgb(0x8e8e93),
            text_inverse: rgb(0xffffff),

            accent: rgb(0x1d1d1f),
            accent_hover: rgb(0x3a3a3c),
            accent_light: hsla(240.0 / 360.0, 0.05, 0.12, 0.12),
            success: rgb(0x30d158),
            success_light: hsla(135.0 / 360.0, 0.59, 0.52, 0.20),
            warning: rgb(0xff9f0a),
            error: rgb(0xff453a),
            error_light: hsla(3.0 / 360.0, 1.0, 0.67, 0.20),
            info: rgb(0x64d2ff),

            border: hsla(0.0, 0.0, 0.0, 0.08),
            border_strong: hsla(0.0, 0.0, 0.0, 0.12),
            border_light: hsla(0.0, 0.0, 0.0, 0.06),

            shadow_color: hsla(0.0, 0.0, 0.0, 0.08),
            shadow_strong: hsla(0.0, 0.0, 0.0, 0.14),

            radius_xs: 4.0,
            radius_sm: 8.0,
            radius_md: 12.0,
            radius_lg: 16.0,
            radius_xl: 20.0,
            radius_2xl: 24.0,
            sidebar_width: 260.0,

            text_xs: 11.0,
            text_sm: 13.0,
            text_base: 14.0,
            text_md: 15.0,
            text_lg: 16.0,
            text_xl: 18.0,
            text_2xl: 22.0,
            text_3xl: 28.0,

            device_android: rgb(0x3ddc84),
            device_ios: rgb(0x007aff),
            device_linux: rgb(0xf5a623),
            device_windows: rgb(0x00a4ef),
            device_macos: rgb(0xa2aaad),
        }
    }

    /// Sidebar background (native glass when enabled).
    pub fn sidebar_bg(&self) -> Background {
        if self.glass {
            let strength = crate::state::get_blur_strength_setting().min(100);
            let alpha = glass_alpha(strength, self.dark);
            if self.dark {
                let soft = (alpha * (0.55 / 0.72)).clamp(0.12, 0.95);
                with_alpha(0x1e1e20, soft).into()
            } else {
                with_alpha(0x1c1c1e, alpha).into()
            }
        } else if self.dark {
            linear_gradient(
                180.0,
                gpui::linear_color_stop(rgb(0x1c1c1e), 0.0),
                gpui::linear_color_stop(rgb(0x000000), 1.0),
            )
        } else {
            linear_gradient(
                180.0,
                gpui::linear_color_stop(rgb(0x2c2c2e), 0.0),
                gpui::linear_color_stop(rgb(0x1c1c1e), 1.0),
            )
        }
    }

    pub fn accent_gradient(&self) -> Background {
        if self.dark {
            linear_gradient(
                135.0,
                gpui::linear_color_stop(rgb(0xffffff), 0.0),
                gpui::linear_color_stop(rgb(0x9e9ea3), 1.0),
            )
        } else {
            linear_gradient(
                135.0,
                gpui::linear_color_stop(rgb(0x1d1d1f), 0.0),
                gpui::linear_color_stop(rgb(0x4a4a4f), 1.0),
            )
        }
    }

    pub fn card_shadow(&self) -> Vec<BoxShadow> {
        vec![BoxShadow::new(px(0.0), px(2.0), self.shadow_color).blur_radius(px(8.0))]
    }

    pub fn card_hover_shadow(&self) -> Vec<BoxShadow> {
        vec![BoxShadow::new(px(0.0), px(8.0), self.shadow_strong).blur_radius(px(24.0))]
    }
}

/// The default UI font. GPUI's `.SystemUIFont` alias is only resolved on
/// macOS; Linux and Windows need a concrete family.
pub fn ui_font() -> &'static str {
    if cfg!(target_os = "macos") {
        ".SystemUIFont"
    } else if cfg!(target_os = "windows") {
        "Segoe UI"
    } else {
        "Noto Sans"
    }
}

/// Monospace family for IPs, paths and sizes.
pub fn mono_font() -> &'static str {
    if cfg!(target_os = "macos") {
        "SF Mono"
    } else if cfg!(target_os = "windows") {
        "Consolas"
    } else {
        "DejaVu Sans Mono"
    }
}

pub fn resolve_ui(mode: ThemeMode, window: &Window, blur_enabled: bool) -> Theme {
    let mut theme = Theme::resolve(mode, window);
    theme.glass = blur_enabled;

    if theme.glass {
        let strength = crate::state::get_blur_strength_setting().min(100);
        let alpha = glass_alpha(strength, theme.dark);
        let soft = (alpha * (0.55 / 0.72)).clamp(0.12, 0.95);
        let titlebar = (0.62 - 0.0028 * f32::from(strength)).clamp(0.12, 0.95);

        if theme.dark {
            // Frosted-glass values. Translucent surfaces let the compositor's
            // blurred wallpaper show through as glass.
            theme.app_bg = with_alpha(0x1c1c1e, alpha);
            theme.bg_secondary = with_alpha(0x1c1c1e, soft);
            theme.bg_tertiary = with_alpha(0x1c1c1e, 0.38);
            theme.bg_hover = with_alpha(0xffffff, 0.16);
            theme.bg_card = with_alpha(0x1c1c1e, 0.35);
            theme.bg_sidebar_solid = with_alpha(0x1c1c1e, titlebar);

            theme.text_secondary = rgba(0xffffffcc);
            theme.text_tertiary = rgba(0xffffff9e);
            theme.text_muted = rgba(0xffffff6b);

            theme.border = hsla(0.0, 0.0, 1.0, 0.16);
            theme.border_strong = hsla(0.0, 0.0, 1.0, 0.24);
            theme.border_light = hsla(0.0, 0.0, 1.0, 0.10);
        } else {
            // Light frosted base; the sidebar and titlebar stay dark glass.
            theme.app_bg = with_alpha(0xf5f5f7, alpha);
            theme.bg_secondary = with_alpha(0xffffff, 0.60);
            theme.bg_tertiary = with_alpha(0x000000, 0.06);
            theme.bg_hover = with_alpha(0x000000, 0.08);
            theme.bg_card = with_alpha(0xffffff, 0.60);
            theme.bg_sidebar_solid = with_alpha(0x1c1c1e, titlebar);

            theme.text_secondary = rgb(0x4a4a4f);
            theme.text_tertiary = rgb(0x6e6e73);
            theme.text_muted = rgb(0x8e8e93);

            theme.border = hsla(0.0, 0.0, 0.0, 0.10);
            theme.border_strong = hsla(0.0, 0.0, 0.0, 0.14);
            theme.border_light = hsla(0.0, 0.0, 0.0, 0.08);
        }
    }

    theme
}

pub fn init(cx: &mut App) {
    cx.set_global(Theme::dark(ThemeMode::Dark));
}

pub fn get(cx: &App) -> &Theme {
    cx.global::<Theme>()
}

pub fn set(cx: &mut App, theme: Theme) {
    cx.set_global(theme);
}
