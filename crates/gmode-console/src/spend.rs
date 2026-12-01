//! What Claude costs in dollars: one ledger row per finished turn in `.gmode/spend.jsonl`
//! (`{ts, claude_session_id, model, cost_usd}`), summed for the footer by period: the conversation in use, today,
//! this week and all time.
//!
//! A turn's cost is the rise in the `result`'s `total_cost_usd`, which is cumulative per claude process and starts
//! from 0 in each. A process started with `--resume` may restore the conversation's earlier cost into that total, so
//! its first delta is either the turn's cost or the restored cost plus the turn's. The total last reported for the
//! conversation (kept in `.gmode/spend-total.json`) and an estimate of the turn's cost from its assistant messages'
//! `usage` tell the two apart ([`resumed_cost`]). A result with no total, or a lower one,
//! loses the baseline: that turn, and the next, count the estimate.

use chrono::{DateTime, Datelike, LocalResult, NaiveDate, SecondsFormat, TimeZone, Utc};
use gmode_protocol::Spend;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;

/// The ledger, in `.gmode/`.
pub const LEDGER: &str = "spend.jsonl";
/// The last `total_cost_usd` per conversation, in `.gmode/`.
pub const TOTALS: &str = "spend-total.json";

/// API prices in USD per million tokens. Cache writes cost 1.25 times input for the 5-minute lifetime and twice
/// input for the hour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
}

const fn per_m(input: f64, output: f64, cache_read: f64) -> Price {
    Price {
        input,
        output,
        cache_read,
    }
}

/// Prices per model. Most specific first: the first of these a model id contains prices it.
const PRICES: &[(&str, Price)] = &[
    ("claude-opus-5-5", per_m(4.0, 20.0, 0.20)),
    ("claude-opus-5", per_m(5.0, 25.0, 0.50)),
    // Opus 4 ("claude-opus-4-0", "claude-opus-4-20250514") and 4.1 cost three times what 4.5 and later 4.x do
    ("claude-opus-4-0", per_m(15.0, 75.0, 1.50)),
    ("claude-opus-4-1", per_m(15.0, 75.0, 1.50)),
    ("claude-opus-4-2025", per_m(15.0, 75.0, 1.50)),
    ("claude-opus-4", per_m(5.0, 25.0, 0.50)),
    ("claude-sonnet-5-5", per_m(2.0, 10.0, 0.20)),
    ("claude-sonnet-5", per_m(2.0, 10.0, 0.20)),
    ("claude-sonnet-4", per_m(3.0, 15.0, 0.30)),
    ("claude-haiku-5-5", per_m(0.10, 0.50, 0.01)),
    ("claude-haiku-4-5", per_m(1.0, 5.0, 0.10)),
    ("claude-fable", per_m(10.0, 50.0, 0.25)),
];

/// The price of a model id ("claude-opus-5-5", "claude-haiku-4-5-20251001"), or of an alias ("opus") by its
/// family's latest model; sonnet 5's for one the table doesn't know.
pub fn price(model: &str) -> Price {
    let m = model.to_ascii_lowercase();
    let find = |id: &str| PRICES.iter().find(|(k, _)| id.contains(k)).map(|(_, p)| *p);
    find(&m).unwrap_or_else(|| {
        let latest = [
            ("opus", "claude-opus-5-5"),
            ("sonnet", "claude-sonnet-5-5"),
            ("haiku", "claude-haiku-5-5"),
            ("fable", "claude-fable"),
        ]
        .into_iter()
        .find(|(family, _)| m.contains(family))
        .map_or("claude-sonnet-5", |(_, id)| id);
        find(latest).expect("the table has every family's latest")
    })
}

/// A message's tokens, with cache writes split by lifetime.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_5m: u64,
    pub cache_1h: u64,
}

impl Tokens {
    /// From an API `usage` object. Cache writes are all 5-minute ones unless `cache_creation` splits them.
    pub fn from_usage(u: &Value) -> Tokens {
        let n = |v: &Value| v.as_u64().unwrap_or(0);
        let written = n(&u["cache_creation_input_tokens"]);
        let split = &u["cache_creation"];
        let (cache_5m, cache_1h) = match (
            split["ephemeral_5m_input_tokens"].as_u64(),
            split["ephemeral_1h_input_tokens"].as_u64(),
        ) {
            (None, None) => (written, 0),
            (m5, h1) => {
                let (m5, h1) = (m5.unwrap_or(0), h1.unwrap_or(0));
                // whatever the split leaves out is priced as 5-minute writes
                (m5 + written.saturating_sub(m5 + h1), h1)
            }
        };
        Tokens {
            input: n(&u["input_tokens"]),
            output: n(&u["output_tokens"]),
            cache_read: n(&u["cache_read_input_tokens"]),
            cache_5m,
            cache_1h,
        }
    }

    /// How long, in seconds, what these tokens wrote to the cache lasts (the longer lifetime when both were
    /// written); None when they wrote nothing.
    pub fn cache_ttl(&self) -> Option<u64> {
        match (self.cache_1h, self.cache_5m) {
            (0, 0) => None,
            (0, _) => Some(5 * 60),
            _ => Some(60 * 60),
        }
    }

    /// Everything the message read and wrote.
    pub fn total(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_5m + self.cache_1h
    }

    fn is_zero(&self) -> bool {
        *self == Tokens::default()
    }

    /// Field by field, the larger: a message seen again may have grown, never shrunk.
    fn max(self, o: Tokens) -> Tokens {
        Tokens {
            input: self.input.max(o.input),
            output: self.output.max(o.output),
            cache_read: self.cache_read.max(o.cache_read),
            cache_5m: self.cache_5m.max(o.cache_5m),
            cache_1h: self.cache_1h.max(o.cache_1h),
        }
    }
}

/// What `t` costs on `model`, in USD at API prices.
pub fn cost(model: &str, t: &Tokens) -> f64 {
    let p = price(model);
    let per_m = t.input as f64 * p.input
        + t.output as f64 * p.output
        + t.cache_read as f64 * p.cache_read
        + t.cache_5m as f64 * p.input * 1.25
        + t.cache_1h as f64 * p.input * 2.0;
    per_m / 1e6
}

/// Characters per output token, about what Claude's tokenizer gives for English prose and code.
const CHARS_PER_TOKEN: u64 = 3;

/// Claude Code writes an assistant message's `usage` as the API's message start gave it: its `output_tokens` is a
/// handful whatever the message went on to say. So a message's output is estimated from the content
/// it streamed when that's more.
fn estimated_output(chars: u64) -> u64 {
    chars.div_ceil(CHARS_PER_TOKEN)
}

/// The content of one assistant line: Claude Code writes a line per content block, all under the message's id.
fn content_chars(content: &Value) -> u64 {
    let len = |v: &Value| v.as_str().map_or(0, |s| s.chars().count() as u64);
    content
        .as_array()
        .into_iter()
        .flatten()
        .map(|b| match b["type"].as_str() {
            Some("text") => len(&b["text"]),
            Some("thinking") => len(&b["thinking"]),
            Some("tool_use") => b["input"].to_string().chars().count() as u64,
            _ => 0,
        })
        .sum()
}

/// One assistant line's spend, as the stdout reader reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct Seen {
    pub msg_id: String,
    pub model: String,
    pub tokens: Tokens,
    pub chars: u64,
}

impl Seen {
    /// From an `assistant` line; None for one with no message id or no tokens (Claude Code's `<synthetic>` ones).
    pub fn from_assistant(msg: &Value) -> Option<Seen> {
        let m = &msg["message"];
        let msg_id = m["id"].as_str().filter(|s| !s.is_empty())?;
        let tokens = Tokens::from_usage(&m["usage"]);
        if tokens.is_zero() {
            return None;
        }
        Some(Seen {
            msg_id: msg_id.to_string(),
            model: m["model"].as_str().unwrap_or_default().to_string(),
            tokens,
            chars: content_chars(&m["content"]),
        })
    }
}

struct Message {
    model: String,
    tokens: Tokens,
    chars: u64,
    cost: f64,
}

/// What the delta at a turn's end is measured from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Baseline {
    /// The total the process reported at its last turn's end (0 for a new process): the delta is the turn's cost.
    Known,
    /// Nothing yet, in a process started with `--resume`: the total may start from the cost Claude Code restored.
    Resumed,
    /// The last result had no total, or a lower one.
    Lost,
}

/// How a turn's cost was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// The rise in the process's total.
    Delta,
    /// A resumed process whose total started from the conversation's earlier cost: the rise less that.
    Restored,
    /// A resumed process whose total started from 0: the rise.
    FromZero,
    /// No baseline to measure from (no total, a lower one, or a resumed process with no total kept): the estimate
    /// from the messages' usage.
    Estimated,
}

impl std::fmt::Display for How {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            How::Delta => "the rise in claude's total",
            How::Restored => "resumed: the total included the conversation's earlier cost",
            How::FromZero => "resumed: the total started from 0",
            How::Estimated => "estimated from the messages' usage",
        })
    }
}

/// A finished turn.
#[derive(Debug, Clone, PartialEq)]
pub struct Ended {
    pub cost: f64,
    pub how: How,
    /// The model the turn's messages spent most on.
    pub model: Option<String>,
    /// What the messages' usage came to.
    pub estimated: f64,
}

/// One claude process's turns: the current turn's messages by id, and the total its last result reported.
pub struct Turn {
    messages: HashMap<String, Message>,
    baseline: Baseline,
    last_total: f64,
}

impl Default for Turn {
    fn default() -> Self {
        Turn::new(false)
    }
}

impl Turn {
    /// `resumed`: the process was started with `--resume`, so its first total may include the restored cost.
    pub fn new(resumed: bool) -> Turn {
        let baseline = if resumed {
            Baseline::Resumed
        } else {
            Baseline::Known
        };
        Turn {
            messages: HashMap::new(),
            baseline,
            last_total: 0.0,
        }
    }

    /// An assistant line. Claude Code prints a message once per content block, repeating its usage, so a message is
    /// counted once, by its id.
    pub fn message(&mut self, seen: Seen) {
        let m = self.messages.entry(seen.msg_id).or_insert_with(|| Message {
            model: seen.model,
            tokens: Tokens::default(),
            chars: 0,
            cost: 0.0,
        });
        m.chars += seen.chars;
        m.tokens = m.tokens.max(seen.tokens);
        m.tokens.output = m.tokens.output.max(estimated_output(m.chars));
        m.cost = cost(&m.model, &m.tokens);
    }

    /// The turn's `result` with its `total_cost_usd` (`total`), and the total last kept for the conversation
    /// (`kept`, read only for a resumed process's first turn). Forgets the turn's messages.
    pub fn ended(&mut self, total: Option<f64>, kept: Option<f64>) -> Ended {
        // a hair under the last total is float noise, not a lower total
        let delta = total
            .and_then(|t| (t > self.last_total - 1e-9).then(|| (t - self.last_total).max(0.0)));
        let next = if delta.is_some() {
            Baseline::Known
        } else {
            Baseline::Lost
        };
        let baseline = std::mem::replace(&mut self.baseline, next);
        if let Some(t) = total {
            self.last_total = t;
        }
        let messages = std::mem::take(&mut self.messages);
        let estimated: f64 = messages.values().map(|m| m.cost).sum();
        let mut by_model: HashMap<&str, f64> = HashMap::new();
        for m in messages.values() {
            *by_model.entry(&m.model).or_default() += m.cost;
        }
        let model = by_model
            .into_iter()
            .filter(|(m, _)| !m.is_empty())
            .max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.cmp(a.0)))
            .map(|(m, _)| m.to_string());
        let (cost, how) = match (baseline, delta) {
            (Baseline::Known, Some(d)) => (d, How::Delta),
            (Baseline::Resumed, Some(d)) => match kept {
                Some(k) => {
                    let c = resumed_cost(d, k, estimated);
                    let how = if c == d { How::FromZero } else { How::Restored };
                    (c, how)
                }
                None => (estimated, How::Estimated),
            },
            _ => (estimated, How::Estimated),
        };
        Ended {
            cost,
            how,
            model,
            estimated,
        }
    }
}

/// What a resumed process's first turn cost, from the rise in its total, `delta`: that alone when Claude Code
/// started the total from nothing, or less `last` (the total last reported for the conversation) when it restored
/// that. Whichever is nearer what the turn's messages came to, `estimated`.
pub fn resumed_cost(delta: f64, last: f64, estimated: f64) -> f64 {
    let restored = delta - last;
    // a total restored and added to can read back a hair under the one kept
    if restored > -1e-9 && (restored - estimated).abs() < (delta - estimated).abs() {
        restored.max(0.0)
    } else {
        delta
    }
}

/// One ledger row, as written to `spend.jsonl`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Row {
    /// RFC3339, UTC.
    pub ts: String,
    pub claude_session_id: String,
    pub model: String,
    pub cost_usd: f64,
}

/// The ledger and the last totals, in memory: gmode reads them once at startup and appends as turns end.
#[derive(Default)]
pub struct Ledger {
    rows: Vec<(DateTime<Utc>, Row)>,
    totals: HashMap<String, f64>,
}

impl Ledger {
    /// Reads `spend.jsonl` and `spend-total.json` from `dir`; lines that don't parse are skipped.
    pub fn load(dir: &Path) -> Ledger {
        let mut ledger = Ledger::default();
        if let Ok(text) = std::fs::read_to_string(dir.join(LEDGER)) {
            for line in text.lines() {
                if let Ok(row) = serde_json::from_str::<Row>(line) {
                    ledger.push(row);
                }
            }
        }
        ledger.totals = std::fs::read_to_string(dir.join(TOTALS))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        ledger
    }

    fn push(&mut self, row: Row) {
        if let Ok(ts) = DateTime::parse_from_rfc3339(&row.ts) {
            self.rows.push((ts.with_timezone(&Utc), row));
        }
    }

    /// The total last reported for a conversation.
    pub fn kept(&self, conversation: &str) -> Option<f64> {
        self.totals.get(conversation).copied()
    }

    /// Adds a turn's row, and the conversation's new `total` when its result had one. Returns the line to append to
    /// `spend.jsonl` and, when the totals changed, the new contents of `spend-total.json`.
    pub fn record(&mut self, row: Row, total: Option<f64>) -> (String, Option<String>) {
        let mut line = serde_json::to_string(&row).expect("a row serialises");
        line.push('\n');
        let totals = match total {
            Some(t) if !row.claude_session_id.is_empty() => {
                self.totals.insert(row.claude_session_id.clone(), t);
                Some(serde_json::to_string_pretty(&self.totals).expect("totals serialise"))
            }
            _ => None,
        };
        self.push(row);
        (line, totals)
    }

    /// The sums for the footer at `now`, in `now`'s time zone: the conversation `session`, since local midnight,
    /// since Monday 00:00 local, and everything.
    pub fn periods<Tz: TimeZone>(&self, session: Option<&str>, now: &DateTime<Tz>) -> Spend {
        let tz = now.timezone();
        let date = now.date_naive();
        let today = midnight(&tz, date);
        let monday = midnight(
            &tz,
            date - chrono::Days::new(u64::from(now.weekday().num_days_from_monday())),
        );
        let mut s = Spend::default();
        for (ts, row) in &self.rows {
            s.all += row.cost_usd;
            if *ts >= monday {
                s.week += row.cost_usd;
            }
            if *ts >= today {
                s.today += row.cost_usd;
            }
            if session.is_some_and(|id| id == row.claude_session_id) {
                s.session += row.cost_usd;
            }
        }
        s
    }
}

/// 00:00 on `date` in `tz`, in UTC (the earlier one where a clock change repeats it, 01:00 where one skips it).
fn midnight<Tz: TimeZone>(tz: &Tz, date: NaiveDate) -> DateTime<Utc> {
    let naive = date.and_hms_opt(0, 0, 0).expect("midnight exists");
    match tz.from_local_datetime(&naive) {
        LocalResult::Single(t) | LocalResult::Ambiguous(t, _) => t.with_timezone(&Utc),
        LocalResult::None => tz
            .from_local_datetime(&(naive + chrono::Duration::hours(1)))
            .earliest()
            .map_or_else(|| naive.and_utc(), |t| t.with_timezone(&Utc)),
    }
}

/// Now, as a ledger row's `ts`.
pub fn now_ts() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;
    use serde_json::json;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    /// An assistant line of message `id` on haiku 4.5 with `input` input tokens and one text block.
    fn line(id: &str, input: u64, text: &str) -> Value {
        json!({"type": "assistant", "message": {"id": id, "model": "claude-haiku-4-5-20251001",
            "content": [{"type": "text", "text": text}],
            "usage": {"input_tokens": input, "output_tokens": 1, "cache_read_input_tokens": 0}}})
    }

    /// A turn whose messages come to `estimated` dollars on haiku 4.5 (1 $ per million input tokens).
    fn turn_costing(resumed: bool, estimated: f64) -> Turn {
        let mut t = Turn::new(resumed);
        let input = (estimated * 1e6).round() as u64 - 5; // the 1 output token costs 5 input tokens' worth
        t.message(Seen::from_assistant(&line("m1", input, "")).unwrap());
        t
    }

    #[test]
    fn prices_by_model_most_specific_first() {
        assert_eq!(price("claude-opus-5-5"), per_m(4.0, 20.0, 0.20));
        assert_eq!(price("claude-opus-4-1-20250805"), per_m(15.0, 75.0, 1.50));
        assert_eq!(price("claude-opus-4-5-20251101"), per_m(5.0, 25.0, 0.50));
        assert_eq!(price("claude-sonnet-4-5-20250929"), per_m(3.0, 15.0, 0.30));
        assert_eq!(price("claude-haiku-4-5-20251001"), per_m(1.0, 5.0, 0.10));
        assert_eq!(price("opus"), price("claude-opus-5-5"));
        assert_eq!(price("haiku"), price("claude-haiku-5-5"));
        assert_eq!(price("<synthetic>"), price("claude-sonnet-5"));
    }

    #[test]
    fn cache_writes_are_priced_by_their_lifetime() {
        let plain = Tokens::from_usage(&json!({"input_tokens": 1000, "output_tokens": 100,
            "cache_read_input_tokens": 10_000, "cache_creation_input_tokens": 2000}));
        assert_eq!(
            plain,
            Tokens {
                input: 1000,
                output: 100,
                cache_read: 10_000,
                cache_5m: 2000,
                cache_1h: 0
            }
        );
        // sonnet 4: 1000 * 3 + 100 * 15 + 10000 * 0.3 + 2000 * 3 * 1.25 = 15000 per million
        assert!(close(cost("claude-sonnet-4-5", &plain), 0.015));
        let split = Tokens::from_usage(&json!({"cache_creation_input_tokens": 3000,
            "cache_creation": {"ephemeral_5m_input_tokens": 1000, "ephemeral_1h_input_tokens": 2000}}));
        assert_eq!((split.cache_5m, split.cache_1h), (1000, 2000));
        assert!(close(cost("claude-sonnet-4-5", &split), 0.01575));
    }

    #[test]
    fn a_message_repeated_per_content_block_counts_once() {
        let mut t = Turn::new(false);
        // Claude Code prints msg_1 twice (a text block, then a tool call), with the same usage each time
        let usage =
            json!({"input_tokens": 1000, "output_tokens": 2, "cache_read_input_tokens": 20_000});
        let block = |content: Value| {
            json!({"type": "assistant", "message": {"id": "msg_1",
            "model": "claude-haiku-4-5-20251001", "content": [content], "usage": usage}})
        };
        t.message(Seen::from_assistant(&block(json!({"type": "text", "text": "ok"}))).unwrap());
        t.message(
            Seen::from_assistant(&block(json!({"type": "tool_use", "input": {"a": 1}}))).unwrap(),
        );
        // msg_2 once
        t.message(Seen::from_assistant(&line("msg_2", 500, "")).unwrap());
        // no id, or no tokens: not counted
        assert_eq!(
            Seen::from_assistant(&json!({"type": "assistant", "message": {"usage": usage}})),
            None
        );
        assert_eq!(
            Seen::from_assistant(
                &json!({"type": "assistant", "message": {"id": "x", "usage": {}}})
            ),
            None
        );
        let one = cost(
            "claude-haiku-4-5",
            &Tokens {
                input: 1000,
                output: 3,
                cache_read: 20_000,
                ..Default::default()
            },
        );
        let two = cost(
            "claude-haiku-4-5",
            &Tokens {
                input: 500,
                output: 1,
                ..Default::default()
            },
        );
        let ended = t.ended(None, None);
        assert!(
            close(ended.estimated, one + two),
            "{} vs {}",
            ended.estimated,
            one + two
        );
        assert_eq!(ended.model.as_deref(), Some("claude-haiku-4-5-20251001"));
        // output estimated from what streamed: 600 characters are 200 tokens
        let mut t = Turn::new(false);
        t.message(Seen::from_assistant(&line("m", 0, &"a".repeat(600))).unwrap());
        assert!(close(t.ended(None, None).estimated, 200.0 * 5.0 / 1e6));
    }

    #[test]
    fn a_normal_turn_is_the_rise_in_the_total() {
        let mut t = turn_costing(false, 0.2);
        let e = t.ended(Some(0.25), Some(9.0));
        assert_eq!(
            (e.how, e.cost),
            (How::Delta, 0.25),
            "a new process starts from 0"
        );
        let e = turn_costing(false, 0.1).ended(Some(0.25), None);
        assert_eq!(e.cost, 0.25);
        let e = t.ended(Some(0.40), None);
        assert!(close(e.cost, 0.15) && e.how == How::Delta);
    }

    #[test]
    fn a_resumed_run_whose_total_was_restored() {
        // the conversation's total was 1.75; the turn cost 0.30 and its messages say 0.28
        let mut t = turn_costing(true, 0.28);
        let e = t.ended(Some(2.05), Some(1.75));
        assert!(close(e.cost, 0.30) && e.how == How::Restored, "{e:?}");
        // the next turn in the same process is the plain rise
        let e = t.ended(Some(2.30), Some(2.05));
        assert!(close(e.cost, 0.25) && e.how == How::Delta, "{e:?}");
    }

    #[test]
    fn a_resumed_run_whose_total_started_from_zero() {
        let mut t = turn_costing(true, 0.28);
        let e = t.ended(Some(0.30), Some(1.75));
        assert!(close(e.cost, 0.30) && e.how == How::FromZero, "{e:?}");
        // a small total kept: 0.30 is nearer the messages than 0.20
        assert_eq!(resumed_cost(0.30, 0.10, 0.28), 0.30);
        assert!(close(resumed_cost(0.30, 0.10, 0.19), 0.20));
        // a hair under the total kept: restored, and nothing spent since
        assert_eq!(resumed_cost(1.75 - 1e-12, 1.75, 0.0), 0.0);
        // no total kept for the conversation: the estimate
        let e = turn_costing(true, 0.28).ended(Some(2.05), None);
        assert!(close(e.cost, 0.28) && e.how == How::Estimated, "{e:?}");
    }

    #[test]
    fn a_lost_baseline_counts_the_estimate() {
        let mut t = turn_costing(false, 0.1);
        assert_eq!(t.ended(Some(1.0), None).how, How::Delta);
        // no total: the estimate, and the next turn's rise would include this turn, so it's estimated too
        t.message(Seen::from_assistant(&line("a", 50_000, "")).unwrap());
        let e = t.ended(None, None);
        assert!(e.how == How::Estimated && close(e.cost, 0.050005), "{e:?}");
        t.message(Seen::from_assistant(&line("b", 20_000, "")).unwrap());
        let e = t.ended(Some(1.3), None);
        assert!(e.how == How::Estimated && close(e.cost, 0.020005), "{e:?}");
        assert_eq!(t.ended(Some(1.4), None).how, How::Delta);
        // a lower total: the estimate
        let e = t.ended(Some(0.5), None);
        assert_eq!((e.how, e.cost), (How::Estimated, 0.0));
    }

    fn row(ts: &str, session: &str, cost_usd: f64) -> Row {
        Row {
            ts: ts.into(),
            claude_session_id: session.into(),
            model: "haiku".into(),
            cost_usd,
        }
    }

    #[test]
    fn periods_at_a_fixed_time_and_offset() {
        let mut l = Ledger::default();
        // Wednesday 2026-11-25. In UTC+02:00, local midnight is 2026-11-24T22:00Z and Monday 00:00 is
        // 2026-11-22T22:00Z; in UTC-05:00 they are 2026-11-25T05:00Z and 2026-11-23T05:00Z.
        for r in [
            row("2026-11-01T12:00:00Z", "old", 10.0),
            row("2026-11-22T23:00:00Z", "a", 1.0), // Mon 01:00 at +2; Sun 18:00 at -5
            row("2026-11-24T21:00:00Z", "a", 0.5), // Tue 23:00 at +2; Tue 16:00 at -5
            row("2026-11-25T03:00:00Z", "b", 0.25), // Wed 05:00 at +2; Tue 22:00 at -5
            row("2026-11-25T09:00:00Z", "b", 0.125), // Wed 11:00 at +2; Wed 04:00 at -5
            row("not a time", "b", 99.0),
        ] {
            l.record(r, None);
        }
        let at = |offset_h: i32| {
            FixedOffset::east_opt(offset_h * 3600)
                .unwrap()
                .from_utc_datetime(
                    &"2026-11-25T09:30:00Z"
                        .parse::<DateTime<Utc>>()
                        .unwrap()
                        .naive_utc(),
                )
        };
        assert_eq!(
            l.periods(Some("b"), &at(2)),
            Spend {
                session: 0.375,
                today: 0.375,
                week: 1.875,
                all: 11.875
            }
        );
        assert_eq!(
            l.periods(Some("a"), &at(-5)),
            Spend {
                session: 1.5,
                today: 0.125,
                week: 0.875,
                all: 11.875
            }
        );
        assert_eq!(l.periods(None, &at(-5)).session, 0.0);
        // on Monday morning the week starts that midnight: the 23:00Z row is Sunday in UTC, Monday at +02:00
        let monday = |offset_h: i32| {
            FixedOffset::east_opt(offset_h * 3600)
                .unwrap()
                .from_utc_datetime(
                    &"2026-11-23T08:00:00Z"
                        .parse::<DateTime<Utc>>()
                        .unwrap()
                        .naive_utc(),
                )
        };
        assert_eq!(l.periods(None, &monday(0)).week, 0.875);
        assert_eq!(l.periods(None, &monday(2)).week, 1.875);
    }

    #[test]
    fn the_ledger_round_trips_through_its_files() {
        let dir = std::env::temp_dir().join(format!(
            "gmode-spend-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut l = Ledger::load(&dir);
        assert_eq!(l.kept("s1"), None);
        let (line, totals) = l.record(row("2026-11-25T09:00:00Z", "s1", 0.25), Some(0.25));
        assert_eq!(
            line,
            "{\"ts\":\"2026-11-25T09:00:00Z\",\"claude_session_id\":\"s1\",\"model\":\"haiku\",\"cost_usd\":0.25}\n"
        );
        std::fs::write(dir.join(LEDGER), format!("{line}garbage\n")).unwrap();
        std::fs::write(dir.join(TOTALS), totals.unwrap()).unwrap();
        let (_, none) = l.record(row("2026-11-25T10:00:00Z", "", 0.5), Some(0.5));
        assert_eq!(none, None, "no conversation, no total kept");
        let back = Ledger::load(&dir);
        assert_eq!(back.kept("s1"), Some(0.25));
        assert_eq!(back.rows.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
