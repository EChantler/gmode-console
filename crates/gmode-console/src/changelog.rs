//! The versions gmode has built of this game, with when and what each was for: kept in `.gmode/changelog.jsonl`,
//! one [`Change`] a line, and shown in the console's Changes view.

use gmode_protocol::Change;
use std::io::Write;
use std::path::Path;

pub const FILE: &str = "changelog.jsonl";
/// The entries the console is sent, the newest; the file keeps them all.
const SHOWN: usize = 200;
/// The characters of a note that are kept.
const NOTE_MAX: usize = 300;

#[derive(Debug, Default)]
pub struct Changelog {
    /// Oldest first.
    changes: Vec<Change>,
}

impl Changelog {
    /// The changelog kept in `dir`; lines that don't parse are skipped.
    pub fn load(dir: &Path) -> Changelog {
        let text = std::fs::read_to_string(dir.join(FILE)).unwrap_or_default();
        Changelog {
            changes: text
                .lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect(),
        }
    }

    pub fn push(&mut self, change: Change) {
        self.changes.push(change);
    }

    pub fn snapshot(&self) -> gmode_protocol::Changelog {
        let skip = self.changes.len().saturating_sub(SHOWN);
        gmode_protocol::Changelog {
            changes: self.changes[skip..].to_vec(),
        }
    }
}

/// `version`, built now (local time) for `note`.
pub fn change(version: &str, note: &str) -> Change {
    let words: Vec<&str> = note.split_whitespace().collect();
    Change {
        version: version.to_string(),
        time: chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(),
        note: crate::claude::truncate(&words.join(" "), NOTE_MAX),
    }
}

/// Adds a line to the file in `dir`. Blocking file I/O.
pub fn append(dir: &Path, change: &Change) -> std::io::Result<()> {
    let mut line = serde_json::to_string(change)?;
    line.push('\n');
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(FILE))?
        .write_all(line.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_across_runs_and_the_newest_shown() {
        let dir = std::env::temp_dir().join(format!("gmode-changelog-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(Changelog::load(&dir).snapshot().changes.is_empty());
        let first = change("0.1.0", "  a pink\n\nshirt ");
        assert_eq!(first.note, "a pink shirt");
        assert_eq!(first.time.len(), "2026-11-27 20:40".len());
        append(&dir, &first).unwrap();
        std::fs::OpenOptions::new()
            .append(true)
            .open(dir.join(FILE))
            .unwrap()
            .write_all(b"not json\n")
            .unwrap();
        let mut log = Changelog::load(&dir);
        assert_eq!(log.snapshot().changes, [first]);
        for i in 1..=SHOWN {
            log.push(change(&format!("0.1.{i}"), &"x".repeat(NOTE_MAX + 5)));
        }
        let shown = log.snapshot().changes;
        assert_eq!((shown.len(), shown[0].version.as_str()), (SHOWN, "0.1.1"));
        assert_eq!(shown[0].note.len(), NOTE_MAX + "...".len());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
