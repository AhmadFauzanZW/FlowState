use gpui::{px, App, Hsla, Window};
use gpui_component::theme::{Theme, ThemeMode};

/// Termix Dark+ design tokens aligned with `apps/web/src/app/globals.css`.
/// Every text/surface pair meets WCAG AA (>= 4.5:1); primary pairings exceed AAA (>= 7:1).
pub mod colors {
    use gpui::Rgba;

    const fn hex(v: u32) -> Rgba {
        Rgba {
            r: ((v >> 16) & 0xff) as f32 / 255.0,
            g: ((v >> 8) & 0xff) as f32 / 255.0,
            b: (v & 0xff) as f32 / 255.0,
            a: 1.0,
        }
    }

    const fn hexa(v: u32) -> Rgba {
        Rgba {
            r: ((v >> 24) & 0xff) as f32 / 255.0,
            g: ((v >> 16) & 0xff) as f32 / 255.0,
            b: ((v >> 8) & 0xff) as f32 / 255.0,
            a: (v & 0xff) as f32 / 255.0,
        }
    }

    pub const TRANSPARENT: Rgba = Rgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };

    // Core surfaces
    pub const SIDEBAR: Rgba = hex(0x21252b); // --sidebar (deepest rail / pane chrome)
    pub const CANVAS: Rgba = hex(0x282c34); // --canvas (primary reading & diff surface)
    pub const SURFACE: Rgba = hex(0x2f343d); // --surface (elevated cards, hover fills)
    pub const SURFACE_HOVER: Rgba = hex(0x373d47); // subtle interactive hover step
    pub const BORDER: Rgba = hex(0x3d414b); // --line (crisp 1px hairlines)
    pub const BORDER_STRONG: Rgba = hex(0x525866); // input/hover border emphasis

    // Ink / Typography
    pub const INK: Rgba = hex(0xd7dce5); // --ink (~10.1:1 on canvas, ~11.1:1 on sidebar)
    pub const INK_SOFT: Rgba = hex(0xabb2bf); // --ink-soft (~6.6:1 on canvas)
    pub const MUTED: Rgba = hex(0xa0a9b8); // --muted (~5.8:1 on canvas, ~6.4:1 on sidebar)

    // Brand & interactive accents
    pub const ACCENT: Rgba = hex(0xcd9bff); // --accent (~6.7:1 on canvas)
    pub const ACCENT_TEXT: Rgba = hex(0xe8d0ff); // button label on purple wash (~9.5:1)
    pub const ACCENT_BORDER: Rgba = hex(0x8553b1); // crisp purple border
    pub const SELECTED_BG: Rgba = hexa(0xa855f71f); // --selected wash
    pub const SELECTED_STRONG: Rgba = hexa(0xa855f733); // primary button / active hover
    pub const FOCUS: Rgba = hex(0x61afef); // --focus (~5.8:1 on canvas)

    // Semantic statuses (AA+ on canvas & sidebar)
    pub const POSITIVE: Rgba = hex(0xa8cd8d); // --positive (~7.7:1 on canvas)
    pub const POSITIVE_BG: Rgba = hex(0x2b342e);
    pub const POSITIVE_BORDER: Rgba = hex(0x4a5d41);

    pub const NEGATIVE: Rgba = hex(0xf0a0a6); // --negative (~6.9:1 on canvas)
    pub const NEGATIVE_BG: Rgba = hex(0x342a30);
    pub const NEGATIVE_BORDER: Rgba = hex(0x69444b);

    pub const WARNING: Rgba = hex(0xf2cc8f); // --warning (~9.1:1 on canvas)
    pub const WARNING_BG: Rgba = hex(0x363129);
    pub const WARNING_BORDER: Rgba = hex(0x6e5d3e);

    pub const INFO: Rgba = hex(0x82aaff); // syntax function blue (~6.2:1 on canvas)
    pub const TEAL: Rgba = hex(0x80cbc4); // staged modify (~8.1:1 on canvas)

    // Primary button solid fallback (gpui-component ButtonVariants::primary)
    pub const PRIMARY_BG: Rgba = hex(0x392a4c);
    pub const PRIMARY_HOVER: Rgba = hex(0x483561);
    pub const PRIMARY_ACTIVE: Rgba = hex(0x523c6e);

    // Subtle elevation overlay for dialogs/popovers
    pub const POPOVER: Rgba = hex(0x242830);
    pub const SCRIM: Rgba = hexa(0x0b0d12aa);
}

fn hsla(c: gpui::Rgba) -> Hsla {
    c.into()
}

/// Applies the FlowState Termix Dark+ theme globally across all `gpui-component` controls.
pub fn apply_termix_dark_theme(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None::<&mut Window>, cx);
    Theme::update(cx, |theme| {
        // Subtle crisp corner geometry matching apps/web (2px–4px radii)
        theme.radius = px(3.);
        theme.radius_lg = px(5.);

        let c = &mut theme.colors;
        c.background = hsla(colors::CANVAS);
        c.foreground = hsla(colors::INK);
        c.border = hsla(colors::BORDER);
        c.input = hsla(colors::BORDER);
        c.caret = hsla(colors::ACCENT);
        c.ring = hsla(colors::FOCUS);
        c.selection = hsla(colors::SELECTED_STRONG);

        // Chrome & panels
        c.title_bar = hsla(colors::SIDEBAR);
        c.title_bar_border = hsla(colors::BORDER);
        c.status_bar = hsla(colors::SIDEBAR);
        c.status_bar_border = hsla(colors::BORDER);
        c.sidebar = hsla(colors::SIDEBAR);
        c.sidebar_foreground = hsla(colors::INK_SOFT);
        c.sidebar_border = hsla(colors::BORDER);
        c.sidebar_accent = hsla(colors::SELECTED_BG);
        c.sidebar_accent_foreground = hsla(colors::ACCENT);
        c.sidebar_primary = hsla(colors::PRIMARY_BG);
        c.sidebar_primary_foreground = hsla(colors::ACCENT_TEXT);

        c.popover = hsla(colors::POPOVER);
        c.popover_foreground = hsla(colors::INK);
        c.overlay = hsla(colors::SCRIM);

        // Buttons & interactive tokens
        c.primary = hsla(colors::PRIMARY_BG);
        c.primary_hover = hsla(colors::PRIMARY_HOVER);
        c.primary_active = hsla(colors::PRIMARY_ACTIVE);
        c.primary_foreground = hsla(colors::ACCENT_TEXT);
        c.button_primary = hsla(colors::PRIMARY_BG);
        c.button_primary_hover = hsla(colors::PRIMARY_HOVER);
        c.button_primary_active = hsla(colors::PRIMARY_ACTIVE);
        c.button_primary_foreground = hsla(colors::ACCENT_TEXT);

        c.button = hsla(colors::SURFACE);
        c.button_hover = hsla(colors::SURFACE_HOVER);
        c.button_active = hsla(colors::BORDER);
        c.button_foreground = hsla(colors::INK);

        c.secondary = hsla(colors::SURFACE);
        c.secondary_hover = hsla(colors::SURFACE_HOVER);
        c.secondary_active = hsla(colors::BORDER);
        c.secondary_foreground = hsla(colors::INK_SOFT);
        c.button_secondary = hsla(colors::SURFACE);
        c.button_secondary_hover = hsla(colors::SURFACE_HOVER);
        c.button_secondary_active = hsla(colors::BORDER);
        c.button_secondary_foreground = hsla(colors::INK_SOFT);

        c.accent = hsla(colors::SELECTED_BG);
        c.accent_foreground = hsla(colors::ACCENT);

        c.muted = hsla(colors::SURFACE);
        c.muted_foreground = hsla(colors::MUTED);

        // Lists & trees
        c.list = hsla(colors::SIDEBAR);
        c.list_head = hsla(colors::SIDEBAR);
        c.list_even = hsla(colors::SIDEBAR);
        c.list_hover = hsla(colors::SURFACE);
        c.list_active = hsla(colors::SELECTED_BG);
        c.list_active_border = hsla(colors::ACCENT_BORDER);
        c.list_highlight_foreground = hsla(colors::ACCENT);

        // Semantic statuses
        c.success = hsla(colors::POSITIVE_BG);
        c.success_foreground = hsla(colors::POSITIVE);
        c.success_hover = hsla(colors::POSITIVE_BORDER);
        c.success_active = hsla(colors::POSITIVE_BORDER);
        c.button_success = hsla(colors::POSITIVE_BG);
        c.button_success_foreground = hsla(colors::POSITIVE);

        c.danger = hsla(colors::NEGATIVE_BG);
        c.danger_foreground = hsla(colors::NEGATIVE);
        c.danger_hover = hsla(colors::NEGATIVE_BORDER);
        c.danger_active = hsla(colors::NEGATIVE_BORDER);
        c.button_danger = hsla(colors::NEGATIVE_BG);
        c.button_danger_foreground = hsla(colors::NEGATIVE);

        c.warning = hsla(colors::WARNING_BG);
        c.warning_foreground = hsla(colors::WARNING);
        c.warning_hover = hsla(colors::WARNING_BORDER);
        c.warning_active = hsla(colors::WARNING_BORDER);

        c.info = hsla(colors::SURFACE);
        c.info_foreground = hsla(colors::FOCUS);

        // Links
        c.link = hsla(colors::ACCENT);
        c.link_hover = hsla(colors::ACCENT_TEXT);
        c.link_active = hsla(colors::FOCUS);

        // Tabs
        c.tab_bar = hsla(colors::SIDEBAR);
        c.tab_bar_segmented = hsla(colors::CANVAS);
        c.tab = hsla(colors::SIDEBAR);
        c.tab_foreground = hsla(colors::MUTED);
        c.tab_active = hsla(colors::CANVAS);
        c.tab_active_foreground = hsla(colors::ACCENT);

        // Scrollbars
        c.scrollbar = hsla(colors::TRANSPARENT);
        c.scrollbar_thumb = hsla(colors::BORDER_STRONG);
        c.scrollbar_thumb_hover = hsla(colors::MUTED);

        // Base hues
        c.red = hsla(colors::NEGATIVE);
        c.green = hsla(colors::POSITIVE);
        c.blue = hsla(colors::FOCUS);
        c.yellow = hsla(colors::WARNING);
        c.magenta = hsla(colors::ACCENT);
    });
}
