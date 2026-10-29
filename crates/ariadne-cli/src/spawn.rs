use std::io;
use std::process::{Command, Stdio};

use camino::Utf8Path;

pub fn spawn_daemon(state_dir: &Utf8Path) -> io::Result<()> {
    std::fs::create_dir_all(state_dir)?;
    let exe = std::env::current_exe()?;
    let log = std::fs::File::create(state_dir.join("daemon.log"))?;
    let log_err = log.try_clone()?;

    let mut cmd = Command::new(exe);
    cmd.arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err));

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x00000008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    cmd.spawn()?;
    Ok(())
}
