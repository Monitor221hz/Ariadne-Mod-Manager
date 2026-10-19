use crate::vfs::{
    MountError, MountGuard, SharedVirtualTree, UnmountError, VFSCapabilities, VFSSettings,
    VirtualFileSystem,
};

#[derive(Debug, Clone)]
pub struct MockFilesystem {
    tree: Option<SharedVirtualTree>,
    settings: Option<VFSSettings>,
    pub unmounted: bool,
}

impl MockFilesystem {
    pub fn mounted_tree(&self) -> Option<&SharedVirtualTree> {
        self.tree.as_ref()
    }
    pub fn settings(&self) -> Option<&VFSSettings> {
        self.settings.as_ref()
    }
}

impl VirtualFileSystem for MockFilesystem {
    fn capabilities(&self) -> VFSCapabilities {
        VFSCapabilities::all()
    }
    fn unmount(mut self) -> Result<(), UnmountError> {
        self.unmounted = true;
        Ok(())
    }
    fn mount(
        tree: SharedVirtualTree,
        settings: VFSSettings,
    ) -> Result<MountGuard<MockFilesystem>, MountError> {
        Ok(MountGuard::new(Self {
            tree: Some(tree),
            settings: Some(settings),
            unmounted: false,
        }))
    }
}
