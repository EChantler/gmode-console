//! `gmode new`: runs the real binary and checks the files it makes. It reads the checkout this gmode was built
//! from and builds nothing.

mod common;

use std::process::Command;

fn gmode_new(args: &[&str]) -> std::process::Output {
    Command::new(common::gmode_bin())
        .arg("new")
        .args(args)
        .env("GMODE_USAGE", "off")
        .output()
        .unwrap()
}

#[test]
fn new_raylib_makes_a_game_folder() {
    let root = common::scratch("new-raylib");
    let game = root.join("Rock Garden");
    let out = gmode_new(&["raylib", game.to_str().unwrap()]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let game = game.canonicalize().unwrap();

    assert!(
        stdout.starts_with(&format!(
            "Created rock-garden (raylib) in {}\n",
            game.display()
        )),
        "{stdout}"
    );
    assert!(
        stdout.contains("  sample: ") && stdout.contains("gmode-demo-raylib"),
        "{stdout}"
    );
    assert!(stdout.contains("  builds share "), "{stdout}");
    assert!(
        // the folder has a space in it, so it's single-quoted
        stdout.contains(&format!("Start it:\n  cd '{}' && gmode\n", game.display())),
        "{stdout}"
    );

    let cargo = std::fs::read_to_string(game.join("Cargo.toml")).unwrap();
    assert!(
        cargo.contains("name = \"rock-garden\"") && cargo.contains("gmode-raylib = { path = "),
        "{cargo}"
    );
    assert!(cargo.contains("prompt = \"rock-garden: "));
    assert!(!cargo.contains("watch"));
    let config = std::fs::read_to_string(game.join(".cargo/config.toml")).unwrap();
    assert!(
        config.contains("target-dir = \"") && config.contains("target\""),
        "{config}"
    );
    for f in [
        "src/main.rs",
        "src/game.rs",
        ".gitignore",
        "README.md",
        "CLAUDE.md",
        "Cargo.lock",
        ".git/HEAD",
    ] {
        assert!(game.join(f).exists(), "{f} is missing");
    }
    assert_eq!(
        std::fs::read_to_string(game.join(".gitignore")).unwrap(),
        "/target\n"
    );
    assert!(
        std::fs::read_to_string(game.join("src/main.rs"))
            .unwrap()
            .contains("CARGO_PKG_NAME")
    );

    // a second run into the same, now non-empty, folder is refused and leaves it alone
    let again = gmode_new(&["raylib", game.to_str().unwrap()]);
    assert!(!again.status.success());
    assert!(String::from_utf8_lossy(&again.stderr).contains("isn't empty"));
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn own_target_and_name_and_a_bad_checkout() {
    let root = common::scratch("new-own");
    let game = root.join("g");
    let out = gmode_new(&[
        "bevy",
        game.to_str().unwrap(),
        "--name",
        "orbs",
        "--own-target",
    ]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("own target/; the first Bevy build takes ~10+ min and ~5 GB"),
        "{stdout}"
    );
    assert!(!game.join(".cargo").exists());
    let cargo = std::fs::read_to_string(game.join("Cargo.toml")).unwrap();
    assert!(
        cargo.contains("name = \"orbs\"") && cargo.contains("dev = [\"bevy/dynamic_linking\"]")
    );
    assert!(game.join("src/state.rs").exists());

    let out = gmode_new(&[
        "bevy",
        root.join("h").to_str().unwrap(),
        "--gmode",
        root.to_str().unwrap(),
    ]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--gmode"));
    let out = gmode_new(&[
        "bevy",
        root.join("v").to_str().unwrap(),
        "--name",
        "gmode-bevy",
    ]);
    assert!(!out.status.success());
    assert!(!root.join("v").exists());
    std::fs::remove_dir_all(&root).unwrap();
}
