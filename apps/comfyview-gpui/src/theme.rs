//! ComfyView dark theme tokens (`src/index.css` parity) and `gpui-component` theme setup.

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{px, rgb, rgba, App, Hsla};

use crate::selectable_text::SelectableTextStyle;

// Solid surface tokens (mirroring `src/index.css` `--rgb-solid-*`).
pub const SOLID_CANVAS: u32 = 0x050505;
pub const SOLID_BASE: u32 = 0x0a0a0a;
pub const SOLID_NESTED: u32 = 0x0d0d0d;
pub const SOLID_SURFACE: u32 = 0x101010;
pub const SOLID_SURFACE_ELEVATED: u32 = 0x141414;
pub const SOLID_PANEL: u32 = 0x181818;
pub const SOLID_CARD: u32 = 0x1c1c1c;
pub const SOLID_ELEMENT: u32 = 0x222222;
pub const SOLID_ACTIVE: u32 = 0x2a2a2a;

// Tinted state background tokens (`src/index.css` `--rgb-tint-*`).
pub const TINT_INFO: u32 = 0x172235;
pub const TINT_INFO_HOVER: u32 = 0x22314a;
pub const TINT_DANGER: u32 = 0x2c1116;
pub const TINT_DANGER_HOVER: u32 = 0x3d171e;
pub const TINT_SUCCESS: u32 = 0x142319;
pub const TINT_SUCCESS_HOVER: u32 = 0x1a3322;
pub const TINT_WARN: u32 = 0x251a10;
pub const TINT_VIOLET: u32 = 0x24142a;

// Accent colors.
pub const ACCENT_BLUE: u32 = 0x2563eb;
pub const ACCENT_BLUE_LIGHT: u32 = 0x3b82f6;
pub const ACCENT_BLUE_TEXT: u32 = 0x60a5fa;
pub const ACCENT_GREEN: u32 = 0x22c55e;
pub const ACCENT_GREEN_TEXT: u32 = 0x4ade80;
pub const ACCENT_RED: u32 = 0xef4444;
pub const ACCENT_RED_TEXT: u32 = 0xf87171;
pub const ACCENT_AMBER: u32 = 0xf59e0b;
pub const ACCENT_AMBER_TEXT: u32 = 0xfbbf24;
pub const ACCENT_PURPLE: u32 = 0xa855f7;
pub const ACCENT_PURPLE_TEXT: u32 = 0xc084fc;
pub const ACCENT_EMERALD: u32 = 0x10b981;
pub const ACCENT_EMERALD_TEXT: u32 = 0x34d399;

// Text & border tokens (`RGBA` hex for translucent borders).
pub const TEXT_PRIMARY: u32 = 0xf4f4f5;
pub const TEXT_SECONDARY: u32 = 0xa3a3a3;
pub const TEXT_MUTED: u32 = 0x8a8a8a;
pub const TEXT_FAINT: u32 = 0x6e6e6e;
pub const SCROLLBAR_THUMB: u32 = 0x6b6b6b;
pub const SCROLLBAR_THUMB_HOVER: u32 = 0x8a8a8a;

pub const BORDER_SUBTLE: u32 = 0xffffff0d;
pub const BORDER_DEFAULT: u32 = 0xffffff1a;
pub const BORDER_STRONG: u32 = 0xffffff40;
pub const BORDER_BLACK: u32 = 0x00000033;

/// Helper struct exposing ComfyView `Hsla` colors for custom GPUI `Element`s.
#[derive(Debug, Clone, Copy)]
pub struct ComfyTheme;

impl ComfyTheme {
    #[inline]
    pub fn solid_canvas() -> Hsla {
        rgb(SOLID_CANVAS).into()
    }

    #[inline]
    pub fn solid_base() -> Hsla {
        rgb(SOLID_BASE).into()
    }

    #[inline]
    pub fn solid_nested() -> Hsla {
        rgb(SOLID_NESTED).into()
    }

    #[inline]
    pub fn solid_panel() -> Hsla {
        rgb(SOLID_PANEL).into()
    }

    #[inline]
    pub fn solid_card() -> Hsla {
        rgb(SOLID_CARD).into()
    }

    #[inline]
    pub fn solid_element() -> Hsla {
        rgb(SOLID_ELEMENT).into()
    }

    #[inline]
    pub fn solid_active() -> Hsla {
        rgb(SOLID_ACTIVE).into()
    }

    #[inline]
    pub fn tint_info() -> Hsla {
        rgb(TINT_INFO).into()
    }

    #[inline]
    pub fn tint_danger() -> Hsla {
        rgb(TINT_DANGER).into()
    }

    #[inline]
    pub fn tint_success() -> Hsla {
        rgb(TINT_SUCCESS).into()
    }

    #[inline]
    pub fn tint_warn() -> Hsla {
        rgb(TINT_WARN).into()
    }

    #[inline]
    pub fn tint_violet() -> Hsla {
        rgb(TINT_VIOLET).into()
    }

    #[inline]
    pub fn text_primary() -> Hsla {
        rgb(TEXT_PRIMARY).into()
    }

    #[inline]
    pub fn text_secondary() -> Hsla {
        rgb(TEXT_SECONDARY).into()
    }

    #[inline]
    pub fn text_muted() -> Hsla {
        rgb(TEXT_MUTED).into()
    }

    #[inline]
    pub fn accent_blue() -> Hsla {
        rgb(ACCENT_BLUE).into()
    }

    #[inline]
    pub fn accent_blue_light() -> Hsla {
        rgb(ACCENT_BLUE_LIGHT).into()
    }

    #[inline]
    pub fn accent_blue_text() -> Hsla {
        rgb(ACCENT_BLUE_TEXT).into()
    }

    #[inline]
    pub fn border_subtle() -> Hsla {
        rgba(BORDER_SUBTLE).into()
    }

    #[inline]
    pub fn border_default() -> Hsla {
        rgba(BORDER_DEFAULT).into()
    }
}

/// Initialize `gpui-component` dark theme and override tokens to match `src/index.css`.
///
/// Must be called after `gpui_kit::init(cx)`. `Theme::change` runs first, followed by a separate
/// `Theme::update` call so `Theme::apply_config` does not overwrite the custom colors.
pub fn init_theme(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |theme| {
        theme.radius = px(6.0);
        theme.radius_lg = px(12.0);

        theme.colors.background = rgb(SOLID_BASE).into();
        theme.colors.foreground = rgb(TEXT_PRIMARY).into();
        theme.colors.popover = rgb(SOLID_PANEL).into();
        theme.colors.popover_foreground = rgb(TEXT_PRIMARY).into();

        theme.colors.sidebar = rgb(SOLID_PANEL).into();
        theme.colors.sidebar_foreground = rgb(TEXT_PRIMARY).into();
        theme.colors.sidebar_border = rgba(BORDER_SUBTLE).into();
        theme.colors.sidebar_accent = rgb(SOLID_ACTIVE).into();
        theme.colors.sidebar_accent_foreground = rgb(TEXT_PRIMARY).into();

        theme.colors.title_bar = rgb(SOLID_PANEL).into();
        theme.colors.title_bar_border = rgba(BORDER_SUBTLE).into();
        theme.colors.status_bar = rgb(SOLID_PANEL).into();
        theme.colors.status_bar_border = rgba(BORDER_SUBTLE).into();

        theme.colors.primary = rgb(ACCENT_BLUE).into();
        theme.colors.primary_hover = rgb(ACCENT_BLUE_LIGHT).into();
        theme.colors.primary_active = rgb(0x1d4ed8).into();
        theme.colors.primary_foreground = rgb(0xffffff).into();

        theme.colors.secondary = rgb(SOLID_ELEMENT).into();
        theme.colors.secondary_hover = rgb(SOLID_ACTIVE).into();
        theme.colors.secondary_active = rgb(0x333333).into();
        theme.colors.secondary_foreground = rgb(TEXT_PRIMARY).into();

        theme.colors.muted = rgb(SOLID_CARD).into();
        theme.colors.muted_foreground = rgb(TEXT_MUTED).into();
        theme.colors.accent = rgb(SOLID_ACTIVE).into();
        theme.colors.accent_foreground = rgb(0xffffff).into();

        theme.colors.border = rgba(BORDER_DEFAULT).into();
        theme.colors.input = rgb(SOLID_BASE).into();
        theme.colors.ring = rgb(ACCENT_BLUE_LIGHT).into();
        theme.colors.selection = rgba(0x3b82f655).into();

        theme.colors.list = rgb(SOLID_BASE).into();
        theme.colors.list_hover = rgb(SOLID_SURFACE_ELEVATED).into();
        theme.colors.list_active = rgb(TINT_INFO).into();
        theme.colors.list_active_border = rgb(ACCENT_BLUE_LIGHT).into();

        theme.colors.tab_bar = rgb(SOLID_BASE).into();
        theme.colors.tab_bar_segmented = rgb(SOLID_BASE).into();
        theme.colors.tab_active = rgb(SOLID_ACTIVE).into();
        theme.colors.tab_active_foreground = rgb(0xffffff).into();
        theme.colors.tab_foreground = rgb(TEXT_SECONDARY).into();

        theme.colors.scrollbar = rgba(0x00000000).into();
        theme.colors.scrollbar_thumb = rgba((SCROLLBAR_THUMB << 8) | 0xe6).into();
        theme.colors.scrollbar_thumb_hover = rgb(SCROLLBAR_THUMB_HOVER).into();

        theme.colors.danger = rgb(ACCENT_RED).into();
        theme.colors.danger_hover = rgb(0xdc2626).into();
        theme.colors.danger_foreground = rgb(0xffffff).into();
        theme.colors.success = rgb(ACCENT_GREEN).into();
        theme.colors.success_foreground = rgb(0xffffff).into();
        theme.colors.warning = rgb(ACCENT_AMBER).into();
        theme.colors.warning_foreground = rgb(SOLID_BASE).into();
        theme.colors.info = rgb(ACCENT_BLUE_LIGHT).into();
        theme.colors.info_foreground = rgb(0xffffff).into();

        theme.colors.drag_border = rgb(ACCENT_BLUE_LIGHT).into();
        theme.colors.drop_target = rgba(0x3b82f626).into();
    });
}

/// Default `SelectableTextStyle` aligned with the ComfyView dark theme.
pub fn selectable_text_style_dark() -> SelectableTextStyle {
    SelectableTextStyle {
        text_color: rgb(TEXT_PRIMARY).into(),
        selection_color: rgba(0x3b82f655).into(),
        ..SelectableTextStyle::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::base::{Theme as BaseTheme, ThemeAppearance};
    use gpui_kit::component::ActiveTheme as _;
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn init_theme_applies_comfy_dark_tokens_and_syncs_base(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(init_theme);

        cx.read(|app| {
            let theme = app.theme();
            assert!(theme.is_dark());
            assert_eq!(theme.colors.background, Hsla::from(rgb(SOLID_BASE)));
            assert_eq!(theme.colors.sidebar, Hsla::from(rgb(SOLID_PANEL)));
            assert_eq!(theme.colors.primary, Hsla::from(rgb(ACCENT_BLUE)));
            assert_eq!(theme.colors.list_active, Hsla::from(rgb(TINT_INFO)));

            let base = BaseTheme::global(app);
            assert_eq!(base.appearance, ThemeAppearance::Dark);
        });

        let style = selectable_text_style_dark();
        assert_eq!(style.text_color, Hsla::from(rgb(TEXT_PRIMARY)));
    }

    fn relative_luminance(rgb_hex: u32) -> f64 {
        let ch = |shift: u32| -> f64 {
            let s = ((rgb_hex >> shift) & 0xff) as f64 / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * ch(16) + 0.7152 * ch(8) + 0.0722 * ch(0)
    }

    fn wcag_contrast_ratio(fg: u32, bg: u32) -> f64 {
        let l1 = relative_luminance(fg);
        let l2 = relative_luminance(bg);
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn wcag_aa_contrast_floor_for_dark_theme_tokens() {
        let surfaces = [
            ("SOLID_BASE", SOLID_BASE),
            ("SOLID_PANEL", SOLID_PANEL),
            ("SOLID_CARD", SOLID_CARD),
            ("SOLID_ELEMENT", SOLID_ELEMENT),
        ];
        for (fg_name, fg) in [
            ("TEXT_PRIMARY", TEXT_PRIMARY),
            ("TEXT_SECONDARY", TEXT_SECONDARY),
            ("TEXT_MUTED", TEXT_MUTED),
        ] {
            for (bg_name, bg) in surfaces {
                let ratio = wcag_contrast_ratio(fg, bg);
                assert!(
                    ratio >= 4.5,
                    "{fg_name} on {bg_name} contrast {ratio:.2}:1 is below WCAG AA 4.5:1"
                );
            }
        }
        let faint_ratio = wcag_contrast_ratio(TEXT_FAINT, SOLID_BASE);
        assert!(
            faint_ratio >= 3.0,
            "TEXT_FAINT on SOLID_BASE contrast {faint_ratio:.2}:1 is below 3.0:1"
        );
        for (bg_name, bg) in [("SOLID_BASE", SOLID_BASE), ("SOLID_PANEL", SOLID_PANEL)] {
            let thumb_ratio = wcag_contrast_ratio(SCROLLBAR_THUMB, bg);
            assert!(
                thumb_ratio >= 3.0,
                "SCROLLBAR_THUMB on {bg_name} contrast {thumb_ratio:.2}:1 is below 3.0:1"
            );
        }
    }
}
