use ariadne_downloads::types::DownloadId;
use ariadne_games::location::VendorId;
use serde::{Deserialize, Serialize};
use url::Url;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Command {
    Ping,
    Shutdown,
    Undo,
    Redo,

    Reconcile,
    NexusLogin,
    RegisterNxm,
    UnregisterNxm,
    DiagNxm,
    LoadGameCatalog,
    DetectGames,
    AddInstance { name: String, vendor: VendorId },
    SelectInstance { name: String },
    Download { source: String }, // modlist Enable, Disable, Reorder, AssignGroup,
                                 // job-spawning ResolveNxm, InstallArchive, ...
                                 // deployment  Deploy, PreviewDeployment, SetMountActive, ...
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Outcome {
    Pong,
    Accepted,
    Undone,
    NothingToUndo,
    Redone,
    NothingToRedo,
    Failed(String),
    LoginPending(Url),
    Report(String),
    DownloadAccepted(DownloadId),
}
