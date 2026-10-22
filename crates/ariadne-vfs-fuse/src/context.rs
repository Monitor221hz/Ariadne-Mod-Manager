use std::{
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io::{self, Error, ErrorKind},
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    sync::{Arc, OnceLock},
    time::{Duration, UNIX_EPOCH},
};

use ariadne_vfs::{
    layer::Provider,
    tree::{
        NodeFlags, NodeId,
        writeback::{
            self, CopyUpCoordinator, CopyUpOutcome, CopyUpRole, CreateTarget, TransferSlot,
        },
    },
    vfs::{DiskEntry, SharedVirtualTree, VFSSettings},
};
use camino::{Utf8Path, Utf8PathBuf};
use fuser::{
    Errno, FileAttr, FileHandle, FileType, Filesystem, FopenFlags, Generation, INodeNo, OpenAccMode,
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
    map: HashMap<u64, Arc<OpenHandle>>, // fh -> open file/dir state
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

    fn copy_up(&self, path: &str, access: OpenAccMode, slot: &TransferSlot) -> io::Result<()> {
        if !self.settings.copy_up {
            return Ok(());
        }

        let Some(plan) = ({
            let tree = self.tree.read();
            writeback::plan_copy_up(&tree, path)?
        }) else {
            return Ok(());
        };

        let Some(target) = plan.target else {
            // rebind the handle if it still points at the pre-copy-up file
            if slot.current_path() != plan.source {
                slot.swap(open_backing(&plan.source, access)?, plan.source);
            }
            return Ok(());
        };

        match self.copies.begin(path) {
            CopyUpRole::Waiter(state) => {
                let outcome = CopyUpCoordinator::wait(&state);
                if outcome.faulted {
                    return self.copy_up(path, access, slot);
                }
                let replacement = outcome
                    .replacement
                    .expect("successful copy has a replacement path");
                slot.swap(open_backing(&replacement, access)?, replacement);
                Ok(())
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

                    slot.swap(
                        open_backing(&target.physical, access)?,
                        target.physical.clone(),
                    );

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
                result.map(|_| ())
            }
        }
    }

    fn prepare_create_path(&self, vpath: &str) -> Result<(CreateTarget, Utf8PathBuf), Errno> {
        let mut tree = self.tree.write();
        if tree.find_resolvable(vpath).is_some() {
            return Err(Errno::EEXIST);
        };

        writeback::prepare_create_path(&mut tree, vpath).map_err(|e| errno_from(e))
    }

    fn create_file(
        &self,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        umask: u32,
        flags: i32,
    ) -> Result<(FileAttr, Generation, FileHandle), Errno> {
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
        let file_result = if physical.exists() {
            OpenOptions::new()
                .custom_flags(flags & O_ACCMODE)
                .create(true)
                .truncate(true)
                .open(&physical)
        } else {
            OpenOptions::new().create_new(true).open(&physical)
        }; // toctou?
        let file = match file_result {
            Ok(f) => f,
            Err(e) => return Err(errno_from(e)),
        };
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

        let Ok(metadata) = fs::metadata(&physical) else {
            return Err(Errno::NO_XATTR);
        };
        let Ok(attr) = attr_from_metadata(&metadata) else {
            return Err(Errno::NO_XATTR);
        };
        if let Err(e) = fs::set_permissions(&physical, PermissionsExt::from_mode(mode & !umask)) {
            return Err(errno_from(e));
        }
        let fh = self.handles.write().insert(
            OpenHandle::File {
                path: vpath.to_string().into(),
                file: TransferSlot::new(file, physical),
                access: OpenAccMode::O_RDWR,
            }
            .into(),
        );
        self.notify_writeback(&target.provider, vpath.as_str());
        Ok((attr, Generation(genr), fh))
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
        let Ok(metadata) = fs::metadata(&physical) else {
            reply.error(Errno::NO_XATTR);
            return;
        };
        let Ok(attr) = attr_from_metadata(&metadata) else {
            reply.error(Errno::NO_XATTR);
            return;
        };
        if let Err(e) = fs::set_permissions(physical, PermissionsExt::from_mode(mode & !umask)) {
            reply.error(errno_from(e));
            return;
        }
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
            Ok(r) => reply.created(&TTL, &r.0, r.1, r.2, FopenFlags::empty()),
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
        let tree = self.tree.read();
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
        let _ = fs::create_dir_all(&whiteout);
        let _ = fs::File::create(&whiteout);
        let mut tree = self.tree.write();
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
        let tree = self.tree.read();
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
        let _ = fs::create_dir_all(&whiteout);
        let _ = fs::File::create(&whiteout);
        let mut tree = self.tree.write();
        tree.push_delete_layer(vpath.as_str(), &target.provider, target.priority.clone());
        self.inodes.unlink(parent.0, name);
        self.notify_writeback(&target.provider, vpath.as_str());
        reply.ok();
    }
}
