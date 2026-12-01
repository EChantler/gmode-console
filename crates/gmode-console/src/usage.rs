//! The plan's quota for the footer: how much of the session (5-hour) and weekly windows is used, and when each
//! resets. A task reads the OAuth usage endpoint that Claude Code's `/usage` reads, about once a minute, never within
//! 15 s of the last read, backing off on 429 and reading less often for a while after one. claude's
//! `rate_limit_event` lines bring the same numbers for free in between.
//!
//! The token is Claude Code's. It's read fresh for each request (Claude Code's processes refresh it), handed to curl
//! on stdin so `ps` never shows it, never logged, and never refreshed here: refreshing rotates the refresh token and
//! can sign Claude Code out. A missing or expired token shows as "signed out". `--no-usage` (or `GMODE_USAGE=off`)
//! turns the endpoint off; claude's events still count.

use chrono::{DateTime, Local, SecondsFormat, TimeZone, Utc};
use gmode_protocol::{Usage, UsageWindow};
use serde_json::Value;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::Notify;

const URL: &str = "https://api.anthropic.com/api/oauth/usage";
/// How often to read the endpoint, and how long an event keeps the numbers fresh instead.
const EVERY: Duration = Duration::from_secs(60);
/// The least time between two reads, however often events ask for one.
const MIN_GAP: Duration = Duration::from_secs(15);
/// The longest wait after repeated 429s without a Retry-After.
const MAX_BACKOFF: Duration = Duration::from_secs(600);
/// The furthest apart 429s push reads that work.
const SLOWEST: Duration = Duration::from_secs(300);
/// This many good reads in a row halve the time between reads again, down to EVERY.
const EASE_AFTER: u32 = 10;
/// Numbers this old, with the reads since failing, are stale.
const STALE_AFTER: Duration = Duration::from_secs(300);

/// A window as read.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    /// 0 to 100, to a tenth.
    pub percent: f64,
    pub resets_at: Option<DateTime<Utc>>,
}

/// The latest numbers, and the bell events ring to ask for a read now.
pub struct Meter {
    state: Mutex<State>,
    kick: Notify,
    enabled: bool,
}

#[derive(Debug, Default)]
struct State {
    session: Option<Window>,
    weekly: Option<Window>,
    stale: bool,
    note: Option<String>,
    /// When numbers last came in, from a read or an event.
    good: Option<Instant>,
    /// When an event last brought numbers.
    fresh: Option<Instant>,
}

impl State {
    fn wire<Tz: TimeZone>(&self, tz: &Tz) -> Usage
    where
        Tz::Offset: std::fmt::Display,
    {
        let w = |w: &Option<Window>, weekly: bool| {
            w.as_ref().map(|w| UsageWindow {
                percent: w.percent,
                resets_at: w
                    .resets_at
                    .map(|t| t.to_rfc3339_opts(SecondsFormat::Secs, true)),
                resets: w.resets_at.map(|t| label(t, tz, weekly)),
            })
        };
        Usage {
            session: w(&self.session, false),
            weekly: w(&self.weekly, true),
            stale: self.stale,
            note: self.note.clone(),
        }
    }
}

/// A reset time as the footer shows it, in `tz`: "14:10" for the session window, "Fri 09:00" for the week.
fn label<Tz: TimeZone>(t: DateTime<Utc>, tz: &Tz, weekly: bool) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let local = t.with_timezone(tz);
    local
        .format(if weekly { "%a %H:%M" } else { "%H:%M" })
        .to_string()
}

impl Meter {
    /// `enabled`: read the endpoint. Without it the numbers come from claude's events only.
    pub fn new(enabled: bool) -> Meter {
        let state = State {
            stale: true, // until the first read or event
            note: (!enabled).then(|| Usage::OFF.to_string()),
            ..Default::default()
        };
        Meter {
            state: Mutex::new(state),
            kick: Notify::new(),
            enabled,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The numbers as the game gets them, reset times in local time.
    pub fn snapshot(&self) -> Usage {
        self.lock().wire(&Local)
    }

    /// Takes the numbers a previous gmode had (`gmode upgrade`), so the footer doesn't lose them until the next read
    /// or event.
    pub fn restore(&self, u: &Usage) {
        let window = |w: &Option<gmode_protocol::UsageWindow>| {
            w.as_ref().map(|w| Window {
                percent: w.percent,
                resets_at: w
                    .resets_at
                    .as_deref()
                    .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
                    .map(|t| t.with_timezone(&Utc)),
            })
        };
        self.update(|st| {
            st.session = window(&u.session);
            st.weekly = window(&u.weekly);
            st.stale = u.stale;
            // "off" is this meter's own to say
            if u.note.is_some() && u.note.as_deref() != Some(Usage::OFF) {
                st.note = u.note.clone();
            }
            if !u.stale {
                st.good = Some(Instant::now());
            }
        });
    }

    /// Changes the numbers; returns them when that changed what the game shows.
    fn update(&self, f: impl FnOnce(&mut State)) -> Option<Usage> {
        let mut st = self.lock();
        let before = st.wire(&Local);
        f(&mut st);
        let after = st.wire(&Local);
        (after != before).then_some(after)
    }

    /// A `rate_limit_event`: its numbers at once when it has them, and a read of the endpoint when it doesn't or a
    /// limit was hit. Runs in claude's stdout reader, so it only locks and rings. Returns the numbers if they changed.
    pub fn on_event(&self, ev: Event) -> Option<Usage> {
        let poll = ev.poll;
        let changed = self.update(|st| {
            apply_event(st, ev, Instant::now());
        });
        if poll && self.enabled {
            self.kick.notify_one();
        }
        changed
    }

    /// Waits for the next read: `gap` after the last one, later while events keep the numbers fresh, and sooner
    /// when an event asks, unless backing off, but never within MIN_GAP of the last read.
    async fn wait(&self, last: Instant, gap: Duration, backing_off: bool) {
        let mut due = last + gap;
        loop {
            tokio::select! {
                () = tokio::time::sleep_until(due.into()) => {
                    let fresh = self.lock().fresh;
                    match fresh {
                        Some(f) if f + EVERY > Instant::now() => due = f + EVERY,
                        _ => return,
                    }
                }
                () = self.kick.notified(), if !backing_off => {
                    tokio::time::sleep_until((last + MIN_GAP).into()).await;
                    return;
                }
            }
        }
    }
}

/// Reads the endpoint now, then about once a minute (less often after 429s) for as long as gmode runs (unless it's
/// off). `on_change` gets the numbers whenever what the game shows changes; `log` gets a line each time the reason
/// reads fail changes, a single 429 aside.
pub fn start(
    meter: Arc<Meter>,
    on_change: impl Fn(Usage) + Send + 'static,
    log: impl Fn(String) + Send + 'static,
) {
    if !meter.enabled {
        return;
    }
    tokio::spawn(async move {
        let mut pace = Pace::default();
        let mut logged: Option<String> = None;
        loop {
            let last = Instant::now();
            let read = fetch().await;
            let failed = read.as_ref().err();
            let gap = pace.after(failed);
            // one 429 on its own is only the reads finding their pace
            if pace.limits != 1
                && let Some(line) = log_line(&mut logged, failed)
            {
                log(line);
            }
            let changed = meter.update(|st| match read {
                Ok((session, weekly)) => read_ok(st, session, weekly, Instant::now()),
                Err(f) => read_failed(st, &f, Instant::now()),
            });
            if let Some(u) = changed {
                on_change(u);
            }
            meter.wait(last, gap, pace.backoff.is_some()).await;
        }
    });
}

/// How far apart the reads are.
#[derive(Debug)]
struct Pace {
    /// Between reads that work: EVERY, doubled by each 429 up to SLOWEST, and eased back after EASE_AFTER good reads.
    every: Duration,
    /// The wait after the last read, when that was a 429.
    backoff: Option<Duration>,
    /// 429s in a row.
    limits: u32,
    /// Good reads since the last 429 or easing.
    good: u32,
}

impl Default for Pace {
    fn default() -> Pace {
        Pace {
            every: EVERY,
            backoff: None,
            limits: 0,
            good: 0,
        }
    }
}

impl Pace {
    /// Takes in how a read went; returns how long after it the next one is due.
    fn after(&mut self, failed: Option<&Failure>) -> Duration {
        if let Some(Failure::Limited(retry_after)) = failed {
            self.every = (self.every * 2).min(SLOWEST);
            let wait = backoff(self.backoff, *retry_after).max(self.every);
            self.backoff = Some(wait);
            self.limits += 1;
            self.good = 0;
            return wait;
        }
        self.backoff = None;
        self.limits = 0;
        if failed.is_none() {
            self.good += 1;
            if self.good >= EASE_AFTER {
                self.every = (self.every / 2).max(EVERY);
                self.good = 0;
            }
        }
        self.every
    }
}

/// The line for gmode's log after a read, if the reason reads fail has changed since the last one.
fn log_line(logged: &mut Option<String>, failed: Option<&Failure>) -> Option<String> {
    let reason = failed.map(Failure::message);
    if reason == *logged {
        return None;
    }
    *logged = reason;
    Some(match failed {
        None => "quota: reading the usage endpoint again".into(),
        Some(f @ Failure::Unreachable(why)) => format!("quota: {}: {why}", f.message()),
        Some(f) => format!("quota: {}", f.message()),
    })
}

/// The endpoint knows both windows, so a good read replaces both.
fn read_ok(st: &mut State, session: Option<Window>, weekly: Option<Window>, now: Instant) {
    st.session = session;
    st.weekly = weekly;
    st.stale = false;
    st.note = None;
    st.good = Some(now);
}

/// A failed read keeps the numbers. They're stale at once when Claude Code is signed out, else once nothing has
/// brought numbers for STALE_AFTER.
fn read_failed(st: &mut State, f: &Failure, now: Instant) {
    st.note = Some(f.note().to_string());
    let old = st
        .good
        .is_none_or(|g| now.saturating_duration_since(g) > STALE_AFTER);
    st.stale = matches!(f, Failure::SignedOut | Failure::Expired) || old;
}

/// An event replaces only the windows it carries. Returns whether it carried any.
fn apply_event(st: &mut State, ev: Event, now: Instant) -> bool {
    if ev.session.is_none() && ev.weekly.is_none() {
        return false;
    }
    st.session = ev.session.or(st.session.take());
    st.weekly = ev.weekly.or(st.weekly.take());
    st.stale = false;
    st.note = None;
    st.good = Some(now);
    st.fresh = Some(now);
    true
}

/// How long to wait after a 429: what Retry-After says, else twice the last wait, up to MAX_BACKOFF.
fn backoff(last: Option<Duration>, retry_after: Option<Duration>) -> Duration {
    match retry_after {
        Some(after) => after.clamp(EVERY, Duration::from_secs(3600)),
        None => (last.unwrap_or(EVERY) * 2).min(MAX_BACKOFF),
    }
}

/// Why a read failed.
#[derive(Debug, PartialEq)]
enum Failure {
    SignedOut,
    Expired,
    /// A 429, with its Retry-After.
    Limited(Option<Duration>),
    Status(u16),
    /// curl's own words, for gmode's log.
    Unreachable(String),
    Unreadable,
}

impl Failure {
    /// For gmode's log: never the token or the answer's body.
    fn message(&self) -> String {
        match self {
            Failure::SignedOut => "Claude Code isn't signed in".into(),
            Failure::Expired => {
                "Claude Code's token expired; it refreshes when claude next runs".into()
            }
            Failure::Limited(_) => "usage reads are rate limited".into(),
            Failure::Status(code) => format!("api.anthropic.com answered {code}"),
            Failure::Unreachable(_) => "can't reach api.anthropic.com".into(),
            Failure::Unreadable => "can't read the usage endpoint's answer".into(),
        }
    }

    /// For the game, in a word or two.
    fn note(&self) -> &'static str {
        match self {
            Failure::SignedOut | Failure::Expired => Usage::SIGNED_OUT,
            Failure::Limited(_) => "rate limited",
            Failure::Status(_) => "api error",
            Failure::Unreachable(_) => "offline",
            Failure::Unreadable => "unreadable",
        }
    }
}

async fn fetch() -> Result<(Option<Window>, Option<Window>), Failure> {
    let json = credentials().await.ok_or(Failure::SignedOut)?;
    let token = access_token(&json, Utc::now().timestamp_millis())?;
    let (code, retry_after, body) = get(&token).await?;
    match code {
        200 => {
            let v = serde_json::from_str(&body).map_err(|_| Failure::Unreadable)?;
            parse_endpoint(&v).ok_or(Failure::Unreadable)
        }
        401 => Err(Failure::Expired),
        429 => Err(Failure::Limited(retry_after)),
        _ => Err(Failure::Status(code)),
    }
}

/// The credentials JSON Claude Code keeps: in the Keychain on a Mac, else in its config folder.
async fn credentials() -> Option<String> {
    if cfg!(target_os = "macos") {
        let mut cmd = Command::new("security");
        cmd.args([
            "find-generic-password",
            "-s",
            "Claude Code-credentials",
            "-w",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true);
        if let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(10), cmd.output()).await
            && out.status.success()
        {
            return Some(String::from_utf8_lossy(&out.stdout).into_owned());
        }
    }
    let dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".claude")))?;
    tokio::fs::read_to_string(dir.join(".credentials.json"))
        .await
        .ok()
}

/// The access token in Claude Code's credentials, unless it has expired (`expiresAt` is in ms).
fn access_token(json: &str, now_ms: i64) -> Result<String, Failure> {
    let v: Value = serde_json::from_str(json).map_err(|_| Failure::SignedOut)?;
    let oauth = &v["claudeAiOauth"];
    // it goes inside a quoted line of curl's config
    let plain = |t: &&str| {
        !t.is_empty()
            && t.bytes()
                .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\')
    };
    let token = oauth["accessToken"]
        .as_str()
        .filter(plain)
        .ok_or(Failure::SignedOut)?;
    if oauth["expiresAt"].as_i64().is_some_and(|at| at <= now_ms) {
        return Err(Failure::Expired);
    }
    Ok(token.to_string())
}

/// GETs the endpoint. curl reads the headers from a config on stdin, keeping the token out of argv where `ps`
/// would show it. Returns the status, any Retry-After, and the body.
async fn get(token: &str) -> Result<(u16, Option<Duration>, String), Failure> {
    let failed = |e: std::io::Error| Failure::Unreachable(format!("curl: {e}"));
    let mut child = Command::new("curl")
        .args([
            "-sS",
            "--max-time",
            "20",
            "-w",
            "\n%{http_code} %header{retry-after}",
            "-K",
            "-",
            URL,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .map_err(failed)?;
    let config = format!(
        "header = \"Authorization: Bearer {token}\"\nheader = \"anthropic-beta: oauth-2025-04-20\"\n"
    );
    let mut stdin = child.stdin.take().expect("piped");
    stdin.write_all(config.as_bytes()).await.map_err(failed)?;
    drop(stdin);
    let out = tokio::time::timeout(Duration::from_secs(30), child.wait_with_output())
        .await
        .map_err(|_| Failure::Unreachable("curl timed out".into()))?
        .map_err(failed)?;
    if !out.status.success() {
        return Err(Failure::Unreachable(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let (body, status) = text.rsplit_once('\n').unwrap_or_default();
    let mut status = status.split_whitespace();
    let code = status
        .next()
        .and_then(|c| c.parse().ok())
        .ok_or(Failure::Unreadable)?;
    let retry_after = status
        .next()
        .and_then(|s| s.parse().ok())
        .map(Duration::from_secs);
    Ok((code, retry_after, body.to_string()))
}

/// The session and weekly windows in the endpoint's answer, where `utilization` is already a percentage.
fn parse_endpoint(v: &Value) -> Option<(Option<Window>, Option<Window>)> {
    if v.get("five_hour").is_none() && v.get("seven_day").is_none() {
        return None;
    }
    let read = |w: &Value| {
        Some(window(
            w["utilization"].as_f64()?,
            w["resets_at"].as_str().and_then(rfc3339),
        ))
    };
    Some((read(&v["five_hour"]), read(&v["seven_day"])))
}

/// What a `rate_limit_event` says.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    session: Option<Window>,
    weekly: Option<Window>,
    /// Read the endpoint now: the event had no windows, or a limit was hit.
    poll: bool,
}

/// A `rate_limit_event` line. Here `utilization` is a fraction and `resetsAt` is in epoch seconds.
pub fn parse_event(msg: &Value) -> Event {
    let info = &msg["rate_limit_info"];
    let windows = &info["unifiedWindows"];
    let read = |w: &Value| {
        Some(window(
            w["utilization"].as_f64()? * 100.0,
            w["resetsAt"]
                .as_f64()
                .and_then(|s| DateTime::from_timestamp(s.ceil() as i64, 0)),
        ))
    };
    let (session, weekly) = (read(&windows["five_hour"]), read(&windows["seven_day"]));
    // "allowed_warning" isn't a limit hit: the windows say how close it is
    let hit = [
        &info["status"],
        &windows["five_hour"]["status"],
        &windows["seven_day"]["status"],
    ]
    .iter()
    .any(|s| s.as_str().is_some_and(|s| !s.starts_with("allowed")));
    Event {
        poll: hit || (session.is_none() && weekly.is_none()),
        session,
        weekly,
    }
}

/// Rounded to a tenth, so an event's 0.2 shows as the endpoint's 20, not 20.000000000000004.
fn window(percent: f64, resets_at: Option<DateTime<Utc>>) -> Window {
    Window {
        percent: (percent * 10.0).round() / 10.0,
        resets_at,
    }
}

/// Whole seconds, rounded up: the endpoint's times carry the request's fraction of a second either side of the real
/// reset (events say 07:00:00 where it says 06:59:59.6), and the weekly reset shouldn't read as 06:59.
fn rfc3339(s: &str) -> Option<DateTime<Utc>> {
    let t = DateTime::parse_from_rfc3339(s).ok()?;
    DateTime::from_timestamp(t.timestamp() + i64::from(t.timestamp_subsec_nanos() > 0), 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;
    use serde_json::json;

    fn at(s: &str) -> Option<DateTime<Utc>> {
        Some(s.parse().unwrap())
    }

    fn w(percent: f64, resets_at: &str) -> Option<Window> {
        Some(Window {
            percent,
            resets_at: at(resets_at),
        })
    }

    /// A real event's shape (from Claude Code 2.1.x).
    fn event() -> Value {
        json!({"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1793877000,"rateLimitType":"five_hour",
            "overageStatus":"rejected","isUsingOverage":false,"unifiedWindows":{
            "five_hour":{"utilization":0.2,"resetsAt":1793877000,"status":"allowed"},
            "seven_day":{"utilization":0.01,"resetsAt":1794466800,"status":"allowed"}}},"uuid":"u","session_id":"s"})
    }

    #[test]
    fn reads_the_endpoint() {
        let v = json!({"five_hour":{"utilization":20.0,"resets_at":"2026-11-05T11:10:00.982740+00:00"},
            "seven_day":{"utilization":1.0,"resets_at":"2026-11-12T06:59:59.982761+00:00"},"seven_day_opus":null,
            "limits":[{"kind":"session","percent":20,"severity":"normal","resets_at":"2026-11-05T11:10:00.982740+00:00"}]});
        assert_eq!(
            parse_endpoint(&v).unwrap(),
            (
                w(20.0, "2026-11-05T11:10:01Z"),
                w(1.0, "2026-11-12T07:00:00Z")
            )
        );
        let v = json!({"five_hour":null,"seven_day":{"utilization":3.25,"resets_at":null}});
        assert_eq!(
            parse_endpoint(&v).unwrap(),
            (
                None,
                Some(Window {
                    percent: 3.3,
                    resets_at: None
                })
            )
        );
        assert_eq!(
            parse_endpoint(&json!({"type":"error","error":{"message":"nope"}})),
            None
        );
    }

    #[test]
    fn reads_an_event_as_percentages() {
        assert_eq!(
            parse_event(&event()),
            Event {
                session: w(20.0, "2026-11-05T11:10:00Z"),
                weekly: w(1.0, "2026-11-12T07:00:00Z"),
                poll: false
            }
        );
        assert_eq!(window(57.84, None).percent, 57.8);
    }

    #[test]
    fn asks_the_endpoint_when_an_event_has_no_windows_or_a_limit_was_hit() {
        let bare = json!({"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1793877000}});
        assert_eq!(
            parse_event(&bare),
            Event {
                session: None,
                weekly: None,
                poll: true
            }
        );
        let mut hit = event();
        hit["rate_limit_info"]["status"] = json!("rejected");
        let ev = parse_event(&hit);
        assert!(ev.poll && ev.session.is_some());
        let mut warned = event();
        warned["rate_limit_info"]["status"] = json!("allowed_warning");
        assert!(!parse_event(&warned).poll);
    }

    #[test]
    fn an_event_replaces_only_the_windows_it_has() {
        let now = Instant::now();
        let mut st = State {
            session: w(5.0, "2026-11-05T00:00:00Z"),
            weekly: w(40.0, "2026-11-06T00:00:00Z"),
            stale: true,
            note: Some("offline".into()),
            ..Default::default()
        };
        let mut only = event();
        only["rate_limit_info"]["unifiedWindows"]
            .as_object_mut()
            .unwrap()
            .remove("seven_day");
        assert!(apply_event(&mut st, parse_event(&only), now));
        assert_eq!(
            (st.session.clone(), st.weekly.clone()),
            (
                w(20.0, "2026-11-05T11:10:00Z"),
                w(40.0, "2026-11-06T00:00:00Z")
            )
        );
        assert!(!st.stale && st.note.is_none() && st.fresh == Some(now));
        assert!(!apply_event(
            &mut st,
            Event {
                session: None,
                weekly: None,
                poll: true
            },
            now
        ));
    }

    #[test]
    fn failed_reads_keep_the_numbers_until_they_are_old_or_signed_out() {
        let t0 = Instant::now();
        let mut st = State::default();
        read_ok(
            &mut st,
            w(20.0, "2026-11-05T11:10:00Z"),
            w(1.0, "2026-11-12T07:00:00Z"),
            t0,
        );
        assert!(!st.stale && st.note.is_none());
        // a blip: the numbers still show
        read_failed(
            &mut st,
            &Failure::Limited(None),
            t0 + Duration::from_secs(60),
        );
        assert!(!st.stale);
        assert_eq!(st.note.as_deref(), Some("rate limited"));
        assert_eq!(st.session, w(20.0, "2026-11-05T11:10:00Z"));
        // nothing new for five minutes: stale
        read_failed(
            &mut st,
            &Failure::Unreachable("x".into()),
            t0 + STALE_AFTER + Duration::from_secs(1),
        );
        assert!(st.stale);
        assert_eq!(st.note.as_deref(), Some("offline"));
        // signed out or expired: stale at once
        for f in [Failure::SignedOut, Failure::Expired] {
            let mut st = State::default();
            read_ok(&mut st, w(20.0, "2026-11-05T11:10:00Z"), None, t0);
            read_failed(&mut st, &f, t0);
            assert!(st.stale);
            assert_eq!(st.note.as_deref(), Some(Usage::SIGNED_OUT));
        }
        // never read: stale whatever the failure
        let mut st = State::default();
        read_failed(&mut st, &Failure::Status(500), t0);
        assert!(st.stale && st.note.as_deref() == Some("api error"));
    }

    #[test]
    fn a_meter_that_is_off_says_so_until_claude_brings_numbers() {
        let m = Meter::new(false);
        assert_eq!(
            m.snapshot(),
            Usage {
                session: None,
                weekly: None,
                stale: true,
                note: Some("off".into())
            }
        );
        let u = m.on_event(parse_event(&event())).expect("it changed");
        assert!(!u.stale && u.note.is_none());
        assert_eq!(u.session.unwrap().percent, 20.0);
        assert_eq!(
            m.on_event(parse_event(&event())),
            None,
            "the same numbers again"
        );
        assert_eq!(Meter::new(true).snapshot().note, None);
    }

    #[test]
    fn reset_labels_in_local_time() {
        let st = State {
            session: w(23.0, "2026-11-25T12:10:00Z"),
            weekly: w(41.0, "2026-11-27T07:00:00Z"),
            ..Default::default()
        };
        let plus2 = FixedOffset::east_opt(2 * 3600).unwrap();
        let u = st.wire(&plus2);
        let s = u.session.unwrap();
        assert_eq!(
            (s.percent, s.resets.as_deref(), s.resets_at.as_deref()),
            (23.0, Some("14:10"), Some("2026-11-25T12:10:00Z"))
        );
        assert_eq!(u.weekly.unwrap().resets.as_deref(), Some("Fri 09:00"));
        let minus8 = FixedOffset::west_opt(8 * 3600).unwrap();
        assert_eq!(
            st.wire(&minus8).weekly.unwrap().resets.as_deref(),
            Some("Thu 23:00")
        );
    }

    #[test]
    fn times() {
        assert_eq!(
            rfc3339("2026-11-12T07:59:59.25+01:00"),
            at("2026-11-12T07:00:00Z")
        );
        assert_eq!(rfc3339("2026-11-12T07:00:00Z"), at("2026-11-12T07:00:00Z"));
        assert_eq!(rfc3339("soon"), None);
    }

    #[test]
    fn reads_the_token_unless_it_expired() {
        let creds = |token: &str, at: i64| {
            json!({"claudeAiOauth":{"accessToken":token,"refreshToken":"r","expiresAt":at}})
                .to_string()
        };
        assert_eq!(
            access_token(&creds("test-token-abc_D-9", 2000), 1000),
            Ok("test-token-abc_D-9".into())
        );
        assert_eq!(
            access_token(&creds("test-token", 1000), 2000),
            Err(Failure::Expired)
        );
        assert_eq!(
            access_token(&creds("a\"\nurl = x", 2000), 1000),
            Err(Failure::SignedOut)
        );
        assert_eq!(
            access_token(r#"{"apiKey":"k"}"#, 0),
            Err(Failure::SignedOut)
        );
        assert_eq!(access_token("", 0), Err(Failure::SignedOut));
        assert_eq!(Failure::Expired.note(), Usage::SIGNED_OUT);
        assert_eq!(Failure::SignedOut.note(), Usage::SIGNED_OUT);
    }

    #[test]
    fn backs_off_on_429() {
        assert_eq!(backoff(None, None), Duration::from_secs(120));
        assert_eq!(
            backoff(Some(Duration::from_secs(240)), None),
            Duration::from_secs(480)
        );
        assert_eq!(backoff(Some(Duration::from_secs(480)), None), MAX_BACKOFF);
        assert_eq!(
            backoff(Some(MAX_BACKOFF), Some(Duration::from_secs(90))),
            Duration::from_secs(90)
        );
        assert_eq!(backoff(None, Some(Duration::from_secs(5))), EVERY);
    }

    #[test]
    fn a_429_slows_the_reads_that_follow_until_enough_work() {
        let secs = Duration::from_secs;
        let limited = Failure::Limited(None);
        let mut pace = Pace::default();
        assert_eq!(pace.after(None), EVERY);
        assert_eq!(pace.after(Some(&limited)), secs(120));
        for _ in 1..EASE_AFTER {
            assert_eq!(pace.after(None), secs(120), "not straight back to a minute");
        }
        assert_eq!(pace.after(None), EVERY);
        // in a row: longer waits, and a slowest pace once they work again
        assert_eq!(pace.after(Some(&limited)), secs(120));
        assert_eq!(pace.after(Some(&limited)), secs(240));
        assert_eq!(pace.after(Some(&limited)), secs(480));
        assert_eq!(pace.after(Some(&limited)), MAX_BACKOFF);
        assert_eq!(pace.after(None), SLOWEST);
        // a short Retry-After doesn't undercut the pace; other failures keep it
        let mut pace = Pace::default();
        pace.after(Some(&limited));
        assert_eq!(
            pace.after(Some(&Failure::Limited(Some(secs(1))))),
            secs(240)
        );
        assert_eq!(pace.after(Some(&Failure::Status(500))), secs(240));
    }

    #[test]
    fn logs_each_change_of_reason_once() {
        let mut logged = None;
        assert_eq!(log_line(&mut logged, None), None);
        let offline = Failure::Unreachable("curl: no route".into());
        assert_eq!(
            log_line(&mut logged, Some(&offline)).as_deref(),
            Some("quota: can't reach api.anthropic.com: curl: no route")
        );
        assert_eq!(log_line(&mut logged, Some(&offline)), None);
        assert_eq!(
            log_line(&mut logged, None).as_deref(),
            Some("quota: reading the usage endpoint again")
        );
    }
}
