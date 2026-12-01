//! The console's footer strip: the game's version and the conversation's size on the left, the Claude plan's quota in
//! the middle and what Claude has cost on the right. A strip too narrow for one line gets two (three at worst) rather than clipped text.
//!
//! An adapter draws each [`Segment`]'s pieces in a row: a [`Join::Dot`] is [`DOT`]'s width with a small dot
//! (radius 2, [`Tone::Dim`]) in its middle, a [`Join::Gap`] is [`GAP`]'s width, then the piece's text in its tone's
//! colour. [`layout`] places the three segments.

use crate::style::{Rgba, rgb};
use gmode_protocol::{Context, GameInfo, Spend, Usage};

/// How a piece of a segment joins the one before it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Join {
    Start,
    /// A small dot between the two, [`DOT`] wide.
    Dot,
    /// A wider space, between the quota's two windows: [`GAP`] wide.
    Gap,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tone {
    Dim,
    Plain,
    /// A quota window at 80% or more.
    Warn,
    /// A quota window at 95% or more.
    Alarm,
}

impl Tone {
    pub fn color(self) -> Rgba {
        match self {
            Tone::Dim => rgb(115, 120, 140),
            Tone::Plain => rgb(170, 176, 198),
            Tone::Warn => rgb(255, 186, 64),
            Tone::Alarm => rgb(255, 92, 82),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    pub join: Join,
    pub text: String,
    pub tone: Tone,
}

fn piece(join: Join, text: impl Into<String>, tone: Tone) -> Piece {
    Piece {
        join,
        text: text.into(),
        tone,
    }
}

/// A run of pieces drawn on one line.
pub type Segment = Vec<Piece>;

/// `v0.1.5   gmode 0.1.0`: the version gmode built of the game and the version of gmode itself, as it told the game.
/// Each is left out while it's unknown.
pub fn version_segment(game: &GameInfo) -> Segment {
    let mut seg = Segment::new();
    if let Some(v) = &game.version {
        seg.push(piece(Join::Start, format!("v{v}"), Tone::Dim));
    }
    if let Some(v) = &game.gmode {
        let join = if seg.is_empty() {
            Join::Start
        } else {
            Join::Gap
        };
        seg.push(piece(join, format!("gmode {v}"), Tone::Dim));
    }
    seg
}

/// `context 84k · 42%`, the percentage once the window is known, amber and red as the quota is; `context ...` while
/// the size isn't known.
pub fn context_segment(c: &Context) -> Segment {
    let Some(used) = c.tokens else {
        return vec![piece(Join::Start, "context ...", Tone::Dim)];
    };
    let percent = c
        .window
        .filter(|w| *w > 0)
        .map(|w| used as f64 * 100.0 / w as f64);
    let tone = percent.map_or(Tone::Plain, tone);
    let mut out = vec![piece(
        Join::Start,
        format!("context {}", tokens(used)),
        tone,
    )];
    if let Some(p) = percent {
        out.push(piece(Join::Dot, format!("{p:.0}%"), tone));
    }
    out
}

/// `840`, `84k`, `1.2M`.
pub fn tokens(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..999_500 => format!("{:.0}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

/// `5h 23% · resets 14:10   week 41% · resets Fri 09:00`, or `quota: signed out`, `quota: off`, `quota: ...` while
/// there are no fresh numbers.
pub fn quota_segment(u: &Usage) -> Segment {
    if u.stale || (u.session.is_none() && u.weekly.is_none()) {
        let what = match u.note.as_deref() {
            Some(Usage::SIGNED_OUT) => "signed out",
            Some(Usage::OFF) => "off",
            _ => "...",
        };
        return vec![piece(Join::Start, format!("quota: {what}"), Tone::Dim)];
    }
    let mut out: Segment = Vec::new();
    for (name, window) in [("5h", &u.session), ("week", &u.weekly)] {
        let Some(w) = window else { continue };
        let tone = tone(w.percent);
        let join = if out.is_empty() {
            Join::Start
        } else {
            Join::Gap
        };
        out.push(piece(join, format!("{name} {:.0}%", w.percent), tone));
        if let Some(r) = &w.resets {
            out.push(piece(Join::Dot, format!("resets {r}"), tone));
        }
    }
    out
}

/// Amber at 80% and up, red at 95% and up.
pub fn tone(percent: f64) -> Tone {
    if percent >= 95.0 {
        Tone::Alarm
    } else if percent >= 80.0 {
        Tone::Warn
    } else {
        Tone::Plain
    }
}

/// `spend  session $0.42 · today $1.10 · week $6.30 · all $12.90`, or `spend ...` before gmode says.
pub fn spend_segment(s: Option<&Spend>) -> Segment {
    let Some(s) = s else {
        return vec![piece(Join::Start, "spend ...", Tone::Dim)];
    };
    vec![
        piece(
            Join::Start,
            format!("spend  session {}", dollars(s.session)),
            Tone::Plain,
        ),
        piece(
            Join::Dot,
            format!("today {}", dollars(s.today)),
            Tone::Plain,
        ),
        piece(Join::Dot, format!("week {}", dollars(s.week)), Tone::Plain),
        piece(Join::Dot, format!("all {}", dollars(s.all)), Tone::Plain),
    ]
}

/// Two decimals, or three below $0.10.
pub fn dollars(x: f64) -> String {
    if x < 0.10 {
        format!("${x:.3}")
    } else {
        format!("${x:.2}")
    }
}

/// The text whose width is a [`Join::Dot`]'s.
pub const DOT: &str = "   ";
/// The text whose width is a [`Join::Gap`]'s, and the least space between two segments on a line.
pub const GAP: &str = "      ";

/// A segment's width by `measure`.
pub fn width(seg: &Segment, measure: &dyn Fn(&str) -> f32) -> f32 {
    seg.iter()
        .map(|p| {
            let join = match p.join {
                Join::Start => 0.0,
                Join::Dot => measure(DOT),
                Join::Gap => measure(GAP),
            };
            join + measure(&p.text)
        })
        .sum()
}

/// Where the left, middle and right segments go in a strip `w` wide, as (line, x) each, and how many lines that
/// takes: one line when they fit with `gap` between them (the middle one centred where it can be), else the left
/// and middle on the first line and the right one on the second, else a line each.
pub fn layout(widths: [f32; 3], w: f32, gap: f32) -> ([(usize, f32); 3], usize) {
    let [l, m, r] = widths;
    let centre = |lo: f32, hi: f32| ((w - m) / 2.0).clamp(lo, hi.max(lo));
    if l + m + r + 2.0 * gap <= w {
        (
            [(0, 0.0), (0, centre(l + gap, w - r - gap - m)), (0, w - r)],
            1,
        )
    } else if l + m + gap <= w {
        (
            [(0, 0.0), (0, centre(l + gap, w - m)), (1, (w - r).max(0.0))],
            2,
        )
    } else {
        (
            [
                (0, 0.0),
                (1, ((w - m) / 2.0).max(0.0)),
                (2, (w - r).max(0.0)),
            ],
            3,
        )
    }
}

/// The footer's three segments laid out in a strip `w` wide: what to draw where.
#[derive(Clone, Debug, PartialEq)]
pub struct Footer {
    /// The version with the context, the quota and the spend.
    pub segments: [Segment; 3],
    /// Each segment's (line, x from the strip's left).
    pub places: [(usize, f32); 3],
    /// How many lines the strip takes.
    pub lines: usize,
}

impl Footer {
    pub fn new(
        game: &GameInfo,
        context: &Context,
        usage: &Usage,
        spend: Option<&Spend>,
        w: f32,
        measure: &dyn Fn(&str) -> f32,
    ) -> Footer {
        let mut left = version_segment(game);
        let mut context = context_segment(context);
        if !left.is_empty() {
            context[0].join = Join::Gap;
        }
        left.append(&mut context);
        let segments = [left, quota_segment(usage), spend_segment(spend)];
        let widths = [
            width(&segments[0], measure),
            width(&segments[1], measure),
            width(&segments[2], measure),
        ];
        let (places, lines) = layout(widths, w, measure(GAP));
        Footer {
            segments,
            places,
            lines,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gmode_protocol::UsageWindow;

    fn mono(s: &str) -> f32 {
        s.chars().count() as f32 * 10.0
    }

    fn text(seg: &Segment) -> String {
        seg.iter()
            .map(|p| {
                let join = match p.join {
                    Join::Start => "",
                    Join::Dot => " · ",
                    Join::Gap => "   ",
                };
                format!("{join}{}", p.text)
            })
            .collect()
    }

    fn window(percent: f64, resets: &str) -> Option<UsageWindow> {
        Some(UsageWindow {
            percent,
            resets_at: None,
            resets: Some(resets.into()),
        })
    }

    #[test]
    fn quota_text_and_tones() {
        let u = Usage {
            session: window(23.4, "14:10"),
            weekly: window(41.0, "Fri 09:00"),
            stale: false,
            note: None,
        };
        let seg = quota_segment(&u);
        assert_eq!(
            text(&seg),
            "5h 23% · resets 14:10   week 41% · resets Fri 09:00"
        );
        assert!(seg.iter().all(|p| p.tone == Tone::Plain));
        let hot = Usage {
            session: window(96.0, "14:10"),
            weekly: window(80.0, "Fri 09:00"),
            ..u.clone()
        };
        let tones: Vec<Tone> = quota_segment(&hot).iter().map(|p| p.tone).collect();
        assert_eq!(tones, [Tone::Alarm, Tone::Alarm, Tone::Warn, Tone::Warn]);
        assert_eq!(
            (tone(79.9), tone(80.0), tone(94.9), tone(95.0)),
            (Tone::Plain, Tone::Warn, Tone::Warn, Tone::Alarm)
        );
        assert_eq!(Tone::Warn.color(), rgb(255, 186, 64));
        assert_eq!(Tone::Alarm.color(), rgb(255, 92, 82));
        // stale or unknown
        let stale = Usage {
            stale: true,
            note: Some("offline".into()),
            ..u.clone()
        };
        assert_eq!(text(&quota_segment(&stale)), "quota: ...");
        assert_eq!(text(&quota_segment(&Usage::default())), "quota: ...");
        let out = Usage {
            stale: true,
            note: Some(Usage::SIGNED_OUT.into()),
            ..Usage::default()
        };
        assert_eq!(text(&quota_segment(&out)), "quota: signed out");
        let off = Usage {
            stale: true,
            note: Some(Usage::OFF.into()),
            ..Usage::default()
        };
        assert_eq!(text(&quota_segment(&off)), "quota: off");
        // only the week known
        let week = Usage { session: None, ..u };
        assert_eq!(text(&quota_segment(&week)), "week 41% · resets Fri 09:00");
    }

    #[test]
    fn spend_text() {
        let s = Spend {
            session: 0.42,
            today: 1.1,
            week: 6.3,
            all: 12.9,
        };
        assert_eq!(
            text(&spend_segment(Some(&s))),
            "spend  session $0.42 · today $1.10 · week $6.30 · all $12.90"
        );
        assert_eq!(text(&spend_segment(None)), "spend ...");
        assert_eq!(
            (dollars(0.0), dollars(0.0994), dollars(0.1), dollars(0.0123)),
            (
                "$0.000".into(),
                "$0.099".into(),
                "$0.10".into(),
                "$0.012".into()
            )
        );
        assert_eq!(dollars(123.456), "$123.46");
    }

    #[test]
    fn context_text_and_tones() {
        let c = |tokens, window| Context { tokens, window };
        let seg = context_segment(&c(Some(84_300), Some(200_000)));
        assert_eq!(text(&seg), "context 84k · 42%");
        assert!(seg.iter().all(|p| p.tone == Tone::Plain));
        let full = context_segment(&c(Some(192_000), Some(200_000)));
        assert!(full.iter().all(|p| p.tone == Tone::Alarm));
        assert_eq!(text(&context_segment(&c(Some(840), None))), "context 840");
        assert_eq!(
            text(&context_segment(&c(None, Some(200_000)))),
            "context ..."
        );
        assert_eq!(
            (
                tokens(999),
                tokens(1_000),
                tokens(999_499),
                tokens(1_240_000)
            ),
            ("999".into(), "1k".into(), "999k".into(), "1.2M".into())
        );
    }

    #[test]
    fn version_shows_what_gmode_said() {
        let game = |version: Option<&str>, gmode: Option<&str>| GameInfo {
            package: "game".into(),
            version: version.map(Into::into),
            gmode: gmode.map(Into::into),
        };
        assert_eq!(text(&version_segment(&game(Some("0.1.5"), None))), "v0.1.5");
        assert_eq!(
            width(&version_segment(&game(Some("0.1.5"), None)), &mono),
            60.0
        );
        assert_eq!(
            text(&version_segment(&game(Some("0.1.5"), Some("0.3.0")))),
            "v0.1.5   gmode 0.3.0"
        );
        assert_eq!(
            text(&version_segment(&game(None, Some("0.3.0")))),
            "gmode 0.3.0"
        );
        assert!(version_segment(&game(None, None)).is_empty());
        let f = Footer::new(
            &game(Some("0.2.0"), Some("0.3.0")),
            &Context::default(),
            &Usage::default(),
            None,
            1000.0,
            &mono,
        );
        assert_eq!(text(&f.segments[0]), "v0.2.0   gmode 0.3.0   context ...");
        assert_eq!(f.lines, 1);
    }

    #[test]
    fn lays_out_on_one_line_when_it_fits_else_wraps() {
        // one line: left, centred middle, right
        assert_eq!(
            layout([60.0, 200.0, 300.0], 1000.0, 20.0),
            ([(0, 0.0), (0, 400.0), (0, 700.0)], 1)
        );
        // the middle shifts right of the left one rather than overlap it
        assert_eq!(
            layout([300.0, 200.0, 100.0], 700.0, 20.0),
            ([(0, 0.0), (0, 320.0), (0, 600.0)], 1)
        );
        // too wide for one: the right one goes to a second line, still on the right
        assert_eq!(
            layout([60.0, 540.0, 620.0], 912.0, 60.0),
            ([(0, 0.0), (0, 186.0), (1, 292.0)], 2)
        );
        // narrower still: a line each, nothing clipped while each fits alone
        let (places, lines) = layout([60.0, 540.0, 620.0], 600.0, 60.0);
        assert_eq!(lines, 3);
        assert_eq!(places, [(0, 0.0), (1, 30.0), (2, 0.0)]);
        // whatever the width, no two segments on a line overlap
        for w in (300..1600).step_by(7) {
            let widths = [60.0, 540.0, 620.0];
            let (places, _) = layout(widths, w as f32, 60.0);
            for a in 0..3 {
                for b in a + 1..3 {
                    if places[a].0 == places[b].0 {
                        assert!(places[a].1 + widths[a] <= places[b].1, "w={w} {places:?}");
                    }
                }
            }
        }
    }
}
