use std::{
    fmt::Debug,
    ops::{Deref, DerefMut},
    sync::Arc,
};

use camino::Utf8PathBuf;

use bitflags::bitflags;
use parking_lot::RwLock;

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

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WritebackEvent {
    pub provider: Provider,
    pub path: String,
}

#[derive(Debug, Clone)]
pub struct WritebackSender(crossbeam_channel::Sender<WritebackEvent>);

impl WritebackSender {
    pub fn send(&self, provider: &Provider, path: &str) {
        let _ = self.0.send(WritebackEvent {
            provider: provider.clone(),
            path: path.to_owned(),
        });
    }
}

pub fn writeback_channel() -> (WritebackSender, crossbeam_channel::Receiver<WritebackEvent>) {
    let (tx, rx) = crossbeam_channel::unbounded();
    (WritebackSender(tx), rx)
}

#[derive(Debug, Clone)]
pub struct VFSSettings {
    pub copy_up: bool,
    pub mount_point: Utf8PathBuf,
    pub output: Option<OutputRegistry>,
    pub in_place_path: Option<Utf8PathBuf>,
    pub writeback_events: Option<WritebackSender>,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writeback_channel_forwards_events_in_order() {
        let (sender, rx) = writeback_channel();
        let provider = Provider("overwrite".into());
        sender.send(&provider, "data/a.txt");
        sender.send(&provider, "data/b.txt");

        let first = rx.recv().unwrap();
        let second = rx.recv().unwrap();
        assert_eq!(first.path, "data/a.txt");
        assert_eq!(second.path, "data/b.txt");
        assert_eq!(first.provider, provider);
        assert!(rx.try_recv().is_err());
    }
}
