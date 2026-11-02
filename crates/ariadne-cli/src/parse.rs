use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(version, about, long_about = None)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand)]
pub enum Commands {
    Daemon,
    Nexus {
        #[command(subcommand)]
        command: NexusCommands,
    },

    Ping,
    Download {
        #[arg(long)]
        nxm: bool,

        #[arg(long)]
        modl: bool,

        resource: String,
    },
    Shutdown,
    Undo,
    Redo,
    Reconcile,
}

#[derive(Subcommand)]
pub enum GameCommands {}

#[derive(Subcommand)]
pub enum InstanceCommands {
    New { name: String },
}

#[derive(Subcommand)]
pub enum NexusCommands {
    Login {
        #[arg(short, long)]
        handle: bool,
    },
    Handle,
    Unhandle, // Account,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_daemon() {
        let cli = Cli::try_parse_from(["ariadne", "daemon"]).unwrap();
        assert!(matches!(cli.command, Commands::Daemon));
    }

    #[test]
    fn parses_ping() {
        let cli = Cli::try_parse_from(["ariadne", "ping"]).unwrap();
        assert!(matches!(cli.command, Commands::Ping));
    }

    #[test]
    fn rejects_unknown_subcommand() {
        assert!(Cli::try_parse_from(["ariadne", "explode"]).is_err());
    }
}
