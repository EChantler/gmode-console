//! Renders the console over a stand-in game with canned data from a scripted gmode, and saves whole frames (console
//! included) as PNGs: closed, the Console view, a permission prompt, the Beads list and an open bead. For checking the
//! drawing. It renders offscreen, so it needs hidden mode:
//!
//! ```sh
//! GMODE_HIDDEN=1 cargo run -p gmode-bevy --example bevy_console_preview -- /tmp/preview
//! ```

// a debug build of a whole Bevy app has more unwind info than the macOS linker's compact table holds: harmless
#![allow(linker_messages)]

use bevy::prelude::*;
use bevy::render::view::screenshot::{Screenshot, ScreenshotCaptured, save_to_disk};
use bevy::window::WindowResolution;
use gmode_bevy::client::protocol::{
    self, Bead, BeadDep, BeadDetail, BeadGroup, BeadList, Entry, FromGame, GameInfo, HostState,
    Permission, Spend, ToGame, Usage, UsageWindow,
};
use gmode_bevy::client::{Client, Input};
use gmode_bevy::{Console, GmodePlugin, Offscreen};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;

fn main() {
    if !gmode_bevy::client::hidden_requested() {
        eprintln!(
            "bevy_console_preview renders offscreen and never shows its window: run it with GMODE_HIDDEN=1"
        );
        std::process::exit(2);
    }
    let out = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| "preview".into()));
    let data = out.join("data");
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(&out).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || fake_gmode(listener));

    App::new()
        .add_plugins(DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                title: "console preview".into(),
                resolution: WindowResolution::new(960, 640),
                ..default()
            }),
            ..default()
        }))
        .insert_resource(Console::new(Client::connect(addr, data)))
        .add_plugins(GmodePlugin)
        .insert_resource(ClearColor(Color::srgb_u8(18, 22, 34)))
        .insert_resource(Script {
            out,
            step: 0,
            since: 0.0,
            shooting: false,
        })
        .add_systems(Startup, stand_in_game)
        .init_resource::<Next>()
        .add_systems(Update, (next_step, script).chain())
        .run();
}

/// A grid and an orb, in UI nodes (under the console's).
fn stand_in_game(mut commands: Commands) {
    commands.spawn(Camera2d);
    for x in (0..960).step_by(40) {
        commands.spawn((
            Node {
                position_type: PositionType::Absolute,
                left: px(x as f32),
                top: px(0.0),
                width: px(1.0),
                height: percent(100.0),
                ..default()
            },
            BackgroundColor(Color::srgb_u8(30, 36, 54)),
        ));
    }
    commands.spawn((
        Node {
            position_type: PositionType::Absolute,
            left: px(464.0),
            top: px(284.0),
            width: px(32.0),
            height: px(32.0),
            border_radius: BorderRadius::MAX,
            ..default()
        },
        BackgroundColor(Color::srgb_u8(255, 105, 180)),
    ));
}

#[derive(Resource)]
struct Script {
    out: PathBuf,
    step: usize,
    /// When the step started (real seconds).
    since: f32,
    /// A screenshot is on its way.
    shooting: bool,
}

/// Steps through the views: makes a step's change, waits for what it shows, saves a frame of it.
fn script(
    mut commands: Commands,
    mut s: ResMut<Script>,
    mut console: ResMut<Console>,
    offscreen: Option<Res<Offscreen>>,
    time: Res<Time<Real>>,
    mut exit: MessageWriter<AppExit>,
) {
    let now = time.elapsed_secs();
    let (Some(offscreen), false) = (offscreen, s.shooting) else {
        return;
    };
    let client = console.client_mut();
    let v = client.view();
    let settled = now - s.since > 0.6;
    let (ready, name) = match s.step {
        0 => (settled && v.connected() && v.spend.is_some(), "closed.png"),
        1 => (settled, "console.png"),
        2 => (settled && v.host.permission.is_some(), "permission.png"),
        3 => (settled && v.beads.list.is_some(), "beads.png"),
        4 => (
            settled && v.beads.detail.as_ref().is_some_and(|d| d.data.is_some()),
            "bead.png",
        ),
        _ => {
            exit.write(AppExit::Success);
            return;
        }
    };
    if !ready {
        return;
    }
    let path = s.out.join(name);
    println!("{}", path.display());
    s.shooting = true;
    commands
        .spawn(Screenshot::image(offscreen.image.clone()))
        .observe(save_to_disk(path))
        .observe(|_: On<ScreenshotCaptured>, mut s: ResMut<Script>| {
            s.shooting = false;
        });
    s.step += 1;
    s.since = now;
    // the next step's change waits for this frame to be captured
    commands.queue(|world: &mut World| world.resource_mut::<Next>().0 = true);
}

/// Set when a frame has been asked for: the next step's change is made once it's captured.
#[derive(Resource, Default)]
struct Next(bool);

fn next_step(mut next: ResMut<Next>, s: Res<Script>, mut console: ResMut<Console>) {
    if !next.0 || s.shooting {
        return;
    }
    next.0 = false;
    let client = console.client_mut();
    match s.step {
        1 => client.set_open(true),
        2 => {
            client.input(&Input {
                chars: "make the orb orange, then restart".chars().collect(),
                ..Input::default()
            });
            client.submit();
        }
        3 => {
            client.answer(true);
            client.input(&Input {
                tab: true,
                ..Input::default()
            });
        }
        4 => {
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
                client.input(&i);
            }
        }
        _ => {}
    }
}

fn fake_gmode(listener: TcpListener) {
    let (stream, _) = listener.accept().unwrap();
    let mut w = stream.try_clone().unwrap();
    let mut send = |m: ToGame| {
        let _ = w.write_all(protocol::line(&m).as_bytes());
    };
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
            text: "make the motes sparkle when they spawn".into(),
            image: true,
        },
        Entry::Status {
            text: "Started claude (sonnet, new conversation).".into(),
        },
        Entry::Claude {
            text: "I'll add a short sparkle to each new mote: a burst of eight particles over 0.3 s, drawn under \
                   the mote so it doesn't hide it. The particles don't need to survive a restart, so they aren't \
                   persisted."
                .into(),
        },
        Entry::Tool {
            summary: "Read src/pickups.rs".into(),
        },
        Entry::Tool {
            summary: "Edit src/pickups.rs".into(),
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
        let Ok(line) = line else { break };
        let Ok(msg) = protocol::parse::<FromGame>(&line) else {
            continue;
        };
        match msg {
            FromGame::Prompt { text, .. } => {
                send(ToGame::Entry(Entry::User { text, image: false }));
                send(ToGame::State(HostState {
                    busy: true,
                    queued: 0,
                    permission: Some(Permission {
                        request_id: "p1".into(),
                        tool: "Bash".into(),
                        summary: "rm -rf target/tmp".into(),
                    }),
                    cost_usd: Some(0.0412),
                    restarting: false,
                }));
            }
            FromGame::Answer { allow, .. } => {
                send(ToGame::Entry(Entry::Status {
                    text: format!(
                        "{} Bash: rm -rf target/tmp",
                        if allow { "Allowed" } else { "Denied" }
                    ),
                }));
                send(ToGame::State(HostState {
                    busy: true,
                    cost_usd: Some(0.0412),
                    ..HostState::default()
                }));
            }
            FromGame::Beads => send(ToGame::Beads(BeadList {
                beads: vec![
                    bead(
                        "game-2f0",
                        "Motes sparkle when they spawn",
                        BeadGroup::InProgress,
                        1,
                        "feature",
                    ),
                    bead(
                        "game-0u7",
                        "Orb clips through the HUD",
                        BeadGroup::Ready,
                        0,
                        "bug",
                    ),
                    bead(
                        "game-09e",
                        "Score counter wobbles on a streak",
                        BeadGroup::Ready,
                        2,
                        "task",
                    ),
                    bead(
                        "game-bjf",
                        "Streak milestones",
                        BeadGroup::Blocked,
                        1,
                        "feature",
                    ),
                    bead("game-4d6", "Pause screen", BeadGroup::Closed, 3, "task"),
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
                    id: "game-bjf".into(),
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
