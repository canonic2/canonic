//! Resolves semantic tokens and text styles; hosts choose terminal capabilities.

pub mod tokens;

use ratatui::style::{Color, Modifier, Style};
pub use tokens::{ColorMode, Colors, Symbols};

/// Background polarity for RGB and indexed tokens. ANSI 16 uses the host palette.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Theme {
    /// Dark palette.
    #[default]
    Dark,
    /// Light palette.
    Light,
}

/// Explicit design-system inputs; performs no environment reads or queries.
#[derive(Clone, Copy, Debug, Default)]
pub struct Presentation {
    /// Background polarity.
    pub theme: Theme,
    /// Color capability.
    pub colors: ColorMode,
    /// Decoration alphabet.
    pub symbols: Symbols,
}

impl Theme {
    /// Toggle background polarity.
    #[must_use]
    pub const fn toggled(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }
    /// Terminal-native presentation.
    #[must_use]
    pub fn presentation(self) -> Presentation {
        Presentation {
            theme: self,
            ..Presentation::default()
        }
    }
    /// Body style.
    #[must_use]
    pub fn base(self) -> Style {
        self.presentation().base()
    }
    /// Focused heading.
    #[must_use]
    pub fn focus(self) -> Style {
        self.presentation().focus()
    }
    /// Secondary text.
    #[must_use]
    pub fn muted(self) -> Style {
        self.presentation().muted()
    }
}

impl Presentation {
    /// Unified-diff row tint; limited profiles retain semantic signs and attributes.
    #[must_use]
    pub fn diff_line(self, added: bool) -> Style {
        let color = match (self.colors, self.theme, added) {
            (ColorMode::TrueColor, Theme::Dark, true) => Some(Color::Rgb(22, 54, 39)),
            (ColorMode::TrueColor, Theme::Dark, false) => Some(Color::Rgb(64, 31, 44)),
            (ColorMode::TrueColor, Theme::Light, true) => Some(Color::Rgb(223, 245, 230)),
            (ColorMode::TrueColor, Theme::Light, false) => Some(Color::Rgb(255, 230, 235)),
            (ColorMode::Ansi256, theme, true) => {
                Some(Color::Indexed(if theme == Theme::Light { 194 } else { 22 }))
            }
            (ColorMode::Ansi256, theme, false) => {
                Some(Color::Indexed(if theme == Theme::Light { 224 } else { 52 }))
            }
            _ => None,
        };
        color.map_or_else(
            || {
                Self::foreground(if added {
                    self.tokens().success
                } else {
                    self.tokens().error
                })
            },
            |c| self.base().bg(c),
        )
    }
    /// Changed-word emphasis with stronger tints or bold/underline fallbacks.
    #[must_use]
    pub fn diff_word(self, added: bool) -> Style {
        let color = match (self.colors, self.theme, added) {
            (ColorMode::TrueColor, Theme::Dark, true) => Some(Color::Rgb(36, 96, 66)),
            (ColorMode::TrueColor, Theme::Dark, false) => Some(Color::Rgb(125, 50, 70)),
            (ColorMode::TrueColor, Theme::Light, true) => Some(Color::Rgb(165, 225, 186)),
            (ColorMode::TrueColor, Theme::Light, false) => Some(Color::Rgb(255, 178, 194)),
            (ColorMode::Ansi256, theme, true) => {
                Some(Color::Indexed(if theme == Theme::Light { 157 } else { 28 }))
            }
            (ColorMode::Ansi256, theme, false) => {
                Some(Color::Indexed(if theme == Theme::Light { 217 } else { 88 }))
            }
            _ => None,
        };
        color.map_or_else(
            || {
                self.base()
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            },
            |c| {
                let style = self.base().bg(c).add_modifier(Modifier::BOLD);
                if self.colors == ColorMode::Ansi256 && self.theme == Theme::Dark {
                    style.fg(Color::Indexed(231))
                } else {
                    style
                }
            },
        )
    }
    /// Solid draft rule, distinct from its brighter label.
    #[must_use]
    pub fn message_line(self) -> Style {
        if matches!(self.colors, ColorMode::Ansi16 | ColorMode::NoColor) {
            self.muted()
        } else {
            Self::foreground(self.tokens().line)
        }
    }
    /// `line-info` (#495F81 / indexed 60) for recalled content.
    #[must_use]
    pub fn info_line(self) -> Style {
        let style = Self::foreground(self.tokens().line_info);
        if self.colors == ColorMode::Ansi16 {
            style
        } else {
            style.add_modifier(Modifier::DIM)
        }
    }
    /// Resolve the semantic palette for this profile.
    #[must_use]
    pub fn tokens(self) -> Colors {
        let dark = self.theme == Theme::Dark;
        // Supporting text, unavailable, focus, path, success, warning, error,
        // rule, surface and selection. Body ink and paper belong to the host.
        let roles = match self.colors {
            ColorMode::NoColor => [None; 10],
            ColorMode::Ansi16 => [
                None,
                Some(Color::DarkGray),
                Some(Color::Cyan),
                Some(Color::Blue),
                Some(Color::Green),
                Some(Color::Yellow),
                Some(Color::Red),
                None,
                None,
                None,
            ],
            ColorMode::Ansi256 => {
                let indices = if dark {
                    [250, 247, 86, 111, 120, 222, 210, 240, 235, 23]
                } else {
                    [239, 240, 23, 25, 22, 94, 88, 249, 254, 158]
                };
                indices.map(|n| Some(Color::Indexed(n)))
            }
            ColorMode::TrueColor => {
                let rgb: [u32; 10] = if dark {
                    [
                        0x00a5_b2c2,
                        0x0091_a1b4,
                        0x006f_e4d0,
                        0x0090_bdff,
                        0x0094_dfa6,
                        0x00ff_cc80,
                        0x00ff_999d,
                        0x0043_5366,
                        0x001a_2330,
                        0x0016_443f,
                    ]
                } else {
                    [
                        0x0049_5b70,
                        0x0053_6477,
                        0x0000_6554,
                        0x001b_51a2,
                        0x0011_6337,
                        0x0083_4600,
                        0x00a4_2341,
                        0x00a7_b6c5,
                        0x00e8_edf3,
                        0x00c3_efe5,
                    ]
                };
                rgb.map(|n| {
                    let [_, r, g, b] = n.to_be_bytes();
                    Some(Color::Rgb(r, g, b))
                })
            }
        };
        Colors {
            foreground: None,
            background: None,
            dim: roles[0],
            faded: roles[1],
            accent: roles[2],
            info: roles[3],
            success: roles[4],
            warning: roles[5],
            error: roles[6],
            line: roles[7],
            line_info: match self.colors {
                ColorMode::TrueColor => Some(Color::Rgb(73, 95, 129)),
                ColorMode::Ansi256 => Some(Color::Indexed(60)),
                ColorMode::Ansi16 => Some(Color::Blue),
                ColorMode::NoColor => None,
            },
            surface: roles[8],
            selection: roles[9],
        }
    }
    fn foreground(color: Option<Color>) -> Style {
        color.map_or_else(Style::default, |color| Style::default().fg(color))
    }
    /// Body text preserves terminal foreground and background.
    #[must_use]
    pub fn base(self) -> Style {
        Style::default()
    }
    /// Readable secondary text; ANSI 16 uses default foreground with faint.
    #[must_use]
    pub fn muted(self) -> Style {
        if self.colors == ColorMode::Ansi16 {
            self.base().fg(Color::Reset).add_modifier(Modifier::DIM)
        } else {
            Self::foreground(self.tokens().dim)
        }
    }
    /// Obscured live content; attribute-only hosts fade without color overrides.
    #[must_use]
    pub fn faded(self) -> Style {
        if self.colors == ColorMode::NoColor {
            self.base()
        } else if self.colors == ColorMode::Ansi16 {
            self.muted()
        } else {
            Self::foreground(self.tokens().faded)
        }
    }
    /// Unavailable controls use faded styling; retain a reason or an
    /// explicit marker when presenting their availability without color.
    #[must_use]
    pub fn disabled(self) -> Style {
        if self.colors == ColorMode::Ansi16 {
            self.muted()
        } else {
            self.faded()
        }
    }
    /// Accent without emphasis.
    #[must_use]
    pub fn accent(self) -> Style {
        Self::foreground(self.tokens().accent)
    }
    /// Container heading, without the reverse emphasis reserved for focused fields.
    #[must_use]
    pub fn heading(self) -> Style {
        self.base()
            .fg(Color::Reset)
            .add_modifier(Modifier::BOLD)
            .remove_modifier(Modifier::DIM | Modifier::REVERSED)
    }
    /// The current question stays distinct from the answer and keyboard hints.
    pub(crate) fn prompt_heading(self) -> Style {
        let color = match (self.colors, self.theme) {
            (ColorMode::NoColor, _) => return self.heading(),
            (ColorMode::Ansi16, _) => Color::Magenta,
            (ColorMode::Ansi256, Theme::Dark) => Color::Indexed(212),
            (ColorMode::Ansi256, Theme::Light) => Color::Indexed(125),
            (ColorMode::TrueColor, Theme::Dark) => Color::Rgb(255, 153, 214),
            (ColorMode::TrueColor, Theme::Light) => Color::Rgb(150, 32, 100),
        };
        self.heading().fg(color)
    }

    pub(crate) fn shortcut(self) -> Style {
        self.heading().patch(self.info())
    }
    /// Focused heading; reverse emphasis in no-color mode.
    #[must_use]
    pub fn focus(self) -> Style {
        let style = self.accent().add_modifier(Modifier::BOLD);
        if self.colors == ColorMode::NoColor {
            style.add_modifier(Modifier::REVERSED)
        } else {
            style
        }
    }
    /// Warning text, meaningful without color.
    #[must_use]
    pub fn warning(self) -> Style {
        Self::foreground(self.tokens().warning).add_modifier(Modifier::BOLD)
    }
    /// Failed or dangerous content, preserving defaults in no-color mode.
    #[must_use]
    pub fn error(self) -> Style {
        Self::foreground(self.tokens().error)
    }
    /// Informational controls and source metadata, including plain ANSI 16 blue.
    #[must_use]
    pub fn info(self) -> Style {
        Self::foreground(self.tokens().info)
    }
    /// Selection tint or reverse fallback.
    #[must_use]
    pub fn selection(self) -> Style {
        self.tokens().selection.map_or_else(
            || self.base().add_modifier(Modifier::REVERSED),
            |color| self.base().bg(color),
        )
    }

    pub(crate) fn boxed_marks(self) -> bool {
        self.colors == ColorMode::NoColor || self.symbols == Symbols::Ascii
    }

    pub(crate) fn mark(self, checked: bool, disabled: bool) -> &'static str {
        match (self.boxed_marks(), checked, disabled) {
            (true, _, true) => "[-]",
            (true, true, _) => "[x]",
            (true, false, _) => "[ ]",
            (false, true, _) => "◉",
            (false, false, _) => "○",
        }
    }

    /// A row cursor is separate from a check mark, digit or expansion glyph.
    pub(crate) fn cursor(self) -> Style {
        if self.colors == ColorMode::TrueColor {
            self.accent()
                .add_modifier(Modifier::BOLD)
                .remove_modifier(Modifier::DIM)
        } else {
            self.base()
                .fg(Color::Reset)
                .add_modifier(Modifier::BOLD)
                .remove_modifier(Modifier::DIM)
        }
    }

    pub(crate) fn detail(self, selected: bool) -> Style {
        if !selected {
            self.muted()
        } else if self.colors != ColorMode::TrueColor {
            self.base().fg(Color::Reset).remove_modifier(Modifier::DIM)
        } else {
            self.muted().remove_modifier(Modifier::DIM)
        }
    }

    pub(crate) fn success(self) -> Style {
        Self::foreground(self.tokens().success)
    }

    /// Input and panel paper. Limited terminals keep the host's background.
    pub(crate) fn field(self) -> Style {
        let ink = match (self.colors, self.theme) {
            (ColorMode::TrueColor, Theme::Dark) => Color::Rgb(228, 234, 241),
            (ColorMode::TrueColor, Theme::Light) => Color::Rgb(32, 41, 51),
            (ColorMode::Ansi256, Theme::Dark) => Color::Indexed(255),
            (ColorMode::Ansi256, Theme::Light) => Color::Indexed(235),
            _ => return self.base(),
        };
        self.tokens()
            .surface
            .map_or_else(Style::default, |c| self.base().fg(ink).bg(c))
    }

    /// Selected list row, with reverse fallback when tint is unavailable.
    #[must_use]
    pub fn surface(self) -> Style {
        self.tokens().surface.map_or_else(
            || self.base().add_modifier(Modifier::REVERSED),
            |color| self.base().bg(color),
        )
    }
}
