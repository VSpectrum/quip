//! Light ("Classic") and Dark ("Twilight") color palettes and `egui` style configuration.
//!
//! Automatically syncs with the macOS system appearance (or `egui::Theme`) and maps
//! [`quip_syntax::HighlightKind`] tokens and diagnostic severities to editor colors.

use egui::{
    Color32, CornerRadius, FontFamily, FontId, Margin, Stroke, Style, TextStyle, Theme, Visuals,
};

pub const FONT_SIZE: f32 = 14.0;

#[derive(Clone, Debug)]
pub struct EditorColors {
    pub dark: bool,
    pub chrome: Color32,
    pub editor_bg: Color32,
    pub border: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub gutter: Color32,
    pub gutter_active: Color32,
    pub line_highlight: Color32,
    pub selection: Color32,
    pub caret: Color32,
    pub hover: Color32,
    pub keyword: Color32,
    pub string: Color32,
    pub comment: Color32,
    pub function: Color32,
    pub type_name: Color32,
    pub number: Color32,
    pub punctuation: Color32,
    pub operator: Color32,
    pub attribute: Color32,
    pub property: Color32,
    pub builtin: Color32,
    pub macro_color: Color32,
    pub find_match: Color32,
    pub find_current: Color32,
    pub error: Color32,
    pub warning: Color32,
    pub info: Color32,
}

impl EditorColors {
    pub fn for_theme(theme: Theme) -> Self {
        if theme == Theme::Dark {
            Self::twilight()
        } else {
            Self::classic()
        }
    }

    /// Light chrome, white page, color used sparingly. Close to TextMate's classic look.
    pub fn classic() -> Self {
        Self {
            dark: false,
            chrome: rgb(0xF3, 0xF3, 0xF3),
            editor_bg: Color32::WHITE,
            border: rgb(0xD8, 0xD8, 0xD8),
            text: rgb(0x1C, 0x1C, 0x1C),
            muted: rgb(0x8A, 0x8A, 0x8A),
            gutter: rgb(0xA3, 0xA3, 0xA3),
            gutter_active: rgb(0x3A, 0x3A, 0x3A),
            line_highlight: rgb(0xF6, 0xF8, 0xFA),
            selection: rgb(0xB4, 0xD5, 0xFE),
            caret: rgb(0x1C, 0x1C, 0x1C),
            hover: rgb(0xE6, 0xE6, 0xE6),
            keyword: rgb(0x00, 0x33, 0xB3),
            string: rgb(0xA3, 0x15, 0x15),
            comment: rgb(0x3C, 0x7A, 0x3C),
            function: rgb(0x79, 0x5E, 0x26),
            type_name: rgb(0x26, 0x7F, 0x99),
            number: rgb(0x1C, 0x00, 0xCF),
            punctuation: rgb(0x6E, 0x6E, 0x6E),
            operator: rgb(0x3A, 0x3A, 0x3A),
            attribute: rgb(0x6B, 0x4C, 0x8A),
            property: rgb(0x4A, 0x4A, 0x4A),
            builtin: rgb(0x00, 0x33, 0xB3),
            macro_color: rgb(0x6B, 0x4C, 0x8A),
            find_match: rgb(0xFF, 0xE0, 0x8A),
            find_current: rgb(0xFF, 0xC8, 0x3D),
            error: rgb(0xD1, 0x24, 0x2F),
            warning: rgb(0x9A, 0x67, 0x00),
            info: rgb(0x3B, 0x6E, 0xA5),
        }
    }

    /// TextMate Twilight: warm gold and olive on a near-black page.
    pub fn twilight() -> Self {
        Self {
            dark: true,
            chrome: rgb(0x10, 0x10, 0x10),
            editor_bg: rgb(0x14, 0x14, 0x14),
            border: rgb(0x2C, 0x2C, 0x2C),
            text: rgb(0xF8, 0xF8, 0xF8),
            muted: rgb(0x8A, 0x86, 0x8A),
            gutter: rgb(0x6A, 0x66, 0x6A),
            gutter_active: rgb(0xD0, 0xCC, 0xC8),
            line_highlight: rgb(0x1E, 0x1E, 0x1E),
            selection: rgb(0x3A, 0x3D, 0x41),
            caret: rgb(0xF8, 0xF8, 0xF8),
            hover: rgb(0x2A, 0x2A, 0x2A),
            keyword: rgb(0xCD, 0xA8, 0x69),
            string: rgb(0x8F, 0x9D, 0x6A),
            comment: rgb(0x5F, 0x5A, 0x60),
            function: rgb(0xE6, 0xC0, 0x7B),
            type_name: rgb(0xE0, 0xC5, 0x89),
            number: rgb(0xCF, 0x6A, 0x4C),
            punctuation: rgb(0xC8, 0xC8, 0xC8),
            operator: rgb(0xCD, 0xA8, 0x69),
            attribute: rgb(0x9B, 0x85, 0x9D),
            property: rgb(0x75, 0x87, 0xA6),
            builtin: rgb(0xCD, 0xA8, 0x69),
            macro_color: rgb(0x9B, 0x85, 0x9D),
            find_match: rgb(0x5A, 0x4A, 0x1F),
            find_current: rgb(0x8A, 0x6A, 0x20),
            error: rgb(0xE0, 0x6C, 0x75),
            warning: rgb(0xE5, 0xC0, 0x7B),
            info: rgb(0x75, 0x87, 0xA6),
        }
    }

    pub fn kind_color(&self, kind: quip_syntax::HighlightKind) -> Color32 {
        use quip_syntax::HighlightKind::*;
        match kind {
            Text => self.text,
            Keyword => self.keyword,
            String => self.string,
            Comment => self.comment,
            Function => self.function,
            Type => self.type_name,
            Number => self.number,
            Punctuation => self.punctuation,
            Operator => self.operator,
            Attribute => self.attribute,
            Property => self.property,
            Builtin => self.builtin,
            Macro => self.macro_color,
        }
    }

    pub fn clear(&self) -> [f32; 4] {
        let [r, g, b, a] = self.chrome.to_array();
        [
            r as f32 / 255.0,
            g as f32 / 255.0,
            b as f32 / 255.0,
            a as f32 / 255.0,
        ]
    }
}

pub fn apply(ctx: &egui::Context, colors: &EditorColors) {
    ctx.all_styles_mut(|style: &mut Style| {
        let visuals: &mut Visuals = &mut style.visuals;
        visuals.dark_mode = colors.dark;
        visuals.window_fill = colors.chrome;
        visuals.panel_fill = colors.chrome;
        visuals.extreme_bg_color = colors.editor_bg;
        visuals.faint_bg_color = colors.chrome;
        visuals.code_bg_color = colors.editor_bg;
        visuals.override_text_color = Some(colors.text);
        visuals.selection.bg_fill = colors.selection;
        visuals.selection.stroke = Stroke::NONE;
        visuals.window_stroke = Stroke::new(1.0, colors.border);
        visuals.window_corner_radius = CornerRadius::same(8);
        visuals.menu_corner_radius = CornerRadius::same(6);
        visuals.popup_shadow = egui::epaint::Shadow::NONE;
        visuals.window_shadow = egui::epaint::Shadow::NONE;
        for widget in [
            &mut visuals.widgets.noninteractive,
            &mut visuals.widgets.inactive,
            &mut visuals.widgets.hovered,
            &mut visuals.widgets.active,
            &mut visuals.widgets.open,
        ] {
            widget.fg_stroke = Stroke::new(1.0, colors.text);
            widget.bg_stroke = Stroke::new(1.0, colors.border);
            widget.corner_radius = CornerRadius::same(4);
        }
        visuals.widgets.noninteractive.bg_fill = colors.chrome;
        visuals.widgets.noninteractive.weak_bg_fill = colors.chrome;
        visuals.widgets.inactive.bg_fill = colors.chrome;
        visuals.widgets.inactive.weak_bg_fill = colors.chrome;
        visuals.widgets.hovered.bg_fill = colors.hover;
        visuals.widgets.hovered.weak_bg_fill = colors.hover;
        visuals.widgets.active.bg_fill = colors.selection;
        visuals.widgets.active.weak_bg_fill = colors.selection;
        visuals.widgets.open.bg_fill = colors.editor_bg;
        visuals.widgets.open.weak_bg_fill = colors.editor_bg;

        style.spacing.item_spacing = egui::vec2(8.0, 2.0);
        style.spacing.button_padding = egui::vec2(6.0, 2.0);
        style.spacing.window_margin = Margin::same(8);
        style.spacing.menu_margin = Margin::same(6);
        style
            .text_styles
            .insert(TextStyle::Monospace, FontId::new(FONT_SIZE, FontFamily::Monospace));
        style
            .text_styles
            .insert(TextStyle::Body, FontId::new(13.0, FontFamily::Proportional));
        style
            .text_styles
            .insert(TextStyle::Button, FontId::new(13.0, FontFamily::Proportional));
        style
            .text_styles
            .insert(TextStyle::Small, FontId::new(11.0, FontFamily::Proportional));
    });
}

fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}
