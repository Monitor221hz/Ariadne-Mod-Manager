use std::{
    ffi::{CString, OsStr, OsString},
    fs::{self, OpenOptions},
    io::{self, Error, ErrorKind},
    os::unix::fs::{FileExt, MetadataExt, PermissionsExt},
    path::Path,
    sync::{Arc, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ariadne_vfs::{
    layer::Provider,
    tree::{
        NodeFlags, NodeId,
        link::{LinkFlags, link_dir},
        writeback::{
            self, CopyUpCoordinator, CopyUpOutcome, CopyUpRole, CreateTarget, TransferSlot,
        },
    },
    vfs::{DiskEntry, SharedVirtualTree, VFSSettings},
};
use camino::{Utf8Path, Utf8PathBuf};
use fuser::{
    Errno, FileAttr, FileHandle, FileType, Filesystem, FopenFlags, Generation, INodeNo,
    OpenAccMode, RenameFlags, TimeOrNow,
};
use hashbrown::HashMap;
use libc::{O_ACCMODE, S_IFMT, S_IFREG};
use parking_lot::RwLock;

use crate::inode_table::{INodeTable, INodeToPath};

const TTL: Duration = Duration::from_secs(1); // 1 second

struct DirEntry {
    ino: INodeNo,
    kind: FileType,
    name: OsString,
}

enum OpenHandle {
    File {
        path: RwLock<String>,
        file: TransferSlot,
        access: OpenAccMode,
    },
    Directory {
        vpath: RwLock<String>,
        node: NodeId,
        entries: OnceLock<Vec<DirEntry>>,
    },
}

struct HandleTable {
    next_fh: u64,
    map: HashMap<u64, Arc<OpenHandle>>,
}

type SharedOpenHandle = Arc<OpenHandle>;

impl HandleTable {
    fn insert(&mut self, handle: SharedOpenHandle) -> FileHandle {
        let fh = self.next_fh;
        self.next_fh += 1;
        self.map.insert(fh, handle);
        FileHandle(fh)
    }
    fn get(&self, fh: FileHandle) -> Option<SharedOpenHandle> {
        self.map.get(&fh.0).cloned()
    }
    fn remove(&mut self, fh: FileHandle) -> Option<SharedOpenHandle> {
        self.map.remove(&fh.0)
    }
    fn files_at(&self, vpath: &str) -> Vec<SharedOpenHandle> {
        self.map
            .values()
            .filter(|handle| {
                matches!(handle.as_ref(),
                        OpenHandle::File { path, .. } if path.read().as_str() == vpath)
            })
            .cloned()
            .collect()
    }

    fn rewrite_paths(&self, old_vpath: &str, new_vpath: &str) {
        for handle in self.map.values() {
            let field = match handle.as_ref() {
                OpenHandle::File { path, .. } => path,
                OpenHandle::Directory { vpath, .. } => vpath,
            };
            let mut guard = field.write();
            let replacement = if guard.as_str() == old_vpath {
                Some(new_vpath.to_owned())
            } else if let Some(rest) = guard.strip_prefix(old_vpath) {
                rest.starts_with('/').then(|| format!("{new_vpath}{rest}"))
            } else {
                None
            };
            if let Some(replacement) = replacement {
                *guard = replacement;
            }
        }
    }
}

fn attr_from_metadata(metadata: &fs::Metadata) -> io::Result<FileAttr> {
    Ok(FileAttr {
        ino: INodeNo(0),
        size: metadata.size(),
        blocks: metadata.blocks(),
        atime: metadata.accessed().unwrap_or(UNIX_EPOCH),
        mtime: metadata.modified().unwrap_or(UNIX_EPOCH),
        ctime: UNIX_EPOCH + Duration::new(metadata.ctime() as u64, metadata.ctime_nsec() as u32),
        crtime: metadata.created().unwrap_or(UNIX_EPOCH),
        kind: FileType::from_std(metadata.file_type())
            .ok_or_else(|| io::Error::from(io::ErrorKind::Unsupported))?,
        perm: (metadata.permissions().mode() & 0o7777) as u16,
        nlink: metadata.nlink() as u32,
        uid: metadata.uid(),
        gid: metadata.gid(),
        rdev: metadata.rdev() as u32,
        blksize: metadata.blksize() as u32,
        flags: 0,
    })
}
fn default_dir_attr() -> FileAttr {
    FileAttr {
        ino: INodeNo(0),
        size: 0,
        blocks: 1,
        atime: UNIX_EPOCH,
        mtime: UNIX_EPOCH,
        ctime: UNIX_EPOCH,
        crtime: UNIX_EPOCH,
        kind: FileType::Directory,
        perm: 0o755,
        nlink: 2,
        uid: unsafe { libc::getuid() },
        gid: unsafe { libc::getgid() },
        rdev: 0,
        flags: 0,
        blksize: 4096,
    }
}
fn open_options_from_acc_mode(access: OpenAccMode) -> OpenOptions {
    let mut options = OpenOptions::new();
    match access {
        OpenAccMode::O_RDONLY => options.read(true),
        OpenAccMode::O_WRONLY => options.write(true),
        OpenAccMode::O_RDWR => options.read(true).write(true),
    };
    options
}
fn open_backing(path: &Utf8Path, access: OpenAccMode) -> io::Result<fs::File> {
    open_options_from_acc_mode(access).open(path)
}

fn errno_from(error: io::Error) -> Errno {
    Errno::from_i32(error.raw_os_error().unwrap_or(libc::EIO))
}

fn cstring(path: &Utf8Path) -> CString {
    CString::new(path.as_str().as_bytes()).expect("paths are NUL-free")
}

fn statvfs(path: &Utf8Path) -> io::Result<libc::statvfs> {
    let c_path = cstring(path);
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut stats) } == 0 {
        Ok(stats)
    } else {
        Err(io::Error::last_os_error())
    }
}

fn to_timespec(time: Option<TimeOrNow>) -> libc::timespec {
    match time {
        None => libc::timespec {
            tv_sec: 0,
            tv_nsec: libc::UTIME_OMIT,
        },
        Some(TimeOrNow::Now) => libc::timespec {
            tv_sec: 0,
            tv_nsec: libc::UTIME_NOW,
        },
        Some(TimeOrNow::SpecificTime(st)) => {
            let since_epoch = st.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO);
            libc::timespec {
                tv_sec: since_epoch.as_secs() as libc::time_t,
                tv_nsec: since_epoch.subsec_nanos() as _,
            }
        }
    }
}

pub struct FuseOverlayFileSystem {
    tree: SharedVirtualTree,
    settings: VFSSettings,
    copies: CopyUpCoordinator,
    inodes: INodeTable,
    handles: RwLock<HandleTable>,
}

impl FuseOverlayFileSystem {
    fn resolve_attr(&self, vpath: &str) -> Result<(bool, FileAttr), io::Error> {
        let (is_dir, backing) = {
            let tree = self.tree.read();
            let Some(node) = tree.find_resolvable(vpath) else {
                return Err(Error::from(ErrorKind::NotFound));
            };
            (tree.is_dir_of(node), tree.data_of(node).cloned())
        };

        let attr = match &backing {
            Some(disk) => attr_from_metadata(&fs::metadata(&disk.path)?)?,
            None => default_dir_attr(),
        };
        Ok((is_dir, attr))
    }

    fn notify_writeback(&self, provider: &Provider, path: &str) {
        if let Some(events) = &self.settings.writeback_events {
            events.send(provider, path);
        }
    }

    fn materialize_placeholder(&self, vpath: &str) -> io::Result<Utf8PathBuf> {
        let mut tree = self.tree.write();
        let Some(provider) = writeback::resolve_create_target(&tree, vpath).map(|t| t.provider)
        else {
            return Err(Error::from(ErrorKind::PermissionDenied));
        };
        let physical = writeback::materialize_dir(&mut tree, vpath)?;
        drop(tree);
        self.notify_writeback(&provider, vpath);
        Ok(physical)
    }

    fn physical_for_attrs(&self, vpath: &str) -> io::Result<Utf8PathBuf> {
        let backing = {
            let tree = self.tree.read();
            let Some(node) = tree.find_resolvable(vpath) else {
                return Err(Error::from(ErrorKind::NotFound));
            };
            tree.data_of(node).cloned()
        };
        match backing {
            Some(disk) => Ok(disk.path.clone()),
            None => self.materialize_placeholder(vpath),
        }
    }

    fn truncate_path(&self, vpath: &str, size: u64) -> io::Result<()> {
        self.copy_up_path(vpath)?;
        let physical = self.physical_for_attrs(vpath)?;
        OpenOptions::new().write(true).open(physical)?.set_len(size)
    }

    fn copy_up_path(&self, path: &str) -> io::Result<Option<Utf8PathBuf>> {
        if !self.settings.copy_up {
            return Ok(None);
        }

        let Some(plan) = ({
            let tree = self.tree.read();
            writeback::plan_copy_up(&tree, path)?
        }) else {
            return Ok(None);
        };

        let Some(target) = plan.target else {
            return Ok(Some(plan.source));
        };

        match self.copies.begin(path) {
            CopyUpRole::Waiter(state) => {
                let outcome = CopyUpCoordinator::wait(&state);
                if outcome.faulted {
                    return self.copy_up_path(path);
                }
                Ok(Some(
                    outcome
                        .replacement
                        .expect("successful copy has a replacement path"),
                ))
            }
            CopyUpRole::Copier => {
                let guard = scopeguard::guard(
                    CopyUpOutcome {
                        replacement: None,
                        faulted: true,
                    },
                    |outcome| self.copies.complete(path, outcome),
                );
                let result = (|| -> io::Result<Utf8PathBuf> {
                    writeback::execute_copy_up(&plan.source, &target.physical)?;

                    let mut tree = self.tree.write();
                    tree.push_file_layer(
                        path,
                        Arc::new(DiskEntry {
                            path: target.physical.clone(),
                        }),
                        NodeFlags::NONE,
                        &target.provider,
                        target.priority.clone(),
                    );
                    Ok(target.physical)
                })();

                self.copies.complete(
                    path,
                    CopyUpOutcome {
                        replacement: result.as_ref().ok().cloned(),
                        faulted: result.is_err(),
                    },
                );
                scopeguard::ScopeGuard::into_inner(guard);

                if result.is_ok() {
                    self.notify_writeback(&target.provider, path);
                }
                result.map(Some)
            }
        }
    }

    fn copy_up(&self, path: &str, access: OpenAccMode, slot: &TransferSlot) -> io::Result<()> {
        let Some(replacement) = self.copy_up_path(path)? else {
            return Ok(());
        };
        if slot.current_path() != replacement {
            slot.swap(open_backing(&replacement, access)?, replacement);
        }
        Ok(())
    }

    fn prepare_create_path(&self, vpath: &str) -> Result<(CreateTarget, Utf8PathBuf), Errno> {
        let mut tree = self.tree.write();
        if tree.find_resolvable(vpath).is_some() {
            return Err(Errno::EEXIST);
        };

        writeback::prepare_create_path(&mut tree, vpath).map_err(errno_from)
    }

    fn create_file(
        &self,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        umask: u32,
        flags: i32,
    ) -> Result<(FileAttr, Generation, OpenHandle), Errno> {
        let Some(entry) = self.inodes.resolve_from_parent(parent.0, name.into()) else {
            return Err(Errno::ENOENT);
        };
        let vpath = entry.full_path();
        let (target, physical) = match self.prepare_create_path(vpath.as_str()) {
            Ok(t) => (t.0, t.1),
            Err(e) => {
                return Err(e);
            }
        };
        let Some(parent_physical) = physical.parent() else {
            return Err(Errno::EACCES);
        };
        if let Err(e) = fs::create_dir_all(parent_physical) {
            return Err(errno_from(e));
        }
        let access = match flags & O_ACCMODE {
            libc::O_WRONLY => OpenAccMode::O_WRONLY,
            libc::O_RDWR => OpenAccMode::O_RDWR,
            _ => OpenAccMode::O_RDONLY,
        };
        let file = if physical.exists() {
            let mut options = open_options_from_acc_mode(access);
            if !matches!(access, OpenAccMode::O_RDONLY) {
                options.create(true).truncate(true);
            }
            options.open(&physical)
        } else if matches!(access, OpenAccMode::O_RDONLY) {
            // std cant read-only create_new
            fs::File::create(&physical).and_then(|_| open_backing(&physical, access))
        } else {
            open_options_from_acc_mode(access)
                .create_new(true)
                .open(&physical)
        };
        let file = file.map_err(errno_from)?;
        let mut tree = self.tree.write();
        tree.push_file_layer(
            vpath.as_str(),
            DiskEntry {
                path: physical.clone(),
            }
            .into(),
            NodeFlags::NONE,
            &target.provider,
            target.priority,
        );
        let Some((_, genr)) = self.inodes.add_leaf(parent.0, name) else {
            return Err(Errno::ENOENT);
        };
        if let Err(e) = fs::set_permissions(&physical, PermissionsExt::from_mode(mode & !umask)) {
            return Err(errno_from(e));
        }
        let metadata = match fs::metadata(&physical) {
            Ok(m) => m,
            Err(e) => return Err(errno_from(e)),
        };
        let attr = match attr_from_metadata(&metadata) {
            Ok(a) => a,
            Err(e) => return Err(errno_from(e)),
        };
        let handle = OpenHandle::File {
            path: vpath.to_string().into(),
            file: TransferSlot::new(file, physical),
            access,
        };
        self.notify_writeback(&target.provider, vpath.as_str());
        Ok((attr, Generation(genr), handle))
    }
}

impl Filesystem for FuseOverlayFileSystem {
    fn lookup(
        &self,
        _req: &fuser::Request,
        parent: fuser::INodeNo,
        name: &std::ffi::OsStr,
        reply: fuser::ReplyEntry,
    ) {
        let Some(entry) = self
            .inodes
            .resolve_from_parent(parent.0, name.to_os_string())
        else {
            reply.error(Errno::ENOENT);
            return;
        };
        let vpath = entry.full_path();
        let (is_dir, attr) = match self.resolve_attr(vpath.as_str()) {
            Ok(resolved) => resolved,
            Err(e) => {
                reply.error(errno_from(e));
                return;
            }
        };
        let bound = if is_dir {
            self.inodes.add_or_get_dir(parent.0, name)
        } else {
            self.inodes.add_or_get_leaf(parent.0, name)
        };
        let Some((ino, generation)) = bound else {
            reply.error(Errno::EIO);
            return;
        };

        let Some(()) = self.inodes.lookup(ino) else {
            reply.error(Errno::EIO);
            return;
        };

        let attr = FileAttr {
            ino: INodeNo(ino),
            ..attr
        };
        reply.entry(&TTL, &attr, Generation(generation));
    }

    fn forget(&self, _req: &fuser::Request, ino: INodeNo, nlookup: u64) {
        let _ = self.inodes.forget(ino.0, nlookup);
    }

    fn getattr(
        &self,
        _req: &fuser::Request,
        ino: INodeNo,
        fh: Option<fuser::FileHandle>,
        reply: fuser::ReplyAttr,
    ) {
        if let Some(fh) = fh {
            let attr = {
                let handle = self.handles.read().get(fh);
                handle.and_then(|handle| match handle.as_ref() {
                    OpenHandle::File { file, .. } => {
                        let snapshot = file.begin_transfer();
                        Some(snapshot.metadata().and_then(|m| attr_from_metadata(&m)))
                    }
                    OpenHandle::Directory { .. } => None,
                })
            };
            if let Some(result) = attr {
                match result {
                    Ok(attr) => {
                        reply.attr(&TTL, &FileAttr { ino, ..attr });
                        return;
                    }
                    Err(e) => {
                        reply.error(errno_from(e));
                        return;
                    }
                }
            }
        }

        let Some(entry) = self.inodes.get_path(ino.0) else {
            reply.error(Errno::ENOENT);
            return;
        };
        let vpath = entry.full_path();

        let (_, attr) = match self.resolve_attr(vpath.as_str()) {
            Ok(resolved) => resolved,
            Err(e) => {
                reply.error(errno_from(e));
                return;
            }
        };

        let attr = FileAttr {
            ino: INodeNo(ino.0),
            ..attr
        };
        reply.attr(&TTL, &attr);
    }

    fn opendir(
        &self,
        _req: &fuser::Request,
        ino: INodeNo,
        _flags: fuser::OpenFlags,
        reply: fuser::ReplyOpen,
    ) {
        let Some(entry) = self.inodes.get_path(ino.0) else {
            reply.error(Errno::ENOENT);
            return;
        };
        let vpath = entry.full_path();
        let tree = self.tree.read();
        let Some(node) = tree.find_resolvable(vpath.as_str()) else {
            reply.error(Errno::ENOENT);
            return;
        };
        if !tree.is_dir_of(node) {
            reply.error(Errno::ENOTDIR);
            return;
        }
        let mut handles = self.handles.write();
        let fh = handles.insert(
            OpenHandle::Directory {
                vpath: RwLock::new(vpath.to_string()),
                node,
                entries: OnceLock::new(),
            }
            .into(),
        );
        reply.opened(fh, FopenFlags::empty());
    }

    fn readdir(
        &self,
        _req: &fuser::Request,
        ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        mut reply: fuser::ReplyDirectory,
    ) {
        let tree = self.tree.read();
        let Some(handle) = self.handles.read().get(fh) else {
            reply.error(Errno::EBADF);
            return;
        };
        let OpenHandle::Directory { node, entries, .. } = handle.as_ref() else {
            reply.error(Errno::ENOTDIR);
            return;
        };
        let list = entries.get_or_init(|| {
            let mut list = vec![
                DirEntry {
                    ino,
                    kind: FileType::Directory,
                    name: OsString::from("."),
                },
                DirEntry {
                    ino: INodeNo(self.inodes.get_parent_inode(ino.0).unwrap_or(ino.0)),
                    kind: FileType::Directory,
                    name: OsString::from(".."),
                },
            ];
            for child in tree.visible_children_of(*node) {
                let name = tree.name_of(child);
                let (bound, kind) = if tree.is_dir_of(child) {
                    (
                        self.inodes.add_or_get_dir(ino.0, OsStr::new(name)),
                        FileType::Directory,
                    )
                } else {
                    (
                        self.inodes.add_or_get_leaf(ino.0, OsStr::new(name)),
                        FileType::RegularFile,
                    )
                };
                if let Some((child_ino, _)) = bound {
                    list.push(DirEntry {
                        ino: INodeNo(child_ino),
                        kind,
                        name: OsString::from(name),
                    });
                }
            }
            list
        });
        for (i, entry) in list.iter().enumerate().skip(offset as usize) {
            if reply.add(entry.ino, (i + 1) as u64, entry.kind, &entry.name) {
                break;
            }
        }
        reply.ok();
    }

    fn releasedir(
        &self,
        _req: &fuser::Request,
        _ino: INodeNo,
        fh: FileHandle,
        _flags: fuser::OpenFlags,
        reply: fuser::ReplyEmpty,
    ) {
        let _ = self.handles.write().remove(fh);
        reply.ok();
    }

    fn open(
        &self,
        _req: &fuser::Request,
        ino: INodeNo,
        flags: fuser::OpenFlags,
        reply: fuser::ReplyOpen,
    ) {
        let Some(entry) = self.inodes.get_path(ino.0) else {
            reply.error(Errno::ENOENT);
            return;
        };
        let vpath = entry.full_path();

        let tree = self.tree.read();
        let Some(node) = tree.find_resolvable(vpath.as_str()) else {
            reply.error(Errno::ENOENT);
            return;
        };
        if tree.is_dir_of(node) {
            reply.error(Errno::EISDIR);
            return;
        }
        let access = flags.acc_mode();

        let Some(entry) = tree.data_of(node).cloned() else {
            reply.error(Errno::EIO);
            return;
        };
        let file = match open_backing(&entry.path, access) {
            Ok(f) => f,
            Err(e) => {
                reply.error(errno_from(e));
                return;
            }
        };
        drop(tree);
        let slot = TransferSlot::new(file, entry.path.clone());
        if flags.0 & libc::O_TRUNC != 0 {
            match self.copy_up(vpath.as_str(), access, &slot) {
                Err(e) => {
                    reply.error(errno_from(e));
                    return;
                }
                _ => {
                    if let Err(e) = slot.begin_transfer().set_len(0) {
                        reply.error(errno_from(e));
                        return;
                    }
                }
            }
        }
        let mut handles = self.handles.write();
        let fh = handles.insert(
            OpenHandle::File {
                path: vpath.to_string().into(),
                file: slot,
                access,
            }
            .into(),
        );
        reply.opened(fh, FopenFlags::empty());
    }

    fn read(
        &self,
        _req: &fuser::Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        size: u32,
        _flags: fuser::OpenFlags,
        _lock_owner: Option<fuser::LockOwner>,
        reply: fuser::ReplyData,
    ) {
        let Some(handle) = self.handles.read().get(fh) else {
            reply.error(Errno::EBADF);
            return;
        };
        let OpenHandle::File { file, .. } = handle.as_ref() else {
            reply.error(Errno::EISDIR);
            return;
        };
        let snapshot = file.begin_transfer();
        let mut buf = vec![0u8; size as usize];
        let bytes_read = match snapshot.read_at(&mut buf, offset) {
            Ok(b) => b,
            Err(e) => {
                reply.error(errno_from(e));
                return;
            }
        };
        reply.data(&buf[..bytes_read]);
    }

    fn release(
        &self,
        _req: &fuser::Request,
        _ino: INodeNo,
        fh: FileHandle,
        _flags: fuser::OpenFlags,
        _lock_owner: Option<fuser::LockOwner>,
        _flush: bool,
        reply: fuser::ReplyEmpty,
    ) {
        let _ = self.handles.write().remove(fh);
        reply.ok();
    }

    fn write(
        &self,
        _req: &fuser::Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        data: &[u8],
        _write_flags: fuser::WriteFlags,
        _flags: fuser::OpenFlags,
        _lock_owner: Option<fuser::LockOwner>,
        reply: fuser::ReplyWrite,
    ) {
        let Some(handle) = self.handles.read().get(fh) else {
            reply.error(Errno::EBADF);
            return;
        };
        let OpenHandle::File { path, file, access } = handle.as_ref() else {
            reply.error(Errno::EISDIR);
            return;
        };
        let vpath = path.read().clone();
        if let Err(e) = self.copy_up(&vpath, *access, file) {
            reply.error(errno_from(e));
            return;
        }

        let snapshot = file.begin_transfer();
        match snapshot.write_at(data, offset) {
            Ok(n) => reply.written(n as u32),
            Err(e) => reply.error(errno_from(e)),
        }
    }

    fn flush(
        &self,
        _req: &fuser::Request,
        _ino: INodeNo,
        fh: FileHandle,
        _lock_owner: fuser::LockOwner,
        reply: fuser::ReplyEmpty,
    ) {
        let Some(handle) = self.handles.read().get(fh) else {
            reply.error(Errno::EBADF);
            return;
        };
        let OpenHandle::File { file, .. } = handle.as_ref() else {
            reply.ok();
            return;
        };

        let snapshot = file.begin_transfer();
        if let Err(e) = snapshot.sync_data() {
            reply.error(errno_from(e));
            return;
        }
        reply.ok();
    }

    fn fsync(
        &self,
        _req: &fuser::Request,
        _ino: INodeNo,
        fh: FileHandle,
        datasync: bool,
        reply: fuser::ReplyEmpty,
    ) {
        let Some(handle) = self.handles.read().get(fh) else {
            reply.error(Errno::EBADF);
            return;
        };
        let OpenHandle::File { file, .. } = handle.as_ref() else {
            reply.ok();
            return;
        };

        let snapshot = file.begin_transfer();

        if let Err(e) = if datasync {
            snapshot.sync_data()
        } else {
            snapshot.sync_all()
        } {
            reply.error(errno_from(e));
            return;
        }

        reply.ok();
    }

    fn mkdir(
        &self,
        _req: &fuser::Request,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        umask: u32,
        reply: fuser::ReplyEntry,
    ) {
        let Some(entry) = self.inodes.resolve_from_parent(parent.0, name.into()) else {
            reply.error(Errno::ENOENT);
            return;
        };
        let vpath = entry.full_path();
        let (target, physical) = match self.prepare_create_path(vpath.as_str()) {
            Ok(t) => (t.0, t.1),
            Err(e) => {
                reply.error(e);
                return;
            }
        };
        if let Err(e) = fs::create_dir_all(&physical) {
            reply.error(errno_from(e));
            return;
        }
        let mut tree = self.tree.write();
        tree.push_dir_layer(
            vpath.as_str(),
            Some(
                DiskEntry {
                    path: physical.clone(),
                }
                .into(),
            ),
            NodeFlags::NONE,
            &target.provider,
            target.priority,
        );

        let Some((_, genr)) = self.inodes.add_dir(parent.0, name) else {
            reply.error(Errno::ENOENT);
            return;
        };
        if let Err(e) = fs::set_permissions(&physical, PermissionsExt::from_mode(mode & !umask)) {
            reply.error(errno_from(e));
            return;
        }
        let metadata = match fs::metadata(&physical) {
            Ok(m) => m,
            Err(e) => {
                reply.error(errno_from(e));
                return;
            }
        };
        let attr = match attr_from_metadata(&metadata) {
            Ok(a) => a,
            Err(e) => {
                reply.error(errno_from(e));
                return;
            }
        };
        self.notify_writeback(&target.provider, vpath.as_str());
        reply.entry(&TTL, &attr, Generation(genr));
    }

    fn create(
        &self,
        _req: &fuser::Request,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        umask: u32,
        flags: i32,
        reply: fuser::ReplyCreate,
    ) {
        match self.create_file(parent, name, mode, umask, flags) {
            Ok(r) => {
                let fh = self.handles.write().insert(r.2.into());
                reply.created(&TTL, &r.0, r.1, fh, FopenFlags::empty());
            }
            Err(e) => reply.error(e),
        }
    }

    fn mknod(
        &self,
        _req: &fuser::Request,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        umask: u32,
        _rdev: u32,
        reply: fuser::ReplyEntry,
    ) {
        if mode & S_IFMT == S_IFREG {
            match self.create_file(parent, name, mode, umask, 0) {
                Ok(r) => reply.entry(&TTL, &r.0, r.1),
                Err(e) => reply.error(e),
            }
        } else {
            reply.error(Errno::ENOSYS);
        }
    }

    fn rmdir(
        &self,
        _req: &fuser::Request,
        parent: INodeNo,
        name: &OsStr,
        reply: fuser::ReplyEmpty,
    ) {
        let Some(entry) = self.inodes.resolve_from_parent(parent.0, name.into()) else {
            reply.error(Errno::ENOENT);
            return;
        };
        let vpath = entry.full_path();
        let mut tree = self.tree.write();
        let Some(node) = tree.find_resolvable(vpath.as_str()) else {
            reply.error(Errno::ENOENT);
            return;
        };
        if !tree.is_dir_of(node) {
            reply.error(Errno::ENOTDIR);
            return;
        }
        if tree.visible_children_of(node).next().is_some() {
            reply.error(Errno::ENOTEMPTY);
            return;
        }
        let Some(target) = writeback::resolve_create_target(&tree, vpath.as_str()) else {
            reply.error(Errno::EACCES);
            return;
        };
        let whiteout = writeback::whiteout_path(&target.physical_path(vpath.as_str()));
        if let Some(w_parent) = whiteout.parent()
            && let Err(e) = fs::create_dir_all(w_parent)
        {
            reply.error(errno_from(e));
            return;
        }
        if let Err(e) = fs::File::create(&whiteout) {
            reply.error(errno_from(e));
            return;
        }
        tree.push_delete_layer(vpath.as_str(), &target.provider, target.priority.clone());
        self.inodes.unlink(parent.0, name);
        self.notify_writeback(&target.provider, vpath.as_str());
        reply.ok();
    }

    fn unlink(
        &self,
        _req: &fuser::Request,
        parent: INodeNo,
        name: &OsStr,
        reply: fuser::ReplyEmpty,
    ) {
        let Some(entry) = self.inodes.resolve_from_parent(parent.0, name.into()) else {
            reply.error(Errno::ENOENT);
            return;
        };
        let vpath = entry.full_path();
        let mut tree = self.tree.write();
        let Some(node) = tree.find_resolvable(vpath.as_str()) else {
            reply.error(Errno::ENOENT);
            return;
        };
        if tree.is_dir_of(node) {
            reply.error(Errno::EISDIR);
            return;
        }
        let Some(target) = writeback::resolve_create_target(&tree, vpath.as_str()) else {
            reply.error(Errno::EACCES);
            return;
        };
        let whiteout = writeback::whiteout_path(&target.physical_path(vpath.as_str()));
        if let Some(w_parent) = whiteout.parent()
            && let Err(e) = fs::create_dir_all(w_parent)
        {
            reply.error(errno_from(e));
            return;
        }
        if let Err(e) = fs::File::create(&whiteout) {
            reply.error(errno_from(e));
            return;
        }
        tree.push_delete_layer(vpath.as_str(), &target.provider, target.priority.clone());
        self.inodes.unlink(parent.0, name);
        self.notify_writeback(&target.provider, vpath.as_str());
        reply.ok();
    }

    fn rename(
        &self,
        _req: &fuser::Request,
        parent: INodeNo,
        name: &OsStr,
        newparent: INodeNo,
        newname: &OsStr,
        flags: fuser::RenameFlags,
        reply: fuser::ReplyEmpty,
    ) {
        if parent == newparent && name == newname {
            reply.ok();
            return;
        }
        let Some(src_entry) = self
            .inodes
            .resolve_from_parent(parent.0, name.to_os_string())
        else {
            reply.error(Errno::ENOENT);
            return;
        };
        let Some(dest_entry) = self
            .inodes
            .resolve_from_parent(newparent.0, newname.to_os_string())
        else {
            reply.error(Errno::ENOENT);
            return;
        };
        let src_vpath = src_entry.full_path();
        let dest_vpath = dest_entry.full_path();
        let tree = self.tree.read();
        let Some(src_node) = tree.find_resolvable(src_vpath.as_str()) else {
            reply.error(Errno::ENOENT);
            return;
        };
        if flags.contains(RenameFlags::RENAME_NOREPLACE)
            && tree.find_resolvable(dest_vpath.as_str()).is_some()
        {
            reply.error(Errno::EEXIST);
            return;
        }
        if flags.contains(RenameFlags::RENAME_WHITEOUT | RenameFlags::RENAME_EXCHANGE) {
            reply.error(Errno::ENOSYS);
            return;
        }

        if tree.is_dir_of(src_node) {
            let Some(sink_root) =
                writeback::find_create_target_root(&tree).and_then(|root| tree.data_of(root))
            else {
                reply.error(Errno::EACCES);
                return;
            };

            let mut stack = vec![src_node];
            while let Some(id) = stack.pop() {
                if let Some(entry) = tree.data_of(id)
                    && !entry.path.starts_with(&sink_root.path)
                {
                    reply.error(Errno::ENOTSUP);
                    return;
                }
                stack.extend(tree.visible_children_of(id));
            }

            let Some(src_backing) = tree.data_of(src_node) else {
                reply.error(Errno::ENOSYS);
                return;
            };

            let src_physical = &src_backing.path;

            let Some(target) = writeback::resolve_create_target(&tree, dest_vpath.as_str()) else {
                reply.error(Errno::EACCES);
                return;
            };
            let dest_physical = target.physical_path(dest_vpath.as_str());

            if let Some(dest_physical_parent) = dest_physical.parent()
                && let Err(e) = fs::create_dir_all(dest_physical_parent)
            {
                reply.error(errno_from(e));
                return;
            }
            if let Err(e) = writeback::remove_whiteout(&dest_physical) {
                reply.error(errno_from(e));
                return;
            }
            if let Err(e) = fs::rename(src_physical, &dest_physical) {
                reply.error(errno_from(e));
                return;
            };
            drop(tree);
            let mut tree = self.tree.write();
            if let Err(e) = link_dir(
                &mut tree,
                &dest_physical,
                dest_vpath.as_str(),
                LinkFlags::RECURSIVE | LinkFlags::WHITEOUTS,
                &target.provider,
                target.priority.clone(),
            ) {
                reply.error(errno_from(e));
                return;
            }
            tree.push_delete_layer(src_vpath.as_str(), &target.provider, target.priority);
            drop(tree);

            let _ = self.inodes.rename(parent.0, name, newparent.0, newname);
            self.handles
                .read()
                .rewrite_paths(src_vpath.as_str(), dest_vpath.as_str());
            self.notify_writeback(&target.provider, src_vpath.as_str());
            reply.ok();
        } else {
            let open_files = self.handles.read().files_at(src_vpath.as_str());
            drop(tree);

            if let Some(first) = open_files.first() {
                let OpenHandle::File { file, access, .. } = first.as_ref() else {
                    unreachable!("files_at only returns file handles")
                };
                if let Err(e) = self.copy_up(src_vpath.as_str(), *access, file) {
                    reply.error(errno_from(e));
                    return;
                }
            } else if let Err(e) = self.copy_up_path(src_vpath.as_str()) {
                reply.error(errno_from(e));
                return;
            }

            let (src_physical, provider, priority, dest_physical) = {
                let tree = self.tree.read();
                let Some(src_node) = tree.find_resolvable(src_vpath.as_str()) else {
                    reply.error(Errno::ENOENT);
                    return;
                };
                let Some(src_backing) = tree.data_of(src_node) else {
                    reply.error(Errno::ENOENT);
                    return;
                };
                let Some(target) = writeback::resolve_create_target(&tree, dest_vpath.as_str())
                else {
                    reply.error(Errno::EACCES);
                    return;
                };
                (
                    src_backing.path.clone(),
                    target.provider.clone(),
                    target.priority.clone(),
                    target.physical_path(dest_vpath.as_str()),
                )
            };

            if let Some(dest_parent) = dest_physical.parent()
                && let Err(e) = fs::create_dir_all(dest_parent)
            {
                reply.error(errno_from(e));
                return;
            }
            if let Err(e) = writeback::remove_whiteout(&dest_physical) {
                reply.error(errno_from(e));
                return;
            }
            if let Err(e) = fs::rename(&src_physical, &dest_physical) {
                reply.error(errno_from(e));
                return;
            }

            let mut tree = self.tree.write();
            tree.push_file_layer(
                dest_vpath.as_str(),
                Arc::new(DiskEntry {
                    path: dest_physical,
                }),
                NodeFlags::NONE,
                &provider,
                priority.clone(),
            );
            tree.push_delete_layer(src_vpath.as_str(), &provider, priority);
            drop(tree);

            let _ = self.inodes.rename(parent.0, name, newparent.0, newname);
            self.handles
                .read()
                .rewrite_paths(src_vpath.as_str(), dest_vpath.as_str());
            self.notify_writeback(&provider, src_vpath.as_str());
            reply.ok();
        }
    }

    fn setattr(
        &self,
        _req: &fuser::Request,
        ino: INodeNo,
        mode: Option<u32>,
        uid: Option<u32>,
        gid: Option<u32>,
        size: Option<u64>,
        atime: Option<TimeOrNow>,
        mtime: Option<TimeOrNow>,
        _ctime: Option<SystemTime>,
        fh: Option<FileHandle>,
        _crtime: Option<SystemTime>,
        _chgtime: Option<SystemTime>,
        _bkuptime: Option<SystemTime>,
        _flags: Option<fuser::BsdFileFlags>,
        reply: fuser::ReplyAttr,
    ) {
        let handle = fh.and_then(|fh| self.handles.read().get(fh));
        let (vpath, slot) = match &handle {
            Some(handle) => match handle.as_ref() {
                OpenHandle::File { path, file, access } => {
                    (path.read().clone(), Some((file, *access)))
                }
                OpenHandle::Directory { vpath, .. } => (vpath.read().clone(), None),
            },
            None => {
                let Some(entry) = self.inodes.get_path(ino.0) else {
                    reply.error(Errno::ENOENT);
                    return;
                };
                (entry.full_path().to_string(), None)
            }
        };

        if let Some(new_size) = size {
            let result = match slot {
                Some((slot, access)) => self
                    .copy_up(&vpath, access, slot)
                    .and_then(|_| slot.begin_transfer().set_len(new_size)),
                None => self.truncate_path(&vpath, new_size),
            };
            if let Err(e) = result {
                reply.error(errno_from(e));
                return;
            }
        }

        let physical = match self.physical_for_attrs(&vpath) {
            Ok(physical) => physical,
            Err(e) => {
                reply.error(errno_from(e));
                return;
            }
        };

        if let Some(mode) = mode
            && let Err(e) = fs::set_permissions(&physical, PermissionsExt::from_mode(mode))
        {
            reply.error(errno_from(e));
            return;
        }

        if uid.is_some() || gid.is_some() {
            let c_path = cstring(&physical);
            let result = unsafe {
                libc::chown(
                    c_path.as_ptr(),
                    uid.unwrap_or(u32::MAX),
                    gid.unwrap_or(u32::MAX),
                )
            };
            if result != 0 {
                reply.error(errno_from(io::Error::last_os_error()));
                return;
            }
        }

        if atime.is_some() || mtime.is_some() {
            let c_path = cstring(&physical);
            let times = [to_timespec(atime), to_timespec(mtime)];
            let result =
                unsafe { libc::utimensat(libc::AT_FDCWD, c_path.as_ptr(), times.as_ptr(), 0) };
            if result != 0 {
                reply.error(errno_from(io::Error::last_os_error()));
                return;
            }
        }

        let attr = match slot {
            Some((slot, _)) => slot
                .begin_transfer()
                .metadata()
                .and_then(|m| attr_from_metadata(&m)),
            None => self.resolve_attr(&vpath).map(|(_, attr)| attr),
        };
        match attr {
            Ok(attr) => reply.attr(&TTL, &FileAttr { ino, ..attr }),
            Err(e) => reply.error(errno_from(e)),
        }
    }

    fn statfs(&self, _req: &fuser::Request, _ino: INodeNo, reply: fuser::ReplyStatfs) {
        let path = {
            let tree = self.tree.read();
            writeback::find_create_target_root(&tree)
                .and_then(|root| tree.data_of(root))
                .map(|entry| entry.path.clone())
        };
        let stats = path.and_then(|path| statvfs(&path).ok());
        match stats {
            Some(s) => reply.statfs(
                s.f_blocks,
                s.f_bfree,
                s.f_bavail,
                s.f_files,
                s.f_ffree,
                s.f_bsize as u32,
                s.f_namemax as u32,
                s.f_frsize as u32,
            ),
            None => reply.statfs(0, 0, 0, 0, 0, 512, 255, 0),
        }
    }

    fn access(
        &self,
        _req: &fuser::Request,
        _ino: INodeNo,
        _mask: fuser::AccessFlags,
        reply: fuser::ReplyEmpty,
    ) {
        reply.ok();
    }

    fn readlink(&self, _req: &fuser::Request, _ino: INodeNo, reply: fuser::ReplyData) {
        reply.error(Errno::ENOSYS);
    }

    fn symlink(
        &self,
        _req: &fuser::Request,
        _parent: INodeNo,
        _link_name: &OsStr,
        _target: &Path,
        reply: fuser::ReplyEntry,
    ) {
        reply.error(Errno::ENOSYS);
    }

    fn link(
        &self,
        _req: &fuser::Request,
        _ino: INodeNo,
        _newparent: INodeNo,
        _newname: &OsStr,
        reply: fuser::ReplyEntry,
    ) {
        reply.error(Errno::ENOSYS);
    }

    fn setxattr(
        &self,
        _req: &fuser::Request,
        _ino: INodeNo,
        _name: &OsStr,
        _value: &[u8],
        _flags: i32,
        _position: u32,
        reply: fuser::ReplyEmpty,
    ) {
        reply.error(Errno::ENOSYS);
    }

    fn getxattr(
        &self,
        _req: &fuser::Request,
        _ino: INodeNo,
        _name: &OsStr,
        _size: u32,
        reply: fuser::ReplyXattr,
    ) {
        reply.error(Errno::ENOSYS);
    }

    fn listxattr(
        &self,
        _req: &fuser::Request,
        _ino: INodeNo,
        _size: u32,
        reply: fuser::ReplyXattr,
    ) {
        reply.error(Errno::ENOSYS);
    }

    fn removexattr(
        &self,
        _req: &fuser::Request,
        _ino: INodeNo,
        _name: &OsStr,
        reply: fuser::ReplyEmpty,
    ) {
        reply.error(Errno::ENOSYS);
    }
}
