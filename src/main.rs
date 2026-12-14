mod bash;
mod blame;
mod cli;
mod comments;
mod editrange;
mod git;
mod hook;
mod lsp;
mod pins;
mod query;
mod review;
mod session;
mod store;
mod transcript;
mod util;

use clap::{Parser, Subcommand};
use std::io::{Read, Write};

#[derive(Parser)]
#[command(name = "botblame", version, about = "Line-level blame and steering for AI coding agents")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create .git/botblame/ and install Claude Code hooks
    Init {
        #[arg(long)]
        yes: bool,
    },
    /// Called by Claude Code (user-prompt, pre-tool, post-tool, stop)
    Hook { event: String },
    /// Like `git blame`, with an owner column
    Blame { path: String },
    /// Chain, sessions, queue, pins, unaccepted agent lines
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Owner of each line: agent (session, turn), human, old or uncommitted
    Who {
        /// path or path:start-end
        target: String,
        #[arg(long)]
        json: bool,
    },
    /// The prompt, reply and thread behind a line
    Why {
        /// path:line
        target: String,
        #[arg(long)]
        json: bool,
    },
    /// Diff of the human's changes since the session's previous turn
    SinceLastTurn {
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Pin lines or a file so the agent can't edit them
    Pin {
        /// path, path:line or path:start-end
        target: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Remove a pin by id, or by path[:range]
    Unpin { target: String },
    /// Deny all agent edits until `resume`
    Pause { reason: Option<String> },
    /// Allow agent edits again
    Resume,
    /// Answer a feedback item (used by the agent)
    Reply { id: String, text: String },
    /// Run the language server on stdio
    Lsp,
    /// Delete refs/botblame/* and .git/botblame/
    Clean {
        #[arg(long)]
        yes: bool,
    },
}

fn main() {
    let cli = Cli::parse();
    // Hooks must never fail: swallow every error and panic, always exit 0.
    if let Cmd::Hook { event } = &cli.cmd {
        let mut buf = Vec::new();
        let _ = std::io::stdin().read_to_end(&mut buf);
        let event = event.clone();
        let out = std::panic::catch_unwind(move || {
            hook::parse_event(&event).ok().and_then(|e| hook::run(e, &buf))
        });
        if let Ok(Some(text)) = out {
            let _ = writeln!(std::io::stdout(), "{text}");
        }
        return;
    }
    if let Err(e) = run(cli) {
        eprintln!("botblame: {e:#}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> anyhow::Result<()> {
    match cli.cmd {
        Cmd::Init { yes } => cli::init(&cli::open_store()?, yes),
        Cmd::Hook { .. } => unreachable!(),
        Cmd::Blame { path } => cli::blame_cmd(&cli::open_store()?, &path),
        Cmd::Status { json } => cli::status(&cli::open_store()?, json),
        Cmd::Who { target, json } => cli::who(&cli::open_store()?, &target, json),
        Cmd::Why { target, json } => cli::why(&cli::open_store()?, &target, json),
        Cmd::SinceLastTurn { session, json } => cli::since_last_turn(&cli::open_store()?, session.as_deref(), json),
        Cmd::Pin { target, reason } => cli::pin(&cli::open_store()?, &target, reason.as_deref()),
        Cmd::Unpin { target } => cli::unpin(&cli::open_store()?, &target),
        Cmd::Pause { reason } => cli::pause(&cli::open_store()?, reason.as_deref()),
        Cmd::Resume => cli::resume(&cli::open_store()?),
        Cmd::Reply { id, text } => cli::reply(&cli::open_store()?, &id, &text),
        Cmd::Lsp => lsp::run(),
        Cmd::Clean { yes } => cli::clean(&cli::open_store()?, yes),
    }
}
