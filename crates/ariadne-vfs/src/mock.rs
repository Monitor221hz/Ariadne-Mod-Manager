use crate::{
    layer::Provider,
    vfs::{
        MountError, MountGuard, SharedVirtualTree, UnmountError, VFSCapabilities, VFSSettings,
        VirtualFileSystem,
    },
};

#[derive(Debug, Clone)]
pub struct MockFilesystem<P: Provider> {
    tree: Option<SharedVirtualTree<P>>,
    settings: Option<VFSSettings<P>>,
    pub unmounted: bool,
}

impl<P: Provider> MockFilesystem<P> {
    pub fn mounted_tree(&self) -> Option<&SharedVirtualTree<P>> {
        self.tree.as_ref()
    }
    pub fn settings(&self) -> Option<&VFSSettings<P>> {
        self.settings.as_ref()
    }
}

impl<P: Provider> VirtualFileSystem<P> for MockFilesystem<P> {
    fn capabilities(&self) -> VFSCapabilities {
        VFSCapabilities::all()
    }
    fn unmount(mut self) -> Result<(), UnmountError> {
        self.unmounted = true;
        Ok(())
    }
    fn mount(
        tree: SharedVirtualTree<P>,
        settings: VFSSettings<P>,
    ) -> Result<MountGuard<Self, P>, MountError> {
        Ok(MountGuard::new(Self {
            tree: Some(tree),
            settings: Some(settings),
            unmounted: false,
        }))
    }
}
