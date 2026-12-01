//! The console's transcript: the lines gmode sends (and the console's own complaints), and their wrapping and
//! scrolling for a panel of a given width and height.

use crate::style::{Rgba, rgb};
use crate::text;
use gmode_protocol::Entry;
use std::collections::VecDeque;

/// Lines kept; older ones go.
pub const CAP: usize = 600;

/// What a transcript line is, which sets its colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LineKind {
    /// A prompt: `> text`, with ` [+screenshot]` when one went with it.
    User,
    /// Claude's text.
    Claude,
    /// A tool call's one-liner, indented: `  Edit src/game.rs`.
    Tool,
    /// gmode's news: restarts, turn ends and costs, answered permissions.
    Status,
    /// Something went wrong.
    Error,
}

impl LineKind {
    pub fn color(self) -> Rgba {
        match self {
            LineKind::User => rgb(130, 190, 255),
            LineKind::Claude => rgb(235, 235, 235),
            LineKind::Tool => rgb(130, 130, 140),
            LineKind::Status => rgb(200, 180, 110),
            LineKind::Error => rgb(255, 110, 100),
        }
    }
}

/// One transcript line, as the console shows it (before wrapping). Its text may hold newlines.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub kind: LineKind,
    pub text: String,
}

impl Line {
    pub fn new(kind: LineKind, text: &str) -> Line {
        Line {
            kind,
            text: text::clean(text),
        }
    }

    /// A line gmode sent, as the console shows it.
    pub fn from_entry(entry: Entry) -> Line {
        match entry {
            Entry::User { text, image } => Line::new(
                LineKind::User,
                &format!("> {text}{}", if image { " [+screenshot]" } else { "" }),
            ),
            Entry::Claude { text } => Line::new(LineKind::Claude, &text),
            Entry::Tool { summary } => Line::new(LineKind::Tool, &format!("  {summary}")),
            Entry::Status { text } => Line::new(LineKind::Status, &text),
            Entry::Error { text } => Line::new(LineKind::Error, &text),
        }
    }
}

/// The transcript's lines wrapped for the panel, bottom-anchored: `lines` are the visible rows, top to bottom, and
/// `below` how many wrapped lines are scrolled out of sight under them (show "N more below (PageDown)" when it isn't
/// 0).
#[derive(Debug, Clone, PartialEq)]
pub struct Page<'a> {
    pub lines: &'a [(LineKind, String)],
    pub below: usize,
}

/// The lines, and their wrapping for the last width asked.
#[derive(Debug, Default)]
pub struct Transcript {
    lines: VecDeque<Line>,
    wrapped: Vec<(LineKind, String)>,
    /// The width `wrapped` was made for; None: wrap everything again.
    width: Option<f32>,
    /// Lines pushed since the last wrap, not yet in `wrapped`.
    fresh: usize,
    /// Wrapped lines scrolled up from the bottom.
    scroll: usize,
    /// The rows the last page had, for PageUp and PageDown.
    rows: usize,
}

impl Transcript {
    pub fn lines(&self) -> &VecDeque<Line> {
        &self.lines
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Wrapped lines scrolled up from the bottom.
    pub fn scroll(&self) -> usize {
        self.scroll
    }

    pub(crate) fn push(&mut self, line: Line) {
        self.lines.push_back(line);
        self.fresh += 1;
        if self.lines.len() > CAP {
            self.lines.pop_front();
            // the oldest wrapped lines went with it: wrap everything again on the next page
            self.width = None;
        }
        self.fresh = self.fresh.min(self.lines.len());
    }

    pub(crate) fn clear(&mut self) {
        self.lines.clear();
        self.wrapped.clear();
        self.fresh = 0;
        self.scroll = 0;
    }

    pub(crate) fn scroll_by(&mut self, delta: isize) {
        self.scroll = self.scroll.saturating_add_signed(delta);
    }

    pub(crate) fn scroll_to_bottom(&mut self) {
        self.scroll = 0;
    }

    /// One page: PageUp and PageDown move this many wrapped lines, the panel's rows less one (9 before the first
    /// page is drawn).
    pub(crate) fn page(&self) -> isize {
        let rows = if self.rows == 0 { 10 } else { self.rows };
        rows.saturating_sub(1).max(1) as isize
    }

    /// The last `rows` wrapped lines above the scroll position, for a panel `width` wide by `measure`. Lines that
    /// arrive while scrolled up don't move what's in view.
    pub fn page_for(&mut self, width: f32, rows: usize, measure: &dyn Fn(&str) -> f32) -> Page<'_> {
        let wrap = |l: &Line| -> Vec<(LineKind, String)> {
            text::wrap(&l.text, width, measure)
                .into_iter()
                .map(|t| (l.kind, t))
                .collect()
        };
        let new: Vec<(LineKind, String)> = self
            .lines
            .iter()
            .skip(self.lines.len() - self.fresh)
            .flat_map(wrap)
            .collect();
        if self.width != Some(width) {
            self.wrapped = self.lines.iter().flat_map(wrap).collect();
            self.width = Some(width);
        } else {
            self.wrapped.extend(new.iter().cloned());
        }
        if self.scroll > 0 {
            self.scroll += new.len();
        }
        self.fresh = 0;
        self.rows = rows;
        self.scroll = self.scroll.min(self.wrapped.len().saturating_sub(rows));
        let end = self.wrapped.len() - self.scroll;
        let start = end.saturating_sub(rows);
        Page {
            lines: &self.wrapped[start..end],
            below: self.scroll,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mono(s: &str) -> f32 {
        s.chars().count() as f32 * 10.0
    }

    fn texts(p: &Page) -> Vec<String> {
        p.lines.iter().map(|(_, t)| t.clone()).collect()
    }

    #[test]
    fn entries_as_the_console_shows_them() {
        let l = Line::from_entry(Entry::User {
            text: "go".into(),
            image: true,
        });
        assert_eq!(
            (l.kind, l.text.as_str()),
            (LineKind::User, "> go [+screenshot]")
        );
        let t = Line::from_entry(Entry::Tool {
            summary: "Edit a.rs".into(),
        });
        assert_eq!((t.kind, t.text.as_str()), (LineKind::Tool, "  Edit a.rs"));
        assert_eq!(Line::new(LineKind::Claude, "a\tb\u{7}").text, "a    b");
        assert_eq!(LineKind::Error.color(), rgb(255, 110, 100));
    }

    #[test]
    fn pages_wrap_scroll_and_stay_put_while_scrolled_up() {
        let mut t = Transcript::default();
        for i in 0..5 {
            t.push(Line::new(LineKind::Claude, &format!("line {i} is long")));
        }
        // 100 wide: each line wraps in two
        let p = t.page_for(100.0, 4, &mono);
        assert_eq!(texts(&p), ["line 3 is", "long", "line 4 is", "long"]);
        assert_eq!(p.below, 0);
        t.scroll_by(3);
        let p = t.page_for(100.0, 4, &mono);
        assert_eq!(texts(&p), ["long", "line 2 is", "long", "line 3 is"]);
        assert_eq!(p.below, 3);
        // a new line while scrolled up: the same lines stay in view
        t.push(Line::new(LineKind::Status, "news"));
        let p = t.page_for(100.0, 4, &mono);
        assert_eq!(texts(&p), ["long", "line 2 is", "long", "line 3 is"]);
        assert_eq!(p.below, 4);
        // scrolling past the top stops at it; a new width wraps everything again
        t.scroll_by(100);
        let p = t.page_for(1000.0, 4, &mono);
        assert_eq!(
            texts(&p),
            [
                "line 0 is long",
                "line 1 is long",
                "line 2 is long",
                "line 3 is long"
            ]
        );
        assert_eq!(p.below, 2);
        t.scroll_to_bottom();
        assert_eq!(t.page(), 3, "a page is the panel's rows less one");
        assert_eq!(
            texts(&t.page_for(1000.0, 2, &mono)),
            ["line 4 is long", "news"]
        );
        assert_eq!(t.page(), 1);
        assert_eq!(Transcript::default().page(), 9);
    }

    #[test]
    fn keeps_the_last_lines() {
        let mut t = Transcript::default();
        for i in 0..CAP + 5 {
            t.push(Line::new(LineKind::Claude, &i.to_string()));
        }
        assert_eq!(t.lines().len(), CAP);
        assert_eq!(t.lines()[0].text, "5");
        let p = t.page_for(100.0, CAP + 10, &mono);
        assert_eq!(p.lines.len(), CAP);
        t.push(Line::new(LineKind::Claude, "last"));
        let p = t.page_for(100.0, 2, &mono);
        assert_eq!(texts(&p), [(CAP + 4).to_string(), "last".into()]);
        t.clear();
        assert!(t.is_empty() && t.page_for(100.0, 2, &mono).lines.is_empty());
    }
}
