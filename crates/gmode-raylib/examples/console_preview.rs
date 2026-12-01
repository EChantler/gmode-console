//! Renders the console over a stand-in game with canned data from a scripted gmode, and saves whole frames
//! (console included) as PNGs: closed, the Console view, the Beads list, an open bead and the Changes view. For checking the drawing:
//!
//! ```sh
//! GMODE_HIDDEN=1 cargo run -p gmode-raylib --example console_preview -- /tmp/preview
//! ```

use gmode_client::protocol::{
    self, Bead, BeadDep, BeadDetail, BeadGroup, BeadList, Change, Changelog, Context, Entry,
    FromGame, GameInfo, HostState, Spend, ToGame, Usage, UsageWindow,
};
use gmode_client::{Client, Input};
use gmode_raylib::Console;
use raylib::prelude::*;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};

fn main() {
    let out = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| "preview".into()));
    std::fs::create_dir_all(&out).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || fake_gmode(listener));

    gmode_raylib::hide_window_if_asked();
    let mut console = Console::new(Client::connect(addr, out.join("data")));
    let (mut rl, thread) = raylib::init()
        .size(960, 640)
        .title("console preview")
        .build();
    rl.set_target_fps(60);
    let shots = [
        (40, "closed.png"),
        (80, "console.png"),
        (120, "beads.png"),
        (160, "bead.png"),
        (200, "changes.png"),
    ];
    for frame in 0..=200 {
        console.update(&mut rl);
        match frame {
            41 => console.client_mut().set_open(true),
            81 | 161 => {
                console.client_mut().input(&Input {
                    tab: true,
                    ..Input::default()
                });
            }
            121 => {
                for i in [
                    Input {
                        down: true,
                        ..Input::default()
                    },
                    Input {
                        enter: true,
                        ..Input::default()
                    },
                ] {
                    console.client_mut().input(&i);
                }
            }
            _ => {}
        }
        let mut d = rl.begin_drawing(&thread);
        d.clear_background(Color::new(18, 22, 34, 255));
        for x in (0..960).step_by(40) {
            d.draw_line(x, 0, x, 640, Color::new(30, 36, 54, 255));
        }
        d.draw_circle(480, 300, 16.0, Color::new(255, 105, 180, 255));
        console.draw(&mut d, &thread);
        if let Some((_, name)) = shots.iter().find(|(f, _)| *f == frame) {
            save(&mut d, &thread, &out.join(name));
            println!("{}", out.join(name).display());
        }
    }
}

/// The whole frame, console included.
fn save(d: &mut RaylibDrawHandle, thread: &RaylibThread, path: &Path) {
    // SAFETY: between BeginDrawing and EndDrawing, on raylib's thread
    unsafe { raylib::ffi::rlDrawRenderBatchActive() };
    let mut image = d.load_image_from_screen(thread);
    let (w, h) = (d.get_screen_width(), d.get_screen_height());
    if image.width() != w || image.height() != h {
        image.resize(w, h);
    }
    image.export_image(path.to_str().unwrap());
}

fn fake_gmode(listener: TcpListener) {
    let (stream, _) = listener.accept().unwrap();
    let mut w = stream.try_clone().unwrap();
    let mut send = |m: ToGame| w.write_all(protocol::line(&m).as_bytes()).unwrap();
    let mut lines = BufReader::new(stream).lines();
    lines.next(); // the hello
    send(ToGame::Info(GameInfo {
        package: "game".into(),
        version: Some("0.1.5".into()),
        gmode: Some("0.1.5".into()),
    }));
    for e in [
        Entry::Status {
            text: "restarted 0.1.4 → 0.1.5".into(),
        },
        Entry::User {
            text: "make the gems sparkle when they spawn".into(),
            image: true,
        },
        Entry::Status {
            text: "Started claude (sonnet, new conversation).".into(),
        },
        Entry::Claude {
            text: "I'll add a short sparkle to each new gem: a burst of eight particles over 0.3 s, drawn under the \
                   gem so it doesn't hide it. The particles don't need to survive a restart, so they stay out of \
                   `GameState`."
                .into(),
        },
        Entry::Tool {
            summary: "Read crates/game/src/game.rs".into(),
        },
        Entry::Tool {
            summary: "Edit crates/game/src/game.rs".into(),
        },
        Entry::Tool {
            summary: "Bash: gmode restart".into(),
        },
        Entry::Error {
            text: "Build failed; the old game keeps running.\nerror[E0308]: mismatched types".into(),
        },
    ] {
        send(ToGame::Entry(e));
    }
    send(ToGame::State(HostState {
        busy: true,
        queued: 1,
        permission: None,
        cost_usd: Some(0.0412),
        restarting: false,
    }));
    send(ToGame::Usage(Usage {
        session: Some(UsageWindow {
            percent: 23.0,
            resets_at: None,
            resets: Some("14:10".into()),
        }),
        weekly: Some(UsageWindow {
            percent: 85.0,
            resets_at: None,
            resets: Some("Fri 09:00".into()),
        }),
        stale: false,
        note: None,
    }));
    send(ToGame::Context(Context {
        tokens: Some(84_300),
        window: Some(200_000),
    }));
    send(ToGame::Changelog(Changelog {
        changes: [
            ("0.1.3", "2026-11-26 18:02", "Add a pause screen"),
            ("0.1.4", "2026-11-27 09:15", "Orb stays below the HUD"),
            (
                "0.1.5",
                "2026-11-27 20:40",
                "Gems sparkle when they spawn: eight particles over 0.3 s, drawn under the gem so that it stays visible",
            ),
        ]
        .map(|(version, time, note)| Change {
            version: version.into(),
            time: time.into(),
            note: note.into(),
        })
        .into(),
    }));
    send(ToGame::Spend(Spend {
        session: 0.42,
        today: 1.1,
        week: 6.3,
        all: 12.9,
    }));
    let bead = |id: &str, title: &str, group, priority, ty: &str| Bead {
        id: id.into(),
        title: title.into(),
        status: "open".into(),
        priority,
        issue_type: ty.into(),
        group,
    };
    for line in lines {
        let Ok(msg) = protocol::parse::<FromGame>(&line.unwrap()) else {
            continue;
        };
        match msg {
            FromGame::Beads => send(ToGame::Beads(BeadList {
                beads: vec![
                    bead(
                        "demo-2f0",
                        "Gems sparkle when they spawn",
                        BeadGroup::InProgress,
                        1,
                        "feature",
                    ),
                    bead(
                        "demo-0u7",
                        "Orb clips through the HUD",
                        BeadGroup::Ready,
                        0,
                        "bug",
                    ),
                    bead(
                        "demo-09e",
                        "Score counter wobbles on a streak",
                        BeadGroup::Ready,
                        2,
                        "task",
                    ),
                    bead(
                        "demo-bjf",
                        "Streak milestones",
                        BeadGroup::Blocked,
                        1,
                        "feature",
                    ),
                    bead("demo-4d6", "Pause screen", BeadGroup::Closed, 3, "task"),
                ],
                error: None,
                fetched_at: None,
            })),
            FromGame::BeadDetail { id } => send(ToGame::BeadDetail(BeadDetail {
                id,
                title: "Orb clips through the HUD".into(),
                status: "open".into(),
                priority: 0,
                issue_type: "bug".into(),
                assignee: None,
                description: "The orb can move under the HUD strip at the top.".into(),
                design: String::new(),
                acceptance: "- The orb stops at the HUD's lower edge".into(),
                notes: String::new(),
                dependencies: vec![],
                dependents: vec![BeadDep {
                    id: "demo-bjf".into(),
                    title: "Streak milestones".into(),
                    status: "open".into(),
                    kind: "blocks".into(),
                }],
                error: None,
            })),
            _ => {}
        }
    }
}
