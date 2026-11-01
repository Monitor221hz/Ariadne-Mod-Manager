use std::{
    fmt::Debug,
    marker::PhantomData,
    ops::{Deref, DerefMut},
    sync::Arc,
};

use camino::Utf8PathBuf;

use bitflags::bitflags;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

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
pub struct OutputRule<K> {
    pub image: String,
    pub output_dir: K,
}

pub struct PriorityLookup<P: Provider>(Arc<dyn Fn(P) -> Option<Priority> + Send + Sync>);

impl<P: Provider> PriorityLookup<P> {
    pub fn new(f: impl Fn(P) -> Option<Priority> + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }

    pub fn get(&self, provider: P) -> Option<Priority> {
        (self.0)(provider)
    }
}

impl<P: Provider, F> From<F> for PriorityLookup<P>
where
    F: Fn(P) -> Option<Priority> + Send + Sync + 'static,
{
    fn from(f: F) -> Self {
        Self::new(f)
    }
}

impl<P: Provider> Clone for PriorityLookup<P> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<P: Provider> Debug for PriorityLookup<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PriorityLookup").finish_non_exhaustive()
    }
}

#[derive(Debug, Clone)]
pub struct OutputRegistry<P: Provider> {
    pub in_place_path: Option<Utf8PathBuf>,
    pub priority_lookup: PriorityLookup<P>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WritebackEvent<P: Provider> {
    pub provider: P,
    pub path: String,
}

#[derive(Debug, Clone)]
pub struct WritebackSender<P: Provider>(crossbeam_channel::Sender<WritebackEvent<P>>);

impl<P: Provider> WritebackSender<P> {
    pub fn send(&self, provider: P, path: &str) {
        let _ = self.0.send(WritebackEvent {
            provider: provider.clone(),
            path: path.to_owned(),
        });
    }
}

pub fn writeback_channel<P: Provider>() -> (
    WritebackSender<P>,
    crossbeam_channel::Receiver<WritebackEvent<P>>,
) {
    let (tx, rx) = crossbeam_channel::unbounded();
    (WritebackSender(tx), rx)
}

#[derive(Debug, Clone)]
pub struct VFSSettings<P: Provider> {
    pub copy_up: bool,
    pub mount_point: Utf8PathBuf,
    pub output: Option<OutputRegistry<P>>,
    pub in_place_path: Option<Utf8PathBuf>,
    pub writeback_events: Option<WritebackSender<P>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskEntry {
    pub path: Utf8PathBuf,
}

pub type SharedDiskEntry = Arc<DiskEntry>;

pub const WHITEOUT_EXT: &str = "snip";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnmountError {} // to-do

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountError {} // to-do

pub type SharedVirtualTree<P: Provider> = Arc<RwLock<VirtualTree<P, SharedDiskEntry>>>;

pub trait VirtualFileSystem<P: Provider>: Sized {
    fn mount(
        tree: SharedVirtualTree<P>,
        settings: VFSSettings<P>,
    ) -> Result<MountGuard<Self, P>, MountError>;
    fn unmount(self) -> Result<(), UnmountError>;
    fn capabilities(&self) -> VFSCapabilities;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountGuard<T: VirtualFileSystem<P>, P: Provider>(Option<T>, PhantomData<fn() -> P>);

impl<T: VirtualFileSystem<P>, P: Provider> MountGuard<T, P> {
    pub fn new(inner: T) -> Self {
        MountGuard(Some(inner), PhantomData)
    }

    pub fn unmount(mut self) -> Result<(), UnmountError> {
        self.0.take().expect("guard is live").unmount()
    }
}

impl<T: VirtualFileSystem<P>, P: Provider> Deref for MountGuard<T, P> {
    type Target = T;
    fn deref(&self) -> &T {
        self.0.as_ref().expect("guard is live")
    }
}

impl<T: VirtualFileSystem<P>, P: Provider> DerefMut for MountGuard<T, P> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0.as_mut().expect("guard is live")
    }
}

impl<T: VirtualFileSystem<P>, P: Provider> Drop for MountGuard<T, P> {
    fn drop(&mut self) {
        if let Some(inner) = self.0.take() {
            let _ = inner.unmount(); //
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layer::ProviderId;

    #[test]
    fn writeback_channel_forwards_events_in_order() {
        let (sender, rx) = writeback_channel();
        let provider = ProviderId::new();
        sender.send(provider, "data/a.txt");
        sender.send(provider, "data/b.txt");

        let first = rx.recv().unwrap();
        let second = rx.recv().unwrap();
        assert_eq!(first.path, "data/a.txt");
        assert_eq!(second.path, "data/b.txt");
        assert_eq!(first.provider, provider);
        assert!(rx.try_recv().is_err());
    }
}
