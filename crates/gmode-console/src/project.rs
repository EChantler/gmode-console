//! Finding the game. `cargo metadata`, run where gmode starts, gives the workspace root, the target directory and the
//! packages. The game is, in this order:
//!
//! 0. the package `-p/--package` names (`gmode run -p <name>`), above every rule below;
//! 1. the package `[workspace.metadata.gmode]` names (`package = "..."`);
//! 2. the one member package with a `[package.metadata.gmode]` table (an empty one will do);
//! 3. the one binary package that depends on a gmode adapter, a crate that ships [`PROMPT_FILE`] next to its
//!    Cargo.toml (gmode-raylib, gmode-bevy);
//! 4. the only binary package.
//!
//! Anything else is an error that lists the candidates and says how to name the game: `-p <name>` for one run, or the
//! workspace setting for every run. gmode builds it with `cargo build -p <package> --bin
//! <bin>` and runs `<target dir>/debug/<bin>`. Its sources, for the version bump, are its own directory and the path
//! dependencies (and theirs) that live inside the workspace root, plus any `watch` directories; crates outside the
//! root, such as gmode's own, aren't the game's.
//!
//! The overrides live in `[package.metadata.gmode]` of the game's Cargo.toml or `[workspace.metadata.gmode]` of the
//! root one (the package's win key by key); see [`Config`].

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// A crate is a gmode adapter when it ships this file next to its Cargo.toml: its paragraph for Claude's system
/// prompt (the engine, how the game's state survives a restart).
pub const PROMPT_FILE: &str = "gmode-prompt.md";

/// The optional settings in `[package.metadata.gmode]` or `[workspace.metadata.gmode]`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Config {
    /// The game's package (workspace table only).
    pub package: Option<String>,
    /// The game's binary, when its package has several.
    pub bin: Option<String>,
    /// Cargo features to build the game with.
    pub features: Option<Vec<String>>,
    /// More directories, relative to the workspace root, whose files count as the game's sources (assets, say).
    pub watch: Option<Vec<String>>,
    /// Claude's model when `--model` isn't given.
    pub model: Option<String>,
    /// Claude's permission mode when neither `--permission-mode` nor `GMODE_PERMISSION_MODE` is given.
    pub permission_mode: Option<String>,
    /// More text for Claude's system prompt: where the game keeps what, conventions.
    pub prompt: Option<String>,
    /// The tokens from which an idle conversation is compacted before its prompt cache expires (0: never), when
    /// neither `--autocompact-above` nor `GMODE_AUTOCOMPACT_ABOVE` is given.
    pub autocompact_above: Option<u64>,
}

impl Config {
    /// `self`, with `base` filling what it leaves out.
    fn over(self, base: Config) -> Config {
        Config {
            package: self.package.or(base.package),
            bin: self.bin.or(base.bin),
            features: self.features.or(base.features),
            watch: self.watch.or(base.watch),
            model: self.model.or(base.model),
            permission_mode: self.permission_mode.or(base.permission_mode),
            prompt: self.prompt.or(base.prompt),
            autocompact_above: self.autocompact_above.or(base.autocompact_above),
        }
    }

    fn parse(v: &Value, table: &str) -> Result<Config> {
        if v.is_null() {
            return Ok(Config::default());
        }
        serde_json::from_value(v.clone()).with_context(|| format!("reading {table}"))
    }
}

/// An adapter the game depends on.
#[derive(Debug, Clone, PartialEq)]
pub struct Adapter {
    pub name: String,
    /// Its [`PROMPT_FILE`].
    pub prompt: String,
}

/// Crates the game builds from source that live outside its workspace root (path dependencies, such as gmode's own
/// crates when the game points at a gmode checkout), grouped by their workspace. Claude, which runs in the game's
/// root, gets each such directory with `--add-dir`, so it can edit them without a y/n per edit.
#[derive(Debug, Clone, PartialEq)]
pub struct Outside {
    /// The workspace root those crates belong to (the nearest directory above them whose Cargo.toml has a
    /// `[workspace]`), or the crate's own directory when it isn't in a workspace.
    pub dir: PathBuf,
    /// The packages the game builds from there, sorted.
    pub packages: Vec<String>,
}

/// Where the game's version is set: the `version` of its own `[package]`, or, when it inherits the workspace's
/// (`version.workspace = true`), the `version` of `[workspace.package]` in the root Cargo.toml, which every member
/// that inherits it shares (gmode's crates and its demo do).
#[derive(Debug, Clone, PartialEq)]
pub struct VersionHome {
    /// The Cargo.toml holding it.
    pub manifest: PathBuf,
    /// Its table there: `package` or `workspace.package`.
    pub table: String,
    /// The packages whose version it is, for their Cargo.lock entries: the game alone, or every member inheriting.
    pub packages: Vec<String>,
}

impl VersionHome {
    pub fn inherited(&self) -> bool {
        self.table == WORKSPACE_PACKAGE
    }
}

/// The root manifest's table that members inherit their version from.
pub const WORKSPACE_PACKAGE: &str = "workspace.package";

/// Whether a manifest's `[package]` inherits its version from the workspace (`version.workspace = true` or
/// `version = { workspace = true }`).
pub fn inherits_version(manifest: &str) -> bool {
    let mut in_package = false;
    for line in manifest.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_package = t == "[package]";
            continue;
        }
        let bare: String = t
            .split('#')
            .next()
            .unwrap_or_default()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if in_package && (bare == "version.workspace=true" || bare == "version={workspace=true}") {
            return true;
        }
    }
    false
}

/// The name of gmode's engine-free console crate: the workspace that has it holds gmode's source.
pub const CLIENT_CRATE: &str = "gmode-client";
/// The name of gmode's protocol crate.
pub const PROTOCOL_CRATE: &str = "gmode-protocol";
/// The name of gmode's supervisor package.
pub const SUPERVISOR_CRATE: &str = "gmode-console";
/// The name of the binary the supervisor package builds: the command people type.
pub const SUPERVISOR_BIN: &str = "gmode";

/// The game, as gmode builds and runs it.
#[derive(Debug, Clone, PartialEq)]
pub struct Project {
    /// The workspace root: gmode's working directory, with `.gmode/` in it.
    pub root: PathBuf,
    pub target_dir: PathBuf,
    pub package: String,
    /// The package's version as cargo reads it (workspace inheritance resolved).
    pub version: Option<String>,
    pub bin: String,
    /// The package's Cargo.toml.
    pub manifest: PathBuf,
    /// Where the package's version is set, and which packages share it.
    pub version_home: VersionHome,
    /// The directories whose files the game's build is made of (absolute), besides the root Cargo.toml and
    /// Cargo.lock: the package's, its path dependencies' inside the root, and the `watch` ones.
    pub sources: Vec<PathBuf>,
    pub adapters: Vec<Adapter>,
    /// The path dependencies outside the root, by workspace.
    pub outside: Vec<Outside>,
    /// The directories of gmode's protocol and console crates the game builds from source (to tell, after `gmode
    /// upgrade`, whether the running game was built against other ones).
    pub client_dirs: Vec<PathBuf>,
    /// The workspace members, by name.
    pub members: Vec<String>,
    pub config: Config,
    /// Why this package is the game, for gmode's startup line.
    pub chosen: String,
}

impl Project {
    /// Runs `cargo metadata` in `cwd` and finds the game.
    #[cfg(test)]
    pub fn discover(cwd: &Path) -> Result<Project> {
        Project::discover_package(cwd, None)
    }

    /// [`Project::discover`], with the game named by `-p` when `package` is given (it overrides every rule).
    pub fn discover_package(cwd: &Path, package: Option<&str>) -> Result<Project> {
        Project::from_metadata_package(&metadata(cwd)?, package)
    }

    /// The game's binary after a build.
    pub fn bin_path(&self) -> PathBuf {
        self.target_dir.join("debug").join(&self.bin)
    }

    /// `cargo build`'s arguments for the game.
    pub fn build_args(&self) -> Vec<String> {
        let mut args: Vec<String> = ["build", "-p", &self.package, "--bin", &self.bin]
            .map(String::from)
            .into();
        let features = self.config.features.clone().unwrap_or_default();
        if !features.is_empty() {
            args.push("--features".into());
            args.push(features.join(","));
        }
        args.push("--message-format=short".into());
        args
    }

    /// The package's directory.
    pub fn dir(&self) -> &Path {
        self.manifest.parent().unwrap_or(&self.root)
    }

    /// `path` relative to the root, with `/` separators ("" for the root itself); None outside it.
    pub fn rel(&self, path: &Path) -> Option<String> {
        rel(&self.root, path)
    }

    /// Where the game lives, for the system prompt: "crates/game" or "the workspace root".
    pub fn place(&self) -> String {
        match self.rel(self.dir()) {
            Some(r) if !r.is_empty() => r,
            _ => "the workspace root".into(),
        }
    }

    /// The directories Claude gets with `--add-dir`: those of [`Project::outside`].
    pub fn add_dirs(&self) -> Vec<PathBuf> {
        self.outside.iter().map(|o| o.dir.clone()).collect()
    }

    /// Where gmode's own source is, as far as the game's metadata tells: the workspace root when gmode's
    /// supervisor is one of its members (gmode's demo), else the outside directory the game builds gmode's
    /// console from. `inside` says which. gmode's upgrade checks that the supervisor really is there.
    pub fn gmode_source(&self) -> Option<(PathBuf, bool)> {
        if self.members.iter().any(|m| m == SUPERVISOR_CRATE) {
            return Some((self.root.clone(), true));
        }
        self.outside
            .iter()
            .find(|o| o.packages.iter().any(|p| p == CLIENT_CRATE))
            .map(|o| (o.dir.clone(), false))
    }

    pub fn from_metadata_package(meta: &Value, requested: Option<&str>) -> Result<Project> {
        let root =
            path_of(&meta["workspace_root"]).context("cargo metadata has no workspace_root")?;
        let target_dir = path_of(&meta["target_directory"]).unwrap_or_else(|| root.join("target"));
        let packages = meta["packages"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let member_ids: Vec<&str> = meta["workspace_members"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let members: Vec<&Value> = packages
            .iter()
            .filter(|p| p["id"].as_str().is_some_and(|id| member_ids.contains(&id)))
            .collect();
        let ws_config = Config::parse(&meta["metadata"]["gmode"], "[workspace.metadata.gmode]")?;

        let (pkg, chosen) = choose(meta, &members, &ws_config, requested)?;
        let name = str_of(&pkg["name"]);
        let pkg_config = Config::parse(
            &pkg["metadata"]["gmode"],
            &format!("[package.metadata.gmode] of {name}"),
        )?;
        let config = pkg_config.over(ws_config);
        let bin = choose_bin(pkg, &config)?;
        let manifest =
            path_of(&pkg["manifest_path"]).context("the package has no manifest_path")?;
        let dir = manifest.parent().unwrap_or(&root).to_path_buf();

        // the build's sources: the package and its path dependencies inside the root, transitively
        let mut sources = vec![dir.clone()];
        let mut queue = vec![pkg];
        let mut seen = vec![str_of(&pkg["id"])];
        while let Some(p) = queue.pop() {
            for dep in deps(meta, p) {
                if dep.dev_only || !dep.dir.starts_with(&root) || dep.dir.starts_with(&target_dir) {
                    continue;
                }
                if !sources.contains(&dep.dir) {
                    sources.push(dep.dir.clone());
                }
                if let Some(dp) = dep.pkg
                    && !seen.contains(&str_of(&dp["id"]))
                {
                    seen.push(str_of(&dp["id"]));
                    queue.push(dp);
                }
            }
        }
        for w in config.watch.iter().flatten() {
            let d = root.join(w);
            if !sources.contains(&d) {
                sources.push(d);
            }
        }

        let adapters = deps(meta, pkg)
            .into_iter()
            .filter(|d| !d.dev_only)
            .filter_map(|d| {
                let prompt = std::fs::read_to_string(d.dir.join(PROMPT_FILE)).ok()?;
                Some(Adapter {
                    name: d.name,
                    prompt: prompt.trim().to_string(),
                })
            })
            .collect();

        let inherits = |p: &Value| {
            path_of(&p["manifest_path"])
                .and_then(|m| std::fs::read_to_string(m).ok())
                .is_some_and(|text| inherits_version(&text))
        };
        let version_home = if inherits(pkg) {
            VersionHome {
                manifest: root.join("Cargo.toml"),
                table: WORKSPACE_PACKAGE.into(),
                packages: members
                    .iter()
                    .filter(|p| inherits(p))
                    .map(|p| str_of(&p["name"]))
                    .collect(),
            }
        } else {
            VersionHome {
                manifest: manifest.clone(),
                table: "package".into(),
                packages: vec![name.clone()],
            }
        };

        Ok(Project {
            version: pkg["version"].as_str().map(String::from),
            version_home,
            outside: outside(meta, pkg, &root),
            client_dirs: packages
                .iter()
                .filter(|p| {
                    p["source"].is_null()
                        && (p["name"] == CLIENT_CRATE || p["name"] == PROTOCOL_CRATE)
                })
                .filter_map(|p| Some(path_of(&p["manifest_path"])?.parent()?.to_path_buf()))
                .collect(),
            members: members.iter().map(|p| str_of(&p["name"])).collect(),
            package: name,
            bin,
            manifest,
            sources,
            adapters,
            config,
            chosen,
            root,
            target_dir,
        })
    }
}

/// The path packages in `pkg`'s dependency closure (not dev-only) whose directories are outside `root`, grouped by
/// their workspace root.
fn outside(meta: &Value, pkg: &Value, root: &Path) -> Vec<Outside> {
    let mut groups: Vec<Outside> = Vec::new();
    let mut seen = vec![str_of(&pkg["id"])];
    let mut queue = vec![pkg];
    while let Some(p) = queue.pop() {
        for dep in deps(meta, p) {
            // a registry or git package can't depend on a path one, so only path packages are followed
            let from_path = dep.pkg.is_none_or(|dp| dp["source"].is_null());
            if dep.dev_only || !from_path {
                continue;
            }
            if let Some(dp) = dep.pkg {
                let id = str_of(&dp["id"]);
                if seen.contains(&id) {
                    continue;
                }
                seen.push(id);
                queue.push(dp);
            }
            if dep.dir.starts_with(root) {
                continue;
            }
            let dir = workspace_root(&dep.dir);
            match groups.iter_mut().find(|g| g.dir == dir) {
                Some(g) if !g.packages.contains(&dep.name) => g.packages.push(dep.name),
                Some(_) => {}
                None => groups.push(Outside {
                    dir,
                    packages: vec![dep.name],
                }),
            }
        }
    }
    for g in &mut groups {
        g.packages.sort();
    }
    groups.sort_by(|a, b| a.dir.cmp(&b.dir));
    groups
}

/// The workspace a crate in `dir` belongs to: the nearest directory from `dir` up whose Cargo.toml has a
/// `[workspace]` table, else `dir` itself.
pub fn workspace_root(dir: &Path) -> PathBuf {
    dir.ancestors()
        .find(|d| {
            std::fs::read_to_string(d.join("Cargo.toml")).is_ok_and(|text| {
                text.lines().any(|l| {
                    let t = l.trim();
                    t == "[workspace]" || t.starts_with("[workspace.")
                })
            })
        })
        .unwrap_or(dir)
        .to_path_buf()
}

/// `cargo metadata`, with the dependencies when cargo can resolve them (an adapter from crates.io is found only
/// then), else the workspace alone.
fn metadata(cwd: &Path) -> Result<Value> {
    let run = |extra: &[&str]| -> Result<Value> {
        let out = Command::new("cargo")
            .args(["metadata", "--format-version", "1"])
            .args(extra)
            .env("CARGO_TERM_COLOR", "never")
            .current_dir(cwd)
            .stdin(Stdio::null())
            .output()
            .context("couldn't run cargo")?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let err = err.trim();
            bail!("{}", err.strip_prefix("error: ").unwrap_or(err));
        }
        serde_json::from_slice(&out.stdout)
            .context("cargo metadata printed something that isn't JSON")
    };
    run(&[])
        .or_else(|full| run(&["--no-deps"]).map_err(|_| full))
        .with_context(|| {
            format!(
                "gmode runs in a game's Cargo project, and `cargo metadata` failed in {}",
                cwd.display()
            )
        })
}

/// A package's dependency, where cargo put it.
struct Dep<'a> {
    name: String,
    dir: PathBuf,
    /// Only a dev-dependency: not part of the game's build.
    dev_only: bool,
    /// The dependency's package, when the metadata has it.
    pkg: Option<&'a Value>,
}

/// `pkg`'s dependencies: from the resolve graph when the metadata has one, else the path dependencies it declares.
fn deps<'a>(meta: &'a Value, pkg: &Value) -> Vec<Dep<'a>> {
    let packages = meta["packages"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let by_id = |id: &str| packages.iter().find(|p| p["id"] == id);
    let node = meta["resolve"]["nodes"]
        .as_array()
        .and_then(|nodes| nodes.iter().find(|n| n["id"] == pkg["id"]));
    if let Some(node) = node {
        return node["deps"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| {
                let p = by_id(d["pkg"].as_str()?)?;
                let kinds = d["dep_kinds"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                Some(Dep {
                    name: str_of(&p["name"]),
                    dir: path_of(&p["manifest_path"])?.parent()?.to_path_buf(),
                    dev_only: !kinds.is_empty() && kinds.iter().all(|k| k["kind"] == "dev"),
                    pkg: Some(p),
                })
            })
            .collect();
    }
    pkg["dependencies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| {
            let dir = path_of(&d["path"])?;
            let pkg = packages
                .iter()
                .find(|p| path_of(&p["manifest_path"]).is_some_and(|m| m.parent() == Some(&dir)));
            Some(Dep {
                name: str_of(&d["name"]),
                dir,
                dev_only: d["kind"] == "dev",
                pkg,
            })
        })
        .collect()
}

fn bins(pkg: &Value) -> Vec<String> {
    pkg["targets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| {
            t["kind"]
                .as_array()
                .is_some_and(|k| k.iter().any(|k| k == "bin"))
        })
        .map(|t| str_of(&t["name"]))
        .collect()
}

/// The adapters `pkg` depends on directly (normal or build dependencies).
fn adapter_deps(meta: &Value, pkg: &Value) -> Vec<String> {
    deps(meta, pkg)
        .into_iter()
        .filter(|d| !d.dev_only && d.dir.join(PROMPT_FILE).is_file())
        .map(|d| d.name)
        .collect()
}

const HOW: &str = "Name it for this run with `gmode run -p <name>`, or for every run in the workspace's Cargo.toml:\n\n    [workspace.metadata.gmode]\n    package = \"<name>\"\n\nor give the game's own Cargo.toml a [package.metadata.gmode] table (an empty one will do).";

fn names(pkgs: &[&Value]) -> String {
    pkgs.iter()
        .map(|p| str_of(&p["name"]))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The game's package and why it's that one.
fn choose<'a>(
    meta: &Value,
    members: &[&'a Value],
    ws: &Config,
    requested: Option<&str>,
) -> Result<(&'a Value, String)> {
    if let Some(name) = requested {
        let candidates: Vec<&Value> = members
            .iter()
            .copied()
            .filter(|p| !bins(p).is_empty())
            .collect();
        return match members.iter().find(|p| p["name"] == name) {
            Some(p) if !bins(p).is_empty() => Ok((p, "named with -p".into())),
            Some(_) => bail!(
                "-p {name}: package `{name}` has no binary, so it isn't a game. Games here: {}",
                names(&candidates)
            ),
            None => bail!(
                "-p {name}: there's no package `{name}` in this workspace. Games here: {}",
                names(&candidates)
            ),
        };
    }
    if let Some(name) = &ws.package {
        let Some(p) = members.iter().find(|p| p["name"] == name.as_str()) else {
            bail!(
                "[workspace.metadata.gmode] says the game is package `{name}`, which isn't a member of this workspace \
                 (members: {})",
                names(members)
            );
        };
        return Ok((p, "named in [workspace.metadata.gmode]".into()));
    }
    let marked: Vec<&Value> = members
        .iter()
        .copied()
        .filter(|p| p["metadata"]["gmode"].is_object())
        .collect();
    match marked[..] {
        [p] => return Ok((p, "it has a [package.metadata.gmode] table".into())),
        [_, _, ..] => bail!(
            "several packages have a [package.metadata.gmode] table ({}), so gmode can't tell which is the game. \
             Name it for this run with `gmode run -p <name>`, or for every run in the workspace's Cargo.toml:\n\n    \
             [workspace.metadata.gmode]\n    package = \"<name>\"\n\nor keep the table in the game's only.",
            names(&marked)
        ),
        [] => {}
    }
    let with_bins: Vec<&Value> = members
        .iter()
        .copied()
        .filter(|p| !bins(p).is_empty())
        .collect();
    let with_adapter: Vec<(&Value, Vec<String>)> = with_bins
        .iter()
        .map(|p| (*p, adapter_deps(meta, p)))
        .filter(|(_, a)| !a.is_empty())
        .collect();
    match &with_adapter[..] {
        [(p, adapters)] => {
            return Ok((p, format!("it depends on {}", adapters.join(" and "))));
        }
        [_, _, ..] => {
            let pkgs: Vec<&Value> = with_adapter.iter().map(|(p, _)| *p).collect();
            bail!(
                "several binary packages depend on a gmode adapter ({}), so gmode can't tell which is the game. {HOW}",
                names(&pkgs)
            );
        }
        [] => {}
    }
    match with_bins[..] {
        [p] => Ok((p, "it's the only binary package".into())),
        [] => bail!(
            "there's no binary package here (members: {}), so there's no game to run. gmode runs in the Cargo \
             project of a game: a package with a binary, usually depending on a gmode adapter such as gmode-raylib.",
            names(members)
        ),
        _ => bail!(
            "several binary packages here ({}) and none depends on a gmode adapter, so gmode can't tell which is \
             the game. {HOW}",
            names(&with_bins)
        ),
    }
}

fn choose_bin(pkg: &Value, config: &Config) -> Result<String> {
    let name = str_of(&pkg["name"]);
    let bins = bins(pkg);
    if let Some(b) = &config.bin {
        if bins.contains(b) {
            return Ok(b.clone());
        }
        bail!(
            "the gmode metadata says the game's binary is `{b}`, but package `{name}` has {}",
            if bins.is_empty() {
                "none".to_string()
            } else {
                bins.join(", ")
            }
        );
    }
    match &bins[..] {
        [b] => Ok(b.clone()),
        [] => bail!("package `{name}` has no binary, so there's no game to run"),
        _ if bins.contains(&name) => Ok(name),
        _ => bail!(
            "package `{name}` has several binaries ({}); say which is the game in its Cargo.toml:\n\n    \
             [package.metadata.gmode]\n    bin = \"<name>\"",
            bins.join(", ")
        ),
    }
}

fn str_of(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn path_of(v: &Value) -> Option<PathBuf> {
    v.as_str().filter(|s| !s.is_empty()).map(PathBuf::from)
}

/// `path` relative to `root` with `/` separators ("" for the root itself); None outside it.
pub fn rel(root: &Path, path: &Path) -> Option<String> {
    let r = path.strip_prefix(root).ok()?;
    Some(
        r.components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch directory with `files` written in it (canonical, as cargo reports paths).
    fn scratch(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "gmode-project-{name}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        for (rel, text) in files {
            let p = dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        dir
    }

    fn package(name: &str, extra: &str) -> String {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{extra}")
    }

    /// An adapter crate outside any workspace, like gmode-raylib is to a game.
    fn adapter(name: &str) -> PathBuf {
        scratch(
            name,
            &[
                ("Cargo.toml", &package(name, "")),
                ("src/lib.rs", ""),
                (PROMPT_FILE, "The game draws with Testlib.\n"),
            ],
        )
    }

    #[test]
    fn a_single_package_is_the_game() {
        let root = scratch(
            "single",
            &[
                ("Cargo.toml", &package("solo", "")),
                ("src/main.rs", "fn main() {}\n"),
            ],
        );
        let p = Project::discover(&root).unwrap();
        assert_eq!(
            (p.package.as_str(), p.bin.as_str(), p.version.as_deref()),
            ("solo", "solo", Some("0.1.0"))
        );
        assert_eq!(p.root, root);
        assert_eq!(p.target_dir, root.join("target"));
        assert_eq!(p.bin_path(), root.join("target/debug/solo"));
        assert_eq!(p.manifest, root.join("Cargo.toml"));
        assert_eq!(p.sources, std::slice::from_ref(&root));
        assert_eq!(p.place(), "the workspace root");
        assert_eq!(p.chosen, "it's the only binary package");
        assert!(p.adapters.is_empty());
        assert_eq!(
            p.build_args(),
            [
                "build",
                "-p",
                "solo",
                "--bin",
                "solo",
                "--message-format=short"
            ]
        );
        // a directory inside it finds the same project
        let inner = root.join("src");
        assert_eq!(Project::discover(&inner).unwrap().root, root);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_game_is_the_binary_that_depends_on_an_adapter() {
        let ad = adapter("gmode-testlib");
        let dep = format!(
            "[dependencies]\ngmode-testlib = {{ path = \"{}\" }}\nshared = {{ path = \"../shared\" }}\n",
            ad.display()
        );
        let root = scratch(
            "adapter",
            &[
                (
                    "Cargo.toml",
                    "[workspace]\nresolver = \"2\"\nmembers = [\"crates/*\"]\n",
                ),
                ("crates/game/Cargo.toml", &package("game", &dep)),
                ("crates/game/src/main.rs", "fn main() {}\n"),
                (
                    "crates/shared/Cargo.toml",
                    &package(
                        "shared",
                        "[dependencies]\nutil = { path = \"../util\" }\n[dev-dependencies]\ntesty = { path = \"../testy\" }\n",
                    ),
                ),
                ("crates/shared/src/lib.rs", ""),
                ("crates/util/Cargo.toml", &package("util", "")),
                ("crates/util/src/lib.rs", ""),
                ("crates/testy/Cargo.toml", &package("testy", "")),
                ("crates/testy/src/lib.rs", ""),
                // another binary that doesn't depend on the adapter
                ("crates/tool/Cargo.toml", &package("tool", "")),
                ("crates/tool/src/main.rs", "fn main() {}\n"),
            ],
        );
        let p = Project::discover(&root).unwrap();
        assert_eq!((p.package.as_str(), p.bin.as_str()), ("game", "game"));
        assert_eq!(p.chosen, "it depends on gmode-testlib");
        assert_eq!(p.place(), "crates/game");
        // its own crate and its path dependencies inside the root (transitively, but not dev ones); not the adapter
        let mut rels: Vec<String> = p.sources.iter().map(|s| p.rel(s).unwrap()).collect();
        rels.sort();
        assert_eq!(rels, ["crates/game", "crates/shared", "crates/util"]);
        assert_eq!(
            p.adapters,
            [Adapter {
                name: "gmode-testlib".into(),
                prompt: "The game draws with Testlib.".into()
            }]
        );
        // the adapter is outside the root and in no workspace: Claude gets its own directory
        assert_eq!(
            p.outside,
            [Outside {
                dir: ad.clone(),
                packages: vec!["gmode-testlib".into()]
            }]
        );
        assert_eq!(p.add_dirs(), std::slice::from_ref(&ad));
        assert_eq!(
            p.gmode_source(),
            None,
            "no gmode-client: not gmode's source"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&ad);
    }

    /// A checkout like gmode's: a workspace with the supervisor, the client and an adapter (which reaches the
    /// protocol through the client); another workspace with a library the game uses; a registry-free game in a
    /// third directory depending on both by path.
    #[test]
    fn path_dependencies_outside_the_root_are_grouped_by_workspace() {
        let lib = |name: &str, deps: &str| package(name, &format!("[dependencies]\n{deps}"));
        let gmode = scratch(
            "outside-gmode",
            &[
                (
                    "Cargo.toml",
                    "[workspace]\nresolver = \"2\"\nmembers = [\"crates/*\"]\n\n[workspace.package]\nversion = \"0.1.0\"\n",
                ),
                (
                    "crates/gmode-console/Cargo.toml",
                    &package("gmode-console", ""),
                ),
                ("crates/gmode-console/src/main.rs", "fn main() {}\n"),
                (
                    "crates/gmode-protocol/Cargo.toml",
                    &package("gmode-protocol", ""),
                ),
                ("crates/gmode-protocol/src/lib.rs", ""),
                (
                    "crates/gmode-client/Cargo.toml",
                    &lib(
                        "gmode-client",
                        "gmode-protocol = { path = \"../gmode-protocol\" }\n",
                    ),
                ),
                ("crates/gmode-client/src/lib.rs", ""),
                ("crates/gmode-fake/src/lib.rs", ""),
                (
                    "crates/gmode-fake/gmode-prompt.md",
                    "The game draws with Fake.\n",
                ),
                // the adapter's test-only dependency isn't part of the game's build
                (
                    "crates/gmode-fake/Cargo.toml",
                    &format!(
                        "{}\n[dev-dependencies]\nhelper = {{ path = \"../helper\" }}\n",
                        lib(
                            "gmode-fake",
                            "gmode-client = { path = \"../gmode-client\" }\n"
                        )
                    ),
                ),
                ("crates/helper/Cargo.toml", &package("helper", "")),
                ("crates/helper/src/lib.rs", ""),
            ],
        );
        let shared = scratch(
            "outside-shared",
            &[
                ("Cargo.toml", "[workspace]\nmembers = [\"util\"]\n"),
                ("util/Cargo.toml", &package("util", "")),
                ("util/src/lib.rs", ""),
            ],
        );
        let game = scratch(
            "outside-game",
            &[
                (
                    "Cargo.toml",
                    &lib(
                        "game",
                        &format!(
                            "gmode-fake = {{ path = \"{}\" }}\nutil = {{ path = \"{}\" }}\n",
                            gmode.join("crates/gmode-fake").display(),
                            shared.join("util").display()
                        ),
                    ),
                ),
                ("src/main.rs", "fn main() {}\n"),
            ],
        );
        let p = Project::discover(&game).unwrap();
        let mut want = vec![
            Outside {
                dir: gmode.clone(),
                packages: ["gmode-client", "gmode-fake", "gmode-protocol"]
                    .map(String::from)
                    .into(),
            },
            Outside {
                dir: shared.clone(),
                packages: vec!["util".into()],
            },
        ];
        want.sort_by(|a, b| a.dir.cmp(&b.dir));
        assert_eq!(p.outside, want);
        assert_eq!(p.gmode_source(), Some((gmode.clone(), false)));
        // the version hash stays the game's own: crates outside the root aren't its sources
        assert_eq!(p.sources, std::slice::from_ref(&game));
        assert_eq!(workspace_root(&gmode.join("crates/gmode-fake")), gmode);
        assert_eq!(workspace_root(&game), game);

        // gmode's own workspace with a demo: everything is inside, and the source is the root
        let demo = gmode.join("crates/demo");
        std::fs::create_dir_all(demo.join("src")).unwrap();
        std::fs::write(
            demo.join("Cargo.toml"),
            lib("demo", "gmode-fake = { path = \"../gmode-fake\" }\n"),
        )
        .unwrap();
        std::fs::write(demo.join("src/main.rs"), "fn main() {}\n").unwrap();
        let p = Project::discover(&gmode).unwrap();
        assert_eq!(
            p.package, "demo",
            "the one binary that depends on an adapter"
        );
        assert!(p.outside.is_empty(), "{:?}", p.outside);
        assert_eq!(p.gmode_source(), Some((gmode.clone(), true)));
        for d in [&gmode, &shared, &game] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    #[test]
    fn a_version_inherited_from_the_workspace_lives_in_the_root() {
        assert!(inherits_version(
            "[package]\nname = \"a\"\nversion.workspace = true\n"
        ));
        assert!(inherits_version(
            "[package]\nversion = { workspace = true } # shared\n"
        ));
        assert!(!inherits_version(
            "[package]\nversion = \"0.1.0\"\n[dependencies]\nversion.workspace = true\n"
        ));
        let member = |name: &str, version: &str| {
            format!("[package]\nname = \"{name}\"\n{version}\nedition = \"2021\"\n")
        };
        let root = scratch(
            "inherited",
            &[
                (
                    "Cargo.toml",
                    "[workspace]\nresolver = \"2\"\nmembers = [\"game\", \"lib\", \"tool\"]\n\n[workspace.package]\nversion = \"0.3.1\"\n",
                ),
                (
                    "game/Cargo.toml",
                    &format!(
                        "{}[package.metadata.gmode]\n",
                        member("game", "version.workspace = true")
                    ),
                ),
                ("game/src/main.rs", "fn main() {}\n"),
                ("lib/Cargo.toml", &member("lib", "version.workspace = true")),
                ("lib/src/lib.rs", ""),
                ("tool/Cargo.toml", &member("tool", "version = \"2.0.0\"")),
                ("tool/src/main.rs", "fn main() {}\n"),
            ],
        );
        let p = Project::discover(&root).unwrap();
        assert_eq!(p.version.as_deref(), Some("0.3.1"));
        assert_eq!(
            p.version_home,
            VersionHome {
                manifest: root.join("Cargo.toml"),
                table: WORKSPACE_PACKAGE.into(),
                packages: vec!["game".into(), "lib".into()],
            }
        );
        assert!(p.version_home.inherited());
        // a version of its own lives in its manifest
        std::fs::write(
            root.join("game/Cargo.toml"),
            format!(
                "{}[package.metadata.gmode]\n",
                member("game", "version = \"1.0.0\"")
            ),
        )
        .unwrap();
        let p = Project::discover(&root).unwrap();
        assert_eq!(
            p.version_home,
            VersionHome {
                manifest: root.join("game/Cargo.toml"),
                table: "package".into(),
                packages: vec!["game".into()],
            }
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn several_candidates_are_an_error_until_one_is_named() {
        let ad = adapter("gmode-testlib2");
        let dep = format!(
            "[dependencies]\ngmode-testlib2 = {{ path = \"{}\" }}\n",
            ad.display()
        );
        let ws = "[workspace]\nresolver = \"2\"\nmembers = [\"a\", \"b\"]\n";
        let root = scratch(
            "ambiguous",
            &[
                ("Cargo.toml", ws),
                ("a/Cargo.toml", &package("a", &dep)),
                ("a/src/main.rs", "fn main() {}\n"),
                ("b/Cargo.toml", &package("b", &dep)),
                ("b/src/main.rs", "fn main() {}\n"),
            ],
        );
        let err = format!("{:#}", Project::discover(&root).unwrap_err());
        assert!(
            err.contains("several binary packages depend on a gmode adapter (a, b)")
                && err.contains("[workspace.metadata.gmode]\n    package = \"<name>\""),
            "{err}"
        );

        // named by the workspace, with overrides from both tables (the package's win)
        std::fs::write(
            root.join("Cargo.toml"),
            format!(
                "{ws}\n[workspace.metadata.gmode]\npackage = \"b\"\nmodel = \"opus\"\nprompt = \"from the workspace\"\nwatch = [\"assets\"]\n"
            ),
        )
        .unwrap();
        std::fs::write(
            root.join("b/Cargo.toml"),
            package(
                "b",
                &format!("[[bin]]\nname = \"b\"\npath = \"src/main.rs\"\n[[bin]]\nname = \"editor\"\npath = \"src/main.rs\"\n\n{dep}\n[package.metadata.gmode]\nbin = \"editor\"\nfeatures = [\"x\", \"y\"]\nprompt = \"from b\"\n"),
            ),
        )
        .unwrap();
        let p = Project::discover(&root).unwrap();
        assert_eq!((p.package.as_str(), p.bin.as_str()), ("b", "editor"));
        assert_eq!(p.chosen, "named in [workspace.metadata.gmode]");
        assert_eq!(p.config.model.as_deref(), Some("opus"));
        assert_eq!(p.config.prompt.as_deref(), Some("from b"));
        assert!(p.sources.contains(&root.join("assets")));
        assert_eq!(
            p.build_args(),
            [
                "build",
                "-p",
                "b",
                "--bin",
                "editor",
                "--features",
                "x,y",
                "--message-format=short"
            ]
        );

        // a typo in the table is an error that says where
        std::fs::write(
            root.join("Cargo.toml"),
            format!("{ws}\n[workspace.metadata.gmode]\npakage = \"b\"\n"),
        )
        .unwrap();
        let err = format!("{:#}", Project::discover(&root).unwrap_err());
        assert!(
            err.contains("[workspace.metadata.gmode]") && err.contains("pakage"),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&ad);
    }

    #[test]
    fn a_marked_package_and_the_fallbacks() {
        let ws = "[workspace]\nresolver = \"2\"\nmembers = [\"a\", \"b\"]\n";
        let root = scratch(
            "marked",
            &[
                ("Cargo.toml", ws),
                ("a/Cargo.toml", &package("a", "")),
                ("a/src/main.rs", "fn main() {}\n"),
                ("b/Cargo.toml", &package("b", "")),
                ("b/src/main.rs", "fn main() {}\n"),
            ],
        );
        // two binaries, no adapter: an error
        let err = format!("{:#}", Project::discover(&root).unwrap_err());
        assert!(
            err.contains("several binary packages here (a, b) and none depends on a gmode adapter"),
            "{err}"
        );
        // an empty [package.metadata.gmode] marks the game
        std::fs::write(
            root.join("a/Cargo.toml"),
            package("a", "[package.metadata.gmode]\n"),
        )
        .unwrap();
        let p = Project::discover(&root).unwrap();
        assert_eq!(
            (p.package.as_str(), p.chosen.as_str()),
            ("a", "it has a [package.metadata.gmode] table")
        );
        // a library only: no game
        std::fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"lib\"]\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("lib/src")).unwrap();
        std::fs::write(root.join("lib/Cargo.toml"), package("lib", "")).unwrap();
        std::fs::write(root.join("lib/src/lib.rs"), "").unwrap();
        let err = format!("{:#}", Project::discover(&root).unwrap_err());
        assert!(err.contains("there's no binary package here"), "{err}");
        // not a Cargo project at all
        let bare = scratch("bare", &[]);
        let err = format!("{:#}", Project::discover(&bare).unwrap_err());
        assert!(
            err.contains("gmode runs in a game's Cargo project") && err.contains("Cargo.toml"),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&bare);
    }

    /// A workspace of two games with a gmode table each, and a library.
    fn two_games(name: &str) -> PathBuf {
        let ws = "[workspace]\nresolver = \"2\"\nmembers = [\"a\", \"b\", \"lib\"]\n";
        scratch(
            name,
            &[
                ("Cargo.toml", ws),
                (
                    "a/Cargo.toml",
                    &package("a", "[package.metadata.gmode]\nprompt = \"game a\"\n"),
                ),
                ("a/src/main.rs", "fn main() {}\n"),
                (
                    "b/Cargo.toml",
                    &package("b", "[package.metadata.gmode]\nprompt = \"game b\"\n"),
                ),
                ("b/src/main.rs", "fn main() {}\n"),
                ("lib/Cargo.toml", &package("lib", "")),
                ("lib/src/lib.rs", ""),
            ],
        )
    }

    #[test]
    fn several_marked_games_are_ambiguous_and_the_error_says_how_to_pick() {
        let root = two_games("two-marked");
        let err = format!("{:#}", Project::discover(&root).unwrap_err());
        assert!(
            err.contains("several packages have a [package.metadata.gmode] table (a, b)")
                && err.contains("gmode run -p <name>")
                && err.contains("[workspace.metadata.gmode]\n    package = \"<name>\""),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dash_p_picks_the_game_over_every_rule() {
        let root = two_games("dash-p");
        let p = Project::discover_package(&root, Some("b")).unwrap();
        assert_eq!((p.package.as_str(), p.bin.as_str()), ("b", "b"));
        assert_eq!(p.chosen, "named with -p");
        assert_eq!(p.config.prompt.as_deref(), Some("game b"));
        assert_eq!(
            p.build_args(),
            ["build", "-p", "b", "--bin", "b", "--message-format=short"]
        );

        // above the workspace setting too
        let ws = "[workspace]\nresolver = \"2\"\nmembers = [\"a\", \"b\", \"lib\"]\n";
        std::fs::write(
            root.join("Cargo.toml"),
            format!("{ws}\n[workspace.metadata.gmode]\npackage = \"a\"\n"),
        )
        .unwrap();
        assert_eq!(Project::discover(&root).unwrap().package, "a");
        let p = Project::discover_package(&root, Some("b")).unwrap();
        assert_eq!(
            (p.package.as_str(), p.chosen.as_str()),
            ("b", "named with -p")
        );

        // an unknown package and a library are errors that list the games
        for (name, says) in [
            ("nope", "there's no package `nope`"),
            ("lib", "package `lib` has no binary"),
        ] {
            let err = format!(
                "{:#}",
                Project::discover_package(&root, Some(name)).unwrap_err()
            );
            assert!(
                err.contains(says) && err.contains("Games here: a, b"),
                "{err}"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
