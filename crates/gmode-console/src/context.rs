//! How full the conversation is, for the console's footer. Claude Code is asked when it starts, after each turn and
//! after a compaction; during a turn each message's usage moves the count. The last answer is kept in
//! `.gmode/context.json`.

use crate::autocompact::CacheClock;
use gmode_protocol::Context;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

pub const FILE: &str = "context.json";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Meter {
    /// None before the first message, and after a compaction until the next one.
    tokens: Option<u64>,
    /// The model of that message.
    model: String,
    /// Each model's context window, in tokens.
    windows: HashMap<String, u64>,
    /// When the conversation's prompt cache expires, for autocompaction.
    pub cache: CacheClock,
}

impl Meter {
    /// The meter kept in `dir`; empty if there is none or it doesn't parse.
    pub fn load(dir: &Path) -> Meter {
        std::fs::read_to_string(dir.join(FILE))
            .ok()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default()
    }

    /// A message of the conversation itself (not a subagent's) used `tokens`, its input and output together.
    pub fn message(&mut self, model: &str, tokens: u64) {
        self.model = model.to_string();
        self.tokens = Some(tokens);
    }

    pub fn windows(&mut self, windows: &[(String, u64)]) {
        self.windows.extend(windows.iter().cloned());
    }

    /// The conversation was compacted, or a new one starts.
    pub fn clear(&mut self) {
        self.tokens = None;
    }

    pub fn snapshot(&self) -> Context {
        Context {
            tokens: self.tokens,
            window: self.window(),
        }
    }

    /// The model's window. claude may name it with a suffix a message's model doesn't carry (`...[1m]`).
    fn window(&self) -> Option<u64> {
        self.windows.get(&self.model).copied().or_else(|| {
            self.windows
                .iter()
                .filter(|(name, _)| name.split('[').next() == Some(self.model.as_str()))
                .map(|(_, window)| *window)
                .max()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_against_the_models_window() {
        let mut m = Meter::default();
        assert_eq!(m.snapshot(), Context::default());
        m.message("claude-a", 1200);
        assert_eq!(
            (m.snapshot().tokens, m.snapshot().window),
            (Some(1200), None)
        );
        m.windows(&[("claude-a".into(), 200_000), ("claude-b".into(), 50_000)]);
        assert_eq!(m.snapshot().window, Some(200_000));
        m.message("claude-c", 10);
        assert_eq!(m.snapshot().window, None);
        m.windows(&[("claude-c[1m]".into(), 1_000_000)]);
        assert_eq!(m.snapshot().window, Some(1_000_000));
        m.clear();
        assert_eq!(m.snapshot().tokens, None);
    }
}
