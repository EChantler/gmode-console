//! The plugin in headless apps (`MinimalPlugins`, no window): the state saved on gmode's save-and-quit and restored
//! before `Startup`, saved states that no longer fit, the keys the console takes from the game, and a game without
//! gmode.

use bevy::input::ButtonState;
use bevy::input::InputPlugin;
use bevy::input::keyboard::{Key, KeyboardInput, NativeKey};
use bevy::prelude::*;
use gmode_bevy::client::protocol::{self, FromGame, HostState, ToGame};
use gmode_bevy::client::{Client, LineKind, Link};
use gmode_bevy::{
    Console, GmodePlugin, PersistApp, Restored, STATE_FILE, console_open, fresh_start,
};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Component, Reflect, Default, Debug, Clone, PartialEq)]
#[reflect(Component)]
struct Player {
    position: Vec2,
    velocity: Vec2,
}

/// Persisted without `#[reflect(Component)]`: `persist_component` registers what it needs.
#[derive(Component, Reflect, Debug, Clone, PartialEq)]
struct Pickup {
    age: f32,
    value: u32,
}

/// A visual, attached to the player but never saved.
#[derive(Component)]
struct Glow;

#[derive(Resource, Reflect, Default, Debug, Clone, PartialEq)]
#[reflect(Resource)]
struct Score {
    current: u32,
    best: u32,
}

#[derive(Resource, Reflect, Default, Debug, Clone, PartialEq)]
#[reflect(Resource)]
struct NotSaved(u32);

/// What the game's `Startup` saw.
#[derive(Resource, Default)]
struct AtStartup {
    players: usize,
    spawned: bool,
}

fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("gmode-bevy-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// gmode's side of the socket.
struct FakeGmode {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
}

impl FakeGmode {
    /// Listens and returns a client connecting to it; the connection is accepted on the first [`FakeGmode::accept`].
    fn client(dir: &Path) -> (TcpListener, Client) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        (listener, Client::connect(addr, dir))
    }

    fn accept(listener: &TcpListener) -> FakeGmode {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut fake = FakeGmode {
            writer: stream.try_clone().unwrap(),
            reader: BufReader::new(stream),
        };
        let mut hello = String::new();
        fake.reader.read_line(&mut hello).unwrap();
        assert!(hello.contains("game"), "{hello}");
        // the replay is over once gmode sends its state
        fake.send(ToGame::State(HostState::default()));
        fake
    }

    fn send(&mut self, msg: ToGame) {
        self.writer
            .write_all(protocol::line(&msg).as_bytes())
            .unwrap();
    }

    /// The next message from the game, or None when it hung up.
    fn recv(&mut self) -> Option<FromGame> {
        let mut l = String::new();
        self.reader.read_line(&mut l).ok().filter(|n| *n > 0)?;
        Some(protocol::parse(&l).unwrap())
    }
}

/// A headless game with two persisted components and one persisted resource, under `console`.
fn game(console: Console) -> App {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, InputPlugin))
        .insert_resource(console)
        .add_plugins(GmodePlugin)
        .init_resource::<Score>()
        .init_resource::<NotSaved>()
        .init_resource::<AtStartup>()
        .persist_resource::<Score>()
        .persist_component::<Player>()
        .persist_component::<Pickup>()
        .add_systems(Startup, (spawn.run_if(fresh_start), look).chain());
    app.finish();
    app.cleanup();
    app
}

fn spawn(mut commands: Commands, mut seen: ResMut<AtStartup>) {
    commands.spawn((Player::default(), Glow));
    commands.spawn(Pickup { age: 0.5, value: 1 });
    commands.spawn(Pickup { age: 2.0, value: 5 });
    seen.spawned = true;
}

fn look(players: Query<(), With<Player>>, mut seen: ResMut<AtStartup>) {
    seen.players = players.iter().count();
}

fn players(app: &mut App) -> Vec<(Player, bool)> {
    let world = app.world_mut();
    world
        .query::<(&Player, Has<Glow>)>()
        .iter(world)
        .map(|(p, g)| (p.clone(), g))
        .collect()
}

fn pickups(app: &mut App) -> Vec<Pickup> {
    let world = app.world_mut();
    let mut v: Vec<Pickup> = world.query::<&Pickup>().iter(world).cloned().collect();
    v.sort_by_key(|p| p.value);
    v
}

/// Updates until `done` (5 s at most).
fn update_until(app: &mut App, mut done: impl FnMut(&mut App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        app.update();
        if done(app) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn connected(app: &mut App) -> bool {
    app.world().resource::<Console>().client().view().link == Link::Connected
}

/// A first game that plays a little, then saves and quits when gmode asks: returns the state file's text.
fn play_and_save(dir: &Path) -> String {
    let (listener, client) = FakeGmode::client(dir);
    let mut app = game(Console::new(client));
    let mut gmode = FakeGmode::accept(&listener);
    app.update();
    assert!(
        app.world().resource::<AtStartup>().spawned,
        "nothing saved: a fresh start"
    );
    assert!(app.world().get_resource::<Restored>().is_none());
    update_until(&mut app, connected);
    for mut p in app
        .world_mut()
        .query::<&mut Player>()
        .iter_mut(app.world_mut())
    {
        p.position = Vec2::new(120.0, -40.0);
        p.velocity = Vec2::new(3.0, 4.0);
    }
    *app.world_mut().resource_mut::<Score>() = Score {
        current: 7,
        best: 9,
    };
    app.world_mut().resource_mut::<NotSaved>().0 = 42;

    gmode.send(ToGame::SaveAndQuit);
    update_until(&mut app, |app| app.should_exit().is_some());
    assert_eq!(app.should_exit(), Some(AppExit::Success));
    // gmode asked for this exit, so the game doesn't say it quit: it just hangs up
    assert_eq!(gmode.recv(), None);
    std::fs::read_to_string(dir.join(STATE_FILE)).expect("the state was saved")
}

#[test]
fn the_state_survives_a_restart() {
    let dir = scratch("restart");
    let saved = play_and_save(&dir);
    assert!(
        saved.contains("Score") && saved.contains("Player") && saved.contains("Pickup"),
        "{saved}"
    );
    assert!(
        !saved.contains("NotSaved") && !saved.contains("Glow"),
        "{saved}"
    );

    // the next game
    let (listener, client) = FakeGmode::client(&dir);
    let mut app = game(Console::new(client));
    let _gmode = FakeGmode::accept(&listener);
    app.update();
    assert_eq!(
        app.world().get_resource::<Restored>(),
        Some(&Restored {
            resources: 1,
            entities: 3
        })
    );
    let seen = app.world().resource::<AtStartup>();
    assert!(!seen.spawned, "fresh_start is false after a restore");
    assert_eq!(seen.players, 1, "restored before Startup");
    assert_eq!(
        players(&mut app),
        [(
            Player {
                position: Vec2::new(120.0, -40.0),
                velocity: Vec2::new(3.0, 4.0)
            },
            false
        )],
        "the persisted component alone"
    );
    assert_eq!(
        pickups(&mut app),
        [Pickup { age: 0.5, value: 1 }, Pickup { age: 2.0, value: 5 }]
    );
    assert_eq!(
        *app.world().resource::<Score>(),
        Score {
            current: 7,
            best: 9
        }
    );
    assert_eq!(app.world().resource::<NotSaved>().0, 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Starts a game on `state` and returns it once its console has shown what came of it.
fn start_on(dir: &Path, state: &str) -> App {
    std::fs::write(dir.join(STATE_FILE), state).unwrap();
    let (listener, client) = FakeGmode::client(dir);
    let mut app = game(Console::new(client));
    let _gmode = FakeGmode::accept(&listener);
    update_until(&mut app, |app| {
        let v = app.world().resource::<Console>().client().view();
        v.connected() && v.host == HostState::default()
    });
    app.update();
    app
}

fn console_lines(app: &App) -> Vec<(LineKind, String)> {
    let v = app.world().resource::<Console>().client().view();
    v.transcript
        .lines()
        .iter()
        .map(|l| (l.kind, l.text.clone()))
        .collect()
}

#[test]
fn a_saved_state_that_no_longer_fits_means_a_fresh_start() {
    let dir = scratch("changed");
    let saved = play_and_save(&dir);
    let without = |line: &str| {
        assert!(saved.contains(line), "{line:?} in {saved}");
        saved.replace(line, "")
    };
    // a field renamed, a field added without a default (the saved player lacks it), a type gone, not RON at all
    let cases = [
        (saved.replace("velocity", "speed"), "unknown field `speed`"),
        (
            without("          velocity: (3.0, 4.0),\n"),
            "`app::Player` has fields the saved state lacks (a field added without #[reflect(default)])",
        ),
        (saved.replace("app::Pickup", "app::Mote"), "app::Mote"),
        ("(resources: {".to_string(), "1:"),
    ];
    for (state, why) in cases {
        let mut app = start_on(&dir, &state);
        assert!(app.world().get_resource::<Restored>().is_none(), "{state}");
        assert!(app.world().resource::<AtStartup>().spawned);
        assert_eq!(players(&mut app), [(Player::default(), true)]);
        assert_eq!(pickups(&mut app).len(), 2);
        assert_eq!(*app.world().resource::<Score>(), Score::default());
        let lines = console_lines(&app);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0].0, LineKind::Error);
        assert!(
            lines[0]
                .1
                .starts_with("The saved state didn't load, so the game started fresh: ")
                && lines[0].1.contains(why),
            "{lines:?}"
        );
        assert_eq!(app.world().resource::<Console>().client().view().unread, 1);
    }
    // a resource the game has already takes the fields that were saved and keeps the others
    let app = start_on(&dir, &without("      best: 9,\n"));
    assert!(
        app.world().get_resource::<Restored>().is_some(),
        "{:?}",
        console_lines(&app)
    );
    assert_eq!(
        *app.world().resource::<Score>(),
        Score {
            current: 7,
            best: 0
        }
    );
    assert!(console_lines(&app).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

fn key(code: KeyCode, text: Option<&str>, state: ButtonState) -> KeyboardInput {
    KeyboardInput {
        key_code: code,
        logical_key: Key::Unidentified(NativeKey::Unidentified),
        state,
        text: text.map(Into::into),
        repeat: false,
        window: Entity::PLACEHOLDER,
    }
}

/// The keys the game's `Update` saw this frame.
#[derive(Resource, Default)]
struct GameKeys {
    pressed: Vec<KeyCode>,
    messages: Vec<KeyCode>,
    console_open: bool,
}

fn game_reads_keys(
    keys: Res<ButtonInput<KeyCode>>,
    mut messages: MessageReader<KeyboardInput>,
    mut seen: ResMut<GameKeys>,
) {
    seen.pressed = keys.get_just_pressed().copied().collect();
    seen.messages = messages.read().map(|k| k.key_code).collect();
}

/// Presses and releases `code`: what the game saw of the press.
fn press(app: &mut App, code: KeyCode, text: Option<&str>) -> (Vec<KeyCode>, Vec<KeyCode>) {
    app.world_mut()
        .write_message(key(code, text, ButtonState::Pressed));
    app.update();
    let seen = app.world().resource::<GameKeys>();
    let seen = (seen.pressed.clone(), seen.messages.clone());
    app.world_mut()
        .write_message(key(code, None, ButtonState::Released));
    app.update();
    seen
}

#[test]
fn the_console_takes_the_keys_while_it_is_open() {
    let dir = scratch("keys");
    let (listener, client) = FakeGmode::client(&dir);
    let mut app = game(Console::new(client));
    app.init_resource::<GameKeys>().add_systems(
        Update,
        (
            game_reads_keys,
            (|mut seen: ResMut<GameKeys>| seen.console_open = true).run_if(console_open),
        ),
    );
    let mut gmode = FakeGmode::accept(&listener);
    update_until(&mut app, connected);
    let paused = |app: &App| app.world().resource::<Time<Virtual>>().is_paused();

    // closed: the game's keys
    app.world_mut()
        .write_message(key(KeyCode::KeyA, Some("a"), ButtonState::Pressed));
    app.update();
    let seen = app.world().resource::<GameKeys>();
    assert_eq!(
        (seen.pressed.as_slice(), seen.messages.as_slice()),
        (&[KeyCode::KeyA][..], &[KeyCode::KeyA][..])
    );
    app.world_mut()
        .write_message(key(KeyCode::KeyA, None, ButtonState::Released));
    app.update();

    // ` opens it: neither that key nor the ones typed into it reach the game, which is paused
    assert_eq!(
        press(&mut app, KeyCode::Backquote, Some("`")),
        (vec![], vec![])
    );
    assert!(app.world().resource::<Console>().is_open() && paused(&app));
    assert!(app.world().resource::<GameKeys>().console_open);
    for c in "hi".chars() {
        let code = if c == 'h' {
            KeyCode::KeyH
        } else {
            KeyCode::KeyI
        };
        assert_eq!(
            press(&mut app, code, Some(&c.to_string())),
            (vec![], vec![])
        );
    }
    assert_eq!(
        app.world().resource::<Console>().client().view().input,
        "hi",
        "the backtick isn't typed"
    );
    assert_eq!(
        press(&mut app, KeyCode::Enter, Some("\r")),
        (vec![], vec![])
    );
    assert_eq!(
        gmode.recv(),
        Some(FromGame::Prompt {
            text: "hi".into(),
            screenshot: None
        })
    );

    // Esc (Claude idle) closes it, unseen too; then the game has its keys and its time back
    assert_eq!(
        press(&mut app, KeyCode::Escape, Some("\u{1b}")),
        (vec![], vec![])
    );
    assert!(!app.world().resource::<Console>().is_open() && !paused(&app));
    app.world_mut().resource_mut::<GameKeys>().console_open = false;
    app.world_mut()
        .write_message(key(KeyCode::KeyD, Some("d"), ButtonState::Pressed));
    app.update();
    let seen = app.world().resource::<GameKeys>();
    assert_eq!(seen.pressed, [KeyCode::KeyD]);
    assert!(!seen.console_open);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn without_gmode_it_does_nothing() {
    let dir = scratch("inert");
    let cwd_state = Path::new(".gmode").join(STATE_FILE);
    let before = cwd_state.exists();
    let mut app = game(Console::new(Client::from_vars(|_| None)));
    app.init_resource::<GameKeys>()
        .add_systems(Update, game_reads_keys);
    app.update();
    assert!(app.world().resource::<AtStartup>().spawned);
    assert!(app.world().get_resource::<Restored>().is_none());
    assert!(!app.world().resource::<Console>().is_active());
    // the backtick is the game's
    assert_eq!(
        press(&mut app, KeyCode::Backquote, Some("`")),
        (vec![KeyCode::Backquote], vec![KeyCode::Backquote])
    );
    assert!(!app.world().resource::<Time<Virtual>>().is_paused());
    // no console UI
    let nodes = app.world_mut().query::<&Node>().iter(app.world()).count();
    assert_eq!(nodes, 0);
    // quitting saves nothing
    app.world_mut().write_message(AppExit::Success);
    app.update();
    assert_eq!(cwd_state.exists(), before);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}
