//! Color profiles (built-in Day & Night presets and user-saved custom profiles) and `egui` style setup.
//!
//! Supports automatic macOS appearance tracking (`"auto"`), six curated Day and Night preset
//! profiles, and arbitrary user-saved [`SavedColorProfile`]s persisted in `settings.toml`.

use egui::{
    Color32, CornerRadius, FontFamily, FontId, Margin, Stroke, Style, TextStyle, Theme, Visuals,
};
use serde::{Deserialize, Serialize};

pub const FONT_SIZE: f32 = 14.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuiltinProfile {
    Auto,
    ClassicDay,
    PaperWarm,
    SolarizedDay,
    TwilightNight,
    MidnightOcean,
    NordicFrost,
}

pub const BUILTIN_PROFILES: &[BuiltinProfile] = &[
    BuiltinProfile::Auto,
    BuiltinProfile::ClassicDay,
    BuiltinProfile::PaperWarm,
    BuiltinProfile::SolarizedDay,
    BuiltinProfile::TwilightNight,
    BuiltinProfile::MidnightOcean,
    BuiltinProfile::NordicFrost,
];

impl BuiltinProfile {
    pub const fn id(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::ClassicDay => "classic",
            Self::PaperWarm => "paper",
            Self::SolarizedDay => "solarized-light",
            Self::TwilightNight => "twilight",
            Self::MidnightOcean => "midnight",
            Self::NordicFrost => "nord",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (Follow macOS)",
            Self::ClassicDay => "Classic Day",
            Self::PaperWarm => "Paper Warm (Day)",
            Self::SolarizedDay => "Solarized Day",
            Self::TwilightNight => "Twilight Night",
            Self::MidnightOcean => "Midnight Ocean (Night)",
            Self::NordicFrost => "Nordic Frost (Night)",
        }
    }

    pub const fn category(self) -> &'static str {
        match self {
            Self::Auto => "System",
            Self::ClassicDay | Self::PaperWarm | Self::SolarizedDay => "Day Preset",
            Self::TwilightNight | Self::MidnightOcean | Self::NordicFrost => "Night Preset",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        BUILTIN_PROFILES
            .iter()
            .copied()
            .find(|p| p.id().eq_ignore_ascii_case(id.trim()))
    }

    pub fn colors(self, system_theme: Theme) -> EditorColors {
        match self {
            Self::Auto => {
                if system_theme == Theme::Dark {
                    EditorColors::twilight()
                } else {
                    EditorColors::classic()
                }
            }
            Self::ClassicDay => EditorColors::classic(),
            Self::PaperWarm => EditorColors::paper_warm(),
            Self::SolarizedDay => EditorColors::solarized_day(),
            Self::TwilightNight => EditorColors::twilight(),
            Self::MidnightOcean => EditorColors::midnight_ocean(),
            Self::NordicFrost => EditorColors::nordic_frost(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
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
    pub line_separator: Color32,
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
            line_separator: rgb(0xE9, 0xEC, 0xF0),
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

    /// Soft cream notebook paper for low-glare daytime writing and coding.
    pub fn paper_warm() -> Self {
        Self {
            dark: false,
            chrome: rgb(0xF1, 0xEC, 0xE1),
            editor_bg: rgb(0xFB, 0xF8, 0xF1),
            border: rgb(0xDD, 0xD5, 0xC5),
            text: rgb(0x2A, 0x25, 0x20),
            muted: rgb(0x88, 0x7F, 0x72),
            gutter: rgb(0xA4, 0x9B, 0x8C),
            gutter_active: rgb(0x45, 0x3D, 0x34),
            line_highlight: rgb(0xF4, 0xEF, 0xE4),
            line_separator: rgb(0xE6, 0xDF, 0xCF),
            selection: rgb(0xDC, 0xE6, 0xF2),
            caret: rgb(0x2A, 0x25, 0x20),
            hover: rgb(0xE7, 0xE0, 0xD2),
            keyword: rgb(0x8C, 0x3B, 0x2B),
            string: rgb(0x4B, 0x6B, 0x3C),
            comment: rgb(0x8A, 0x82, 0x75),
            function: rgb(0x2E, 0x5B, 0x88),
            type_name: rgb(0x7A, 0x52, 0x29),
            number: rgb(0x9E, 0x47, 0x70),
            punctuation: rgb(0x6B, 0x62, 0x57),
            operator: rgb(0x52, 0x4A, 0x41),
            attribute: rgb(0x6E, 0x50, 0x7F),
            property: rgb(0x3D, 0x52, 0x66),
            builtin: rgb(0x8C, 0x3B, 0x2B),
            macro_color: rgb(0x6E, 0x50, 0x7F),
            find_match: rgb(0xF6, 0xDC, 0x92),
            find_current: rgb(0xF0, 0xBE, 0x59),
            error: rgb(0xC4, 0x2B, 0x2B),
            warning: rgb(0x9A, 0x67, 0x00),
            info: rgb(0x2E, 0x5B, 0x88),
        }
    }

    /// Classic Solarized Light palette.
    pub fn solarized_day() -> Self {
        Self {
            dark: false,
            chrome: rgb(0xEE, 0xE8, 0xD5),
            editor_bg: rgb(0xFD, 0xF6, 0xE3),
            border: rgb(0xDF, 0xD8, 0xC2),
            text: rgb(0x58, 0x6E, 0x75),
            muted: rgb(0x93, 0xA1, 0xA1),
            gutter: rgb(0x93, 0xA1, 0xA1),
            gutter_active: rgb(0x07, 0x36, 0x42),
            line_highlight: rgb(0xF5, 0xEF, 0xDC),
            line_separator: rgb(0xE7, 0xE0, 0xCC),
            selection: rgb(0xD6, 0xE4, 0xEA),
            caret: rgb(0x07, 0x36, 0x42),
            hover: rgb(0xE4, 0xDE, 0xCA),
            keyword: rgb(0x85, 0x99, 0x00),
            string: rgb(0x2A, 0xA1, 0x98),
            comment: rgb(0x93, 0xA1, 0xA1),
            function: rgb(0x26, 0x8B, 0xD2),
            type_name: rgb(0xB5, 0x89, 0x00),
            number: rgb(0xD3, 0x36, 0x82),
            punctuation: rgb(0x65, 0x7B, 0x83),
            operator: rgb(0x58, 0x6E, 0x75),
            attribute: rgb(0x6C, 0x71, 0xC4),
            property: rgb(0x26, 0x8B, 0xD2),
            builtin: rgb(0xCB, 0x4B, 0x16),
            macro_color: rgb(0xCB, 0x4B, 0x16),
            find_match: rgb(0xF5, 0xDE, 0x93),
            find_current: rgb(0xEE, 0xC3, 0x5E),
            error: rgb(0xDC, 0x32, 0x2F),
            warning: rgb(0xB5, 0x89, 0x00),
            info: rgb(0x26, 0x8B, 0xD2),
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
            line_separator: rgb(0x25, 0x25, 0x28),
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

    /// Deep slate-navy night theme with cool ice-blue and mint accents.
    pub fn midnight_ocean() -> Self {
        Self {
            dark: true,
            chrome: rgb(0x0E, 0x13, 0x1A),
            editor_bg: rgb(0x13, 0x19, 0x22),
            border: rgb(0x23, 0x2D, 0x3B),
            text: rgb(0xE6, 0xED, 0xF3),
            muted: rgb(0x7D, 0x8B, 0x99),
            gutter: rgb(0x56, 0x64, 0x73),
            gutter_active: rgb(0xC9, 0xD4, 0xE0),
            line_highlight: rgb(0x19, 0x21, 0x2D),
            line_separator: rgb(0x20, 0x29, 0x36),
            selection: rgb(0x26, 0x41, 0x5E),
            caret: rgb(0x79, 0xC0, 0xFF),
            hover: rgb(0x1E, 0x27, 0x35),
            keyword: rgb(0xFF, 0x7B, 0x72),
            string: rgb(0xA5, 0xD6, 0xFF),
            comment: rgb(0x6E, 0x7C, 0x8B),
            function: rgb(0xD2, 0xA8, 0xFF),
            type_name: rgb(0x79, 0xC0, 0xFF),
            number: rgb(0x7E, 0xE7, 0x87),
            punctuation: rgb(0xB6, 0xC2, 0xCF),
            operator: rgb(0xFF, 0x7B, 0x72),
            attribute: rgb(0xD2, 0xA8, 0xFF),
            property: rgb(0x79, 0xC0, 0xFF),
            builtin: rgb(0xFF, 0xA6, 0x57),
            macro_color: rgb(0xD2, 0xA8, 0xFF),
            find_match: rgb(0x4B, 0x3D, 0x19),
            find_current: rgb(0x7A, 0x5D, 0x1A),
            error: rgb(0xF8, 0x51, 0x49),
            warning: rgb(0xD2, 0x99, 0x22),
            info: rgb(0x58, 0xA6, 0xFF),
        }
    }

    /// Calm arctic slate night theme inspired by Nord.
    pub fn nordic_frost() -> Self {
        Self {
            dark: true,
            chrome: rgb(0x24, 0x29, 0x33),
            editor_bg: rgb(0x2E, 0x34, 0x40),
            border: rgb(0x3B, 0x42, 0x52),
            text: rgb(0xEC, 0xEF, 0xF4),
            muted: rgb(0x88, 0x92, 0xA4),
            gutter: rgb(0x61, 0x6E, 0x88),
            gutter_active: rgb(0xD8, 0xDE, 0xE9),
            line_highlight: rgb(0x35, 0x3C, 0x4A),
            line_separator: rgb(0x3B, 0x42, 0x52),
            selection: rgb(0x43, 0x4C, 0x5E),
            caret: rgb(0x88, 0xC0, 0xD0),
            hover: rgb(0x3B, 0x42, 0x52),
            keyword: rgb(0x81, 0xA1, 0xC1),
            string: rgb(0xA3, 0xBE, 0x8C),
            comment: rgb(0x6C, 0x7A, 0x96),
            function: rgb(0x88, 0xC0, 0xD0),
            type_name: rgb(0x8F, 0xBC, 0xBB),
            number: rgb(0xB4, 0x8E, 0xAD),
            punctuation: rgb(0xD8, 0xDE, 0xE9),
            operator: rgb(0x81, 0xA1, 0xC1),
            attribute: rgb(0xD0, 0x87, 0x70),
            property: rgb(0x88, 0xC0, 0xD0),
            builtin: rgb(0x5E, 0x81, 0xAC),
            macro_color: rgb(0xD0, 0x87, 0x70),
            find_match: rgb(0x5A, 0x4E, 0x33),
            find_current: rgb(0x80, 0x69, 0x3B),
            error: rgb(0xBF, 0x61, 0x6A),
            warning: rgb(0xEB, 0xCB, 0x8B),
            info: rgb(0x88, 0xC0, 0xD0),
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

/// A user-saved color profile persisted in `settings.toml` under `[[profiles]]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedColorProfile {
    pub name: String,
    pub dark: bool,
    pub chrome: String,
    pub editor_bg: String,
    pub border: String,
    pub text: String,
    pub muted: String,
    pub selection: String,
    pub line_highlight: String,
    pub line_separator: String,
    pub keyword: String,
    pub string: String,
    pub comment: String,
    pub function: String,
    pub type_name: String,
    pub number: String,
}

impl SavedColorProfile {
    pub fn from_colors(name: impl Into<String>, c: &EditorColors) -> Self {
        Self {
            name: name.into(),
            dark: c.dark,
            chrome: format_hex_color(c.chrome),
            editor_bg: format_hex_color(c.editor_bg),
            border: format_hex_color(c.border),
            text: format_hex_color(c.text),
            muted: format_hex_color(c.muted),
            selection: format_hex_color(c.selection),
            line_highlight: format_hex_color(c.line_highlight),
            line_separator: format_hex_color(c.line_separator),
            keyword: format_hex_color(c.keyword),
            string: format_hex_color(c.string),
            comment: format_hex_color(c.comment),
            function: format_hex_color(c.function),
            type_name: format_hex_color(c.type_name),
            number: format_hex_color(c.number),
        }
    }

    pub fn to_colors(&self) -> EditorColors {
        let base = if self.dark {
            EditorColors::twilight()
        } else {
            EditorColors::classic()
        };
        let text = parse_hex_color(&self.text).unwrap_or(base.text);
        let muted = parse_hex_color(&self.muted).unwrap_or(base.muted);
        let keyword = parse_hex_color(&self.keyword).unwrap_or(base.keyword);
        let editor_bg = parse_hex_color(&self.editor_bg).unwrap_or(base.editor_bg);
        let chrome = parse_hex_color(&self.chrome).unwrap_or(base.chrome);
        let border = parse_hex_color(&self.border).unwrap_or(base.border);
        let hover = blend_rgb(chrome, text, 0.08);
        EditorColors {
            dark: self.dark,
            chrome,
            editor_bg,
            border,
            text,
            muted,
            gutter: muted,
            gutter_active: text,
            line_highlight: parse_hex_color(&self.line_highlight).unwrap_or(base.line_highlight),
            line_separator: parse_hex_color(&self.line_separator).unwrap_or(base.line_separator),
            selection: parse_hex_color(&self.selection).unwrap_or(base.selection),
            caret: text,
            hover,
            keyword,
            string: parse_hex_color(&self.string).unwrap_or(base.string),
            comment: parse_hex_color(&self.comment).unwrap_or(base.comment),
            function: parse_hex_color(&self.function).unwrap_or(base.function),
            type_name: parse_hex_color(&self.type_name).unwrap_or(base.type_name),
            number: parse_hex_color(&self.number).unwrap_or(base.number),
            punctuation: blend_rgb(text, editor_bg, 0.25),
            operator: keyword,
            attribute: base.attribute,
            property: base.property,
            builtin: keyword,
            macro_color: base.macro_color,
            find_match: base.find_match,
            find_current: base.find_current,
            error: base.error,
            warning: base.warning,
            info: base.info,
        }
    }
}

pub fn format_hex_color(color: Color32) -> String {
    let [r, g, b, a] = color.to_srgba_unmultiplied();
    if a == 255 {
        format!("#{r:02X}{g:02X}{b:02X}")
    } else {
        format!("#{r:02X}{g:02X}{b:02X}{a:02X}")
    }
}

pub fn parse_hex_color(text: &str) -> Option<Color32> {
    let hex = text.trim().strip_prefix('#').unwrap_or(text.trim());
    match hex.len() {
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some(Color32::from_rgb(r, g, b))
        }
        8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
            Some(Color32::from_rgba_unmultiplied(r, g, b, a))
        }
        _ => None,
    }
}

fn blend_rgb(a: Color32, b: Color32, t: f32) -> Color32 {
    let [ar, ag, ab, _] = a.to_srgba_unmultiplied();
    let [br, bg, bb, _] = b.to_srgba_unmultiplied();
    let mix = |x: u8, y: u8| ((x as f32) * (1.0 - t) + (y as f32) * t).round() as u8;
    Color32::from_rgb(mix(ar, br), mix(ag, bg), mix(ab, bb))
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
        visuals.selection.stroke = Stroke::new(0.0, colors.text);
        visuals.text_cursor.blink = false;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_colors_and_saved_profiles_round_trip() {
        let c = Color32::from_rgba_unmultiplied(0xE9, 0xEC, 0xF0, 0xC0);
        assert_eq!(parse_hex_color(&format_hex_color(c)), Some(c));

        let opaque = Color32::from_rgb(0xFB, 0xF8, 0xF1);
        assert_eq!(format_hex_color(opaque), "#FBF8F1");
        assert_eq!(parse_hex_color("#FBF8F1"), Some(opaque));

        let saved = SavedColorProfile::from_colors("My Notebook", &EditorColors::paper_warm());
        let rebuilt = saved.to_colors();
        assert_eq!(rebuilt.editor_bg, EditorColors::paper_warm().editor_bg);
        assert_eq!(rebuilt.line_separator, EditorColors::paper_warm().line_separator);
        assert!(!rebuilt.dark);
    }

    #[test]
    fn all_builtin_profiles_resolve_by_id() {
        for &profile in BUILTIN_PROFILES {
            assert_eq!(BuiltinProfile::from_id(profile.id()), Some(profile));
            let _ = profile.colors(Theme::Light);
            let _ = profile.colors(Theme::Dark);
        }
    }
}
