//! The prompts sent so far, brought back into the input with Up and Down. gmode's transcript replay fills it, so it
//! lasts through restarts.

#[derive(Debug, Default)]
pub(crate) struct History {
    /// Oldest first, without immediate repeats.
    prompts: Vec<String>,
    /// While browsing: the prompt shown, and what was in the input before.
    browsing: Option<(usize, String)>,
}

impl History {
    pub(crate) fn add(&mut self, prompt: &str) {
        if self.prompts.last().is_none_or(|last| last != prompt) {
            self.prompts.push(prompt.to_string());
        }
    }

    pub(crate) fn clear(&mut self) {
        self.prompts.clear();
        self.browsing = None;
    }

    /// The input was edited or sent: the next Up starts from the newest prompt again.
    pub(crate) fn leave(&mut self) {
        self.browsing = None;
    }

    /// Up: the prompt before the one shown, stopping at the oldest.
    pub(crate) fn older(&mut self, input: &mut String) {
        let (at, draft) = match self.browsing.take() {
            Some((at, draft)) => (at.saturating_sub(1), draft),
            None if self.prompts.is_empty() => return,
            None => (self.prompts.len() - 1, input.clone()),
        };
        input.clone_from(&self.prompts[at]);
        self.browsing = Some((at, draft));
    }

    /// Down: the prompt after the one shown, then what was being typed.
    pub(crate) fn newer(&mut self, input: &mut String) {
        let Some((at, draft)) = self.browsing.take() else {
            return;
        };
        match self.prompts.get(at + 1) {
            Some(prompt) => {
                input.clone_from(prompt);
                self.browsing = Some((at + 1, draft));
            }
            None => *input = draft,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn up_and_down_cycle_through_prompts_and_back_to_the_draft() {
        let mut h = History::default();
        let mut input = String::from("draft");
        h.older(&mut input);
        h.newer(&mut input);
        assert_eq!(input, "draft", "nothing sent yet");
        for p in ["one", "two", "two"] {
            h.add(p);
        }
        h.older(&mut input);
        assert_eq!(input, "two");
        h.older(&mut input);
        h.older(&mut input);
        assert_eq!(input, "one", "stops at the oldest");
        h.newer(&mut input);
        assert_eq!(input, "two");
        h.newer(&mut input);
        assert_eq!(input, "draft");
        // an edit starts over, with the edited text as the draft
        h.older(&mut input);
        input.push('!');
        h.leave();
        h.older(&mut input);
        h.newer(&mut input);
        assert_eq!(input, "two!");
    }
}
