//! The gmode console for raylib games: a panel over the game where you prompt Claude Code, which edits the game
//! while it runs under `gmode`. This crate is the raylib half (keys in, drawing out); the console itself is
//! [`gmode_client`].
//!
//! A game calls three things a frame, and [`Console::exit`] on its way out:
//!
//! ```no_run
//! use raylib::prelude::*;
//! use gmode_raylib::Console;
//!
//! // before the window opens: GMODE_HIDDEN=1 keeps it hidden and unfocused
//! let mut console = Console::from_env();
//! // the state that must survive a restart lives in gmode's data dir; a plain `cargo run` has none
//! let state_path = console.data_dir().map(|d| d.join("state.json"));
//! let (mut rl, thread) = raylib::init().size(960, 640).title("game").build();
//! rl.set_exit_key(None); // Esc belongs to the console
//! loop {
//!     if rl.window_should_close() {
//!         // save the game's state to state_path, then:
//!         console.exit(); // tells gmode the player quit
//!         break;
//!     }
//!     let console_has_keys = console.update(&mut rl); // before the game reads input
//!     if console.quit_requested() {
//!         // gmode is restarting the game: save its state to state_path, then:
//!         console.exit();
//!         break;
//!     }
//!     if !console_has_keys {
//!         // ... read input, update the game ...
//!     }
//!     let mut d = rl.begin_drawing(&thread);
//!     // ... draw the game ...
//!     console.draw(&mut d, &thread); // last: screenshots show the game without the console
//! }
//! ```
//!
//! Without gmode (`cargo run`, a shipped game) the console is inert: it draws nothing, takes no keys and starts no
//! threads.
//!
//! The console draws with raylib's default font, which has ASCII glyphs only: other characters are shown as their
//! nearest ASCII ([`gmode_client::text::ascii`]).

pub use gmode_client as client;
pub use raylib;

use gmode_client::beads::{self, DetailPage, ListPage, ListRow, Style};
use gmode_client::footer::{self, Join, Tone};
use gmode_client::style::{self, Rgba};
use gmode_client::text::{ascii, fit};
use gmode_client::{Capture, Client, Event, Input, LineKind, Tab};
use raylib::prelude::*;
use std::path::Path;

const FONT: i32 = 20;
const LINE_H: i32 = 22;
const PAD: i32 = 12;
/// The footer strip's text and lines, smaller than the rest.
const FOOTER_FONT: i32 = 15;
const FOOTER_LINE_H: i32 = 17;

/// Applies `GMODE_HIDDEN=1`: the window opens hidden and unfocused. Call it before `raylib::init()...build()`
/// ([`Console::from_env`] does); called once the window is open, it hides the window then.
pub fn hide_window_if_asked() {
    if !gmode_client::hidden_requested() {
        return;
    }
    let flags = ConfigFlags::FLAG_WINDOW_HIDDEN as u32 | ConfigFlags::FLAG_WINDOW_UNFOCUSED as u32;
    // SAFETY: plain flag setters. Before InitWindow, SetConfigFlags adds to the flags the builder sets when it opens
    // the window.
    unsafe {
        if raylib::ffi::IsWindowReady() {
            raylib::ffi::SetWindowState(flags);
        } else {
            raylib::ffi::SetConfigFlags(flags);
        }
    }
}

/// The console. Create it with [`Console::from_env`] before the window opens.
pub struct Console {
    client: Client,
    /// Screenshots asked for, taken from the next frame drawn.
    captures: Vec<Capture>,
}

impl Console {
    /// Connects to gmode when it launched the game, else an inert console; applies `GMODE_HIDDEN`
    /// ([`hide_window_if_asked`]).
    pub fn from_env() -> Console {
        hide_window_if_asked();
        Console::new(Client::from_env())
    }

    /// A console over `client`.
    pub fn new(client: Client) -> Console {
        Console {
            client,
            captures: Vec::new(),
        }
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    pub fn client_mut(&mut self) -> &mut Client {
        &mut self.client
    }

    /// Whether the game runs under gmode.
    pub fn is_active(&self) -> bool {
        self.client.is_active()
    }

    /// Where gmode keeps the game's files (`.gmode/` in the workspace root): the place for the state that must
    /// survive a restart. None without gmode.
    pub fn data_dir(&self) -> Option<&Path> {
        self.client.data_dir()
    }

    /// gmode is about to replace the game with a new build: save the game's state, call [`Console::exit`] and
    /// return from main. gmode kills a game that hasn't exited within 3 s.
    pub fn quit_requested(&self) -> bool {
        self.client.quit_requested()
    }

    /// Call just before the game exits, after saving its state: keeps the console's own state for the next game
    /// and, when it's the player quitting (the window closed), tells gmode, which stops too.
    pub fn exit(&mut self) {
        self.client.exit();
    }

    /// Handles gmode's messages and the console's keys. Call it once a frame before the game reads input; it
    /// returns true while the console is open, when the game should ignore the keyboard.
    pub fn update(&mut self, rl: &mut RaylibHandle) -> bool {
        if !self.client.is_active() {
            return false;
        }
        self.take_events();
        let pressed = |k| rl.is_key_pressed(k);
        let held = |k| rl.is_key_pressed(k) || rl.is_key_pressed_repeat(k);
        let open = self.client.view().open;
        let toggle = pressed(KeyboardKey::KEY_GRAVE) || pressed(KeyboardKey::KEY_F1);
        let shift = rl.is_key_down(KeyboardKey::KEY_LEFT_SHIFT)
            || rl.is_key_down(KeyboardKey::KEY_RIGHT_SHIFT);
        let f5 = pressed(KeyboardKey::KEY_F5);
        let mut input = Input {
            toggle,
            attach: pressed(KeyboardKey::KEY_F2),
            restart: f5 && !shift,
            upgrade: f5 && shift,
            tab: pressed(KeyboardKey::KEY_TAB),
            enter: pressed(KeyboardKey::KEY_ENTER) || pressed(KeyboardKey::KEY_KP_ENTER),
            escape: pressed(KeyboardKey::KEY_ESCAPE),
            backspace: held(KeyboardKey::KEY_BACKSPACE),
            up: held(KeyboardKey::KEY_UP),
            down: held(KeyboardKey::KEY_DOWN),
            left: held(KeyboardKey::KEY_LEFT),
            right: held(KeyboardKey::KEY_RIGHT),
            by_word: (held(KeyboardKey::KEY_LEFT) || held(KeyboardKey::KEY_RIGHT))
                && (rl.is_key_down(KeyboardKey::KEY_LEFT_ALT)
                    || rl.is_key_down(KeyboardKey::KEY_RIGHT_ALT)),
            page_up: held(KeyboardKey::KEY_PAGE_UP),
            page_down: held(KeyboardKey::KEY_PAGE_DOWN),
            wheel: if open { rl.get_mouse_wheel_move() } else { 0.0 },
            chars: Vec::new(),
        };
        // typed characters are the game's while the console is closed
        if open || toggle {
            while let Some(c) = rl.get_char_pressed() {
                input.chars.push(c);
            }
        }
        let taken = self.client.input(&input);
        // an F2 prompt asks for its screenshot right away
        self.take_events();
        taken
    }

    fn take_events(&mut self) {
        for event in self.client.poll() {
            match event {
                Event::Capture(c) => self.captures.push(c),
                Event::SaveAndQuit => {}
            }
        }
    }

    /// Takes the screenshots asked for from the frame drawn so far, then draws the console over it. Call it last in
    /// the frame.
    pub fn draw(&mut self, d: &mut RaylibDrawHandle, thread: &RaylibThread) {
        if !self.client.is_active() {
            return;
        }
        if !self.captures.is_empty() {
            // flush the batched draw calls so the back buffer holds the whole frame so far
            // SAFETY: called between BeginDrawing and EndDrawing, on raylib's thread
            unsafe { raylib::ffi::rlDrawRenderBatchActive() };
            for capture in std::mem::take(&mut self.captures) {
                let result = save_png(d, thread, &capture.path);
                self.client.screenshot_done(capture.id, result);
            }
        }
        let (sw, sh) = (d.get_screen_width(), d.get_screen_height());
        let spinner = self.client.spinner();
        let view = self.client.view();
        if !view.open {
            if let Some(v) = view.version_label() {
                d.draw_text(&v, 6, sh - 14, 10, color(style::CORNER_VERSION));
            }
            draw_hint(d, &view.hint(spinner), sw, sh);
            return;
        }

        let panel = Rectangle::new(
            PAD as f32,
            (sh / 3) as f32,
            (sw - 2 * PAD) as f32,
            (sh - sh / 3 - PAD) as f32,
        );
        d.draw_rectangle_rec(panel, color(style::PANEL));
        d.draw_rectangle_lines_ex(panel, 1.0, color(style::PANEL_BORDER));
        let (x, w) = (panel.x as i32 + PAD, panel.width as i32 - 2 * PAD);
        let top = panel.y as i32 + PAD / 2;
        let bottom = (panel.y + panel.height) as i32 - PAD / 2;
        let tab = view.tab;

        // header: the view tabs, then the connection and keys
        let mut hx = x;
        for (t, name) in Tab::ALL {
            let tw = d.measure_text(name, FONT) + 12;
            let active = tab == t;
            if active {
                d.draw_rectangle(hx, top - 2, tw, LINE_H, color(style::HIGHLIGHT));
            }
            let c = if active { style::BRIGHT } else { style::TAB };
            d.draw_text(name, hx + 6, top, FONT, color(c));
            hx += tw + 4;
        }
        d.draw_text("Tab", hx + 2, top + 6, 10, color(style::TAB));
        hx += d.measure_text("Tab", 10) + 6;
        let header = fit_px(d, &view.header(), x + w - hx);
        d.draw_text(&header, hx, top, FONT, color(style::HEADER));
        d.draw_line(x, top + LINE_H, x + w, top + LINE_H, color(style::RULE));

        // the footer strip, then the input (or the Beads view's keys) and status lines above it
        let strip = view.footer(w as f32, &|s| d.measure_text(&ascii(s), FOOTER_FONT) as f32);
        let footer_y = bottom - strip.lines as i32 * FOOTER_LINE_H;
        d.draw_line(x, footer_y - 4, x + w, footer_y - 4, color(style::RULE));
        draw_footer(d, &strip, x, footer_y);
        let input_y = footer_y - 6 - LINE_H;
        let status_y = input_y - LINE_H;
        let body_top = top + LINE_H + 6;
        let rows = ((status_y - body_top) / LINE_H).max(1) as usize;

        match tab {
            Tab::Changes => {
                let (status, c) = view.changes_status(spinner);
                d.draw_text(&fit_px(d, &status, w), x, status_y, FONT, color(c));
                let hint = fit_px(d, gmode_client::CHANGES_HINT, w);
                d.draw_text(&hint, x, input_y, FONT, color(LineKind::Tool.color()));
                let page = self.client.changes_page(w as f32, rows, &|s| measure(d, s));
                for (row, (kind, text)) in page.lines.iter().enumerate() {
                    let y = body_top + row as i32 * LINE_H;
                    d.draw_text(&ascii(text), x, y, FONT, color(kind.color()));
                }
            }
            Tab::Beads => {
                let (status, c) = view.beads_status(spinner);
                d.draw_text(&fit_px(d, &status, w), x, status_y, FONT, color(c));
                let hint = fit_px(d, view.beads.hint(), w);
                d.draw_text(&hint, x, input_y, FONT, color(LineKind::Tool.color()));
                if view.beads.detail.is_some() {
                    self.draw_bead(d, x, body_top, w, rows);
                } else {
                    self.draw_beads(d, x, body_top, w, rows);
                }
            }
            Tab::Console => {
                let (status, c) = view.status(spinner).unwrap_or((String::new(), style::NONE));
                d.draw_text(&fit_px(d, &status, w), x, status_y, FONT, color(c));
                let line = view.input_line(w as f32, &|s| measure(d, s));
                d.draw_text(&ascii(&line.text), x, input_y, FONT, color(style::BRIGHT));
                if self.client.caret_on() {
                    // raylib leaves a spacing of a tenth of the size between characters
                    let before = measure(d, &line.before) as i32;
                    let cx = x + before + if before > 0 { FONT / 10 } else { 0 };
                    let cw = measure(d, &line.under) as i32;
                    d.draw_rectangle(cx, input_y + FONT - 2, cw, 2, color(style::BRIGHT));
                }
                let page = self
                    .client
                    .transcript_page(w as f32, rows, &|s| measure(d, s));
                for (row, (kind, text)) in page.lines.iter().enumerate() {
                    let y = body_top + row as i32 * LINE_H;
                    d.draw_text(&ascii(text), x, y, FONT, color(kind.color()));
                }
                if page.below > 0 {
                    let more = format!("{} more below (PageDown)", page.below);
                    let mw = d.measure_text(&more, FONT);
                    let c = color(LineKind::Tool.color());
                    d.draw_text(&more, x + w - mw, status_y, FONT, c);
                }
            }
        }
    }

    /// The Beads list: `id  P2  type  title`, grouped, the selection highlighted.
    fn draw_beads(&mut self, d: &mut RaylibDrawHandle, x: i32, top: i32, w: i32, n: usize) {
        let beads = self.client.view().beads.beads();
        let widest = |f: &dyn Fn(&gmode_client::protocol::Bead) -> &str| {
            beads.iter().map(|b| measure(d, f(b))).fold(0.0, f32::max) as i32
        };
        let gap = beads::COL_GAP as i32;
        let id_w = widest(&|b| &b.id) + gap;
        let type_w = widest(&|b| &b.issue_type) + gap;
        let p_w = d.measure_text("P0", FONT) + gap;
        let indent = beads::INDENT as i32;
        let title_x = x + indent + id_w + p_w + type_w;
        let title_w = (x + w - title_x).max(0);
        match self.client.beads_list_page(n) {
            ListPage::Message(lines) => {
                for (row, (text, c)) in lines.iter().enumerate() {
                    let y = top + row as i32 * LINE_H;
                    d.draw_text(&fit_px(d, text, w), x, y, FONT, color(*c));
                }
            }
            ListPage::Rows(rows) => {
                for (row, line) in rows.iter().enumerate() {
                    let y = top + row as i32 * LINE_H;
                    match line {
                        ListRow::Header(label, c) => d.draw_text(label, x, y, FONT, color(*c)),
                        ListRow::Bead { bead, selected } => {
                            if *selected {
                                let hl = color(style::HIGHLIGHT);
                                d.draw_rectangle(x - 4, y - 1, w + 8, LINE_H, hl);
                            }
                            let mut cx = x + indent;
                            d.draw_text(&ascii(&bead.id), cx, y, FONT, color(beads::ID));
                            cx += id_w;
                            let p = format!("P{}", bead.priority);
                            let pc = color(beads::priority_color(bead.priority));
                            d.draw_text(&p, cx, y, FONT, pc);
                            cx += p_w;
                            let ty = ascii(&bead.issue_type);
                            d.draw_text(&ty, cx, y, FONT, color(Style::Meta.color()));
                            let title = fit_px(d, &bead.title, title_w);
                            let tc = color(beads::title_color(bead));
                            d.draw_text(&title, title_x, y, FONT, tc);
                        }
                    }
                }
            }
        }
    }

    /// The opened bead, wrapped and scrolled.
    fn draw_bead(&mut self, d: &mut RaylibDrawHandle, x: i32, top: i32, w: i32, n: usize) {
        let page = self
            .client
            .beads_detail_page(w as f32, beads::INDENT, n, &|s| measure(d, s));
        match page {
            None => {}
            Some(DetailPage::Reading(title)) => {
                let tc = color(Style::Title.color());
                d.draw_text(&fit_px(d, &title, w), x, top, FONT, tc);
                d.draw_text("Reading...", x, top + LINE_H, FONT, color(style::DIM));
            }
            Some(DetailPage::Lines { lines, below }) => {
                for (row, (s, text)) in lines.iter().enumerate() {
                    let y = top + row as i32 * LINE_H;
                    let indent = if s.indented() {
                        beads::INDENT as i32
                    } else {
                        0
                    };
                    d.draw_text(&ascii(text), x + indent, y, FONT, color(s.color()));
                }
                if below > 0 {
                    let more = format!("{below} more (Down)");
                    let mw = d.measure_text(&more, FONT);
                    let y = top + (n as i32 - 1) * LINE_H;
                    d.draw_text(&more, x + w - mw, y, FONT, color(style::DIM));
                }
            }
        }
    }
}

fn color(c: Rgba) -> Color {
    Color::new(c.r, c.g, c.b, c.a)
}

/// The width of `s` as the console draws it.
fn measure(d: &RaylibHandle, s: &str) -> f32 {
    d.measure_text(&ascii(s), FONT) as f32
}

/// `s` as drawn, cut with "..." to fit `width`.
fn fit_px(d: &RaylibHandle, s: &str, width: i32) -> String {
    fit(&ascii(s), width as f32, &|t| d.measure_text(t, FONT) as f32)
}

fn draw_footer(d: &mut RaylibDrawHandle, strip: &footer::Footer, x: i32, y: i32) {
    for (seg, (line, sx)) in strip.segments.iter().zip(strip.places) {
        let mut px = x + sx as i32;
        let py = y + line as i32 * FOOTER_LINE_H;
        for p in seg {
            match p.join {
                Join::Start => {}
                Join::Dot => {
                    let dw = d.measure_text(footer::DOT, FOOTER_FONT);
                    d.draw_circle(
                        px + dw / 2,
                        py + FOOTER_FONT / 2,
                        1.5,
                        color(Tone::Dim.color()),
                    );
                    px += dw;
                }
                Join::Gap => px += d.measure_text(footer::GAP, FOOTER_FONT),
            }
            let text = ascii(&p.text);
            d.draw_text(&text, px, py, FOOTER_FONT, color(p.tone.color()));
            px += d.measure_text(&text, FOOTER_FONT);
        }
    }
}

/// The hint in the bottom-right corner while the console is closed.
fn draw_hint(d: &mut RaylibDrawHandle, hint: &str, sw: i32, sh: i32) {
    let hint = ascii(hint);
    let hw = d.measure_text(&hint, FONT);
    d.draw_rectangle(
        sw - hw - 2 * PAD,
        sh - LINE_H - PAD,
        hw + PAD,
        LINE_H + 4,
        color(style::HINT_BACKGROUND),
    );
    d.draw_text(
        &hint,
        sw - hw - PAD - PAD / 2,
        sh - LINE_H - PAD + 2,
        FONT,
        color(style::HINT),
    );
}

/// Saves the back buffer (the frame drawn so far) as a PNG at `path`, scaled to the window's logical size. raylib's
/// `TakeScreenshot` keeps only the file name and writes to the working directory, so it isn't used.
fn save_png(d: &mut RaylibDrawHandle, thread: &RaylibThread, path: &Path) -> Result<(), String> {
    let _ = std::fs::remove_file(path);
    let mut image = d.load_image_from_screen(thread);
    let (w, h) = (d.get_screen_width(), d.get_screen_height());
    if image.width() != w || image.height() != h {
        image.resize(w, h); // Retina: the back buffer is twice the window size
    }
    let name = path
        .to_str()
        .ok_or_else(|| format!("{} isn't valid UTF-8", path.display()))?;
    image.export_image(name);
    if path.is_file() {
        Ok(())
    } else {
        Err(format!("raylib couldn't write {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_gmode_the_console_is_inert() {
        let console = Console::new(Client::from_vars(|_| None));
        assert!(!console.is_active() && console.data_dir().is_none() && !console.quit_requested());
    }

    #[test]
    fn the_prompt_paragraph_names_the_engine_and_the_hooks() {
        let prompt = include_str!("../gmode-prompt.md");
        for needle in [
            "raylib",
            "console.update(&mut rl)",
            "console.quit_requested()",
            "console.draw(",
            "#[serde(default)]",
        ] {
            assert!(prompt.contains(needle), "{needle}");
        }
    }
}
