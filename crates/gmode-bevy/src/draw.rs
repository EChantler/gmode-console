//! Drawing the console with `bevy_ui`. [`draw`] lays the console out as the reference console (gmode-raylib) does,
//! as a list of rectangles, dots and text runs in logical pixels; [`Canvas`] keeps a pool of absolutely placed UI
//! nodes in step with that list, touching only the nodes whose item changed.
//!
//! The text is Bevy's default font, Fira Mono (ASCII only, every glyph 0.6 em wide), so widths are counted rather
//! than measured, and other characters are drawn as their nearest ASCII ([`gmode_client::text::ascii`]).

use crate::Console;
use bevy::prelude::*;
use bevy::text::FontSize;
use bevy::ui::ComputedUiRenderTargetInfo;
use gmode_client::beads::{self, DetailPage, ListPage, ListRow, Style};
use gmode_client::footer::{self, Join, Tone};
use gmode_client::style::{self, Rgba};
use gmode_client::text::{ascii, fit};
use gmode_client::{Client, LineKind, Tab};

/// The console's text size, in logical pixels.
pub(crate) const FONT: f32 = 18.0;
/// The small text: the "Tab" key hint and the version in the corner.
pub(crate) const SMALL: f32 = 11.0;
pub(crate) const LINE_H: f32 = 22.0;
pub(crate) const PAD: f32 = 12.0;
/// Fira Mono's advance, in ems.
const ADVANCE: f32 = 0.6;
/// The footer strip's text and lines, smaller than the rest.
const FOOTER_FONT: f32 = 14.0;
const FOOTER_LINE_H: f32 = 17.0;
/// The footer's dots sit at the middle of the lower-case letters.
const DOT_Y: f32 = 9.5;

/// What the console draws, in logical pixels from the top-left corner.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Item {
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: Rgba,
        border: Option<Rgba>,
    },
    /// A round dot centred on (x, y).
    Dot { x: f32, y: f32, r: f32, color: Rgba },
    /// One line of ASCII text, its top-left corner at (x, y).
    Text {
        x: f32,
        y: f32,
        size: f32,
        text: String,
        color: Rgba,
    },
}

impl Item {
    /// Rectangles under dots under text.
    fn layer(&self) -> usize {
        match self {
            Item::Rect { .. } => 0,
            Item::Dot { .. } => 1,
            Item::Text { .. } => 2,
        }
    }
}

/// The width of ASCII `s` at `size`.
pub(crate) fn width(s: &str, size: f32) -> f32 {
    s.chars().count() as f32 * ADVANCE * size
}

/// The width of `s` as the console draws it: the client's `measure`.
pub(crate) fn measure(s: &str) -> f32 {
    width(&ascii(s), FONT)
}

/// `s` as drawn, cut with "..." to fit `w`.
fn fit_px(s: &str, w: f32) -> String {
    fit(&ascii(s), w, &|t| width(t, FONT))
}

#[derive(Default)]
struct Items(Vec<Item>);

impl Items {
    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Rgba) {
        self.0.push(Item::Rect {
            x,
            y,
            w,
            h,
            color,
            border: None,
        });
    }

    fn text(&mut self, x: f32, y: f32, size: f32, text: &str, color: Rgba) {
        if !text.is_empty() && color.a > 0 {
            self.0.push(Item::Text {
                x,
                y,
                size,
                text: text.to_string(),
                color,
            });
        }
    }

    /// A one-pixel rule `w` wide.
    fn rule(&mut self, x: f32, y: f32, w: f32) {
        self.rect(x, y, w, 1.0, style::RULE);
    }
}

/// The console for a window (or image) `sw` by `sh` logical pixels: the panel over the bottom two thirds while it's
/// open, else the version in the bottom-left corner and the hint in the bottom-right one.
pub(crate) fn draw(client: &mut Client, sw: f32, sh: f32) -> Vec<Item> {
    let mut d = Items::default();
    let spinner = client.spinner();
    let caret = client.caret_on();
    let view = client.view();
    if !view.open {
        if let Some(v) = view.version_label() {
            d.text(6.0, sh - 16.0, SMALL, &ascii(&v), style::CORNER_VERSION);
        }
        let hint = ascii(&view.hint(spinner));
        let hw = width(&hint, FONT);
        d.rect(
            sw - hw - 2.0 * PAD,
            sh - LINE_H - PAD,
            hw + PAD,
            LINE_H + 4.0,
            style::HINT_BACKGROUND,
        );
        d.text(
            sw - hw - PAD - PAD / 2.0,
            sh - LINE_H - PAD + 2.0,
            FONT,
            &hint,
            style::HINT,
        );
        return d.0;
    }

    let panel_y = (sh / 3.0).floor();
    let (panel_w, panel_h) = (sw - 2.0 * PAD, sh - panel_y - PAD);
    d.0.push(Item::Rect {
        x: PAD,
        y: panel_y,
        w: panel_w,
        h: panel_h,
        color: style::PANEL,
        border: Some(style::PANEL_BORDER),
    });
    let (x, w) = (2.0 * PAD, panel_w - 2.0 * PAD);
    let top = panel_y + PAD / 2.0;
    let bottom = panel_y + panel_h - PAD / 2.0;
    let tab = view.tab;

    // header: the view tabs, then the connection and keys
    let mut hx = x;
    for (t, name) in Tab::ALL {
        let tw = width(name, FONT) + 12.0;
        let active = tab == t;
        if active {
            d.rect(hx, top - 1.0, tw, LINE_H, style::HIGHLIGHT);
        }
        let c = if active { style::BRIGHT } else { style::TAB };
        d.text(hx + 6.0, top, FONT, name, c);
        hx += tw + 4.0;
    }
    d.text(hx + 2.0, top + 6.0, SMALL, "Tab", style::TAB);
    hx += width("Tab", SMALL) + 6.0;
    d.text(
        hx,
        top,
        FONT,
        &fit_px(&view.header(), x + w - hx),
        style::HEADER,
    );
    d.rule(x, top + LINE_H, w);

    // the footer strip, then the input (or the Beads view's keys) and status lines above it
    let strip = view.footer(w, &|s| width(&ascii(s), FOOTER_FONT));
    let footer_y = bottom - strip.lines as f32 * FOOTER_LINE_H;
    d.rule(x, footer_y - 4.0, w);
    draw_footer(&mut d, &strip, x, footer_y);
    let input_y = footer_y - 6.0 - LINE_H;
    let status_y = input_y - LINE_H;
    let body_top = top + LINE_H + 6.0;
    let rows = ((status_y - body_top) / LINE_H).floor().max(1.0) as usize;

    match tab {
        Tab::Changes => {
            let (status, c) = view.changes_status(spinner);
            d.text(x, status_y, FONT, &fit_px(&status, w), c);
            let hint = fit_px(gmode_client::CHANGES_HINT, w);
            d.text(x, input_y, FONT, &hint, LineKind::Tool.color());
            let page = client.changes_page(w, rows, &measure);
            for (row, (kind, text)) in page.lines.iter().enumerate() {
                let y = body_top + row as f32 * LINE_H;
                d.text(x, y, FONT, &ascii(text), kind.color());
            }
        }
        Tab::Beads => {
            let (status, c) = view.beads_status(spinner);
            d.text(x, status_y, FONT, &fit_px(&status, w), c);
            let hint = fit_px(view.beads.hint(), w);
            d.text(x, input_y, FONT, &hint, LineKind::Tool.color());
            if view.beads.detail.is_some() {
                draw_bead(&mut d, client, x, body_top, w, rows);
            } else {
                draw_beads(&mut d, client, x, body_top, w, rows);
            }
        }
        Tab::Console => {
            if let Some((status, c)) = view.status(spinner) {
                d.text(x, status_y, FONT, &fit_px(&status, w), c);
            }
            let line = view.input_line(w, &measure);
            d.text(x, input_y, FONT, &ascii(&line.text), style::BRIGHT);
            if caret {
                let cx = x + measure(&line.before);
                let cy = input_y + FONT;
                d.rect(cx, cy, measure(&line.under), 2.0, style::BRIGHT);
            }
            let page = client.transcript_page(w, rows, &measure);
            for (row, (kind, text)) in page.lines.iter().enumerate() {
                let y = body_top + row as f32 * LINE_H;
                d.text(x, y, FONT, &ascii(text), kind.color());
            }
            if page.below > 0 {
                let more = format!("{} more below (PageDown)", page.below);
                let mx = x + w - width(&more, FONT);
                d.text(mx, status_y, FONT, &more, LineKind::Tool.color());
            }
        }
    }
    d.0
}

/// The Beads list: `id  P2  type  title`, grouped, the selection highlighted.
fn draw_beads(d: &mut Items, client: &mut Client, x: f32, top: f32, w: f32, n: usize) {
    let beads = client.view().beads.beads();
    let widest = |f: &dyn Fn(&gmode_client::protocol::Bead) -> &str| {
        beads.iter().map(|b| measure(f(b))).fold(0.0, f32::max)
    };
    let id_w = widest(&|b| &b.id) + beads::COL_GAP;
    let type_w = widest(&|b| &b.issue_type) + beads::COL_GAP;
    let p_w = width("P0", FONT) + beads::COL_GAP;
    let title_x = x + beads::INDENT + id_w + p_w + type_w;
    let title_w = (x + w - title_x).max(0.0);
    match client.beads_list_page(n) {
        ListPage::Message(lines) => {
            for (row, (text, c)) in lines.iter().enumerate() {
                d.text(x, top + row as f32 * LINE_H, FONT, &fit_px(text, w), *c);
            }
        }
        ListPage::Rows(rows) => {
            for (row, line) in rows.iter().enumerate() {
                let y = top + row as f32 * LINE_H;
                match line {
                    ListRow::Header(label, c) => d.text(x, y, FONT, &ascii(label), *c),
                    ListRow::Bead { bead, selected } => {
                        if *selected {
                            d.rect(x - 4.0, y - 1.0, w + 8.0, LINE_H, style::HIGHLIGHT);
                        }
                        let mut cx = x + beads::INDENT;
                        d.text(cx, y, FONT, &ascii(&bead.id), beads::ID);
                        cx += id_w;
                        let p = format!("P{}", bead.priority);
                        d.text(cx, y, FONT, &p, beads::priority_color(bead.priority));
                        cx += p_w;
                        d.text(cx, y, FONT, &ascii(&bead.issue_type), Style::Meta.color());
                        let title = fit_px(&bead.title, title_w);
                        d.text(title_x, y, FONT, &title, beads::title_color(bead));
                    }
                }
            }
        }
    }
}

/// The opened bead, wrapped and scrolled.
fn draw_bead(d: &mut Items, client: &mut Client, x: f32, top: f32, w: f32, n: usize) {
    match client.beads_detail_page(w, beads::INDENT, n, &measure) {
        None => {}
        Some(DetailPage::Reading(title)) => {
            d.text(x, top, FONT, &fit_px(&title, w), Style::Title.color());
            d.text(x, top + LINE_H, FONT, "Reading...", style::DIM);
        }
        Some(DetailPage::Lines { lines, below }) => {
            for (row, (s, text)) in lines.iter().enumerate() {
                let indent = if s.indented() { beads::INDENT } else { 0.0 };
                let y = top + row as f32 * LINE_H;
                d.text(x + indent, y, FONT, &ascii(text), s.color());
            }
            if below > 0 {
                let more = format!("{below} more (Down)");
                let y = top + (n as f32 - 1.0) * LINE_H;
                d.text(x + w - width(&more, FONT), y, FONT, &more, style::DIM);
            }
        }
    }
}

fn draw_footer(d: &mut Items, strip: &footer::Footer, x: f32, y: f32) {
    for (seg, (line, sx)) in strip.segments.iter().zip(strip.places) {
        let mut px = x + sx;
        let py = y + line as f32 * FOOTER_LINE_H;
        for p in seg {
            match p.join {
                Join::Start => {}
                Join::Dot => {
                    let dw = width(footer::DOT, FOOTER_FONT);
                    d.0.push(Item::Dot {
                        x: px + dw / 2.0,
                        y: py + DOT_Y,
                        r: 1.5,
                        color: Tone::Dim.color(),
                    });
                    px += dw;
                }
                Join::Gap => px += width(footer::GAP, FOOTER_FONT),
            }
            let text = ascii(&p.text);
            d.text(px, py, FOOTER_FONT, &text, p.tone.color());
            px += width(&text, FOOTER_FONT);
        }
    }
}

// ---- the UI nodes ----

/// The console's root node: zero-sized at the top-left corner, so it blocks no picking, with everything absolutely
/// placed in three layers under it, over all the game's UI.
#[derive(Component)]
pub(crate) struct ConsoleRoot;

/// The console's nodes: the root, a layer per [`Item`] kind, and each layer's pool with the item it shows.
#[derive(Resource)]
pub(crate) struct Canvas {
    pub(crate) root: Entity,
    layers: [Entity; 3],
    slots: [Vec<(Entity, Option<Item>)>; 3],
}

pub(crate) fn spawn_canvas(mut commands: Commands) {
    let at_origin = || Node {
        position_type: PositionType::Absolute,
        left: px(0.0),
        top: px(0.0),
        width: px(0.0),
        height: px(0.0),
        ..default()
    };
    let root = commands
        .spawn((
            Name::new("gmode console"),
            ConsoleRoot,
            at_origin(),
            GlobalZIndex(i32::MAX),
            Visibility::Inherited,
        ))
        .id();
    let layers = [0, 1, 2].map(|_| commands.spawn((at_origin(), ChildOf(root))).id());
    commands.insert_resource(Canvas {
        root,
        layers,
        slots: Default::default(),
    });
}

/// `PostUpdate`, before the UI's layout: lays the console out for the size of the UI's target.
pub(crate) fn draw_console(
    mut commands: Commands,
    mut console: ResMut<Console>,
    canvas: Option<ResMut<Canvas>>,
    targets: Query<&ComputedUiRenderTargetInfo, With<ConsoleRoot>>,
) {
    let Some(mut canvas) = canvas else { return };
    let Ok(target) = targets.get(canvas.root) else {
        return;
    };
    let size = target.logical_size();
    if !(size.x >= 1.0 && size.y >= 1.0) {
        return;
    }
    let items = draw(console.client_mut(), size.x, size.y);
    canvas.show(&mut commands, items);
}

impl Canvas {
    /// Makes the nodes show `items`: a changed item's node gets new components, unused nodes are hidden.
    fn show(&mut self, commands: &mut Commands, items: Vec<Item>) {
        let mut by_layer: [Vec<Item>; 3] = Default::default();
        for item in items {
            by_layer[item.layer()].push(item);
        }
        for (layer, items) in by_layer.into_iter().enumerate() {
            let slots = &mut self.slots[layer];
            let n = items.len();
            for (i, item) in items.into_iter().enumerate() {
                if i == slots.len() {
                    let e = commands
                        .spawn((
                            Node {
                                display: Display::None,
                                ..default()
                            },
                            ChildOf(self.layers[layer]),
                        ))
                        .id();
                    slots.push((e, None));
                }
                let (e, shown) = &mut slots[i];
                if shown.as_ref() != Some(&item) {
                    insert(commands.entity(*e), &item);
                    *shown = Some(item);
                }
            }
            for (e, shown) in &mut slots[n..] {
                if shown.take().is_some() {
                    commands.entity(*e).insert(Node {
                        display: Display::None,
                        ..default()
                    });
                }
            }
        }
    }
}

fn color(c: Rgba) -> Color {
    Color::srgba_u8(c.r, c.g, c.b, c.a)
}

fn insert(mut e: EntityCommands, item: &Item) {
    let at = |x: f32, y: f32| Node {
        position_type: PositionType::Absolute,
        left: px(x),
        top: px(y),
        ..default()
    };
    match item {
        Item::Rect {
            x,
            y,
            w,
            h,
            color: c,
            border,
        } => {
            e.insert((
                Node {
                    width: px(*w),
                    height: px(*h),
                    border: UiRect::all(px(if border.is_some() { 1.0 } else { 0.0 })),
                    ..at(*x, *y)
                },
                BackgroundColor(color(*c)),
                BorderColor::all(color(border.unwrap_or(*c))),
            ));
        }
        Item::Dot { x, y, r, color: c } => {
            e.insert((
                Node {
                    width: px(2.0 * r),
                    height: px(2.0 * r),
                    border_radius: BorderRadius::MAX,
                    ..at(x - r, y - r)
                },
                BackgroundColor(color(*c)),
            ));
        }
        Item::Text {
            x,
            y,
            size,
            text,
            color: c,
        } => {
            e.insert((
                at(*x, *y),
                Text::new(text.clone()),
                TextFont {
                    font_size: FontSize::Px(*size),
                    ..default()
                },
                TextColor(color(*c)),
                TextLayout::no_wrap(),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gmode_client::Input;

    /// A console that's active (it tries a port nothing listens on), for drawing.
    fn console() -> Client {
        let dir = std::env::temp_dir().join(format!("gmode-bevy-draw-{}", std::process::id()));
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        Client::connect(format!("127.0.0.1:{port}"), dir)
    }

    fn texts(items: &[Item]) -> Vec<&str> {
        items
            .iter()
            .filter_map(|i| match i {
                Item::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn closed_the_console_is_a_hint_in_the_corner() {
        let mut c = console();
        let items = draw(&mut c, 1024.0, 680.0);
        assert_eq!(texts(&items), ["` console  (gmode not connected)"]);
        let Item::Text { x, y, text, .. } = &items[1] else {
            panic!("{items:?}")
        };
        assert!(x + width(text, FONT) <= 1024.0 - PAD && *y > 600.0);
    }

    #[test]
    fn open_it_fills_the_bottom_two_thirds_and_fits_the_width() {
        let mut c = console();
        c.set_open(true);
        c.input(&Input {
            chars: "make the orb orange and much bigger, then run gmode restart please"
                .chars()
                .collect(),
            ..Input::default()
        });
        for (sw, sh) in [(1024.0, 680.0), (390.0, 600.0)] {
            let items = draw(&mut c, sw, sh);
            let Item::Rect { x, y, w, h, .. } = items[0] else {
                panic!("{items:?}")
            };
            assert_eq!(
                (x, y, x + w, y + h),
                (PAD, (sh / 3.0).floor(), sw - PAD, sh - PAD)
            );
            for item in &items {
                if let Item::Text { x, text, size, .. } = item {
                    assert!(
                        *x >= 2.0 * PAD && x + width(text, *size) <= sw - 2.0 * PAD + 0.01,
                        "{text:?} at {x}"
                    );
                }
            }
            let t = texts(&items);
            assert!(
                t.contains(&"Console") && t.contains(&"Beads") && t.contains(&"Tab"),
                "{t:?}"
            );
            // the input's tail
            assert!(
                t.iter().any(|s| s.contains("gmode restart please")),
                "{t:?}"
            );
            assert!(t.iter().any(|s| s.starts_with("spend")), "{t:?}");
        }
    }

    #[test]
    fn the_layers_put_text_over_dots_over_rectangles() {
        let r = Item::Rect {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
            color: style::PANEL,
            border: None,
        };
        let d = Item::Dot {
            x: 0.0,
            y: 0.0,
            r: 2.0,
            color: style::PANEL,
        };
        let t = Item::Text {
            x: 0.0,
            y: 0.0,
            size: FONT,
            text: "a".into(),
            color: style::PANEL,
        };
        assert!(r.layer() < d.layer() && d.layer() < t.layer());
        assert_eq!(measure("a \u{2014} b"), width("a - b", FONT));
    }
}
