//! The console's keys: Bevy's keyboard and wheel messages as a [`gmode_client::Input`], and the game's input emptied
//! while the console has it.

use crate::Console;
use crate::capture::Captures;
use crate::draw::LINE_H;
use bevy::ecs::message::MessageCursor;
use bevy::input::ButtonState;
use bevy::input::keyboard::{Key, KeyboardInput};
use bevy::input::mouse::{AccumulatedMouseScroll, MouseScrollUnit, MouseWheel};
use bevy::prelude::*;
use gmode_client::{Event, Input};

/// The console's own input bookkeeping.
#[derive(Resource, Default)]
pub(crate) struct Keys {
    keys: MessageCursor<KeyboardInput>,
    wheel: MessageCursor<MouseWheel>,
    /// Transcript lines of trackpad scrolling not yet whole.
    wheel_rest: f32,
    /// The console paused `Time<Virtual>` (it leaves a pause of the game's own alone).
    paused: bool,
}

/// One frame's key messages as the console's input. Typed characters count only while the console is `open` or the
/// frame opens it (they're the game's otherwise); Backspace, the arrows and PageUp/PageDown repeat while held, the
/// other keys fire on the press alone. The toggle is `` ` `` (the key left of 1) or F1; F5 is a restart, or with
/// `shift` held an upgrade of gmode itself. With `alt` held, Left and Right go by words.
pub(crate) fn input_from<'a>(
    keys: impl IntoIterator<Item = &'a KeyboardInput>,
    open: bool,
    shift: bool,
    alt: bool,
) -> Input {
    let mut input = Input::default();
    let mut chars = Vec::new();
    for k in keys {
        if k.state != ButtonState::Pressed {
            continue;
        }
        let press = !k.repeat;
        match k.key_code {
            KeyCode::Backquote | KeyCode::F1 if press => input.toggle = true,
            KeyCode::F2 if press => input.attach = true,
            KeyCode::F5 if press && shift => input.upgrade = true,
            KeyCode::F5 if press => input.restart = true,
            KeyCode::Tab if press => input.tab = true,
            KeyCode::Enter | KeyCode::NumpadEnter if press => input.enter = true,
            KeyCode::Escape if press => input.escape = true,
            KeyCode::Backspace => input.backspace = true,
            KeyCode::ArrowUp => input.up = true,
            KeyCode::ArrowDown => input.down = true,
            KeyCode::ArrowLeft => (input.left, input.by_word) = (true, alt),
            KeyCode::ArrowRight => (input.right, input.by_word) = (true, alt),
            KeyCode::PageUp => input.page_up = true,
            KeyCode::PageDown => input.page_down = true,
            _ => {}
        }
        // Enter's "\r", Tab's "\t" and the like are control characters, which the client drops
        if let Some(text) = &k.text {
            chars.extend(text.chars());
        }
    }
    if open || input.toggle {
        input.chars = chars;
    }
    input
}

/// The wheel's move in the client's notches (3 transcript lines each, positive up). A mouse's line steps count as
/// notches; a trackpad's pixels become transcript lines, the part of a line left over kept in `rest` for the next
/// frame so slow scrolling still moves.
pub(crate) fn wheel_notches<'a>(
    wheel: impl IntoIterator<Item = &'a MouseWheel>,
    rest: &mut f32,
) -> f32 {
    let mut lines = *rest;
    for w in wheel {
        lines += match w.unit {
            MouseScrollUnit::Line => w.y * 3.0,
            MouseScrollUnit::Pixel => w.y / LINE_H,
        };
    }
    let whole = lines.trunc();
    *rest = lines - whole;
    whole / 3.0
}

/// The console's frame, before the game's `Update`: gmode's news, the keys, and the game's input emptied while the
/// console has it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn console_input(
    mut console: ResMut<Console>,
    mut state: ResMut<Keys>,
    mut captures: ResMut<Captures>,
    mut exit: MessageWriter<AppExit>,
    keyboard: Option<ResMut<Messages<KeyboardInput>>>,
    wheel: Option<ResMut<Messages<MouseWheel>>>,
    key_codes: Option<ResMut<ButtonInput<KeyCode>>>,
    logical_keys: Option<ResMut<ButtonInput<Key>>>,
    mouse: Option<ResMut<ButtonInput<MouseButton>>>,
    scroll: Option<ResMut<AccumulatedMouseScroll>>,
    time: Option<ResMut<Time<Virtual>>>,
) {
    let state = &mut *state;
    let client = console.client_mut();
    let mut events = client.poll();
    let open = client.view().open;
    let shift = key_codes
        .as_ref()
        .is_some_and(|k| k.any_pressed([KeyCode::ShiftLeft, KeyCode::ShiftRight]));
    let alt = key_codes
        .as_ref()
        .is_some_and(|k| k.any_pressed([KeyCode::AltLeft, KeyCode::AltRight]));
    let mut input = match &keyboard {
        Some(k) => input_from(state.keys.read(k), open, shift, alt),
        None => Input::default(),
    };
    if let Some(w) = &wheel {
        let wheel = state.wheel.read(w);
        if open {
            input.wheel = wheel_notches(wheel, &mut state.wheel_rest);
        } else {
            state.wheel_rest = 0.0;
        }
    }
    let taken = client.input(&input);
    // an F2 prompt asks for its screenshot right away
    events.extend(client.poll());
    let open_now = client.view().open;

    for event in events {
        match event {
            Event::Capture(c) => captures.ask(c),
            Event::SaveAndQuit => {
                // the state is saved on the way out (`save_on_exit`), as for any exit
                exit.write(AppExit::Success);
            }
        }
    }

    if taken || open_now {
        if let Some(mut k) = keyboard {
            k.clear();
        }
        if let Some(mut k) = key_codes {
            k.reset_all();
        }
        if let Some(mut k) = logical_keys {
            k.reset_all();
        }
    }
    if open || open_now {
        if let Some(mut w) = wheel {
            w.clear();
        }
        if let Some(mut s) = scroll {
            *s = AccumulatedMouseScroll::default();
        }
        if let Some(mut m) = mouse {
            m.reset_all();
        }
    }
    if let Some(mut time) = time {
        if open_now && !state.paused && !time.is_paused() {
            time.pause();
            state.paused = true;
        } else if !open_now && state.paused {
            time.unpause();
            state.paused = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(code: KeyCode, text: Option<&str>) -> KeyboardInput {
        KeyboardInput {
            key_code: code,
            logical_key: Key::Unidentified(bevy::input::keyboard::NativeKey::Unidentified),
            state: ButtonState::Pressed,
            text: text.map(Into::into),
            repeat: false,
            window: Entity::PLACEHOLDER,
        }
    }

    fn repeat(code: KeyCode) -> KeyboardInput {
        KeyboardInput {
            repeat: true,
            ..press(code, None)
        }
    }

    fn release(code: KeyCode) -> KeyboardInput {
        KeyboardInput {
            state: ButtonState::Released,
            ..press(code, None)
        }
    }

    #[test]
    fn keys_map_as_the_reference_console_maps_them() {
        let keys = [
            press(KeyCode::Backquote, Some("`")),
            press(KeyCode::F2, None),
            press(KeyCode::F5, None),
            press(KeyCode::Tab, Some("\t")),
            press(KeyCode::NumpadEnter, Some("\r")),
            press(KeyCode::Escape, Some("\u{1b}")),
            press(KeyCode::Backspace, Some("\u{8}")),
            press(KeyCode::ArrowUp, None),
            press(KeyCode::ArrowDown, None),
            press(KeyCode::PageUp, None),
            press(KeyCode::PageDown, None),
            press(KeyCode::ArrowLeft, None),
            press(KeyCode::ArrowRight, None),
        ];
        let input = input_from(&keys, true, false, false);
        assert_eq!(
            input,
            Input {
                toggle: true,
                attach: true,
                restart: true,
                upgrade: false,
                tab: true,
                enter: true,
                escape: true,
                backspace: true,
                up: true,
                down: true,
                left: true,
                right: true,
                by_word: false,
                page_up: true,
                page_down: true,
                wheel: 0.0,
                chars: vec!['`', '\t', '\r', '\u{1b}', '\u{8}'],
            }
        );
        assert!(input_from(&[press(KeyCode::F1, None)], false, false, false).toggle);
        // Shift+F5 upgrades gmode instead of restarting the game
        let shifted = input_from(&[press(KeyCode::F5, None)], false, true, false);
        assert!(shifted.upgrade && !shifted.restart);
        // releases do nothing
        assert!(
            input_from(
                &[release(KeyCode::Backquote), release(KeyCode::Enter)],
                true,
                false,
                false
            )
            .is_empty()
        );
    }

    #[test]
    fn typed_characters_are_the_games_while_the_console_is_closed() {
        let typed = [
            press(KeyCode::KeyH, Some("h")),
            press(KeyCode::KeyI, Some("i")),
        ];
        assert!(input_from(&typed, false, false, false).is_empty());
        assert_eq!(input_from(&typed, true, false, false).chars, ['h', 'i']);
        // the frame that opens it hands them over (the client drops them, the toggle's character included)
        let opening = [
            press(KeyCode::Backquote, Some("`")),
            press(KeyCode::KeyH, Some("h")),
        ];
        let input = input_from(&opening, false, false, false);
        assert!(input.toggle);
        assert_eq!(input.chars, ['`', 'h']);
    }

    #[test]
    fn held_keys_repeat_only_where_the_reference_console_repeats() {
        let held = [
            repeat(KeyCode::Backspace),
            repeat(KeyCode::ArrowUp),
            repeat(KeyCode::PageDown),
        ];
        let input = input_from(&held, true, false, false);
        assert!(input.backspace && input.up && input.page_down);
        // Alt only matters with Left or Right
        let word = input_from(&[repeat(KeyCode::ArrowLeft)], true, false, true);
        assert!(word.left && word.by_word);
        assert!(input_from(&[], true, false, true).is_empty());
        for key in [
            KeyCode::Backquote,
            KeyCode::F1,
            KeyCode::F2,
            KeyCode::F5,
            KeyCode::Tab,
            KeyCode::Enter,
            KeyCode::Escape,
        ] {
            assert!(
                input_from(&[repeat(key)], true, true, false).is_empty(),
                "{key:?}"
            );
        }
    }

    #[test]
    fn the_wheel_in_notches_and_trackpad_pixels_in_lines() {
        let wheel = |unit, y| MouseWheel {
            unit,
            x: 0.0,
            y,
            window: Entity::PLACEHOLDER,
            phase: bevy::input::touch::TouchPhase::Moved,
        };
        let mut rest = 0.0;
        assert_eq!(
            wheel_notches(&[wheel(MouseScrollUnit::Line, 1.0)], &mut rest),
            1.0
        );
        assert_eq!(
            wheel_notches(&[wheel(MouseScrollUnit::Line, -2.0)], &mut rest),
            -2.0
        );
        // half a line of pixels twice makes one line (a third of a notch), then nothing is left over
        let half = wheel(MouseScrollUnit::Pixel, LINE_H / 2.0);
        assert_eq!(wheel_notches(std::slice::from_ref(&half), &mut rest), 0.0);
        let n = wheel_notches(std::slice::from_ref(&half), &mut rest);
        assert!((n * 3.0 - 1.0).abs() < 1e-5, "{n}");
        assert!(rest.abs() < 1e-5);
    }
}
