use std::{
    fs,
    io::{self, Error, ErrorKind},
    os::unix::fs::{MetadataExt, PermissionsExt},
    time::{Duration, UNIX_EPOCH},
};

use ariadne_vfs::{
    tree::{
        NodeId,
        writeback::{CopyUpCoordinator, TransferSlot},
    },
    vfs::{SharedVirtualTree, VFSSettings},
};
use fuser::{Errno, FileAttr, FileHandle, FileType, Filesystem, Generation, INodeNo};
use hashbrown::HashMap;
use parking_lot::RwLock;

use crate::inode_table::{INodeTable, INodeToPath};

const TTL: Duration = Duration::from_secs(1); // 1 second

pub enum OpenHandle {
    File {
        path: RwLock<String>,
        file: TransferSlot,
    },
    Directory {
        vpath: RwLock<String>,
        node: NodeId,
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
}
