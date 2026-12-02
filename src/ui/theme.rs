//! Colours and egui style. One restrained accent on graphite (dark) or paper (light).

use egui::{Color32, Context, CornerRadius, FontId, Stroke, TextStyle, Theme, Ui, Visuals};

use crate::store::Theme as Pref;

#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: Color32,
    pub panel: Color32,
    pub raised: Color32,
    pub hover: Color32,
    pub line: Color32,
    pub text: Color32,
    pub weak: Color32,
    pub accent: Color32,
    pub on_accent: Color32,
    pub danger: Color32,
    pub danger_bg: Color32,
}

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

pub const DARK: Palette = Palette {
    bg: rgb(0x0f, 0x11, 0x14),
    panel: rgb(0x15, 0x18, 0x1c),
    raised: rgb(0x1e, 0x22, 0x27),
    hover: rgb(0x26, 0x2b, 0x31),
    line: rgb(0x2a, 0x30, 0x37),
    text: rgb(0xe8, 0xea, 0xed),
    weak: rgb(0x8d, 0x96, 0xa0),
    accent: rgb(0x35, 0xc2, 0xa1),
    on_accent: rgb(0x06, 0x20, 0x1a),
    danger: rgb(0xf0, 0x6a, 0x5e),
    danger_bg: rgb(0x3a, 0x1c, 0x1a),
};

pub const LIGHT: Palette = Palette {
    bg: rgb(0xf5, 0xf6, 0xf7),
    panel: rgb(0xff, 0xff, 0xff),
    raised: rgb(0xec, 0xee, 0xf0),
    hover: rgb(0xe2, 0xe5, 0xe8),
    line: rgb(0xd7, 0xdb, 0xe0),
    text: rgb(0x16, 0x19, 0x1d),
    weak: rgb(0x62, 0x6b, 0x75),
    accent: rgb(0x0b, 0x8a, 0x72),
    on_accent: rgb(0xff, 0xff, 0xff),
    danger: rgb(0xc0, 0x39, 0x2b),
    danger_bg: rgb(0xfb, 0xe4, 0xe1),
};

impl Palette {
    pub fn of(ui: &Ui) -> Self {
        if ui.visuals().dark_mode { DARK } else { LIGHT }
    }

    fn visuals(self, dark: bool) -> Visuals {
        let mut v = if dark {
            Visuals::dark()
        } else {
            Visuals::light()
        };
        v.panel_fill = self.bg;
        v.window_fill = self.panel;
        v.extreme_bg_color = self.raised;
        v.faint_bg_color = self.raised;
        v.window_stroke = Stroke::new(1.0, self.line);
        v.override_text_color = Some(self.text);
        v.hyperlink_color = self.accent;
        v.selection.bg_fill = self.accent.gamma_multiply(0.35);
        v.selection.stroke = Stroke::new(1.0, self.accent);
        let r = CornerRadius::same(7);
        for w in [
            &mut v.widgets.noninteractive,
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.corner_radius = r;
        }
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, self.line);
        v.widgets.inactive.bg_fill = self.raised;
        v.widgets.inactive.weak_bg_fill = self.raised;
        v.widgets.inactive.bg_stroke = Stroke::new(1.0, self.line);
        v.widgets.hovered.bg_fill = self.hover;
        v.widgets.hovered.weak_bg_fill = self.hover;
        v.widgets.hovered.bg_stroke = Stroke::new(1.0, self.weak);
        v.widgets.active.bg_fill = self.hover;
        v.widgets.active.weak_bg_fill = self.hover;
        v.widgets.open.bg_fill = self.hover;
        v.window_corner_radius = CornerRadius::same(12);
        v.menu_corner_radius = CornerRadius::same(10);
        v
    }
}

/// Install the style once per theme choice (cheap to call every frame).
pub fn apply(ctx: &Context, pref: Pref) {
    let key = egui::Id::unique("undertow-theme-applied");
    let applied: Option<u8> = ctx.data(|d| d.get_temp(key));
    let want = pref as u8 + 1;
    if applied == Some(want) {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(key, want));
    ctx.set_visuals_of(Theme::Dark, DARK.visuals(true));
    ctx.set_visuals_of(Theme::Light, LIGHT.visuals(false));
    for theme in [Theme::Dark, Theme::Light] {
        ctx.style_mut_of(theme, |s| {
            s.spacing.item_spacing = egui::vec2(8.0, 6.0);
            s.spacing.button_padding = egui::vec2(12.0, 6.0);
            s.spacing.interact_size.y = 28.0;
            s.text_styles
                .insert(TextStyle::Body, FontId::proportional(14.0));
            s.text_styles
                .insert(TextStyle::Button, FontId::proportional(14.0));
            s.text_styles
                .insert(TextStyle::Heading, FontId::proportional(24.0));
            s.text_styles
                .insert(TextStyle::Small, FontId::proportional(11.5));
            s.text_styles
                .insert(TextStyle::Monospace, FontId::monospace(13.0));
        });
    }
    ctx.set_theme(match pref {
        Pref::System => egui::ThemePreference::System,
        Pref::Dark => egui::ThemePreference::Dark,
        Pref::Light => egui::ThemePreference::Light,
    });
}
