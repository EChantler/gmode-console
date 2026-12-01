//! The client against a scripted gmode on a local socket, and without gmode at all.

use super::*;
use gmode_protocol::{BeadList, Entry, Hello, Permission};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};

fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "gmode-client-{name}-{}-{nanos}",
        std::process::id()
    ))
}

/// gmode's side of the socket, scripted by the test.
struct FakeGmode {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
}

impl FakeGmode {
    /// Listens, starts a client on it and accepts its connection and hello.
    fn start(dir: &Path) -> (FakeGmode, Client) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let dir_s = dir.display().to_string();
        let client = Client::from_vars(|k| match k {
            ADDR_ENV => Some(addr.clone()),
            DIR_ENV => Some(dir_s.clone()),
            _ => None,
        });
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut fake = FakeGmode {
            writer: stream.try_clone().unwrap(),
            reader: BufReader::new(stream),
        };
        assert_eq!(fake.line::<Hello>(), Hello::Game);
        (fake, client)
    }

    fn line<T: for<'a> serde::Deserialize<'a>>(&mut self) -> T {
        let mut l = String::new();
        self.reader.read_line(&mut l).unwrap();
        assert!(!l.is_empty(), "the client hung up");
        gmode_protocol::parse(&l).unwrap()
    }

    fn recv(&mut self) -> FromGame {
        self.line()
    }

    fn send(&mut self, msg: ToGame) {
        self.writer
            .write_all(gmode_protocol::line(&msg).as_bytes())
            .unwrap();
    }

    /// Whether the client hung up.
    fn closed(&mut self) -> bool {
        let mut l = String::new();
        matches!(self.reader.read_line(&mut l), Ok(0))
    }
}

/// Polls until `done` holds (5 s at most), returning the events seen on the way.
fn poll_until(c: &mut Client, mut done: impl FnMut(&Client) -> bool) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut events = Vec::new();
    loop {
        events.extend(c.poll());
        if done(c) {
            return events;
        }
        assert!(Instant::now() < deadline, "timed out; view: {:?}", c.view());
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn typed(s: &str) -> Input {
    Input {
        chars: s.chars().collect(),
        ..Input::default()
    }
}

fn key(f: impl FnOnce(&mut Input)) -> Input {
    let mut i = Input::default();
    f(&mut i);
    i
}

fn mono(s: &str) -> f32 {
    s.chars().count() as f32 * 10.0
}

#[test]
fn it_fits_in_an_ecs_resource() {
    fn send_sync<T: Send + Sync + 'static>() {}
    send_sync::<Client>();
}

#[test]
fn without_gmode_it_is_inert() {
    let mut c = Client::from_vars(|_| None);
    assert!(!c.is_active());
    assert_eq!(c.view().link, Link::Inert);
    assert_eq!(c.data_dir(), None);
    // no keys taken, nothing to do, nothing drawn-worthy
    let all = Input {
        toggle: true,
        attach: true,
        restart: true,
        tab: true,
        enter: true,
        escape: true,
        chars: vec!['a'],
        ..Input::default()
    };
    assert!(!c.input(&all));
    assert!(!c.view().open && c.view().input.is_empty() && !c.view().attach);
    assert!(c.poll().is_empty());
    assert!(c.view().transcript.is_empty(), "no complaints either");
    c.set_open(true);
    c.submit();
    c.exit();
    assert!(!c.view().open && c.view().transcript.is_empty());
    assert!(!c.quit_requested());
    assert_eq!(c.view().version_label(), None);
    // an empty address is no address
    assert!(!Client::from_vars(|k| (k == ADDR_ENV).then(String::new)).is_active());
}

#[test]
fn the_version_and_the_transcript_come_from_gmode() {
    let dir = scratch("connect");
    let (mut gmode, mut c) = FakeGmode::start(&dir);
    assert!(c.is_active());
    assert_eq!(c.data_dir(), Some(dir.as_path()));
    gmode.send(ToGame::Info(GameInfo {
        package: "game".into(),
        version: Some("0.1.4".into()),
        gmode: Some("0.3.0".into()),
    }));
    gmode.send(ToGame::Entry(Entry::User {
        text: "make it pink".into(),
        image: true,
    }));
    gmode.send(ToGame::Entry(Entry::Tool {
        summary: "Edit src/game.rs".into(),
    }));
    gmode.send(ToGame::State(HostState {
        busy: true,
        queued: 1,
        cost_usd: Some(0.0123),
        ..HostState::default()
    }));
    poll_until(&mut c, |c| c.view().host.busy);
    let v = c.view();
    assert_eq!(v.link, Link::Connected);
    assert_eq!(v.game.version.as_deref(), Some("0.1.4"));
    assert_eq!(v.version_label().as_deref(), Some("v0.1.4"));
    let f = v.footer(2000.0, &mono);
    assert_eq!(f.segments[0][0].text, "v0.1.4");
    assert_eq!(f.segments[0][1].text, "gmode 0.3.0");
    assert_eq!(
        v.transcript
            .lines()
            .iter()
            .map(|l| (l.kind, l.text.as_str()))
            .collect::<Vec<_>>(),
        [
            (LineKind::User, "> make it pink [+screenshot]"),
            (LineKind::Tool, "  Edit src/game.rs")
        ]
    );
    assert_eq!(v.unread, 0, "the replay isn't news");
    assert_eq!(
        v.header(),
        "  connected  |  F2 screenshot: off  |  F5 restart  |  last turn $0.0123"
    );
    assert_eq!(
        v.status("|").unwrap().0,
        "| Claude is working 0s (1 queued)... Esc interrupts"
    );
    assert_eq!(v.hint("/"), "` console  / Claude working 0s");
    // news while closed
    gmode.send(ToGame::Entry(Entry::Claude {
        text: "Done.".into(),
    }));
    poll_until(&mut c, |c| c.view().unread == 1);
    assert_eq!(c.view().hint("/"), "` console (1 new)  / Claude working 0s");
    let page = c.transcript_page(1000.0, 2, &mono);
    assert_eq!(page.lines[1], (LineKind::Claude, "Done.".to_string()));
    // gmode goes away
    drop(gmode);
    poll_until(&mut c, |c| c.view().link == Link::Lost);
    assert!(!c.view().host.busy);
    assert_eq!(
        c.view().transcript.lines().back().unwrap().text,
        "Lost the connection to gmode (another game took it, or gmode stopped)."
    );
    assert!(c.view().hint("|").ends_with("(gmode not connected)"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn keys_prompts_permissions_and_interrupts() {
    let dir = scratch("keys");
    let (mut gmode, mut c) = FakeGmode::start(&dir);
    gmode.send(ToGame::State(HostState::default()));
    poll_until(&mut c, |c| c.view().connected());

    // closed: typing is the game's, F5 isn't
    assert!(!c.input(&typed("wasd")));
    assert!(c.view().input.is_empty());
    assert!(!c.input(&key(|i| i.restart = true)));
    assert_eq!(gmode.recv(), FromGame::Restart);
    // open it: the toggle's own character isn't input
    let mut open = typed("`");
    open.toggle = true;
    assert!(c.input(&open));
    assert!(c.view().open && c.view().input.is_empty());
    assert!(c.input(&typed("hi`\u{7}x")));
    assert!(c.input(&key(|i| i.backspace = true)));
    assert_eq!(c.view().input, "hi");
    assert_eq!(c.view().input_line(500.0, &mono).text, "> hi");
    c.input(&key(|i| i.enter = true));
    assert_eq!(
        gmode.recv(),
        FromGame::Prompt {
            text: "hi".into(),
            screenshot: None
        }
    );
    assert!(c.view().input.is_empty());
    // Enter with nothing typed sends nothing; Esc while idle closes
    c.input(&key(|i| i.enter = true));
    assert!(c.input(&key(|i| i.escape = true)));
    assert!(!c.view().open);

    // a permission prompt opens the console on itself; y answers it, other keys aren't input
    c.input(&key(|i| i.toggle = true));
    c.input(&key(|i| i.tab = true));
    assert_eq!(gmode.recv(), FromGame::Beads, "the Beads view asks at once");
    c.input(&key(|i| i.toggle = true));
    assert!(!c.view().open);
    gmode.send(ToGame::State(HostState {
        busy: true,
        permission: Some(Permission {
            request_id: "r1".into(),
            tool: "Bash".into(),
            summary: "rm -rf target".into(),
        }),
        ..HostState::default()
    }));
    poll_until(&mut c, |c| c.view().host.permission.is_some());
    assert!(c.view().open && c.view().tab == Tab::Console);
    assert_eq!(
        c.view().status("|"),
        Some(("Allow Bash: rm -rf target? [y/n]".into(), style::PERMISSION))
    );
    c.input(&typed("ay"));
    assert_eq!(
        gmode.recv(),
        FromGame::Answer {
            request_id: "r1".into(),
            allow: true
        }
    );
    assert!(c.view().input.is_empty() && c.view().host.permission.is_none());
    // Esc while Claude works interrupts rather than closes
    c.input(&key(|i| i.escape = true));
    assert_eq!(gmode.recv(), FromGame::Interrupt);
    assert!(c.view().open);

    // scrolling: the wheel moves three lines a notch, PageUp a page
    for i in 0..30 {
        gmode.send(ToGame::Entry(Entry::Claude {
            text: format!("line {i}"),
        }));
    }
    poll_until(&mut c, |c| c.view().transcript.lines().len() >= 30);
    c.transcript_page(1000.0, 5, &mono);
    c.input(&key(|i| i.wheel = 1.0));
    assert_eq!(c.transcript_page(1000.0, 5, &mono).below, 3);
    c.input(&key(|i| i.page_up = true));
    let page = c.transcript_page(1000.0, 5, &mono);
    assert_eq!(page.below, 7);
    assert_eq!(page.lines[4].1, "line 22");
    c.input(&key(|i| i.page_down = true));
    c.input(&key(|i| i.wheel = -5.0));
    assert_eq!(c.transcript_page(1000.0, 5, &mono).below, 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn screenshots_are_answered_later() {
    let dir = scratch("shots");
    let (mut gmode, mut c) = FakeGmode::start(&dir);
    gmode.send(ToGame::State(HostState::default()));
    poll_until(&mut c, |c| c.view().connected());

    // `gmode screenshot`: an event now, the answer whenever the game has it
    let path = dir.join("screenshot.png");
    gmode.send(ToGame::Screenshot {
        id: 7,
        path: path.display().to_string(),
    });
    let events = poll_until(&mut c, |c| !c.owed.is_empty());
    let [Event::Capture(shot)] = &events[..] else {
        panic!("{events:?}")
    };
    assert_eq!(shot.path, path);
    for _ in 0..3 {
        assert!(c.poll().is_empty(), "asked once");
    }
    c.screenshot_done(shot.id, Err("no GPU".into()));
    assert_eq!(
        gmode.recv(),
        FromGame::ScreenshotDone {
            id: 7,
            error: Some("no GPU".into())
        }
    );
    c.screenshot_done(shot.id, Ok(()));

    // F2 then Enter: the prompt waits for its screenshot
    c.input(&key(|i| i.toggle = true));
    c.input(&key(|i| i.attach = true));
    assert!(c.view().attach);
    assert_eq!(c.view().input_line(500.0, &mono).text, "[+screenshot] > ");
    c.input(&typed("look"));
    c.input(&key(|i| i.enter = true));
    assert!(!c.view().attach, "F2 is for one prompt");
    let [Event::Capture(attach)] = &c.poll()[..] else {
        panic!()
    };
    assert_eq!(attach.path, dir.join(ATTACH_FILE));
    c.screenshot_done(attach.id, Ok(()));
    assert_eq!(
        gmode.recv(),
        FromGame::Prompt {
            text: "look".into(),
            screenshot: Some(dir.join(ATTACH_FILE).display().to_string())
        }
    );
    // a failed capture still sends the prompt, without the screenshot, and says why
    c.input(&key(|i| i.attach = true));
    c.input(&typed("again"));
    c.input(&key(|i| i.enter = true));
    let [Event::Capture(attach)] = &c.poll()[..] else {
        panic!()
    };
    c.screenshot_done(attach.id, Err("window minimised".into()));
    assert_eq!(
        gmode.recv(),
        FromGame::Prompt {
            text: "again".into(),
            screenshot: None
        }
    );
    assert_eq!(
        c.view().transcript.lines().back().unwrap().text,
        "No screenshot attached: window minimised"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn save_and_quit_then_exit_keeps_the_console_state() {
    let dir = scratch("quit");
    let (mut gmode, mut c) = FakeGmode::start(&dir);
    gmode.send(ToGame::State(HostState::default()));
    poll_until(&mut c, |c| c.view().connected());
    c.input(&key(|i| i.toggle = true));
    c.input(&typed("half a thought"));
    gmode.send(ToGame::SaveAndQuit);
    let events = poll_until(&mut c, Client::quit_requested);
    assert_eq!(events, [Event::SaveAndQuit]);
    gmode.send(ToGame::SaveAndQuit);
    assert!(poll_until(&mut c, |_| true).is_empty(), "said once");
    // the game saves its own state, then:
    c.exit();
    assert!(
        gmode.closed(),
        "hung up without a Quit: gmode asked for this exit"
    );
    assert!(!c.input(&key(|i| i.toggle = true)), "nothing after exit");
    c.exit();

    // the next game opens where this one left off
    let (mut gmode, mut c) = FakeGmode::start(&dir);
    assert!(c.view().open);
    assert_eq!(c.view().input, "half a thought");
    // the player closes the window: gmode hears Quit (and stops too)
    gmode.send(ToGame::State(HostState::default()));
    poll_until(&mut c, |c| c.view().connected());
    c.exit();
    assert_eq!(gmode.recv(), FromGame::Quit);
    assert!(gmode.closed());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_beads_view() {
    let dir = scratch("beads");
    let (mut gmode, mut c) = FakeGmode::start(&dir);
    gmode.send(ToGame::State(HostState::default()));
    poll_until(&mut c, |c| c.view().connected());
    c.input(&key(|i| i.toggle = true));
    c.input(&key(|i| i.tab = true));
    assert_eq!(gmode.recv(), FromGame::Beads);
    assert_eq!(c.view().beads_status("|").0, "Reading beads...");
    // no database: how to start one
    gmode.send(ToGame::Beads(BeadList {
        error: Some(BeadList::NO_DATABASE.into()),
        ..BeadList::default()
    }));
    poll_until(&mut c, |c| c.view().beads.list.is_some());
    let ListPage::Message(lines) = c.beads_list_page(5) else {
        panic!()
    };
    assert!(
        lines.iter().any(|(l, _)| l.contains("bd init")),
        "{lines:?}"
    );

    let bead = |id: &str, group| gmode_protocol::Bead {
        id: id.into(),
        title: format!("{id} title"),
        status: "open".into(),
        priority: 1,
        issue_type: "task".into(),
        group,
    };
    gmode.send(ToGame::Beads(BeadList {
        beads: vec![
            bead("demo-1", gmode_protocol::BeadGroup::Ready),
            bead("demo-2", gmode_protocol::BeadGroup::Ready),
        ],
        ..BeadList::default()
    }));
    poll_until(&mut c, |c| c.view().beads.beads().len() == 2);
    assert_eq!(c.view().beads_status("|").0, "2 open beads");
    // typing goes nowhere; Down selects, Enter opens and asks for the detail
    c.input(&typed("xyz"));
    assert!(c.view().input.is_empty());
    c.input(&key(|i| i.down = true));
    c.input(&key(|i| i.enter = true));
    assert_eq!(
        gmode.recv(),
        FromGame::BeadDetail {
            id: "demo-2".into()
        }
    );
    assert!(matches!(
        c.beads_detail_page(500.0, 14.0, 5, &mono),
        Some(DetailPage::Reading(_))
    ));
    // c: work on it in the console
    c.input(&typed("c"));
    assert_eq!(c.view().tab, Tab::Console);
    assert_eq!(c.view().input, "Work on demo-2: demo-2 title");
    // back in the Beads view, Esc leaves the bead, then closes the console
    c.input(&key(|i| i.tab = true));
    c.input(&key(|i| i.escape = true));
    assert!(c.view().beads.detail.is_none() && c.view().open);
    c.input(&key(|i| i.escape = true));
    assert!(!c.view().open);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_changes_view() {
    let dir = scratch("changes");
    let (mut gmode, mut c) = FakeGmode::start(&dir);
    gmode.send(ToGame::State(HostState::default()));
    poll_until(&mut c, |c| c.view().connected());
    c.input(&key(|i| i.toggle = true));
    // Console, Beads, Changes
    c.input(&key(|i| i.tab = true));
    c.input(&key(|i| i.tab = true));
    assert_eq!(c.view().tab, Tab::Changes);
    assert_eq!(c.view().changes_status("|").0, "No versions recorded yet.");
    let change = |n: u32| gmode_protocol::Change {
        version: format!("0.1.{n}"),
        time: "2026-11-27 20:40".into(),
        note: format!("change {n}"),
    };
    gmode.send(ToGame::Changelog(gmode_protocol::Changelog {
        changes: (1..=3).map(change).collect(),
    }));
    poll_until(&mut c, |c| c.view().changes_status("|").0 == "3 versions");
    let shown = |c: &mut Client| -> Vec<String> {
        let page = c.changes_page(500.0, 2, &mono);
        page.lines.iter().map(|(_, text)| text.clone()).collect()
    };
    // the newest at the bottom, and Up scrolls to older ones; typing goes nowhere
    assert_eq!(shown(&mut c), ["v0.1.3   2026-11-27 20:40", "  change 3"]);
    c.input(&typed("xyz"));
    c.input(&key(|i| i.up = true));
    c.input(&key(|i| i.up = true));
    assert_eq!(shown(&mut c), ["v0.1.2   2026-11-27 20:40", "  change 2"]);
    assert!(c.view().input.is_empty());
    c.input(&key(|i| i.tab = true));
    assert_eq!(c.view().tab, Tab::Console);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_cursor_moves_through_the_input() {
    let dir = scratch("cursor");
    let (mut gmode, mut c) = FakeGmode::start(&dir);
    gmode.send(ToGame::State(HostState::default()));
    poll_until(&mut c, |c| c.view().connected());
    c.input(&key(|i| i.toggle = true));
    c.input(&typed("make it pink"));
    let left = key(|i| i.left = true);
    let right = key(|i| i.right = true);
    let word_left = key(|i| (i.left, i.by_word) = (true, true));
    let word_right = key(|i| (i.right, i.by_word) = (true, true));
    // by words, then typing and Backspace in the middle
    c.input(&word_left);
    c.input(&word_left);
    c.input(&typed("all of "));
    assert_eq!(c.view().input, "make all of it pink");
    c.input(&left);
    c.input(&key(|i| i.backspace = true));
    assert_eq!(c.view().input, "make all o it pink");
    let line = c.view().input_line(500.0, &mono);
    assert_eq!(
        (line.before.as_str(), line.under.as_str()),
        ("> make all o", " ")
    );
    // neither end is passed; characters wider than a byte are stepped over whole
    for _ in 0..40 {
        c.input(&left);
    }
    c.input(&key(|i| i.backspace = true));
    c.input(&typed("\u{e9}"));
    c.input(&left);
    c.input(&right);
    c.input(&typed("!"));
    assert_eq!(c.view().input, "\u{e9}!make all o it pink");
    c.input(&word_right);
    c.input(&typed(","));
    assert_eq!(c.view().input, "\u{e9}!make, all o it pink");
    for _ in 0..40 {
        c.input(&right);
    }
    assert_eq!(c.view().cursor, c.view().input.len());
    // sent whole, wherever the cursor is; a prompt brought back has it at the end
    c.input(&word_left);
    c.input(&key(|i| i.enter = true));
    assert!(matches!(gmode.recv(), FromGame::Prompt { text, .. } if text.ends_with("it pink")));
    assert_eq!(c.view().cursor, 0);
    c.input(&typed("ab"));
    c.input(&left);
    // the next game's console has the input and the cursor
    c.exit();
    let (_gmode, again) = FakeGmode::start(&dir);
    assert_eq!(
        (again.view().input.as_str(), again.view().cursor),
        ("ab", 1)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// gmode's side of a connection the client made to `listener`, once it said hello.
fn accept(listener: &TcpListener) -> FakeGmode {
    let (stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut fake = FakeGmode {
        writer: stream.try_clone().unwrap(),
        reader: BufReader::new(stream),
    };
    assert_eq!(fake.line::<Hello>(), Hello::Game);
    fake
}

fn texts(c: &Client) -> Vec<String> {
    c.view()
        .transcript
        .lines()
        .iter()
        .map(|l| l.text.clone())
        .collect()
}

#[test]
fn it_reconnects_when_gmode_replaces_itself_but_not_when_another_game_takes_over() {
    let dir = scratch("reconnect");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut c = Client::connect(listener.local_addr().unwrap().to_string(), &dir);
    let mut old = accept(&listener);
    old.send(ToGame::Entry(Entry::Status {
        text: "before".into(),
    }));
    old.send(ToGame::State(HostState {
        busy: true,
        ..HostState::default()
    }));
    poll_until(&mut c, |c| c.view().host.busy);

    // `gmode upgrade`: the old image's connection ends, its listening socket stays open for the new one
    drop(old);
    let lost = Instant::now();
    let mut new = accept(&listener);
    assert!(
        lost.elapsed() < Duration::from_millis(500),
        "reconnected after {:?}",
        lost.elapsed()
    );
    // nothing is known about Claude until the new gmode says
    poll_until(&mut c, |c| !c.view().host.busy);
    new.send(ToGame::Entry(Entry::Status {
        text: "before".into(),
    }));
    new.send(ToGame::Entry(Entry::Status {
        text: "gmode upgraded 0.1.3 → 0.1.4".into(),
    }));
    new.send(ToGame::State(HostState::default()));
    poll_until(&mut c, |c| c.view().connected() && texts(c).len() == 2);
    assert_eq!(
        texts(&c),
        ["before", "gmode upgraded 0.1.3 → 0.1.4"],
        "replayed, nothing lost or doubled"
    );
    // Shift+F5 asks for the same as `gmode upgrade`
    c.input(&key(|i| i.upgrade = true));
    assert_eq!(new.recv(), FromGame::Upgrade);

    // another game took the console over: this one stays off
    new.send(ToGame::Replaced);
    drop(new);
    poll_until(&mut c, |c| c.view().link == Link::Lost);
    assert_eq!(
        texts(&c).last().unwrap(),
        "Lost the connection to gmode (another game took it, or gmode stopped)."
    );
    listener.set_nonblocking(true).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(listener.accept().is_err(), "it didn't try again");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_gmode_that_is_not_there() {
    // a port nothing listens on: the console says so after its tries, and complains rather than sends
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let dir = scratch("absent");
    let mut c = Client::connect(format!("127.0.0.1:{port}"), &dir);
    assert_eq!(c.view().link, Link::Connecting);
    poll_until(&mut c, |c| c.view().link == Link::Lost);
    assert_eq!(
        c.view().transcript.lines().back().unwrap().text,
        "Couldn't connect to gmode."
    );
    c.input(&key(|i| i.restart = true));
    assert_eq!(
        c.view().transcript.lines().back().unwrap().text,
        "Not connected to gmode."
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_games_own_notes_wait_for_the_replay() {
    let dir = scratch("notes");
    let (mut gmode, mut c) = FakeGmode::start(&dir);
    // given before the connection is up (an adapter restoring the game's state at startup)
    c.note(
        LineKind::Error,
        "The saved state didn't load; the game started fresh.",
    );
    assert!(c.view().transcript.is_empty());
    gmode.send(ToGame::Entry(Entry::Status {
        text: "restarted 0.1.4 → 0.1.5".into(),
    }));
    gmode.send(ToGame::State(HostState::default()));
    poll_until(&mut c, |c| c.view().transcript.lines().len() == 2);
    let lines: Vec<_> = c
        .view()
        .transcript
        .lines()
        .iter()
        .map(|l| (l.kind, l.text.as_str()))
        .collect();
    assert_eq!(
        lines,
        [
            (LineKind::Status, "restarted 0.1.4 → 0.1.5"),
            (
                LineKind::Error,
                "The saved state didn't load; the game started fresh."
            ),
        ]
    );
    assert_eq!(c.view().unread, 1, "the replay isn't news, the note is");
    // once connected and replayed, a note shows at once
    c.set_open(true);
    c.note(LineKind::Status, "later");
    assert_eq!(c.view().transcript.lines().back().unwrap().text, "later");
    assert_eq!(c.view().unread, 0);
    // inert: nothing
    let mut inert = Client::inert();
    inert.note(LineKind::Error, "x");
    assert!(inert.view().transcript.is_empty() && inert.view().unread == 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn up_recalls_prompts_and_the_timer_lasts_through_a_restart() {
    let dir = scratch("history");
    let (mut gmode, mut c) = FakeGmode::start(&dir);
    for text in ["first", "second"] {
        gmode.send(ToGame::Entry(Entry::User {
            text: text.into(),
            image: true,
        }));
    }
    let busy = ToGame::State(HostState {
        busy: true,
        ..HostState::default()
    });
    gmode.send(busy.clone());
    poll_until(&mut c, |c| c.view().host.busy);
    c.set_open(true);
    c.input(&typed("dra"));
    c.input(&key(|i| i.up = true));
    assert_eq!(c.view().input, "second");
    c.input(&key(|i| i.up = true));
    assert_eq!(c.view().input, "first");
    c.input(&key(|i| i.down = true));
    c.input(&key(|i| i.down = true));
    assert_eq!(c.view().input, "dra");

    let since = c.view().busy_since.expect("timing the turn");
    c.exit();
    drop(gmode);
    let (mut gmode, mut c) = FakeGmode::start(&dir);
    gmode.send(busy);
    poll_until(&mut c, |c| c.view().host.busy);
    assert_eq!(c.view().busy_since, Some(since));
    gmode.send(ToGame::State(HostState::default()));
    poll_until(&mut c, |c| !c.view().host.busy);
    assert_eq!(c.view().busy_since, None);
    let _ = std::fs::remove_dir_all(&dir);
}
