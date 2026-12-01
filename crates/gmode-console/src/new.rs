//! `gmode new <engine> <path>`: a new game folder made from one of gmode's sample games, ready for `gmode`.
//!
//! The sources are copied from the sample crate in the gmode checkout at run time (so a new game starts from whatever
//! the sample is now); the Cargo.toml comes from a template in `templates/<engine>/` that a unit test keeps in step
//! with the sample's own dependencies.

use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Args, Debug)]
#[command(
    about = "Create a new game from one of gmode's sample games",
    long_about = "Create a new game folder from one of gmode's sample games (raylib: Rock Dodge; bevy: an orb catching \
sparks), ready to run with `gmode` from there. The sources are copied from the sample in the gmode checkout this \
binary was built from (or --gmode), the Cargo.toml depends on that checkout's adapter by path, and by default the \
game builds into the checkout's target/ so that a Bevy game reuses the Bevy compiled there (a first build of its own \
takes ~10+ min and ~5 GB). `<path>` must not exist or must be empty."
)]
pub struct NewArgs {
    /// The engine, which picks the sample: raylib (Rock Dodge) or bevy (an orb catching sparks).
    pub engine: Engine,
    /// The new game's folder (created; must not exist or be empty).
    pub path: PathBuf,
    /// The Cargo package name [default: the folder's name, made into a valid crate name].
    #[arg(long)]
    pub name: Option<String>,
    /// The gmode checkout to take the sample and the adapter from [default: the one this gmode was built from].
    #[arg(long, value_name = "DIR")]
    pub gmode: Option<PathBuf>,
    /// Build into the game's own target/ instead of the checkout's (a first Bevy build then takes ~10+ min, ~5 GB).
    #[arg(long)]
    pub own_target: bool,
    /// Start the game under gmode at once, as a bare `gmode` in the new folder would.
    #[arg(long)]
    pub run: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Engine {
    Raylib,
    Bevy,
}

impl Engine {
    fn word(self) -> &'static str {
        match self {
            Engine::Raylib => "raylib",
            Engine::Bevy => "bevy",
        }
    }
    /// The sample's crate directory under `crates/` in the checkout.
    fn sample(self) -> &'static str {
        match self {
            Engine::Raylib => "gmode-demo-raylib",
            Engine::Bevy => "gmode-demo",
        }
    }
    fn adapter(self) -> &'static str {
        match self {
            Engine::Raylib => "gmode-raylib",
            Engine::Bevy => "gmode-bevy",
        }
    }
    fn template(self) -> &'static str {
        match self {
            Engine::Raylib => include_str!("../templates/raylib/Cargo.toml"),
            Engine::Bevy => include_str!("../templates/bevy/Cargo.toml"),
        }
    }
}

/// Packages of gmode's own workspace: a game can't take these names (nor `bevy` and the other crates it depends on).
const TAKEN_NAMES: &[&str] = &[
    "gmode",
    "gmode-console",
    "gmode-protocol",
    "gmode-client",
    "gmode-raylib",
    "gmode-bevy",
    "gmode-demo",
    "gmode-demo-raylib",
    "bevy",
    "raylib",
    "serde",
    "serde-json",
];

/// Names cargo itself refuses for a package.
const CARGO_RESERVED: &[&str] = &[
    "test",
    "core",
    "std",
    "alloc",
    "proc-macro",
    "proc_macro",
    "build",
    "deps",
    "examples",
    "incremental",
];

/// `raw` as a valid crate name: lowercase ASCII letters, digits, `-` and `_`; anything else becomes `-`, runs of them
/// collapse and the ends are trimmed; a leading digit gets `game-` in front.
pub fn sanitise_name(raw: &str) -> String {
    let mut out = String::new();
    for c in raw.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches(|c| c == '-' || c == '_').to_string();
    if out.starts_with(|c: char| c.is_ascii_digit()) {
        format!("game-{out}")
    } else {
        out
    }
}

/// Why `name` can't be the new game's package name, if it can't.
pub fn check_name(name: &str) -> Result<()> {
    let valid = !name.is_empty()
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    if !valid {
        bail!(
            "`{name}` isn't a usable package name (lowercase letters, digits, `-` and `_`, starting with a letter); \
             pass one with --name"
        );
    }
    let norm = name.replace('_', "-");
    if TAKEN_NAMES.contains(&norm.as_str()) {
        bail!("`{name}` is the name of a crate gmode or its samples use; pass another with --name");
    }
    if CARGO_RESERVED.contains(&name)
        || [
            "abstract", "as", "break", "const", "crate", "else", "enum", "extern", "fn", "for",
            "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref",
            "return", "self", "static", "struct", "super", "trait", "type", "unsafe", "use",
            "where", "while", "async", "await", "dyn",
        ]
        .contains(&name)
    {
        bail!("`{name}` is a name cargo or Rust reserves; pass another with --name");
    }
    Ok(())
}

/// `path` made absolute against the current directory, with `.` and `..` resolved lexically.
fn absolute(path: &Path) -> Result<PathBuf> {
    let full = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut out = PathBuf::new();
    for c in full.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c.as_os_str()),
        }
    }
    Ok(out)
}

/// `to` as a path relative to the directory `from` (both absolute and clean), or `None` when they share nothing but
/// the filesystem root (or a Windows drive), where an absolute path reads better than a string of `..`.
pub fn relative(from: &Path, to: &Path) -> Option<PathBuf> {
    let f: Vec<_> = from.components().collect();
    let t: Vec<_> = to.components().collect();
    let common = f.iter().zip(&t).take_while(|(a, b)| a == b).count();
    if common < 2 {
        return None;
    }
    let mut out = PathBuf::new();
    for _ in common..f.len() {
        out.push("..");
    }
    for c in &t[common..] {
        out.push(c.as_os_str());
    }
    Some(out)
}

/// `to` relative to `from` when it can be, else absolute; always with `/` separators (it goes into TOML).
fn display_path(from: &Path, to: &Path) -> String {
    let p = relative(from, to).unwrap_or_else(|| to.to_path_buf());
    p.to_string_lossy().replace('\\', "/")
}

/// A TOML basic string's content for `s`.
fn toml_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// The game's Cargo.toml: the engine's template with the name and the adapter's path filled in.
pub fn render_cargo_toml(engine: Engine, name: &str, adapter_path: &str) -> String {
    engine
        .template()
        .replace("{{name}}", name)
        .replace("{{adapter}}", &toml_escape(adapter_path))
}

fn readme(name: &str, engine: Engine, shared_target: bool) -> String {
    let (state, sample) = match engine {
        Engine::Raylib => ("state.json", "gmode's raylib sample (Rock Dodge)"),
        Engine::Bevy => ("state.ron", "gmode's Bevy sample (an orb catching sparks)"),
    };
    let build = if shared_target {
        "Builds go into gmode's own `target/` (see `.cargo/config.toml`), so the engine compiled there is reused.\n\
         Delete that file to build into this folder's `target/` instead.\n"
    } else {
        "Builds go into this folder's `target/`.\n"
    };
    format!(
        "# {name}\n\n\
         A {engine} game, started from {sample} with `gmode new`.\n\n\
         ```sh\n\
         gmode          # builds and runs the game; press ` (backtick) in it to open the console and ask Claude for changes\n\
         cargo run       # the game alone: the console is inert\n\
         ```\n\n\
         The console's key is ` (backtick). The game's state is saved in `.gmode/{state}` when it restarts or the window \
         closes; delete that file to start fresh. gmode keeps its other files (Claude's session, the game's log) in \
         `.gmode/`, which ignores itself in git.\n\n\
         {build}",
        engine = engine.word(),
    )
}

fn claude_md(name: &str, engine: Engine) -> String {
    format!(
        "# {name}: notes for agents\n\n\
         A {engine} game made with `gmode new`.\n\n\
         - `cargo run` runs the game alone (the gmode console is inert); `gmode` runs it with the console and a Claude \
         agent that edits it while it runs. `gmode restart` rebuilds and restarts the running game with its state.\n\
         - The engine notes (how the console is wired into the main loop, how state survives a restart) live in the \
         adapter's `gmode-prompt.md`: see `{adapter}` in this package's Cargo.toml for where it is.\n\
         - Keep the console's calls in the main loop as they are; add new fields to saved state with `#[serde(default)]` \
         (raylib) or by registering them with gmode-bevy (Bevy), so the state saved before a restart still loads.\n",
        engine = engine.word(),
        adapter = engine.adapter(),
    )
}

/// Copies the directory `from` into `to`, recursively.
fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from).with_context(|| format!("reading {}", from.display()))? {
        let entry = entry?;
        let dest = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &dest)?;
        } else {
            std::fs::copy(entry.path(), &dest)?;
        }
    }
    Ok(())
}

/// The checkout this binary was built from.
fn built_from() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The gmode checkout to use, canonical, with the sample and the adapter checked.
fn find_checkout(engine: Engine, given: Option<&Path>) -> Result<PathBuf> {
    let dir = given.map(Path::to_path_buf).unwrap_or_else(built_from);
    let hint = "pass --gmode <gmode checkout dir>";
    let dir = dir.canonicalize().map_err(|_| {
        anyhow::anyhow!("the gmode checkout {} doesn't exist; {hint}", dir.display())
    })?;
    for rel in [
        format!("crates/{}/Cargo.toml", engine.sample()),
        format!("crates/{}/src", engine.sample()),
        format!("crates/{}/Cargo.toml", engine.adapter()),
    ] {
        if !dir.join(&rel).exists() {
            bail!(
                "{} has no {rel}, so it isn't a gmode checkout with the {} sample; {hint}",
                dir.display(),
                engine.word()
            );
        }
    }
    Ok(dir)
}

/// The checkout's cargo target directory (`cargo metadata`'s), `target/` in it when cargo can't say.
fn checkout_target_dir(checkout: &Path) -> PathBuf {
    let fallback = checkout.join("target");
    let Ok(out) = Command::new("cargo")
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--offline",
        ])
        .current_dir(checkout)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return fallback;
    };
    serde_json::from_slice::<serde_json::Value>(&out.stdout)
        .ok()
        .and_then(|v| v["target_directory"].as_str().map(PathBuf::from))
        .unwrap_or(fallback)
}

fn inside_git_work_tree(dir: &Path) -> bool {
    Command::new("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true")
}

/// Refuses a `path` that exists and isn't an empty directory.
fn check_empty(path: &Path) -> Result<()> {
    match std::fs::metadata(path) {
        Err(_) => Ok(()),
        Ok(m) if !m.is_dir() => bail!("{} exists and isn't a directory", path.display()),
        Ok(_) => {
            if std::fs::read_dir(path)?.next().is_some() {
                bail!(
                    "{} exists and isn't empty; pick a new folder",
                    path.display()
                );
            }
            Ok(())
        }
    }
}

/// What `create` made, for the report.
#[derive(Debug)]
pub struct Created {
    pub dir: PathBuf,
    pub name: String,
    pub engine: Engine,
    pub sample: PathBuf,
    pub adapter_path: String,
    /// The shared target dir, `None` for the game's own.
    pub shared_target: Option<PathBuf>,
}

impl Created {
    pub fn report(&self, start_hint: bool) -> String {
        let mut s = format!(
            "Created {} ({}) in {}\n  sample: {}\n  gmode: {}\n",
            self.name,
            self.engine.word(),
            self.dir.display(),
            self.sample.display(),
            self.adapter_path
        );
        match &self.shared_target {
            Some(t) => s.push_str(&format!("  builds share {}\n", t.display())),
            None if self.engine == Engine::Bevy => {
                s.push_str("  own target/; the first Bevy build takes ~10+ min and ~5 GB\n")
            }
            None => s.push_str("  own target/\n"),
        }
        if start_hint {
            s.push_str(&format!(
                "\nStart it:\n  cd {} && gmode\n",
                shell_quote(&self.dir.display().to_string())
            ));
        }
        s
    }
}

/// Makes the game folder. Nothing is written before every refusal has been checked.
pub fn create(args: &NewArgs) -> Result<Created> {
    let dir = absolute(&args.path)?;
    let name = match &args.name {
        Some(n) => n.clone(),
        None => {
            let last = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            sanitise_name(&last)
        }
    };
    check_name(&name)?;
    check_empty(&dir)?;
    let engine = args.engine;
    let checkout = find_checkout(engine, args.gmode.as_deref())?;
    let target = if args.own_target {
        None
    } else {
        Some(checkout_target_dir(&checkout))
    };

    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let dir = dir.canonicalize()?;
    let sample = checkout.join("crates").join(engine.sample());
    let adapter = checkout.join("crates").join(engine.adapter());
    let adapter_path = display_path(&dir, &adapter);

    copy_dir(&sample.join("src"), &dir.join("src"))?;
    std::fs::write(
        dir.join("Cargo.toml"),
        render_cargo_toml(engine, &name, &adapter_path),
    )?;
    if let Some(t) = &target {
        std::fs::create_dir_all(dir.join(".cargo"))?;
        std::fs::write(
            dir.join(".cargo/config.toml"),
            format!(
                "[build]\n# builds share gmode's target dir, so the engine compiled there is reused; delete this file for a target/ of \
                 this game's own\ntarget-dir = \"{}\"\n",
                toml_escape(&display_path(&dir, t))
            ),
        )?;
    }
    // the checkout's lock gives the exact versions gmode is tested with (and the shared artifacts' identity); cargo
    // drops what this game doesn't use when it next runs
    let lock = checkout.join("Cargo.lock");
    if lock.exists() {
        std::fs::copy(&lock, dir.join("Cargo.lock"))?;
    }
    std::fs::write(dir.join(".gitignore"), "/target\n")?;
    std::fs::write(
        dir.join("README.md"),
        readme(&name, engine, target.is_some()),
    )?;
    std::fs::write(dir.join("CLAUDE.md"), claude_md(&name, engine))?;

    if !inside_git_work_tree(&dir) {
        let ok = Command::new("git")
            .args(["init", "-q"])
            .current_dir(&dir)
            .stdin(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            eprintln!(
                "gmode: couldn't run `git init` in {}; the game is made without it",
                dir.display()
            );
        }
    }
    trim_lock(&dir);

    Ok(Created {
        dir,
        name,
        engine,
        sample,
        adapter_path,
        shared_target: target,
    })
}

/// Lets cargo trim the seeded lock down to this game's packages (offline: nothing new is needed). A failure is only
/// said, the first build will say more.
fn trim_lock(dir: &Path) {
    let out = Command::new("cargo")
        .args(["metadata", "--format-version", "1", "--offline"])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .output();
    match out {
        Ok(o) if o.status.success() => {}
        Ok(o) => eprintln!(
            "gmode: `cargo metadata --offline` in the new game failed (the first build will say more): {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ),
        Err(e) => eprintln!("gmode: couldn't run cargo in the new game: {e}"),
    }
}

/// `gmode new`: makes the game and reports it. Returns the folder to run in when `--run` was given.
pub fn command(args: &NewArgs) -> Result<Option<PathBuf>> {
    let created = create(args)?;
    print!("{}", created.report(!args.run));
    Ok(args.run.then_some(created.dir))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn scratch(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("gmode-new-{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    #[test]
    fn names_are_sanitised() {
        assert_eq!(sanitise_name("rocks"), "rocks");
        assert_eq!(sanitise_name("My Cool Game!"), "my-cool-game");
        assert_eq!(sanitise_name("  --a  b--  "), "a-b");
        assert_eq!(sanitise_name("snake_case"), "snake_case");
        assert_eq!(sanitise_name("2048"), "game-2048");
        assert_eq!(sanitise_name("Ünï.cöde"), "n-c-de");
        assert_eq!(sanitise_name("***"), "");
    }

    #[test]
    fn names_that_clash_are_refused() {
        assert!(check_name("rocks").is_ok());
        assert!(check_name("my_game-2").is_ok());
        for bad in [
            "",
            "Rocks",
            "2d",
            "a b",
            "gmode",
            "gmode-bevy",
            "gmode_demo",
            "bevy",
            "raylib",
            "test",
            "core",
            "fn",
        ] {
            assert!(check_name(bad).is_err(), "{bad} should be refused");
        }
    }

    #[test]
    fn relative_paths() {
        let r = |a: &str, b: &str| relative(Path::new(a), Path::new(b));
        assert_eq!(
            r(
                "/Users/me/Projects/game",
                "/Users/me/Projects/gmode/crates/gmode-raylib"
            ),
            Some(PathBuf::from("../gmode/crates/gmode-raylib"))
        );
        assert_eq!(
            r(
                "/Users/me/Projects/gmode/sub",
                "/Users/me/Projects/gmode/target"
            ),
            Some(PathBuf::from("../target"))
        );
        assert_eq!(
            r("/Users/me/a", "/Users/me/a/b/c"),
            Some(PathBuf::from("b/c"))
        );
        // only the root in common: absolute reads better
        assert_eq!(r("/tmp/x/game", "/Users/me/Projects/gmode"), None);
        assert_eq!(
            display_path(Path::new("/tmp/x"), Path::new("/Users/me/v")),
            "/Users/me/v"
        );
        assert_eq!(
            absolute(Path::new("/a/b/../c/./d")).unwrap(),
            PathBuf::from("/a/c/d")
        );
    }

    fn args(engine: Engine, path: &Path, gmode: Option<&Path>) -> NewArgs {
        NewArgs {
            engine,
            path: path.to_path_buf(),
            name: None,
            gmode: gmode.map(Path::to_path_buf),
            own_target: false,
            run: false,
        }
    }

    #[test]
    fn a_folder_with_something_in_it_is_refused() {
        let root = scratch("refuse");
        let full = root.join("full");
        std::fs::create_dir_all(&full).unwrap();
        std::fs::write(full.join("a.txt"), "x").unwrap();
        let err = create(&args(Engine::Raylib, &full, None))
            .unwrap_err()
            .to_string();
        assert!(err.contains("isn't empty"), "{err}");
        let file = root.join("file");
        std::fs::write(&file, "x").unwrap();
        assert!(create(&args(Engine::Raylib, &file, None)).is_err());
        // an empty folder is fine to check; nothing was written to the refused ones
        assert!(check_empty(&root.join("nope")).is_ok());
        assert_eq!(std::fs::read_dir(&full).unwrap().count(), 1);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_checkout_without_the_sample_says_to_pass_gmode() {
        let root = scratch("nocheckout");
        let err = create(&args(
            Engine::Bevy,
            &root.join("game"),
            Some(&root.join("missing")),
        ))
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("--gmode") && err.contains("doesn't exist"),
            "{err}"
        );
        let err = create(&args(Engine::Bevy, &root.join("game"), Some(&root)))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("--gmode") && err.contains("gmode-demo"),
            "{err}"
        );
        assert!(!root.join("game").exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_clashing_or_unusable_folder_name_is_refused_before_anything_is_written() {
        let root = scratch("badname");
        for folder in ["gmode", "!!!"] {
            let err = create(&args(Engine::Raylib, &root.join(folder), None))
                .unwrap_err()
                .to_string();
            assert!(err.contains("--name"), "{err}");
            assert!(!root.join(folder).exists());
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    // ---- the templates against their samples

    fn parse(path: &Path) -> toml::Table {
        std::fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
            .parse()
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    /// A dependency as (version, sorted features, default-features), or `None` for a path dependency.
    type Dep = (String, Vec<String>, bool);

    fn features(v: &toml::Value) -> Vec<String> {
        let mut f: Vec<String> = v
            .get("features")
            .and_then(|f| f.as_array())
            .into_iter()
            .flatten()
            .map(|f| f.as_str().unwrap().to_string())
            .collect();
        f.sort();
        f
    }

    fn resolved(deps: &toml::Table, workspace_deps: &toml::Table) -> BTreeMap<String, Dep> {
        let mut out = BTreeMap::new();
        for (name, v) in deps {
            let mut v = v.clone();
            if v.get("workspace").and_then(|w| w.as_bool()) == Some(true) {
                let base = workspace_deps
                    .get(name)
                    .unwrap_or_else(|| panic!("{name} isn't a workspace dependency"));
                let mut merged = features(base);
                merged.extend(features(&v));
                merged.sort();
                merged.dedup();
                let mut t = match base {
                    toml::Value::String(s) => toml::Table::from_iter([(
                        "version".to_string(),
                        toml::Value::String(s.clone()),
                    )]),
                    toml::Value::Table(t) => t.clone(),
                    _ => panic!("odd dependency {name}"),
                };
                t.insert(
                    "features".into(),
                    toml::Value::Array(merged.into_iter().map(toml::Value::String).collect()),
                );
                v = toml::Value::Table(t);
            }
            if v.get("path").is_some() {
                continue; // gmode's own crates: the template points them at the checkout instead
            }
            let version = match &v {
                toml::Value::String(s) => s.clone(),
                t => t["version"].as_str().unwrap().to_string(),
            };
            let default = v
                .get("default-features")
                .and_then(|d| d.as_bool())
                .unwrap_or(true);
            out.insert(name.clone(), (version, features(&v), default));
        }
        out
    }

    fn drift_check(engine: Engine) {
        let checkout = built_from();
        let root = parse(&checkout.join("Cargo.toml"));
        let workspace_deps = root["workspace"]["dependencies"].as_table().unwrap();
        let demo = parse(
            &checkout
                .join("crates")
                .join(engine.sample())
                .join("Cargo.toml"),
        );
        let rendered = render_cargo_toml(engine, "some-game", "../gmode/crates/x");
        let template: toml::Table = rendered.parse().unwrap();

        assert_eq!(
            resolved(demo["dependencies"].as_table().unwrap(), workspace_deps),
            resolved(template["dependencies"].as_table().unwrap(), workspace_deps),
            "templates/{}/Cargo.toml's dependencies drifted from {}'s",
            engine.word(),
            engine.sample()
        );
        // the adapter is a path dependency in both
        let adapter = engine.adapter();
        assert!(template["dependencies"][adapter].get("path").is_some());
        assert!(demo["dependencies"][adapter].get("path").is_some());
        // the profiles are the gmode root's
        assert_eq!(
            template["profile"]["dev"]["opt-level"],
            root["profile"]["dev"]["opt-level"]
        );
        assert_eq!(
            template["profile"]["dev"]["package"]["*"],
            root["profile"]["dev"]["package"]["*"]
        );
        assert_eq!(template["package"]["edition"].as_str(), Some("2024"));
        assert_eq!(template["package"]["version"].as_str(), Some("0.1.0"));
        assert!(
            template["package"]["metadata"]["gmode"]
                .get("watch")
                .is_none()
        );
        assert!(
            template["package"]["metadata"]["gmode"]["prompt"]
                .as_str()
                .unwrap()
                .starts_with("some-game: ")
        );
    }

    #[test]
    fn the_raylib_template_matches_its_sample() {
        drift_check(Engine::Raylib);
    }

    #[test]
    fn the_bevy_template_matches_its_sample() {
        drift_check(Engine::Bevy);
        let t: toml::Table = render_cargo_toml(Engine::Bevy, "g", "x").parse().unwrap();
        assert_eq!(
            t["features"]["dev"][0].as_str(),
            Some("bevy/dynamic_linking")
        );
    }
}

/// `path` as one shell word: as is when it's plain, else in single quotes.
fn shell_quote(path: &str) -> String {
    if !path.is_empty()
        && path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+~:@,".contains(c))
    {
        path.to_string()
    } else {
        format!("'{}'", path.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod shell_quote_tests {
    use super::shell_quote;

    #[test]
    fn plain_paths_stay_bare_and_others_are_single_quoted() {
        assert_eq!(
            shell_quote("/Users/me/Projects/rocks"),
            "/Users/me/Projects/rocks"
        );
        assert_eq!(shell_quote("/tmp/My Game"), "'/tmp/My Game'");
        assert_eq!(shell_quote("/tmp/it's"), r"'/tmp/it'\''s'");
    }
}
