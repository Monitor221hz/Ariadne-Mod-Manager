//! Write-back operations: create-target resolution, copy-up planning and
//! execution, placeholder materialization, and whiteout handling for session
//! writes.

use std::{collections::HashMap, fs, io, sync::Arc};

use arc_swap::{ArcSwap, Guard};
use camino::{Utf8Path, Utf8PathBuf};
use parking_lot::{Condvar, Mutex};
use uncased::{AsUncased, Uncased};

use crate::{
    layer::{Priority, Provider},
    tree::{NodeFlags, NodeId, VirtualTree, components},
    vfs::{DiskEntry, SharedDiskEntry, WHITEOUT_EXT},
};

fn no_create_target() -> io::Error {
    io::Error::from(io::ErrorKind::PermissionDenied)
}

pub struct CreateTarget<P: Provider> {
    pub node: NodeId,
    pub provider: P,
    pub priority: Priority,
    pub root: Utf8PathBuf,
    pub depth: usize,
}

impl<P: Provider> CreateTarget<P> {
    pub fn physical_path(&self, path: &str) -> Utf8PathBuf {
        let mut physical = self.root.clone();
        physical.extend(components(path).skip(self.depth));
        physical
    }
}

pub fn resolve_create_target<P: Provider>(
    tree: &VirtualTree<P, SharedDiskEntry>,
    path: &str,
) -> Option<CreateTarget<P>> {
    let root = tree.find("")?;
    let mut target = tree
        .flags_of(root)
        .contains(NodeFlags::CREATE_TARGET)
        .then_some((root, 0usize));
    for (i, id) in tree.walk_resolvable_from(root, path).enumerate() {
        if tree.flags_of(id).contains(NodeFlags::CREATE_TARGET) {
            target = Some((id, i + 1));
        }
    }
    let (node, depth) = target?;
    let layers = tree.layers_of(node);
    Some(CreateTarget {
        node,
        provider: layers.top_provider_owned()?,
        priority: layers.top_priority_owned()?,
        root: tree.data_of(node)?.path.clone(),
        depth,
    })
}

pub fn find_create_target_root<P: Provider>(
    tree: &VirtualTree<P, SharedDiskEntry>,
) -> Option<NodeId> {
    fn visit<P: Provider>(tree: &VirtualTree<P, SharedDiskEntry>, id: NodeId) -> Option<NodeId> {
        if tree.flags_of(id).contains(NodeFlags::CREATE_TARGET) {
            return Some(id);
        }
        tree.children_of(id).find_map(|child| visit(tree, child))
    }
    visit(tree, tree.find("")?)
}

pub fn whiteout_path(physical: &Utf8Path) -> Utf8PathBuf {
    Utf8PathBuf::from(format!("{physical}.{WHITEOUT_EXT}"))
}

pub fn remove_whiteout(physical: &Utf8Path) -> io::Result<()> {
    match fs::remove_file(whiteout_path(physical)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

pub fn prepare_create_path<P: Provider>(
    tree: &mut VirtualTree<P, SharedDiskEntry>,
    path: &str,
) -> io::Result<(CreateTarget<P>, Utf8PathBuf)> {
    let Some(target) = resolve_create_target(tree, path) else {
        return Err(no_create_target());
    };

    let mut physical = target.root.clone();
    let mut virtual_prefix: Option<String> = None;

    let mut rest = components(path).skip(target.depth).peekable();
    while let Some(comp) = rest.next() {
        physical.push(comp);
        remove_whiteout(&physical)?;

        if rest.peek().is_none() {
            break;
        }

        let vprefix = virtual_prefix.get_or_insert_with(|| tree.path_of(target.node));
        if !vprefix.is_empty() {
            vprefix.push('\\');
        }
        vprefix.push_str(comp);
        if tree.find(vprefix).is_some_and(|id| !tree.is_visible_of(id)) {
            tree.push_dir_layer(
                vprefix,
                Some(Arc::new(DiskEntry {
                    path: physical.clone(),
                })),
                NodeFlags::NONE,
                target.provider,
                target.priority.clone(),
            );
        }
    }

    Ok((target, physical))
}

pub fn materialize_dir<P: Provider>(
    tree: &mut VirtualTree<P, SharedDiskEntry>,
    vpath: &str,
) -> io::Result<Utf8PathBuf> {
    let Some(target) = resolve_create_target(tree, vpath) else {
        return Err(no_create_target());
    };
    let physical = target.physical_path(vpath);
    fs::create_dir_all(&physical)?;
    remove_whiteout(&physical)?;
    tree.push_dir_layer(
        vpath,
        Some(Arc::new(DiskEntry {
            path: physical.clone(),
        })),
        NodeFlags::NONE,
        target.provider,
        target.priority,
    );
    Ok(physical)
}

pub struct CopyUpPlan<P: Provider> {
    pub source: Utf8PathBuf,

    pub target: Option<CopyUpTarget<P>>,
}

pub struct CopyUpTarget<P: Provider> {
    pub physical: Utf8PathBuf,
    pub provider: P,
    pub priority: Priority,
}

pub fn plan_copy_up<P: Provider>(
    tree: &VirtualTree<P, SharedDiskEntry>,
    path: &str,
) -> io::Result<Option<CopyUpPlan<P>>> {
    let Some(node) = tree.find_resolvable(path) else {
        return Err(io::Error::from(io::ErrorKind::NotFound));
    };
    let Some(entry) = tree.data_of(node) else {
        return Ok(None);
    };
    let Some(target) = resolve_create_target(tree, path) else {
        return Err(no_create_target());
    };

    let source = entry.path.clone();
    let target = if source.starts_with(&target.root) {
        None
    } else {
        Some(CopyUpTarget {
            physical: target.physical_path(path),
            provider: target.provider,
            priority: target.priority,
        })
    };
    Ok(Some(CopyUpPlan { source, target }))
}

pub fn execute_copy_up(source: &Utf8Path, target: &Utf8Path) -> io::Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(source, target)?;
    remove_whiteout(target)
}

pub struct SlotInner {
    pub file: Arc<fs::File>,
    pub path: Utf8PathBuf,
}

impl std::ops::Deref for SlotInner {
    type Target = fs::File;
    fn deref(&self) -> &fs::File {
        &self.file
    }
}

/// A swappable handle to a backing file. all 3 of the following must hold
///
/// 1. A transfer snapshots the current file handle by cloning the `Arc`
/// 2. ([`TransferSlot::begin_transfer`]); [`TransferSlot::swap`] replaces the handle for new transfers
/// 3. the retired handle stays alive until the last in-flight snapshot on it is dropped.
pub struct TransferSlot(ArcSwap<SlotInner>);

impl TransferSlot {
    pub fn new(file: fs::File, path: Utf8PathBuf) -> Self {
        Self(ArcSwap::from_pointee(SlotInner {
            file: Arc::new(file),
            path,
        }))
    }

    pub fn begin_transfer(&self) -> Guard<Arc<SlotInner>> {
        self.0.load()
    }

    pub fn current_path(&self) -> Utf8PathBuf {
        self.0.load().path.clone()
    }

    pub fn swap(&self, file: fs::File, path: Utf8PathBuf) -> Arc<fs::File> {
        let old = self.0.swap(Arc::new(SlotInner {
            file: Arc::new(file),
            path,
        }));
        old.file.clone()
    }
}

#[derive(Debug, Clone)]
pub struct CopyUpOutcome {
    pub replacement: Option<Utf8PathBuf>,
    pub faulted: bool,
}

type CopyState = Arc<(Mutex<Option<CopyUpOutcome>>, Condvar)>;

pub enum CopyUpRole {
    Copier,
    Waiter(CopyState),
}

#[derive(Default)]
pub struct CopyUpCoordinator {
    states: Mutex<HashMap<Uncased<'static>, CopyState>>,
}

impl CopyUpCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin(&self, path: &str) -> CopyUpRole {
        let mut states = self.states.lock();
        if let Some(state) = states.get(path.as_uncased()) {
            return CopyUpRole::Waiter(state.clone());
        }
        states.insert(
            Uncased::from_owned(path.to_owned()),
            Arc::new((Mutex::new(None), Condvar::new())),
        );
        CopyUpRole::Copier
    }

    pub fn wait(state: &CopyState) -> CopyUpOutcome {
        let (lock, cvar) = &**state;
        let mut guard = lock.lock();
        while guard.is_none() {
            cvar.wait(&mut guard);
        }
        guard.clone().expect("completed copy has an outcome")
    }

    pub fn complete(&self, path: &str, outcome: CopyUpOutcome) {
        let mut states = self.states.lock();
        if let Some(state) = states.remove(path.as_uncased()) {
            let (lock, cvar) = &*state;
            *lock.lock() = Some(outcome);
            cvar.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        layer::{Priority, ProviderId},
        tree::link::{LinkFlags, link_dir},
    };
    use camino::Utf8Path;

    fn write_file(root: &Utf8Path, rel: &str) -> Utf8PathBuf {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"x").unwrap();
        path
    }

    fn setup() -> (
        tempfile::TempDir,
        Utf8PathBuf,
        VirtualTree<ProviderId, SharedDiskEntry>,
        ProviderId,
        Priority,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let out = root.join("out");
        let mod_a = root.join("mod");
        write_file(&out, "keep.txt");
        write_file(&mod_a, "data/file.txt");

        let provider = ProviderId::new();
        let mod_provider = ProviderId::new();
        let prio = Priority::first();
        let mod_prio = prio.before();

        let mut tree = VirtualTree::new();
        link_dir(
            &mut tree,
            &mod_a,
            "",
            LinkFlags::RECURSIVE,
            mod_provider,
            mod_prio.clone(),
        )
        .unwrap();
        link_dir(
            &mut tree,
            &out,
            "",
            LinkFlags::RECURSIVE | LinkFlags::CREATE_TARGET,
            provider,
            prio.clone(),
        )
        .unwrap();
        (tmp, out, tree, provider, prio)
    }

    #[test]
    fn resolve_create_target_finds_flagged_root() {
        let (_tmp, out, tree, provider, _) = setup();
        let target = resolve_create_target(&tree, "data/file.txt").unwrap();
        assert_eq!(target.provider, provider);
        assert_eq!(target.root, out);
        assert_eq!(target.depth, 0);
    }

    #[test]
    fn resolve_create_target_none_without_flag() {
        let mut tree = VirtualTree::new();
        let provider = ProviderId::new();
        let tmp = tempfile::tempdir().unwrap();
        let dir = Utf8Path::from_path(tmp.path()).unwrap();
        write_file(dir, "a.txt");
        link_dir(
            &mut tree,
            dir,
            "",
            LinkFlags::RECURSIVE,
            provider,
            Priority::first(),
        )
        .unwrap();
        assert!(resolve_create_target(&tree, "a.txt").is_none());
    }

    #[test]
    fn prepare_create_path_revives_deleted_ancestors_and_removes_whiteouts() {
        let (_tmp, out, mut tree, provider, prio) = setup();
        tree.push_delete_layer("data/sub", provider, prio.clone());
        fs::write(out.join("data.snip"), b"").unwrap();

        let (_target, physical) = prepare_create_path(&mut tree, "data/sub/new.txt").unwrap();
        assert_eq!(physical, out.join("data/sub/new.txt"));
        assert!(!out.join("data.snip").exists());
        assert!(tree.is_visible_of(tree.find("data/sub").unwrap()));
    }

    #[test]
    fn materialize_dir_creates_and_backs_placeholder() {
        let (_tmp, out, mut tree, _provider, _prio) = setup();
        let placeholder = tree.pseudo_dir_all("fresh/dir");
        assert!(tree.data_of(placeholder).is_none());

        let physical = materialize_dir(&mut tree, "fresh/dir").unwrap();
        assert_eq!(physical, out.join("fresh/dir"));
        assert!(physical.is_dir());
        let node = tree.find("fresh/dir").unwrap();
        assert_eq!(tree.data_of(node).unwrap().path, physical);
    }

    #[test]
    fn plan_copy_up_cases() {
        let (_tmp, _out, mut tree, _, _) = setup();

        let plan = plan_copy_up(&tree, "data/file.txt").unwrap().unwrap();
        assert!(plan.target.is_some());

        let plan = plan_copy_up(&tree, "keep.txt").unwrap().unwrap();
        assert!(plan.target.is_none());

        tree.pseudo_dir_all("fresh");
        assert!(plan_copy_up(&tree, "fresh").unwrap().is_none());
    }

    #[test]
    fn coordinator_single_copier_then_waiter() {
        let coord = CopyUpCoordinator::new();
        assert!(matches!(coord.begin("a.txt"), CopyUpRole::Copier));
        let state = match coord.begin("A.txt") {
            CopyUpRole::Waiter(state) => state,
            CopyUpRole::Copier => panic!("second begin must wait"),
        };
        coord.complete(
            "a.txt",
            CopyUpOutcome {
                replacement: Some(Utf8PathBuf::from("/sink/a.txt")),
                faulted: false,
            },
        );
        let outcome = CopyUpCoordinator::wait(&state);
        assert!(!outcome.faulted);
        assert!(matches!(coord.begin("a.txt"), CopyUpRole::Copier));
    }

    #[test]
    fn transfer_slot_swap_updates_path_and_keeps_old_handle() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let a = write_file(root, "a.txt");
        let b = write_file(root, "b.txt");

        let slot = TransferSlot::new(fs::File::open(&a).unwrap(), a.clone());
        assert_eq!(slot.current_path(), a);
        let old = slot.swap(fs::File::open(&b).unwrap(), b.clone());
        assert_eq!(slot.current_path(), b);

        use std::io::Read as _;
        let mut buf = [0u8; 1];
        (&*old as &fs::File).read(&mut buf).unwrap();
        assert_eq!(buf, *b"x");
    }
}
