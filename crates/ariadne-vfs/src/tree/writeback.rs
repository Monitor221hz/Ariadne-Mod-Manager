//! Write-back operations: create-target resolution, copy-up planning and
//! execution, placeholder materialization, and whiteout handling for session
//! writes.

use std::{
    collections::HashMap,
    fs, io,
    sync::{Arc, Condvar, Mutex, RwLock},
};

use camino::{Utf8Path, Utf8PathBuf};
use uncased::{AsUncased, Uncased};

use crate::{
    layer::{Priority, Provider},
    tree::{NodeFlags, NodeId, VirtualTree, components},
    vfs::{DiskEntry, WHITEOUT_EXT},
};

fn no_create_target() -> io::Error {
    io::Error::from(io::ErrorKind::PermissionDenied)
}

fn poisoned() -> io::Error {
    io::Error::from(io::ErrorKind::Deadlock)
}

pub struct CreateTarget {
    pub node: NodeId,
    pub provider: Provider,
    pub priority: Priority,
    pub root: Utf8PathBuf,
    pub depth: usize,
}

impl CreateTarget {
    pub fn physical_path(&self, path: &str) -> Utf8PathBuf {
        let mut physical = self.root.clone();
        physical.extend(components(path).skip(self.depth));
        physical
    }
}

pub fn resolve_create_target(
    tree: &VirtualTree<Arc<DiskEntry>>,
    path: &str,
) -> Option<CreateTarget> {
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

pub fn find_create_target_root(tree: &VirtualTree<Arc<DiskEntry>>) -> Option<NodeId> {
    fn visit(tree: &VirtualTree<Arc<DiskEntry>>, id: NodeId) -> Option<NodeId> {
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

pub fn prepare_create_path(
    tree: &mut VirtualTree<Arc<DiskEntry>>,
    path: &str,
) -> io::Result<(CreateTarget, Utf8PathBuf)> {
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
                &target.provider,
                target.priority.clone(),
            );
        }
    }

    Ok((target, physical))
}

pub fn materialize_dir(
    tree: &mut VirtualTree<Arc<DiskEntry>>,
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
        &target.provider,
        target.priority,
    );
    Ok(physical)
}

pub struct CopyUpPlan {
    pub source: Utf8PathBuf,

    pub target: Option<CopyUpTarget>,
}

pub struct CopyUpTarget {
    pub physical: Utf8PathBuf,
    pub provider: Provider,
    pub priority: Priority,
}

pub fn plan_copy_up(
    tree: &VirtualTree<Arc<DiskEntry>>,
    path: &str,
) -> io::Result<Option<CopyUpPlan>> {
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

struct SlotInner {
    file: Arc<fs::File>,
    path: Utf8PathBuf,
}

/// A swappable handle to a backing file.
///
/// A transfer snapshots the current file handle by cloning the `Arc`
/// ([`TransferSlot::begin_transfer`]); [`TransferSlot::swap`] replaces the
/// handle for new transfers, while the retired handle stays alive until the
/// last in-flight snapshot on it is dropped.
pub struct TransferSlot(RwLock<SlotInner>);

impl TransferSlot {
    pub fn new(file: fs::File, path: Utf8PathBuf) -> Self {
        Self(RwLock::new(SlotInner {
            file: Arc::new(file),
            path,
        }))
    }

    pub fn begin_transfer(&self) -> io::Result<Arc<fs::File>> {
        Ok(self.0.read().map_err(|_| poisoned())?.file.clone())
    }

    pub fn current_path(&self) -> io::Result<Utf8PathBuf> {
        Ok(self.0.read().map_err(|_| poisoned())?.path.clone())
    }

    pub fn swap(&self, file: fs::File, path: Utf8PathBuf) -> io::Result<Arc<fs::File>> {
        let mut guard = self.0.write().map_err(|_| poisoned())?;
        guard.path = path;
        Ok(std::mem::replace(&mut guard.file, Arc::new(file)))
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

    pub fn begin(&self, path: &str) -> io::Result<CopyUpRole> {
        let mut states = self.states.lock().map_err(|_| poisoned())?;
        if let Some(state) = states.get(path.as_uncased()) {
            return Ok(CopyUpRole::Waiter(state.clone()));
        }
        states.insert(
            Uncased::from_owned(path.to_owned()),
            Arc::new((Mutex::new(None), Condvar::new())),
        );
        Ok(CopyUpRole::Copier)
    }

    pub fn wait(state: &CopyState) -> io::Result<CopyUpOutcome> {
        let (lock, cvar) = &**state;
        let mut guard = lock.lock().map_err(|_| poisoned())?;
        while guard.is_none() {
            guard = cvar.wait(guard).map_err(|_| poisoned())?;
        }
        Ok(guard.clone().expect("completed copy has an outcome"))
    }

    pub fn complete(&self, path: &str, outcome: CopyUpOutcome) {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = states.remove(path.as_uncased()) {
            let (lock, cvar) = &*state;
            if let Ok(mut slot) = lock.lock() {
                *slot = Some(outcome);
            }
            cvar.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        layer::{Priority, Provider},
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
        VirtualTree<Arc<DiskEntry>>,
        Provider,
        Priority,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let out = root.join("out");
        let mod_a = root.join("mod");
        write_file(&out, "keep.txt");
        write_file(&mod_a, "data/file.txt");

        let provider = Provider("out".into());
        let mod_provider = Provider("mod".into());
        let prio = Priority::first();
        let mod_prio = prio.before();

        let mut tree = VirtualTree::new();
        link_dir(
            &mut tree,
            &mod_a,
            "",
            LinkFlags::RECURSIVE,
            &mod_provider,
            mod_prio.clone(),
        )
        .unwrap();
        link_dir(
            &mut tree,
            &out,
            "",
            LinkFlags::RECURSIVE | LinkFlags::CREATE_TARGET,
            &provider,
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
        let provider = Provider("mod".into());
        let tmp = tempfile::tempdir().unwrap();
        let dir = Utf8Path::from_path(tmp.path()).unwrap();
        write_file(dir, "a.txt");
        link_dir(
            &mut tree,
            dir,
            "",
            LinkFlags::RECURSIVE,
            &provider,
            Priority::first(),
        )
        .unwrap();
        assert!(resolve_create_target(&tree, "a.txt").is_none());
    }

    #[test]
    fn prepare_create_path_revives_deleted_ancestors_and_removes_whiteouts() {
        let (_tmp, out, mut tree, provider, prio) = setup();
        tree.push_delete_layer("data/sub", &provider, prio.clone());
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
        assert!(matches!(coord.begin("a.txt").unwrap(), CopyUpRole::Copier));
        let state = match coord.begin("A.txt").unwrap() {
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
        let outcome = CopyUpCoordinator::wait(&state).unwrap();
        assert!(!outcome.faulted);
        assert!(matches!(coord.begin("a.txt").unwrap(), CopyUpRole::Copier));
    }

    #[test]
    fn transfer_slot_swap_updates_path_and_keeps_old_handle() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let a = write_file(root, "a.txt");
        let b = write_file(root, "b.txt");

        let slot = TransferSlot::new(fs::File::open(&a).unwrap(), a.clone());
        assert_eq!(slot.current_path().unwrap(), a);
        let old = slot.swap(fs::File::open(&b).unwrap(), b.clone()).unwrap();
        assert_eq!(slot.current_path().unwrap(), b);

        use std::io::Read as _;
        let mut buf = [0u8; 1];
        (&*old as &fs::File).read(&mut buf).unwrap();
        assert_eq!(buf, *b"x");
    }
}
