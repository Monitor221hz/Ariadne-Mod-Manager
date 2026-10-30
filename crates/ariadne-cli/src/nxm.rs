use ariadne_core::{Client, Command, Outcome};
use camino::Utf8Path;

use crate::spawn;

pub async fn nxm_report(
    scope: &str,
    state_dir: &Utf8Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::new(scope);

    let outcome = client
        .execute_or_spawn(Command::DiagNxm, || spawn::spawn_daemon(state_dir))
        .await?;
    let Outcome::Report(content) = outcome else {
        return Err("unexpected outcome".into());
    };
    println!("{content}");
    Ok(())
}
