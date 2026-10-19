use std::{
    fmt::Debug,
    ops::{Deref, DerefMut},
    sync::{Arc, RwLock},
};

use camino::Utf8PathBuf;

use bitflags::bitflags;

use crate::{
    layer::{Priority, Provider},
    tree::VirtualTree,
};

bitflags! {
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct VFSCapabilities : u8
    {
        const NONE = 0;
        const IN_PLACE_MOUNT = 0x1;
        const OUTPUT_RULES = 0x2;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputRule {
    pub image: String,
    pub output_dir: Provider,
}

pub trait PriorityMap: Send + Sync + Debug {
    fn get(&self, provider: &Provider) -> Option<Priority>;
}

#[derive(Debug, Clone)]
pub struct OutputRegistry {
    pub in_place_path: Option<Utf8PathBuf>,
    pub priority_lookup: Arc<dyn PriorityMap>,
}

#[derive(Debug, Clone)]
pub struct VFSSettings {
    pub copy_up: bool,
    pub mount_point: Utf8PathBuf,
    pub output: Option<OutputRegistry>,
    pub in_place_path: Option<Utf8PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskEntry {
    pub path: Utf8PathBuf,
}

pub const WHITEOUT_EXT: &str = "snip";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnmountError {} // to-do

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountError {} // to-do

pub type SharedVirtualTree = Arc<RwLock<VirtualTree<Arc<DiskEntry>>>>;

pub trait VirtualFileSystem: Sized {
    fn mount(
        tree: SharedVirtualTree,
        settings: VFSSettings,
    ) -> Result<MountGuard<Self>, MountError>;
    fn unmount(self) -> Result<(), UnmountError>;
    fn capabilities(&self) -> VFSCapabilities;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountGuard<T: VirtualFileSystem>(Option<T>);

impl<T: VirtualFileSystem> MountGuard<T> {
    pub fn new(inner: T) -> Self {
        MountGuard(Some(inner))
    }

    pub fn unmount(mut self) -> Result<(), UnmountError> {
        self.0.take().expect("guard is live").unmount()
    }
}

impl<T: VirtualFileSystem> Deref for MountGuard<T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.0.as_ref().expect("guard is live")
    }
}

impl<T: VirtualFileSystem> DerefMut for MountGuard<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0.as_mut().expect("guard is live")
    }
}

impl<T: VirtualFileSystem> Drop for MountGuard<T> {
    fn drop(&mut self) {
        if let Some(inner) = self.0.take() {
            let _ = inner.unmount(); //
        }
    }
}
