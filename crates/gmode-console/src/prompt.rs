//! Claude's system prompt (appended to Claude Code's own). gmode writes the engine-agnostic part: the game runs,
//! `gmode restart`, `gmode screenshot`, `gmode log`, the version, and bd when the project has a beads database.
//! The engine's paragraph (which engine, how the game's state survives a restart, what not to touch) comes from the
//! adapter the game depends on, as its `gmode-prompt.md`; the project can add its own with `prompt = "..."` in its
//! gmode metadata.

use crate::project::{self, Project};

/// The system prompt for a claude started in `project`; `beads`: the project has a beads database.
pub fn system_prompt(project: &Project, beads: bool) -> String {
    let home = &project.version_home;
    let manifest = project
        .rel(&home.manifest)
        .unwrap_or_else(|| home.manifest.display().to_string());
    let version = if home.inherited() {
        format!(
            "the `version` of `[workspace.package]` in {manifest}, which {} inherit",
            match &home.packages[..] {
                [_] => "it alone".to_string(),
                ps => format!(
                    "all {} of the workspace's crates that say `version.workspace = true`",
                    ps.len()
                ),
            }
        )
    } else {
        format!("the `version` in {manifest}")
    };
    let mut out = format!(
        "\
You are editing a game written in Rust that is running right now: the `{package}` package, in {place}. The user is \
prompting you from a console inside the game, which shows your replies in a small panel: keep them short.

- After changing code, run `gmode restart -m \"<what changed, in a short line>\"`: the line goes in the console's \
changelog with the new version. It rebuilds the game and restarts it in place, keeping its state. If \
it prints compiler errors and exits non-zero, the old game keeps running: fix the errors and run `gmode restart` \
again until it prints `restarted`.
- `gmode screenshot` saves a PNG of the running game (without the console) and prints its absolute path: Read that \
path to see the game.
- `gmode log` (or `gmode log --lines N`) prints the game's recent stdout and stderr, panics included.
- The game's version is {version}. gmode bumps its patch on every build whose sources changed, so don't bump it \
yourself.",
        package = project.package,
        place = project.place(),
    );
    out.push_str(&source_bullets(project));
    if beads {
        out.push_str(
            "\n- Track work with bd (beads), which the user sees in the console's Beads view: `bd ready` for what's \
next, `bd create \"Title\" -d \"...\"` for new work, `bd update <id> --claim` when you start on one, `bd close <id>` \
when it's done. Never push (no `bd dolt push`, no `git push`).",
        );
    }
    for a in &project.adapters {
        out.push_str("\n\n");
        out.push_str(&a.prompt);
    }
    if let Some(p) = project
        .config
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        out.push_str("\n\n");
        out.push_str(p);
    }
    out
}

/// The bullets about source the game builds from beyond its own: gmode's (its console, and the supervisor that
/// `gmode upgrade` swaps in), and any other crates outside the workspace that Claude can edit (`--add-dir`).
fn source_bullets(project: &Project) -> String {
    let mut out = String::new();
    let gmode = project.gmode_source();
    if let Some((dir, inside)) = &gmode {
        let mut console: Vec<String> = vec![format!("`{}`", project::CLIENT_CRATE)];
        console.extend(project.adapters.iter().map(|a| format!("`{}`", a.name)));
        let (whose, scope) = if *inside {
            (
                "This workspace is gmode itself and the game is its demo: the console you're prompted from is \
                 gmode's"
                    .to_string(),
                "this checkout",
            )
        } else {
            (
                format!(
                    "The console you're prompted from is gmode's, and its source is at {}, which you can edit too",
                    dir.display()
                ),
                "that gmode checkout",
            )
        };
        out.push_str(&format!(
            "\n- {whose}. A change to the console ({}) shows after `gmode restart`. A change to the supervisor \
             (`crates/gmode-console`) or the protocol (`gmode-protocol`) needs `gmode upgrade`: it builds gmode and, once \
             your turn ends, switches to the new build, keeping the game running and this conversation; if the build \
             fails it prints the errors and the running gmode carries on. A change there affects every game that \
             uses {scope}.",
            console.join(", "),
        ));
    }
    let others: Vec<String> = project
        .outside
        .iter()
        .filter(|o| gmode.as_ref().is_none_or(|(d, _)| *d != o.dir))
        .map(|o| format!("{} ({})", o.dir.display(), o.packages.join(", ")))
        .collect();
    if !others.is_empty() {
        out.push_str(&format!(
            "\n- The game also builds crates from outside its workspace, which you can edit: {}. `gmode restart` \
             rebuilds them with the game; other projects may use them too.",
            others.join("; ")
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{Adapter, Config, Outside, VersionHome, WORKSPACE_PACKAGE};
    use std::path::PathBuf;

    fn project() -> Project {
        Project {
            root: "/work/gems".into(),
            target_dir: "/work/gems/target".into(),
            package: "game".into(),
            version: Some("0.1.0".into()),
            bin: "game".into(),
            manifest: "/work/gems/crates/game/Cargo.toml".into(),
            version_home: VersionHome {
                manifest: "/work/gems/crates/game/Cargo.toml".into(),
                table: "package".into(),
                packages: vec!["game".into()],
            },
            sources: vec![PathBuf::from("/work/gems/crates/game")],
            adapters: vec![],
            outside: vec![],
            client_dirs: vec![],
            members: vec!["game".into()],
            config: Config::default(),
            chosen: String::new(),
        }
    }

    #[test]
    fn gmode_s_source_and_other_crates_outside_the_root() {
        let mut p = project();
        let plain = system_prompt(&p, false);
        assert!(!plain.contains("gmode upgrade") && !plain.contains("outside its workspace"));

        // a game pointing at a gmode checkout, and at a shared library elsewhere
        p.adapters.push(Adapter {
            name: "gmode-bevy".into(),
            prompt: "Bevy.".into(),
        });
        p.outside = vec![
            Outside {
                dir: "/src/gmode".into(),
                packages: ["gmode-bevy", "gmode-client", "gmode-protocol"]
                    .map(String::from)
                    .into(),
            },
            Outside {
                dir: "/src/shared".into(),
                packages: vec!["util".into()],
            },
        ];
        let text = system_prompt(&p, false);
        assert!(
            text.contains(
                "\n- The console you're prompted from is gmode's, and its source is at /src/gmode, which you can \
                 edit too. A change to the console (`gmode-client`, `gmode-bevy`) shows after `gmode restart`. A \
                 change to the supervisor (`crates/gmode-console`) or the protocol (`gmode-protocol`) needs `gmode upgrade`"
            ),
            "{text}"
        );
        assert!(
            text.contains("affects every game that uses that gmode checkout."),
            "{text}"
        );
        assert!(
            text.contains(
                "\n- The game also builds crates from outside its workspace, which you can edit: /src/shared (util)."
            ),
            "{text}"
        );

        // gmode's own demo: the source is this workspace
        p.outside.clear();
        p.members.push("gmode-console".into());
        let text = system_prompt(&p, false);
        assert!(
            text.contains("\n- This workspace is gmode itself and the game is its demo")
                && text.contains("every game that uses this checkout.")
                && !text.contains("outside its workspace"),
            "{text}"
        );
    }

    #[test]
    fn the_agnostic_part_then_the_adapter_then_the_project() {
        let mut p = project();
        let plain = system_prompt(&p, false);
        assert!(
            plain.starts_with(
                "You are editing a game written in Rust that is running right now: the `game` package, in crates/game."
            ),
            "{plain}"
        );
        assert!(plain.contains("run `gmode restart`") && plain.contains("`gmode screenshot`"));
        assert!(plain.contains("the `version` in crates/game/Cargo.toml"));
        assert!(!plain.contains("bd"), "no beads database, no bd: {plain}");
        for engine in ["raylib", "bevy", "Bevy"] {
            assert!(!plain.contains(engine), "engine-free: {plain}");
        }

        let with_bd = system_prompt(&p, true);
        assert!(with_bd.contains("Track work with bd (beads)") && with_bd.contains("`bd ready`"));

        p.adapters.push(Adapter {
            name: "gmode-raylib".into(),
            prompt: "The game draws with raylib.".into(),
        });
        p.config.prompt = Some("  The state is `GameState` in src/game.rs.\n".into());
        let full = system_prompt(&p, true);
        assert!(
            full.ends_with(
                "Never push (no `bd dolt push`, no `git push`).\n\nThe game draws with raylib.\n\nThe state is `GameState` in src/game.rs."
            ),
            "{full}"
        );
        // a game at the root of a single-package project
        p.manifest = "/work/gems/Cargo.toml".into();
        // a version inherited from the workspace
        let mut q = project();
        q.version_home = VersionHome {
            manifest: "/work/gems/Cargo.toml".into(),
            table: WORKSPACE_PACKAGE.into(),
            packages: vec!["game".into(), "protocol".into()],
        };
        let text = system_prompt(&q, false);
        assert!(
            text.contains(
                "The game's version is the `version` of `[workspace.package]` in Cargo.toml, which all 2 of the \
                 workspace's crates that say `version.workspace = true` inherit."
            ),
            "{text}"
        );
        assert!(system_prompt(&p, false).contains("package, in the workspace root."));
    }
}
