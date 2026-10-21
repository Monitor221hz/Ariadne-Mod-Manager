use std::{
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io::{self, Error, ErrorKind},
    option,
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    sync::{Arc, OnceLock},
    time::{Duration, UNIX_EPOCH},
};

use ariadne_vfs::{
    layer::Provider,
    tree::{
        NodeFlags, NodeId,
        writeback::{self, CopyUpCoordinator, CopyUpOutcome, CopyUpRole, TransferSlot},
    },
    vfs::{DiskEntry, SharedVirtualTree, VFSSettings},
};
use camino::{Utf8Path, Utf8PathBuf};
use fuser::{
    Errno, FileAttr, FileHandle, FileType, Filesystem, FopenFlags, Generation, INodeNo, OpenAccMode,
};
use hashbrown::HashMap;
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
    map: HashMap<u64, OpenHandle>, // fh -> open file/dir state
}

impl HandleTable {
    fn insert(&mut self, handle: OpenHandle) -> FileHandle {
        let fh = self.next_fh;
        self.next_fh += 1;
        self.map.insert(fh, handle);
        FileHandle(fh)
    }
    fn get(&self, fh: FileHandle) -> Option<&OpenHandle> {
        self.map.get(&fh.0)
    }
    fn remove(&mut self, fh: FileHandle) -> Option<OpenHandle> {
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
fn open_backing(path: &Utf8Path, access: OpenAccMode) -> io::Result<fs::File> {
    let mut options = OpenOptions::new();
    match access {
        OpenAccMode::O_RDONLY => options.read(true),
        OpenAccMode::O_WRONLY => options.write(true),
        OpenAccMode::O_RDWR => options.read(true).write(true),
    }
    .open(path)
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
                let handles = self.handles.read();
                handles.get(fh).and_then(|handle| match handle {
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
        let fh = handles.insert(OpenHandle::Directory {
            vpath: RwLock::new(vpath.to_string()),
            node,
            entries: OnceLock::new(),
        });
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
        let handles = self.handles.read();
        let Some(handle) = handles.get(fh) else {
            reply.error(Errno::EBADF);
            return;
        };
        let OpenHandle::Directory { node, entries, .. } = handle else {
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
                    let _ = slot.begin_transfer().set_len(0);
                }
            }
        }
        let mut handles = self.handles.write();
        let fh = handles.insert(OpenHandle::File {
            path: vpath.to_string().into(),
            file: slot,
            access,
        });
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
        let handles = self.handles.read();
        let Some(handle) = handles.get(fh) else {
            reply.error(Errno::EBADF);
            return;
        };
        let OpenHandle::File { file, .. } = handle else {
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
}
