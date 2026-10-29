use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Command {
    Ping,
    Shutdown,
    Undo,
    Redo,

    Reconcile,
    // modlist Enable, Disable, Reorder, AssignGroup,
    // job-spawning ResolveNxm, InstallArchive, ...
    // deployment  Deploy, PreviewDeployment, SetMountActive, ...
}
