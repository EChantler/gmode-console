//! The console's colours, so every adapter draws the same console. Convert [`Rgba`] to the engine's colour type
//! (`raylib::Color::new(c.r, c.g, c.b, c.a)`, `bevy::Color::srgba_u8(c.r, c.g, c.b, c.a)`).

/// An sRGB colour, 0 to 255 per channel, alpha last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

/// An opaque colour.
pub const fn rgb(r: u8, g: u8, b: u8) -> Rgba {
    Rgba { r, g, b, a: 255 }
}

/// A colour with alpha.
pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Rgba {
    Rgba { r, g, b, a }
}

/// The panel's background (translucent: the game shows through).
pub const PANEL: Rgba = rgba(8, 10, 18, 225);
/// The panel's border.
pub const PANEL_BORDER: Rgba = rgb(70, 80, 110);
/// The rules under the header and over the footer.
pub const RULE: Rgba = rgb(50, 58, 80);
/// The active view's tab, and the selected bead's line.
pub const HIGHLIGHT: Rgba = rgb(45, 55, 85);
/// The active tab's name, and the input line.
pub const BRIGHT: Rgba = rgb(245, 245, 245);
/// An inactive tab's name, and the "Tab" key hint.
pub const TAB: Rgba = rgb(110, 118, 145);
/// The header after the tabs: connection, keys, the last turn's cost.
pub const HEADER: Rgba = rgb(150, 160, 190);
/// The status line while a permission prompt waits for y/n.
pub const PERMISSION: Rgba = rgb(255, 220, 90);
/// Quiet text: "Reading beads...", "3 more below".
pub const DIM: Rgba = rgb(130, 130, 140);
/// The hint's background in the corner while the console is closed.
pub const HINT_BACKGROUND: Rgba = rgba(8, 10, 18, 180);
/// The hint's text.
pub const HINT: Rgba = rgb(170, 175, 200);
/// The version in the bottom-left corner while the console is closed.
pub const CORNER_VERSION: Rgba = rgba(150, 155, 175, 150);
/// Nothing: a status line with nothing to say.
pub const NONE: Rgba = rgba(0, 0, 0, 0);
