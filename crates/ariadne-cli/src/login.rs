use ariadne_core::{Client, Command, Event, Outcome, event::AccountEvent};
use camino::Utf8Path;

use crate::spawn;

pub async fn nexus_login(
    scope: &str,
    state_dir: &Utf8Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::new(scope);

    let outcome = client
        .execute_or_spawn(Command::NexusLogin, || spawn::spawn_daemon(state_dir))
        .await?;

    let Outcome::LoginPending(url) = outcome else {
        return Err("unexpected outcome".into());
    };

    println!("open this link in your browser to log in:\n{url}");

    let (_snapshot, mut events) = client.subscribe().await?;
    loop {
        match events.recv().await? {
            Event::Account(AccountEvent::NexusAuth(account)) => {
                println!("logged in as {}", account.name);
                return Ok(());
            }
            Event::Account(AccountEvent::FailedAuth(reason)) => {
                eprintln!("login failed: {reason}");
                std::process::exit(1);
            }
            _ => {}
        }
    }
}
