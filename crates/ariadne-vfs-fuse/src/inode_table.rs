// InodeTable :: a bi-directional map of paths to inodes.
//
// Copyright (c) 2026 by Monitor221hz, 2026 by François NT (https://github.com/francois-nt/fuser-ng), 2016-2022 by William R. Fraser (https://github.com/wfraser/fuse-mt)
// The code in this file is licensed under Apache 2.0

use camino::{Utf8Path, Utf8PathBuf};
use hashbrown::HashMap;
use log::{debug, error, warn};

use std::collections::{BTreeMap, VecDeque};
use std::ffi::{OsStr, OsString};

use std::ops::Deref;
use std::sync::Arc;

pub type Generation = u64;
pub type LookupCount = u64;

#[derive(Debug, Clone)]
pub struct EntryName {
    parent: Arc<Utf8PathBuf>,
    //parent_ino: Inode,
    name: Arc<OsStr>,
}
/// Path resolved from an inode with the current inode number attached.
#[derive(Debug, Clone)]
pub struct ResolvedPath {
    parent: Arc<Utf8PathBuf>,
    name: Arc<OsStr>,
    ino: INode,
}

impl ResolvedPath {
    /// Returns the full path by joining the parent path and entry name.
    pub fn full_path(&self) -> Utf8PathBuf {
        self.parent
            .join(Utf8Path::from_os_str(self.name.as_ref()).unwrap())
    }
    /// Returns the final path component.
    pub fn name(&self) -> &OsStr {
        &self.name
    }
    /// Returns the inode associated with this resolved path.
    pub fn ino(&self) -> INode {
        self.ino
    }
    /// Returns the parent directory path.
    pub fn parent_path(&self) -> Arc<Utf8PathBuf> {
        self.parent.clone()
    }
}

impl EntryName {
    /// Attaches an inode to this entry name.
    pub(crate) fn with(self, ino: INode) -> ResolvedPath {
        ResolvedPath {
            parent: self.parent,
            name: self.name,
            ino,
        }
    }
    /// Creates an entry name from a parent folder path and child name.
    pub(crate) fn new(parent: FolderPath, name: Arc<OsStr>) -> Self {
        Self {
            parent: parent.0,
            name,
        }
    }
    /// Returns the full path by joining the parent path and entry name.
    pub fn full_path(&self) -> Utf8PathBuf {
        self.parent
            .join(Utf8Path::from_os_str(self.name.as_ref()).unwrap())
    }
    /// Returns the final path component.
    pub fn name(&self) -> &OsStr {
        &self.name
    }

    /// Returns the parent directory path.
    pub fn parent_path(&self) -> Arc<Utf8PathBuf> {
        self.parent.clone()
    }
}

/// Shared path for a directory entry in the inode table.
#[repr(transparent)]
#[derive(Debug)]
pub struct FolderPath(Arc<Utf8PathBuf>);

impl From<Arc<Utf8PathBuf>> for FolderPath {
    fn from(value: Arc<Utf8PathBuf>) -> Self {
        Self(value)
    }
}

impl From<&OsStr> for FolderPath {
    fn from(value: &OsStr) -> Self {
        Self(Arc::new(
            Utf8Path::from_os_str(value).unwrap().to_path_buf(),
        ))
    }
}

impl Deref for FolderPath {
    type Target = Arc<Utf8PathBuf>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

pub type INode = u64;

pub(crate) trait INodeToPath: std::fmt::Debug {
    fn add_leaf(&self, parent: INode, name: &OsStr) -> Option<(INode, Generation)>;
    fn add_dir(&self, parent: INode, name: &OsStr) -> Option<(INode, Generation)>;
    fn add_or_get_leaf(&self, parent: INode, name: &OsStr) -> Option<(INode, Generation)>;
    fn add_or_get_dir(&self, parent: INode, name: &OsStr) -> Option<(INode, Generation)>;
    fn create_or_get_leaf(&self, parent: INode, name: &OsStr) -> Option<(bool, INode, Generation)>;
    fn forget(&self, inode: INode, n: LookupCount) -> Option<LookupCount>;
    fn get_path(&self, inode: INode) -> Option<EntryName>;
    fn resolve_from_parent(&self, parent: INode, name: OsString) -> Option<EntryName> {
        let parent = self.get_folder_path(parent)?;
        Some(EntryName::new(parent, name.into()))
    }
    fn get_folder_path(&self, inode: INode) -> Option<FolderPath>;
    fn get_parent_inode(&self, ino: INode) -> Option<INode>;
    fn lookup(&self, inode: INode) -> Option<()>;
    fn rename(
        &self,
        oldparent: INode,
        oldname: &OsStr,
        newparent: INode,
        newname: &OsStr,
    ) -> Option<()>;
    fn unlink(&self, parent: INode, name: &OsStr);
}

mod child_key {
    use std::{ffi::OsStr, sync::Arc};

    use hashbrown::Equivalent;

    use crate::inode_table::INode;

    /// Owned key stored in the map.
    #[derive(Debug, Hash, PartialEq, Eq)]
    pub struct ChildKey {
        parent: INode,
        name: Arc<OsStr>,
    }

    impl ChildKey {
        pub(super) fn new(parent: INode, name: Arc<OsStr>) -> Self {
            Self { parent, name }
        }
    }

    /// Borrowed key for allocation-free lookups.
    #[derive(Clone, Copy, Debug, Hash)]
    pub struct ChildKeyRef<'a> {
        parent: INode,
        name: &'a OsStr,
    }

    impl Equivalent<ChildKey> for ChildKeyRef<'_> {
        fn equivalent(&self, key: &ChildKey) -> bool {
            self.parent == key.parent && self.name == &*key.name
        }
    }

    impl<'a> ChildKeyRef<'a> {
        pub(super) fn new(parent: INode, name: &'a OsStr) -> Self {
            Self { parent, name }
        }

        pub(super) fn name(&self) -> &OsStr {
            self.name
        }
    }
}

/// Cached path data for directory inodes.
#[derive(Debug)]

struct FolderEntry {
    parent: INode,
    path: Arc<Utf8PathBuf>,
    parent_path: Arc<Utf8PathBuf>,
    name: Arc<OsStr>,
}

impl FolderEntry {
    /// Builds a directory entry from a live parent path and child name.
    fn with_parent(parent: INode, parent_path: Arc<Utf8PathBuf>, name: Arc<OsStr>) -> Self {
        Self {
            path: Arc::new(parent_path.join(Utf8Path::from_os_str(name.as_ref()).unwrap())),
            parent,
            parent_path,
            name,
        }
    }

    /// Replaces cached directory path metadata after a rename.
    fn set_path(&mut self, full_path: Arc<Utf8PathBuf>) -> Option<()> {
        self.name = Arc::from(full_path.as_os_str());
        self.parent_path = Arc::new(full_path.parent()?.into());
        self.path = full_path;
        Some(())
    }

    fn path(&self) -> Arc<Utf8PathBuf> {
        self.path.clone()
    }

    fn name(&self) -> &OsStr {
        &self.name
    }
}

/// File-like entry whose full path is derived from its parent directory.
#[derive(Debug)]

struct LeafEntry {
    parent: INode,
    name: Arc<OsStr>,
}

#[derive(Debug)]
struct RootEntry {
    path: Arc<Utf8PathBuf>,
    name: Arc<OsStr>,
}

impl RootEntry {
    fn to_pair(&self) -> (Arc<Utf8PathBuf>, Arc<OsStr>) {
        (self.path.clone(), self.name.clone())
    }
}

/// Occupancy state for a table slot.
#[derive(Debug)]

enum Entry {
    Vacant,
    Root(RootEntry),
    Folder(FolderEntry),
    Leaf(LeafEntry),
}

#[inline(always)]
fn root_path() -> Arc<Utf8PathBuf> {
    Arc::from(Utf8PathBuf::from("/"))
}

#[inline(always)]
fn empty_name() -> Arc<OsStr> {
    Arc::from(OsStr::new(""))
}

/// Metadata stored for one inode slot.
#[derive(Debug)]

struct INodeEntry {
    entry: Entry,
    linked: bool,
    child_count: usize,
    lookups: LookupCount,
    generation: Generation,
}

impl INodeEntry {
    /// Returns the parent path and name needed to build an entry path.
    fn path(&self, table: &[INodeEntry]) -> Option<(Arc<Utf8PathBuf>, Arc<OsStr>)> {
        match &self.entry {
            Entry::Vacant => None,
            Entry::Root(root_entry) => Some(root_entry.to_pair()),
            Entry::Folder(folder) => Some((folder.parent_path.clone(), folder.name.clone())),
            Entry::Leaf(leaf) => {
                let parent_idx = leaf.parent as usize - 1;
                match &table.get(parent_idx)?.entry {
                    Entry::Root(root_entry) => Some((root_entry.path.clone(), leaf.name.clone())),
                    Entry::Folder(parent) => Some((parent.path(), leaf.name.clone())),
                    _ => None,
                }
            }
        }
    }
}

/// Tree-backed inode table with live child and folder-path indexes.
#[derive(Debug)]

pub(crate) struct INodeTable {
    inner: parking_lot::RwLock<InnerINodeTable>,
}

impl INodeTable {
    /// Creates a table containing only the root inode.
    pub(crate) fn new() -> Self {
        Self {
            inner: InnerINodeTable::new().into(),
        }
    }
    fn access_write<R, F: FnOnce(&mut InnerINodeTable) -> R>(&self, cb: F) -> R {
        let mut this = self.inner.write();
        cb(&mut this)
    }
    fn access_read<R, F: FnOnce(&InnerINodeTable) -> R>(&self, cb: F) -> R {
        let this = self.inner.read();
        cb(&this)
    }
}

impl Default for INodeTable {
    fn default() -> Self {
        Self::new()
    }
}

/// Tree-backed inode table with live child and folder-path indexes.
#[derive(Debug)]
struct InnerINodeTable {
    // Inode n is stored at table[n - 1].
    table: Vec<INodeEntry>,
    // Vacant slots that can be reused with a bumped generation.
    free_list: VecDeque<usize>,
    // Live lookup index for parent inode and child name operations.
    children: HashMap<child_key::ChildKey, usize>,
    // Live folders sorted by path for subtree renames.
    folder_list: BTreeMap<Arc<Utf8PathBuf>, usize>,
}

impl InnerINodeTable {
    /// Creates a table containing only the root inode.
    fn new() -> Self {
        let root = root_path();
        let mut folder_list = BTreeMap::new();
        folder_list.insert(root.clone(), 0);

        Self {
            table: vec![INodeEntry {
                entry: Entry::Root(RootEntry {
                    path: root,
                    name: empty_name(),
                }),
                linked: true,
                child_count: 0,
                lookups: 0,
                generation: 0,
            }],
            free_list: VecDeque::new(),
            children: HashMap::new(),
            folder_list,
        }
    }

    /// Builds an owned key for storing in the child index.
    fn child_key(parent: INode, name: Arc<OsStr>) -> child_key::ChildKey {
        child_key::ChildKey::new(parent, name)
    }

    /// Builds a borrowed key for looking up the child index.
    fn child_key_ref<'a>(parent: INode, name: &'a OsStr) -> child_key::ChildKeyRef<'a> {
        child_key::ChildKeyRef::new(parent, name)
    }

    /// Converts a table index back to a public inode number.
    fn inode_for_idx(idx: usize) -> INode {
        (idx + 1) as INode
    }

    /// Returns a non-vacant inode entry.
    fn get_entry(&self, inode: INode) -> Option<&INodeEntry> {
        let idx = inode.checked_sub(1)? as usize;
        let entry = self.table.get(idx)?;
        match entry.entry {
            Entry::Vacant => None,
            _ => Some(entry),
        }
    }

    /// Returns the path for a currently linked directory parent.
    fn live_dir_path(&self, inode: INode) -> Option<Arc<Utf8PathBuf>> {
        let idx = (inode as usize).checked_sub(1)?;
        let slot = self.table.get(idx)?;
        match &slot.entry {
            Entry::Root(root_entry) => Some(root_entry.path.clone()),
            Entry::Folder(folder) if self.table[idx].linked => Some(folder.path()),
            _ => {
                error!("inode {inode} is not a live directory!");
                None
            }
        }
    }

    /// Allocates or reuses a slot and returns its inode number.
    fn get_inode_entry<'a>(
        free_list: &mut VecDeque<usize>,
        table: &'a mut Vec<INodeEntry>,
    ) -> (INode, &'a mut INodeEntry) {
        let idx = match free_list.pop_front() {
            Some(idx) => {
                debug!("re-using inode {}", idx + 1);
                table[idx].generation += 1;
                idx
            }
            None => {
                table.push(INodeEntry {
                    entry: Entry::Vacant,
                    linked: false,
                    child_count: 0,
                    lookups: 0,
                    generation: 0,
                });
                table.len() - 1
            }
        };
        ((idx + 1) as INode, &mut table[idx])
    }

    /// Shared insertion path for files and directories.
    fn add_child(
        &mut self,
        parent: INode,
        name: &OsStr,
        is_dir: bool,
        initial_lookups: LookupCount,
        allow_existing: bool,
    ) -> Option<(bool, INode, Generation)> {
        let key = Self::child_key_ref(parent, name);
        if let Some(idx) = self.children.get(&key).copied() {
            let type_matches = matches!(
                (&self.table[idx].entry, is_dir),
                (Entry::Folder(_), true) | (Entry::Leaf(_), false)
            );
            if type_matches {
                if allow_existing {
                    return Some((false, Self::inode_for_idx(idx), self.table[idx].generation));
                }
                error!(
                    "attempted to insert duplicate child under inode {parent}: {:?}",
                    name
                );
                return None;
            }
            // Backing changed file between dir outside the mount. Detach the stale inode;
            // it's freed when the kernel forgets it.
            warn!(
                "type changed for {:?} under inode {parent}; replacing inode {}",
                name,
                idx + 1
            );
            self.remove_live_indexes(idx);
            self.maybe_free_inode(idx);
        }

        let parent_path = self.live_dir_path(parent)?;
        // A child keeps its parent slot from being freed.
        self.table[parent as usize - 1].child_count += 1;

        let child_name: Arc<OsStr> = Arc::from(name);
        let (inode, generation, folder_path) = {
            let (inode, entry) = Self::get_inode_entry(&mut self.free_list, &mut self.table);

            entry.entry = if is_dir {
                Entry::Folder(FolderEntry::with_parent(
                    parent,
                    parent_path.clone(),
                    child_name.clone(),
                ))
            } else {
                Entry::Leaf(LeafEntry {
                    parent,
                    name: child_name.clone(),
                })
            };
            entry.linked = true;
            entry.child_count = 0;
            entry.lookups = initial_lookups;

            let folder_path = match &entry.entry {
                Entry::Folder(folder) => Some(folder.path()),
                _ => None,
            };
            (inode, entry.generation, folder_path)
        };

        let idx = inode as usize - 1;
        self.children
            .insert(Self::child_key(parent, child_name), idx);
        if let Some(path) = folder_path {
            self.folder_list.insert(path, idx);
        }

        Some((true, inode, generation))
    }

    /// Drops live lookup indexes without freeing the inode slot.
    fn remove_live_indexes(&mut self, idx: usize) {
        if !self.table[idx].linked {
            return;
        }

        let (child_key, folder_path) = match &self.table[idx].entry {
            Entry::Folder(folder) => (
                Some(Self::child_key_ref(folder.parent, folder.name())),
                Some(folder.path()),
            ),
            Entry::Leaf(leaf) => (Some(Self::child_key_ref(leaf.parent, &leaf.name)), None),
            _ => (None, None),
        };

        if let Some(key) = child_key {
            self.children.remove(&key);
        }
        if let Some(path) = folder_path {
            self.folder_list.remove(&path);
        }

        self.table[idx].linked = false;
    }

    /// Frees an inode once it has no lookups and no children.
    fn maybe_free_inode(&mut self, idx: usize) {
        if idx == 0 {
            return;
        }

        let (parent_inode, linked, child_key, folder_path) = {
            let entry = &self.table[idx];
            if entry.lookups != 0 || entry.child_count != 0 {
                return;
            }

            match &entry.entry {
                Entry::Folder(folder) => (
                    folder.parent,
                    entry.linked,
                    Some(Self::child_key_ref(folder.parent, folder.name())),
                    Some(folder.path()),
                ),
                Entry::Leaf(leaf) => (
                    leaf.parent,
                    entry.linked,
                    Some(Self::child_key_ref(leaf.parent, &leaf.name)),
                    None,
                ),
                _ => return,
            }
        };

        if linked {
            if let Some(key) = child_key {
                self.children.remove(&key);
            }
            if let Some(path) = folder_path.as_ref() {
                self.folder_list.remove(path);
            }
        }

        self.table[idx].entry = Entry::Vacant;
        self.table[idx].linked = false;
        self.table[idx].child_count = 0;
        self.table[idx].lookups = 0;
        self.free_list.push_back(idx);

        let parent_idx = parent_inode as usize - 1;
        self.table[parent_idx].child_count -= 1;
        // Freeing a child may make an unlinked parent eligible too.
        self.maybe_free_inode(parent_idx);
    }

    /// Updates cached folder paths under a renamed directory.
    fn rename_folder_subtree(&mut self, old_path: Arc<Utf8PathBuf>, new_path: Arc<Utf8PathBuf>) {
        // Path orders by component, so descendants are contiguous after old_path.
        let moved: Vec<(Arc<Utf8PathBuf>, usize)> = self
            .folder_list
            .range(old_path.clone()..)
            .take_while(|(p, _)| p.starts_with(old_path.as_path()))
            .map(|(p, &idx)| (p.clone(), idx))
            .collect();

        for (path, idx) in moved {
            self.folder_list.remove(&path);
            let rest = path
                .strip_prefix(old_path.as_path())
                .expect("take_while guarantees prefix");
            let next = if rest.as_os_str().is_empty() {
                new_path.clone()
            } else {
                Arc::new(new_path.join(rest))
            };
            match &mut self.table[idx].entry {
                Entry::Folder(folder) => {
                    let _ = folder.set_path(next.clone());
                    self.folder_list.insert(next, idx);
                }
                other => {
                    debug_assert!(false, "folder_list holds non-folder {other:?}");
                    error!("folder_list holds non-folder entry at idx {idx}");
                }
            }
        }
    }
}

impl INodeToPath for INodeTable {
    fn add_leaf(&self, parent: INode, name: &OsStr) -> Option<(INode, Generation)> {
        self.access_write(|inner| {
            inner
                .add_child(parent, name, false, 1, false)
                .map(|(_, inode, generation)| (inode, generation))
        })
    }

    fn add_dir(&self, parent: INode, name: &OsStr) -> Option<(INode, Generation)> {
        self.access_write(|inner| {
            inner
                .add_child(parent, name, true, 1, false)
                .map(|(_, inode, generation)| (inode, generation))
        })
    }

    fn add_or_get_leaf(&self, parent: INode, name: &OsStr) -> Option<(INode, Generation)> {
        self.access_write(|inner| {
            inner
                .add_child(parent, name, false, 0, true)
                .map(|(_, inode, generation)| (inode, generation))
        })
    }

    fn create_or_get_leaf(&self, parent: INode, name: &OsStr) -> Option<(bool, INode, Generation)> {
        self.access_write(|inner| inner.add_child(parent, name, false, 1, true))
    }

    fn add_or_get_dir(&self, parent: INode, name: &OsStr) -> Option<(INode, Generation)> {
        self.access_write(|inner| {
            inner
                .add_child(parent, name, true, 0, true)
                .map(|(_, inode, generation)| (inode, generation))
        })
    }

    fn forget(&self, inode: INode, n: LookupCount) -> Option<LookupCount> {
        if inode == 1 {
            return Some(1);
        }
        self.access_write(|inner| {
            let idx = (inode as usize).checked_sub(1)?;
            let entry = inner.table.get_mut(idx)?;
            if !matches!(entry.entry, Entry::Vacant) && n <= entry.lookups {
                entry.lookups -= n;
                let lookups = entry.lookups;
                inner.maybe_free_inode(idx);
                Some(lookups)
            } else {
                if matches!(entry.entry, Entry::Vacant) {
                    log::error!("forget : vacant entry {:?} for inode {inode}", entry.entry);
                } else {
                    log::error!("forget : n is above total lookups {n} {}", entry.lookups);
                }

                None
            }
        })
    }

    fn get_path(&self, inode: INode) -> Option<EntryName> {
        self.access_read(|inner| {
            inner
                .get_entry(inode)?
                .path(&inner.table)
                .map(|val| EntryName::new(val.0.into(), val.1))
        })
    }

    fn get_folder_path(&self, inode: INode) -> Option<FolderPath> {
        self.access_read(|inner| match &inner.get_entry(inode)?.entry {
            Entry::Root(root_entry) => Some(root_entry.path.clone().into()),
            Entry::Folder(folder) => Some(folder.path().into()),
            _ => None,
        })
    }

    fn get_parent_inode(&self, ino: INode) -> Option<INode> {
        self.access_read(|inner| match &inner.get_entry(ino)?.entry {
            Entry::Folder(folder) => Some(folder.parent),
            Entry::Leaf(leaf) => Some(leaf.parent),
            _ => None,
        })
    }

    fn lookup(&self, inode: INode) -> Option<()> {
        if inode == 1 {
            return Some(());
        }
        self.access_write(|inner| {
            let entry = inner.table.get_mut((inode as usize).checked_sub(1)?)?;
            if matches!(entry.entry, Entry::Vacant) {
                log::error!("lookup : vacant entry {:?} for inode {inode}", entry.entry);
                return None;
            }

            entry.lookups += 1;
            Some(())
        })
    }

    fn rename(
        &self,
        oldparent: INode,
        oldname: &OsStr,
        newparent: INode,
        newname: &OsStr,
    ) -> Option<()> {
        if oldparent == newparent && oldname == newname {
            return Some(());
        }

        let old_key = InnerINodeTable::child_key_ref(oldparent, oldname);

        self.access_write(|inner| {
            let idx = *inner.children.get(&old_key)?;

            let new_parent_path = inner.live_dir_path(newparent)?;
            let old_folder_path = match &inner.table[idx].entry {
                Entry::Folder(folder) => Some(folder.path()),
                Entry::Leaf(_) => None,
                _ => return None, // exit function
            };

            // Remove any replaced live entry before inserting the moved one.
            let new_key = InnerINodeTable::child_key_ref(newparent, newname);
            let replaced_idx = inner.children.get(&new_key).copied();
            if let Some(replaced_idx) = replaced_idx {
                inner.remove_live_indexes(replaced_idx);
                inner.maybe_free_inode(replaced_idx);
            }

            inner.children.remove(&old_key);
            let newname: Arc<OsStr> = Arc::from(newname);
            inner
                .children
                .insert(InnerINodeTable::child_key(newparent, newname.clone()), idx);

            if oldparent != newparent {
                inner.table[oldparent as usize - 1].child_count -= 1;
                inner.table[newparent as usize - 1].child_count += 1;
            }

            // Folder entries cache paths, so moving one may update its subtree.
            let mut moved_folder = None;
            match &mut inner.table[idx].entry {
                Entry::Folder(folder) => {
                    let new_path = Arc::new(
                        new_parent_path.join(Utf8Path::from_os_str(newname.as_ref()).unwrap()),
                    );
                    folder.parent = newparent;
                    folder.set_path(new_path.clone());
                    let old = old_folder_path.expect("checked as Folder above");
                    moved_folder = Some((old, new_path));
                }
                Entry::Leaf(leaf) => {
                    leaf.parent = newparent;
                    leaf.name = newname;
                }
                _ => unreachable!("checked as Folder/Leaf above"),
            }

            if let Some((old_path, new_path)) = moved_folder {
                inner.rename_folder_subtree(old_path, new_path);
            }

            inner.table[idx].linked = true;
            Some(())
        })
    }

    fn unlink(&self, parent: INode, name: &OsStr) {
        // Remove the live name; open inodes are freed later.
        let key = InnerINodeTable::child_key_ref(parent, name);
        self.access_write(|inner| {
            if let Some(idx) = inner.children.remove(&key) {
                if let Entry::Folder(folder) = &inner.table[idx].entry {
                    inner.folder_list.remove(&folder.path);
                }
                inner.table[idx].linked = false;
                inner.maybe_free_inode(idx);
            }
        })
    }
}

#[cfg(test)]
// Tests for the tree-backed table
mod tests {
    use camino::{Utf8Path, Utf8PathBuf};

    use super::INodeToPath;
    use super::{INode, INodeTable};
    use hashbrown::HashMap;
    use std::ffi::OsStr;

    fn name(value: &'static str) -> &'static OsStr {
        OsStr::new(value)
    }

    fn assert_path(table: &INodeTable, inode: INode, expected: &str) {
        assert_eq!(
            Utf8PathBuf::from(expected),
            table.get_path(inode).unwrap().full_path()
        );
    }

    fn assert_folder_path(table: &INodeTable, inode: INode, expected: &str) {
        let path = table.get_folder_path(inode).unwrap();
        assert_eq!(Utf8Path::new(expected), path.0.as_ref());
    }

    fn assert_no_path(table: &INodeTable, inode: INode) {
        assert!(table.get_path(inode).is_none());
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ModelKind {
        Dir,
        Leaf,
    }

    #[derive(Clone, Debug)]
    struct ModelNode {
        parent: INode,
        name: &'static str,
        kind: ModelKind,
        live: bool,
    }

    #[derive(Debug)]
    struct Model {
        nodes: HashMap<INode, ModelNode>,
    }

    impl Model {
        fn new() -> Self {
            let mut nodes = HashMap::new();
            nodes.insert(
                1,
                ModelNode {
                    parent: 1,
                    name: "",
                    kind: ModelKind::Dir,
                    live: true,
                },
            );
            Self { nodes }
        }

        fn add(&mut self, inode: INode, parent: INode, name: &'static str, kind: ModelKind) {
            assert_eq!(
                Some(ModelKind::Dir),
                self.nodes.get(&parent).map(|node| node.kind)
            );
            assert!(self.live_child(parent, name).is_none());
            assert!(
                self.nodes
                    .insert(
                        inode,
                        ModelNode {
                            parent,
                            name,
                            kind,
                            live: true,
                        },
                    )
                    .is_none()
            );
        }

        fn live_child(&self, parent: INode, name: &str) -> Option<INode> {
            self.nodes.iter().find_map(|(inode, node)| {
                (node.live && node.parent == parent && node.name == name).then_some(*inode)
            })
        }

        fn rename(
            &mut self,
            oldparent: INode,
            oldname: &str,
            newparent: INode,
            newname: &'static str,
        ) {
            let moved = self.live_child(oldparent, oldname).unwrap();
            if let Some(replaced) = self.live_child(newparent, newname) {
                self.nodes.get_mut(&replaced).unwrap().live = false;
            }

            let moved = self.nodes.get_mut(&moved).unwrap();
            moved.parent = newparent;
            moved.name = newname;
            moved.live = true;
        }

        fn unlink(&mut self, parent: INode, name: &str) {
            let removed = self.live_child(parent, name).unwrap();
            self.nodes.get_mut(&removed).unwrap().live = false;
        }

        fn path(&self, inode: INode) -> Utf8PathBuf {
            if inode == 1 {
                return Utf8PathBuf::from("/");
            }

            let node = &self.nodes[&inode];
            self.path(node.parent).join(node.name)
        }

        fn assert_paths_match(&self, table: &INodeTable) {
            for (&inode, node) in &self.nodes {
                assert_eq!(self.path(inode), table.get_path(inode).unwrap().full_path());

                if node.kind == ModelKind::Dir {
                    let folder_path = table
                        .get_folder_path(inode)
                        .map(|path| path.as_path().to_path_buf());
                    assert_eq!(Some(self.path(inode)), folder_path);
                } else {
                    assert!(table.get_folder_path(inode).is_none());
                }
            }
        }
    }

    #[test]
    fn inode_numbers_are_reused_after_forget() {
        let table = INodeTable::new();

        let (inode1, generation1) = table.add_leaf(1, name("a")).unwrap();
        assert_ne!(1, inode1);
        assert_eq!(0, generation1);
        assert_path(&table, inode1, "/a");

        let (inode2, _) = table.add_leaf(1, name("b")).unwrap();
        assert_ne!(inode1, inode2);
        assert_ne!(1, inode2);
        assert_path(&table, inode2, "/b");

        assert_eq!(Some(0), table.forget(inode1, 1));
        assert!(table.get_path(inode1).is_none());

        let (inode3, generation3) = table.add_leaf(1, name("c")).unwrap();
        assert_eq!(inode1, inode3);
        assert_eq!(generation1 + 1, generation3);
        assert_path(&table, inode3, "/c");
    }

    #[test]
    fn invalid_inode_operations_return_none() {
        let table = INodeTable::new();

        assert_eq!(None, table.lookup(0));
        assert_eq!(None, table.lookup(u64::MAX));
        assert_eq!(None, table.forget(0, 1));
        assert_eq!(None, table.forget(u64::MAX, 1));
    }

    #[test]
    fn vacant_inode_operations_return_none() {
        let table = INodeTable::new();
        let (inode, _) = table.add_leaf(1, name("a")).unwrap();

        table.unlink(1, name("a"));
        assert_eq!(Some(0), table.forget(inode, 1));
        assert_eq!(None, table.lookup(inode));
        assert_eq!(None, table.forget(inode, 1));
    }

    #[test]
    fn forget_rejects_excessive_lookup_count() {
        let table = INodeTable::new();
        let (inode, _) = table.add_leaf(1, name("a")).unwrap();

        assert_eq!(None, table.forget(inode, 2));
        assert_eq!(Some(0), table.forget(inode, 1));
    }

    #[test]
    fn add_or_get_returns_existing_inode_without_lookup() {
        let table = INodeTable::new();

        let (inode1, generation1) = table.add_or_get_leaf(1, name("a")).unwrap();
        assert_eq!(0, generation1);
        assert_path(&table, inode1, "/a");
        assert_eq!(Some(()), table.lookup(inode1));

        let (inode2, generation2) = table.add_leaf(1, name("b")).unwrap();
        assert_path(&table, inode2, "/b");

        let (inode2_again, generation2_again) = table.add_or_get_leaf(1, name("b")).unwrap();
        assert_eq!(inode2, inode2_again);
        assert_eq!(generation2, generation2_again);
        assert_eq!(Some(()), table.lookup(inode2));

        assert_eq!(Some(0), table.forget(inode1, 1));
        assert_eq!(Some(1), table.forget(inode2, 1));
    }

    #[test]
    fn create_or_get_leaf_creates_with_lookup_and_reports_existing_without_lookup() {
        let table = INodeTable::new();

        let (created, inode, generation) = table.create_or_get_leaf(1, name("a")).unwrap();
        assert!(created);
        assert_eq!(0, generation);
        assert_path(&table, inode, "/a");
        assert_eq!(Some(0), table.forget(inode, 1));
        assert_no_path(&table, inode);

        let (existing, existing_generation) = table.add_leaf(1, name("b")).unwrap();
        let (created_again, same, same_generation) =
            table.create_or_get_leaf(1, name("b")).unwrap();
        assert!(!created_again);
        assert_eq!(existing, same);
        assert_eq!(existing_generation, same_generation);
        assert_eq!(Some(0), table.forget(existing, 1));
    }

    #[test]
    fn rename_leaf_keeps_inode_and_updates_live_name() {
        let table = INodeTable::new();

        let (inode, generation) = table.add_leaf(1, name("a")).unwrap();
        assert_path(&table, inode, "/a");

        assert_eq!(Some(()), table.rename(1, name("a"), 1, name("b")));
        assert_path(&table, inode, "/b");
        assert_eq!(None, table.rename(1, name("a"), 1, name("c")));

        let (inode_again, generation_again) = table.add_or_get_leaf(1, name("b")).unwrap();
        assert_eq!(inode, inode_again);
        assert_eq!(generation, generation_again);
    }

    #[test]
    fn unlink_removes_live_name_but_keeps_open_inode_path() {
        let table = INodeTable::new();

        let (inode, _) = table.add_leaf(1, name("bar")).unwrap();
        table.unlink(1, name("bar"));

        assert_path(&table, inode, "/bar");
        let (new_inode, _) = table.add_or_get_leaf(1, name("bar")).unwrap();
        assert_ne!(inode, new_inode);

        assert_eq!(Some(0), table.forget(inode, 1));
        assert!(table.get_path(inode).is_none());
        assert_path(&table, new_inode, "/bar");
    }

    #[test]
    fn folders_report_paths_and_parent_inodes() {
        let table = INodeTable::new();

        let (dir, _) = table.add_dir(1, name("dir")).unwrap();
        let (child, _) = table.add_leaf(dir, name("child")).unwrap();

        assert_path(&table, dir, "/dir");
        assert_folder_path(&table, dir, "/dir");
        assert_eq!(Some(1), table.get_parent_inode(dir));

        assert_path(&table, child, "/dir/child");
        assert!(table.get_folder_path(child).is_none());
        assert_eq!(Some(dir), table.get_parent_inode(child));
    }

    #[test]
    fn duplicate_names_and_wrong_parent_kinds_are_rejected() {
        let table = INodeTable::new();

        let (dir, dir_generation) = table.add_dir(1, name("dir")).unwrap();
        let (leaf, leaf_generation) = table.add_leaf(dir, name("leaf")).unwrap();

        // Strict inserts reject exact duplicates.
        assert!(table.add_dir(1, name("dir")).is_none());
        assert_eq!(
            Some((dir, dir_generation)),
            table.add_or_get_dir(1, name("dir"))
        );
        assert!(table.add_leaf(dir, name("leaf")).is_none());
        assert_eq!(
            Some((leaf, leaf_generation)),
            table.add_or_get_leaf(dir, name("leaf"))
        );

        // A leaf inode cannot parent new entries.
        assert!(table.add_leaf(leaf, name("child")).is_none());
        assert!(table.add_dir(leaf, name("child")).is_none());
    }

    #[test]
    fn kind_mismatch_replaces_stale_inode() {
        let table = INodeTable::new();

        // Directory replaced by a leaf.
        let (dir, _) = table.add_dir(1, name("entry")).unwrap();
        let (child, _) = table.add_leaf(dir, name("child")).unwrap();

        let (leaf, leaf_generation) = table.add_leaf(1, name("entry")).unwrap();
        assert_ne!(dir, leaf);
        assert_path(&table, leaf, "/entry");

        // Stale entries keep their paths until the kernel forgets them.
        assert_path(&table, dir, "/entry");
        assert_path(&table, child, "/entry/child");

        // Live lookups now resolve to the replacement leaf.
        let (again, again_generation) = table.add_or_get_leaf(1, name("entry")).unwrap();
        assert_eq!(leaf, again);
        assert_eq!(leaf_generation, again_generation);

        // Leaf replaced by a directory.
        let (new_dir, new_dir_generation) = table.add_or_get_dir(1, name("entry")).unwrap();
        assert_ne!(leaf, new_dir);
        assert_folder_path(&table, new_dir, "/entry");
        assert_path(&table, leaf, "/entry");

        let (dir_again, dir_again_generation) = table.add_or_get_dir(1, name("entry")).unwrap();
        assert_eq!(new_dir, dir_again);
        assert_eq!(new_dir_generation, dir_again_generation);

        // Forgetting the stale chain frees every detached inode.
        assert_eq!(Some(0), table.forget(dir, 1));
        assert_eq!(Some(0), table.forget(child, 1));
        assert_eq!(Some(0), table.forget(leaf, 1));
        assert_no_path(&table, dir);
        assert_no_path(&table, child);
        assert_no_path(&table, leaf);
        assert_path(&table, new_dir, "/entry");
    }

    #[test]
    fn moving_leaf_between_directories_updates_live_binding() {
        let table = INodeTable::new();

        let (left, _) = table.add_dir(1, name("left")).unwrap();
        let (right, _) = table.add_dir(1, name("right")).unwrap();
        let (file, generation) = table.add_leaf(left, name("file")).unwrap();

        assert_eq!(
            Some(()),
            table.rename(left, name("file"), right, name("file"))
        );
        assert_path(&table, file, "/right/file");
        assert_eq!(Some(right), table.get_parent_inode(file));

        let (again, again_generation) = table.add_or_get_leaf(right, name("file")).unwrap();
        assert_eq!(file, again);
        assert_eq!(generation, again_generation);

        let (new_left_file, _) = table.add_or_get_leaf(left, name("file")).unwrap();
        assert_ne!(file, new_left_file);
        assert_path(&table, new_left_file, "/left/file");
    }

    #[test]
    fn unlinking_directory_with_open_descendants_keeps_paths_until_forget_chain() {
        let table = INodeTable::new();

        let (dir, _) = table.add_dir(1, name("dir")).unwrap();
        let (child_dir, _) = table.add_dir(dir, name("child")).unwrap();
        let (leaf, _) = table.add_leaf(child_dir, name("leaf")).unwrap();

        table.unlink(1, name("dir"));

        assert_path(&table, dir, "/dir");
        assert_path(&table, child_dir, "/dir/child");
        assert_path(&table, leaf, "/dir/child/leaf");

        let (new_dir, _) = table.add_or_get_dir(1, name("dir")).unwrap();
        assert_ne!(dir, new_dir);

        assert_eq!(Some(0), table.forget(dir, 1));
        assert_path(&table, dir, "/dir");
        assert_eq!(Some(0), table.forget(child_dir, 1));
        assert_path(&table, child_dir, "/dir/child");
        assert_eq!(Some(0), table.forget(leaf, 1));

        assert_no_path(&table, dir);
        assert_no_path(&table, child_dir);
        assert_no_path(&table, leaf);
        assert_path(&table, new_dir, "/dir");
    }

    #[test]
    fn scripted_model_matches_inode_table_paths() {
        let table = INodeTable::new();
        let mut model = Model::new();

        let (a, _) = table.add_dir(1, name("a")).unwrap();
        model.add(a, 1, "a", ModelKind::Dir);
        let (b, _) = table.add_dir(1, name("b")).unwrap();
        model.add(b, 1, "b", ModelKind::Dir);
        let (a_file, _) = table.add_leaf(a, name("file")).unwrap();
        model.add(a_file, a, "file", ModelKind::Leaf);
        let (sub, _) = table.add_dir(a, name("sub")).unwrap();
        model.add(sub, a, "sub", ModelKind::Dir);
        let (deep, _) = table.add_leaf(sub, name("deep")).unwrap();
        model.add(deep, sub, "deep", ModelKind::Leaf);
        let (b_file, _) = table.add_leaf(b, name("file")).unwrap();
        model.add(b_file, b, "file", ModelKind::Leaf);

        assert_eq!(Some(()), table.rename(a, name("sub"), b, name("moved")));
        model.rename(a, "sub", b, "moved");

        assert_eq!(Some(()), table.rename(b, name("file"), a, name("file")));
        model.rename(b, "file", a, "file");

        table.unlink(b, name("moved"));
        model.unlink(b, "moved");

        model.assert_paths_match(&table);
        assert_path(&table, a_file, "/a/file");
        assert_path(&table, b_file, "/a/file");
        assert_path(&table, deep, "/b/moved/deep");

        let (live_a_file, _) = table.add_or_get_leaf(a, name("file")).unwrap();
        assert_eq!(b_file, live_a_file);

        let (new_moved, _) = table.add_or_get_dir(b, name("moved")).unwrap();
        assert_ne!(sub, new_moved);
        assert_path(&table, new_moved, "/b/moved");
    }

    #[test]
    fn forget_keeps_parent_directory_until_children_are_gone() {
        let table = INodeTable::new();

        let (dir, _) = table.add_dir(1, name("dir")).unwrap();
        let (child, _) = table.add_leaf(dir, name("child")).unwrap();

        assert_eq!(Some(0), table.forget(dir, 1));
        assert_path(&table, dir, "/dir");
        assert_path(&table, child, "/dir/child");

        assert_eq!(Some(0), table.forget(child, 1));
        assert!(table.get_path(child).is_none());
        assert!(table.get_path(dir).is_none());
    }

    #[test]
    fn renaming_parent_directory_updates_descendant_paths() {
        let table = INodeTable::new();

        let (parent, parent_generation) = table.add_dir(1, name("parent")).unwrap();
        let (child_dir, _) = table.add_dir(parent, name("child")).unwrap();
        let (grandchild_dir, _) = table.add_dir(child_dir, name("grandchild")).unwrap();
        let (leaf, _) = table.add_leaf(grandchild_dir, name("leaf")).unwrap();

        assert_eq!(
            Some(()),
            table.rename(1, name("parent"), 1, name("renamed"))
        );

        assert_path(&table, parent, "/renamed");
        assert_folder_path(&table, parent, "/renamed");
        assert_path(&table, child_dir, "/renamed/child");
        assert_folder_path(&table, child_dir, "/renamed/child");
        assert_path(&table, grandchild_dir, "/renamed/child/grandchild");
        assert_folder_path(&table, grandchild_dir, "/renamed/child/grandchild");
        assert_path(&table, leaf, "/renamed/child/grandchild/leaf");
        assert_eq!(Some(parent), table.get_parent_inode(child_dir));
        assert_eq!(Some(grandchild_dir), table.get_parent_inode(leaf));
        assert_eq!(None, table.rename(1, name("parent"), 1, name("again")));

        let (parent_again, generation_again) = table.add_or_get_dir(1, name("renamed")).unwrap();
        assert_eq!(parent, parent_again);
        assert_eq!(parent_generation, generation_again);
    }

    #[test]
    fn moving_directory_to_another_parent_updates_descendant_paths() {
        let table = INodeTable::new();

        let (source, _) = table.add_dir(1, name("source")).unwrap();
        let (destination, _) = table.add_dir(1, name("destination")).unwrap();
        let (child_dir, child_generation) = table.add_dir(source, name("child")).unwrap();
        let (leaf, _) = table.add_leaf(child_dir, name("leaf")).unwrap();

        assert_eq!(
            Some(()),
            table.rename(source, name("child"), destination, name("moved"))
        );

        assert_path(&table, child_dir, "/destination/moved");
        assert_folder_path(&table, child_dir, "/destination/moved");
        assert_path(&table, leaf, "/destination/moved/leaf");
        assert_eq!(Some(destination), table.get_parent_inode(child_dir));
        assert_eq!(Some(child_dir), table.get_parent_inode(leaf));

        let (child_again, generation_again) =
            table.add_or_get_dir(destination, name("moved")).unwrap();
        assert_eq!(child_dir, child_again);
        assert_eq!(child_generation, generation_again);
    }

    #[test]
    fn renaming_directory_does_not_move_path_prefix_siblings() {
        let table = INodeTable::new();

        let (foo, _) = table.add_dir(1, name("foo")).unwrap();
        let (foo_child, _) = table.add_dir(foo, name("child")).unwrap();
        let (foo_file, _) = table.add_leaf(foo, name("file")).unwrap();
        let (fo, _) = table.add_dir(1, name("fo")).unwrap();
        let (foo2, foo2_generation) = table.add_dir(1, name("foo2")).unwrap();
        let (foo_bar, _) = table.add_dir(1, name("foo_bar")).unwrap();

        assert_eq!(Some(()), table.rename(1, name("foo"), 1, name("bar")));

        assert_path(&table, foo, "/bar");
        assert_path(&table, foo_child, "/bar/child");
        assert_path(&table, foo_file, "/bar/file");
        assert_path(&table, fo, "/fo");
        assert_path(&table, foo2, "/foo2");
        assert_folder_path(&table, foo2, "/foo2");
        assert_path(&table, foo_bar, "/foo_bar");
        assert_folder_path(&table, foo_bar, "/foo_bar");

        let (foo2_again, foo2_generation_again) = table.add_or_get_dir(1, name("foo2")).unwrap();
        assert_eq!(foo2, foo2_again);
        assert_eq!(foo2_generation, foo2_generation_again);
    }

    #[test]
    fn rename_over_existing_leaf_keeps_new_name_bound_to_moved_inode() {
        let table = INodeTable::new();

        let (moved, moved_generation) = table.add_leaf(1, name("a")).unwrap();
        let (replaced, _) = table.add_leaf(1, name("b")).unwrap();

        assert_eq!(Some(()), table.rename(1, name("a"), 1, name("b")));
        assert_path(&table, moved, "/b");
        assert_path(&table, replaced, "/b");

        let (live_inode, live_generation) = table.add_or_get_leaf(1, name("b")).unwrap();
        assert_eq!(moved, live_inode);
        assert_eq!(moved_generation, live_generation);

        assert_eq!(Some(0), table.forget(replaced, 1));
        assert!(table.get_path(replaced).is_none());
    }
}
