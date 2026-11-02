mod login;
pub mod nxm;
mod parse;
mod spawn;

use ariadne_core::{Client, Command, default_scope, default_state_dir};
use clap::Parser;
use parse::{Cli, Commands};
use tokio::runtime::Handle;

use crate::{
    nxm::nxm_report,
    parse::NexusCommands::{self},
};

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let scope = default_scope();
    let state_dir = default_state_dir()?;
    // to-do: console + dialoguer + indicatif
    match cli.command {
        Commands::Daemon => {
            ariadne_core::server::serve(&Handle::current(), &scope, &state_dir).await?;
        }
        Commands::Ping => run(Command::Ping, &scope, &state_dir).await?,
        Commands::Shutdown => shutdown(&scope).await,
        Commands::Undo => run(Command::Undo, &scope, &state_dir).await?,
        Commands::Redo => run(Command::Redo, &scope, &state_dir).await?,
        Commands::Reconcile => run(Command::Reconcile, &scope, &state_dir).await?,
        Commands::Nexus {
            command: nexus_command,
        } => match nexus_command {
            NexusCommands::Login { handle } => {
                login::nexus_login(&scope, &state_dir).await?;
                if handle {
                    run(Command::RegisterNxm, &scope, &state_dir).await?
                }
            }
            NexusCommands::Handle => {
                run(Command::RegisterNxm, &scope, &state_dir).await?;
                nxm_report(&scope, &state_dir).await?
            }
            NexusCommands::Unhandle => {
                run(Command::UnregisterNxm, &scope, &state_dir).await?;
                nxm_report(&scope, &state_dir).await?
            }
        },
        Commands::Download {
            resource,
            nxm,
            modl,
        } => {}
    }
    Ok(())
}

async fn shutdown(scope: &str) {
    let client = Client::new(scope);
    match client.execute(Command::Shutdown).await {
        Ok(o) => {
            println!("{o:?}");
        }
        Err(_) => {}
    }
}
async fn run(
    command: Command,
    scope: &str,
    state_dir: &camino::Utf8Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::new(scope);
    let receipt = client
        .execute_or_spawn(command, || spawn::spawn_daemon(state_dir))
        .await?;
    println!("{receipt:?}");
    Ok(())
}
