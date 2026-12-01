//! Text helpers for drawing the console with whatever font the engine has. Widths come from the engine's own
//! `measure` closure (pixels, or any unit, as long as it's the same one as the width given).

/// Splits `text` into lines no wider than `width` by `measure`: at newlines, between words, and inside words longer
/// than a line. A paragraph's leading spaces stay on its first line.
pub fn wrap(text: &str, width: f32, measure: &dyn Fn(&str) -> f32) -> Vec<String> {
    let mut out = Vec::new();
    for paragraph in text.split('\n') {
        let body = paragraph.trim_start_matches(' ');
        let mut line = paragraph[..paragraph.len() - body.len()].to_string();
        let mut fresh = true;
        for word in body.split(' ') {
            let candidate = if fresh {
                format!("{line}{word}")
            } else {
                format!("{line} {word}")
            };
            if measure(&candidate) <= width {
                line = candidate;
                fresh = false;
                continue;
            }
            if !fresh {
                out.push(std::mem::take(&mut line));
            }
            let mut rest: Vec<char> = word.chars().collect();
            while measure(&rest.iter().collect::<String>()) > width && rest.len() > 1 {
                let mut n = rest.len() - 1;
                while n > 1 && measure(&rest[..n].iter().collect::<String>()) > width {
                    n -= 1;
                }
                out.push(rest[..n].iter().collect());
                rest.drain(..n);
            }
            line = rest.into_iter().collect();
            fresh = false;
        }
        out.push(line);
    }
    out
}

/// The longest prefix of `s`, with "..." when it's cut, that fits in `width`.
pub fn fit(s: &str, width: f32, measure: &dyn Fn(&str) -> f32) -> String {
    if measure(s) <= width {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let mut n = chars.len();
    while n > 0 && measure(&format!("{}...", chars[..n].iter().collect::<String>())) > width {
        n -= 1;
    }
    format!("{}...", chars[..n].iter().collect::<String>())
}

/// The input line as it fits its panel: draw `text`, and while the caret shows ([`crate::Client::caret_on`]) a line
/// under `under`, the character the caret is on (`_` past the last one), which starts where `before` ends.
#[derive(Debug, Clone, PartialEq)]
pub struct InputLine {
    pub text: String,
    pub before: String,
    pub under: String,
}

/// The part of `line` to show in `width` with the caret on its character `at` (`line`'s length: past its end): all
/// of it when it fits, else its end, or, with the caret further back than that, the stretch around the caret.
pub fn caret_fit(line: &str, at: usize, width: f32, measure: &dyn Fn(&str) -> f32) -> InputLine {
    let mut chars: Vec<char> = line.chars().collect();
    let len = chars.len();
    let at = at.min(len);
    // past the end the caret needs room of its own
    if at == len {
        chars.push('_');
    }
    let text = |from: usize, to: usize| chars[from..to].iter().collect::<String>();
    let fits = |from: usize, to: usize| measure(&text(from, to)) <= width;
    let mut start = 0;
    while start < at && !fits(start, chars.len()) {
        start += 1;
    }
    if !fits(start, chars.len()) {
        // too far from the end to show both: the caret goes mid-panel
        start = 0;
        while start < at && measure(&text(start, at + 1)) > width / 2.0 {
            start += 1;
        }
    }
    let mut end = chars.len();
    while end > at + 1 && !fits(start, end) {
        end -= 1;
    }
    InputLine {
        text: text(start, end.min(len)),
        before: text(start, at),
        under: text(at, at + 1),
    }
}

/// Where Alt+Left takes a cursor at byte `at` of `s`: to the start of the word it's in or after.
pub(crate) fn word_left(s: &str, at: usize) -> usize {
    let word = s[..at].trim_end_matches(|c| !in_word(c));
    word.trim_end_matches(in_word).len()
}

/// Where Alt+Right takes a cursor at byte `at` of `s`: to the end of the word it's in or before.
pub(crate) fn word_right(s: &str, at: usize) -> usize {
    let word = s[at..].trim_start_matches(|c| !in_word(c));
    s.len() - word.trim_start_matches(in_word).len()
}

/// Letters, digits, `_` and the apostrophe of "don't" make words.
fn in_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '\''
}

/// The text as a font with ASCII glyphs only can draw it (raylib's default font): common typography as ASCII, other
/// characters as `?`, no control characters but newlines.
pub fn ascii(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\n' | ' '..='~' => out.push(c),
            '\t' => out.push_str("    "),
            '\u{2014}' | '\u{2013}' | '\u{2212}' => out.push('-'),
            '\u{2018}' | '\u{2019}' => out.push('\''),
            '\u{201c}' | '\u{201d}' => out.push('"'),
            '\u{2026}' => out.push_str("..."),
            '\u{2022}' | '\u{00b7}' => out.push('*'),
            '\u{2192}' => out.push_str("->"),
            c if c.is_control() => {}
            _ => out.push('?'),
        }
    }
    out
}

/// The text with tabs as four spaces and no control characters but newlines: what the transcript keeps, whatever
/// the font.
pub fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\n' => out.push(c),
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// A running time as the console shows it: `45s`, `2m 05s`, `1h 02m`.
pub fn duration(d: std::time::Duration) -> String {
    let s = d.as_secs();
    match (s / 3600, s / 60 % 60, s % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m {s:02}s"),
        (h, m, _) => format!("{h}h {m:02}m"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 10 per character, like a monospace font.
    fn mono(s: &str) -> f32 {
        s.chars().count() as f32 * 10.0
    }

    #[test]
    fn durations() {
        let text = |s| duration(std::time::Duration::from_secs(s));
        assert_eq!(
            [text(0), text(59), text(125), text(3725)],
            ["0s", "59s", "2m 05s", "1h 02m"]
        );
    }

    #[test]
    fn wraps_words_newlines_and_long_words() {
        assert_eq!(
            wrap("the quick brown fox", 100.0, &mono),
            vec!["the quick", "brown fox"]
        );
        assert_eq!(wrap("a\n\nb", 100.0, &mono), vec!["a", "", "b"]);
        assert_eq!(
            wrap("abcdefghijklmnopqrstuvwxy z", 100.0, &mono),
            vec!["abcdefghij", "klmnopqrst", "uvwxy z"]
        );
        assert_eq!(wrap("", 100.0, &mono), vec![""]);
        assert_eq!(
            wrap("  Edit src/a.rs", 100.0, &mono),
            vec!["  Edit", "src/a.rs"]
        );
        for line in wrap(
            "lorem ipsum dolor sit amet, consectetur adipiscing elit",
            120.0,
            &mono,
        ) {
            assert!(mono(&line) <= 120.0, "{line:?}");
        }
    }

    #[test]
    fn fits_heads() {
        assert_eq!(fit("short", 100.0, &mono), "short");
        assert_eq!(fit("a long line of text", 100.0, &mono), "a long ...");
        assert_eq!(fit("abc", 20.0, &mono), "...");
    }

    #[test]
    fn the_input_line_follows_the_caret() {
        let shown = |at| {
            let l = caret_fit("> typing a long prompt", at, 100.0, &mono);
            (l.text, l.before, l.under)
        };
        let s = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());
        // at the end: the tail, with room for the caret
        assert_eq!(shown(22), s("ng prompt", "ng prompt", "_"));
        // back within the tail: the same stretch, the caret on a character
        assert_eq!(shown(16), s("ong prompt", "ong ", "p"));
        // further back: scrolled, with some of what's before it
        assert_eq!(shown(11), s("g a long p", "g a ", "l"));
        assert_eq!(shown(0), s("> typing a", "", ">"));
        // a line that fits is shown whole wherever the caret is
        let l = caret_fit("> hi", 3, 100.0, &mono);
        assert_eq!((l.text.as_str(), l.before.as_str()), ("> hi", "> h"));
        assert_eq!(caret_fit("> hi", 99, 100.0, &mono).under, "_");
    }

    #[test]
    fn words_to_jump_over() {
        let s = "fix the ball's  spin, caf\u{e9}!";
        let rights: Vec<usize> =
            std::iter::successors(Some(0), |&at| (at < s.len()).then(|| word_right(s, at)))
                .collect();
        assert_eq!(rights, [0, 3, 7, 14, 20, 27, 28]);
        let lefts: Vec<usize> =
            std::iter::successors(Some(s.len()), |&at| (at > 0).then(|| word_left(s, at)))
                .collect();
        assert_eq!(lefts, [28, 22, 16, 8, 4, 0]);
        // from inside a word
        assert_eq!((word_left(s, 10), word_right(s, 10)), (8, 14));
    }

    #[test]
    fn ascii_for_the_default_font_and_clean_for_any() {
        assert_eq!(
            ascii("a \u{2014} \u{201c}b\u{201d}\u{2026}\t\u{0}x\u{1F600}"),
            "a - \"b\"...    x?"
        );
        assert_eq!(
            clean("a \u{2014}\t\u{0}x\u{1F600}\nb"),
            "a \u{2014}    x\u{1F600}\nb"
        );
    }
}
