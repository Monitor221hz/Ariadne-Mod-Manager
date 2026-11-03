use ariadne_games::location::InstalledGame;
use ariadne_nexus::account::NexusAccount;
use serde::{Deserialize, Serialize};

use crate::manager::login::NexusLoginState;

pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Event {
    // remember that subscribers rebind on snapshots!
    Snapshot(Snapshot),
    ModList(ModListEvent),
    Downloads(DownloadsEvent),
    Conflicts(ConflictsEvent),
    Overwrite(OverwriteEvent),
    Mount(MountEvent),
    Account(AccountEvent),
    Instances(InstancesEvent),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModListEvent;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DownloadsEvent;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConflictsEvent;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverwriteEvent;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MountEvent;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AccountEvent {
    NexusAuth(NexusAccount),
    FailedAuth(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum InstancesEvent {
    Added(String),
    Activated(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DetectedGame {
    pub name: String,
    pub game: InstalledGame,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Snapshot {
    pub mod_list: ModListSnapshot,
    pub downloads: DownloadsSnapshot,
    pub conflicts: ConflictsSnapshot,
    pub overwrite: OverwriteSnapshot,
    pub mount: MountSnapshot,
    pub account: AccountSnapshot,
    pub instances: InstancesSnapshot,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ModListSnapshot;

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct DownloadsSnapshot;

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ConflictsSnapshot;

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct OverwriteSnapshot;

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MountSnapshot;

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct AccountSnapshot {
    pub nexus: NexusLoginState,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct InstancesSnapshot {
    pub names: Vec<String>,
    pub active: Option<String>,
    pub detected: Vec<DetectedGame>,
}
