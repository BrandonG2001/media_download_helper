//! Colour themes: Dark (default), Light, Dark Blue and Gray.

use eframe::egui::{Color32, Context, Theme, Visuals};
use serde::{Deserialize, Serialize};

/// A selectable colour theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ThemeChoice {
    /// egui's standard dark theme.
    #[default]
    Dark,
    /// egui's standard light theme.
    Light,
    /// Dark theme tinted navy blue.
    DarkBlue,
    /// Lower-contrast neutral gray.
    Gray,
}

/// Fill colours used to derive a custom dark theme.
struct Palette {
    panel: Color32,
    window: Color32,
    extreme: Color32,
    widget: Color32,
    hovered: Color32,
    selection: Color32,
}

impl ThemeChoice {
    /// Every theme, in menu order.
    pub const ALL: [Self; 4] = [Self::Dark, Self::Light, Self::DarkBlue, Self::Gray];

    /// Menu label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::DarkBlue => "Dark Blue",
            Self::Gray => "Gray",
        }
    }

    /// Apply this theme to the whole application.
    ///
    /// # Arguments
    ///
    /// * `ctx` - The egui context shared by every widget
    pub fn apply(self, ctx: &Context) {
        let (theme, visuals) = match self {
            Self::Dark => (Theme::Dark, Visuals::dark()),
            Self::Light => (Theme::Light, Visuals::light()),
            Self::DarkBlue => (
                Theme::Dark,
                tinted(&Palette {
                    panel: Color32::from_rgb(16, 24, 40),
                    window: Color32::from_rgb(20, 31, 52),
                    extreme: Color32::from_rgb(10, 16, 28),
                    widget: Color32::from_rgb(30, 45, 75),
                    hovered: Color32::from_rgb(42, 62, 102),
                    selection: Color32::from_rgb(37, 99, 235),
                }),
            ),
            Self::Gray => (
                Theme::Dark,
                tinted(&Palette {
                    panel: Color32::from_rgb(58, 58, 60),
                    window: Color32::from_rgb(66, 66, 68),
                    extreme: Color32::from_rgb(44, 44, 46),
                    widget: Color32::from_rgb(82, 82, 86),
                    hovered: Color32::from_rgb(98, 98, 104),
                    selection: Color32::from_rgb(110, 118, 140),
                }),
            ),
        };
        ctx.set_theme(theme);
        ctx.set_visuals_of(theme, visuals);
    }
}

/// Build a dark theme variant from a palette.
fn tinted(palette: &Palette) -> Visuals {
    let mut visuals = Visuals::dark();
    visuals.panel_fill = palette.panel;
    visuals.window_fill = palette.window;
    visuals.extreme_bg_color = palette.extreme;
    visuals.faint_bg_color = palette.window;
    visuals.selection.bg_fill = palette.selection;
    let widgets = &mut visuals.widgets;
    for (state, fill) in [
        (&mut widgets.noninteractive, palette.panel),
        (&mut widgets.inactive, palette.widget),
        (&mut widgets.hovered, palette.hovered),
        (&mut widgets.active, palette.selection),
        (&mut widgets.open, palette.hovered),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
    }
    visuals
}
