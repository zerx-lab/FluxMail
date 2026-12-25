//! FluxMail as an MCP server: AI agents read, search and send the mail of the
//! accounts set up here.
//!
//! It hosts the same engine as the app and shares nothing with it at run
//! time: its accounts, database and keychain entries are its own.

mod accounts;
mod daemon;
mod ipc;
mod page;
mod server;
#[cfg(test)]
mod tests;

use std::{
    error::Error,
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
    sync::Arc,
};

use clap::{Args, Parser, Subcommand};
use rmcp::{ServiceExt, transport::stdio};

use ipc::Client;
use server::{MailServer, Options};

/// Mail for AI agents, over the Model Context Protocol.
#[derive(Parser)]
#[command(name = "fluxmail-mcp", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Serve MCP on standard input and output; the MCP host starts this
    Serve(Serve),
    /// Set up the accounts the server may use
    #[command(subcommand)]
    Account(accounts::Command),
    /// Hold the mail engine for every session (started when needed)
    #[command(hide = true)]
    Daemon,
}

#[derive(Args)]
struct Serve {
    /// Offer no tool that sends mail, changes the outbox or removes accounts
    #[arg(long)]
    read_only: bool,
    /// The one directory attachments are sent from and saved to; without it
    /// no local file is read or written
    #[arg(long, value_name = "DIR")]
    files_dir: Option<PathBuf>,
}

fn main() -> ExitCode {
    // Standard output carries the protocol; logs go to standard error.
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    match run(Cli::parse().command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            if writeln!(io::stderr(), "error: {error}").is_err() {
                log::error!("{error}");
            }
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<(), Box<dyn Error>> {
    let dir = dirs::data_local_dir()
        .ok_or("this user has no data directory")?
        .join("fluxmail-mcp");
    match command {
        Command::Daemon => Ok(daemon::run(&dir)?),
        Command::Account(command) => {
            accounts::run(&Client::new(dir), command, &mut accounts::Terminal)
        }
        Command::Serve(options) => {
            let files = options
                .files_dir
                .map(|dir| {
                    dir.canonicalize()
                        .map_err(|error| format!("cannot use {}: {error}", dir.display()))
                })
                .transpose()?;
            let server = MailServer::new(
                Client::new(dir),
                Options {
                    files,
                    read_only: options.read_only,
                    browse: Arc::new(accounts::open_browser),
                    patience: server::SETUP_PATIENCE,
                    unheard: server::UNHEARD,
                },
            );
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(async {
                    server.serve(stdio()).await?.waiting().await?;
                    Ok(())
                })
        }
    }
}
