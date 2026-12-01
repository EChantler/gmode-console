//! gmode: supervises a Rust game and the Claude Code agent that edits it while it runs. `gmode` (or `gmode run`)
//! starts the supervisor in the game's Cargo project; `gmode restart`, `gmode log` and `gmode screenshot` are the
//! commands Claude runs to rebuild the running game, read its output and see it, and `gmode upgrade` rebuilds gmode
//! itself and switches the running supervisor to the new build.

mod autocompact;
mod beads;
mod changelog;
mod claude;
mod cli;
mod context;
mod host;
mod new;
mod project;
mod prompt;
mod spend;
mod upgrade;
mod usage;
mod version;

use clap::{Parser, Subcommand};
use gmode_protocol::CliRequest;

#[derive(Parser)]
#[command(name = "gmode", version, about, args_conflicts_with_subcommands = true)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
    #[command(flatten)]
    run: host::RunArgs,
}

#[derive(Subcommand)]
enum Cmd {
    /// Supervise the game and Claude from the game's Cargo project (the default).
    Run(host::RunArgs),
    /// Rebuild the game and restart it with its state. On a build failure the old game keeps running and the
    /// compiler errors are printed (exit status 1).
    Restart {
        /// What changed, in a line: it goes in the console's changelog with the new version.
        #[arg(short, long)]
        message: Option<String>,
    },
    /// Print the tail of the game's stdout and stderr, panics included.
    Log {
        #[arg(long, default_value_t = gmode_protocol::default_log_lines())]
        lines: usize,
    },
    /// Save a PNG of the running game and print its absolute path.
    Screenshot,
    /// Create a new game folder from one of gmode's sample games, ready to run with `gmode` from there.
    New(new::NewArgs),
    /// Send Claude a prompt as if it was typed in the game's console.
    Prompt {
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
    },
    /// Build gmode from its source and switch the running gmode to the new build when Claude's turn ends (at once
    /// when no turn is running), keeping the game and the conversation. On a build failure the running gmode carries
    /// on and the compiler errors are printed (exit status 1).
    Upgrade,
    /// Print the claude command line gmode would run here, without running anything but `cargo metadata`.
    #[command(hide = true)]
    ClaudeCommand(host::RunArgs),
    /// Check that this gmode can take over from the running one's handover file (asked before an upgrade's switch).
    #[command(hide = true)]
    CheckHandover { file: std::path::PathBuf },
}

fn main() {
    // before any thread: a gmode taking over from another learns it here, and no child inherits it
    let taken = upgrade::take_env();
    let cli = Cli::parse();
    let request = match cli.cmd {
        None => return finish(host::run(cli.run, taken)),
        Some(Cmd::Run(args)) => return finish(host::run(args, taken)),
        Some(Cmd::CheckHandover { file }) => match upgrade::check(&file) {
            Ok(text) => {
                println!("{text}");
                return;
            }
            Err(e) => {
                eprintln!("gmode: {e}");
                std::process::exit(1);
            }
        },
        Some(Cmd::New(args)) => {
            return finish(new::command(&args).and_then(|run_in| match run_in {
                None => Ok(()),
                // the normal run path, as a bare `gmode` in the new folder
                Some(dir) => {
                    std::env::set_current_dir(&dir)?;
                    let bare = Cli::try_parse_from(["gmode"])?;
                    host::run(bare.run, taken)
                }
            }));
        }
        Some(Cmd::Upgrade) => CliRequest::Upgrade,
        Some(Cmd::ClaudeCommand(args)) => {
            return finish(
                std::env::current_dir()
                    .map_err(anyhow::Error::from)
                    .and_then(|cwd| host::claude_command(&args, &cwd))
                    .map(|text| println!("{text}")),
            );
        }
        Some(Cmd::Restart { message }) => CliRequest::Restart { message },
        Some(Cmd::Log { lines }) => CliRequest::Log { lines },
        Some(Cmd::Screenshot) => CliRequest::Screenshot,
        Some(Cmd::Prompt { text }) => CliRequest::Prompt {
            text: text.join(" "),
        },
    };
    match cli::run(request) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("gmode: {e:#}");
            std::process::exit(2);
        }
    }
}

fn finish(result: anyhow::Result<()>) {
    if let Err(e) = result {
        eprintln!("gmode: {e:#}");
        std::process::exit(1);
    }
}
