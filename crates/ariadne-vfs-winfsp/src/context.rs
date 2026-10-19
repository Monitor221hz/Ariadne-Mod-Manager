use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::ErrorKind,
    os::windows::{
        fs::{FileExt, MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
        raw::HANDLE,
    },
    sync::{
        Arc, Condvar, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
};

use ariadne_vfs::{
    layer::{Priority, Provider},
    tree::{
        NodeFlags, NodeId, VirtualTree, components,
        link::{LinkFlags, link_dir},
    },
    vfs::{DiskEntry, SharedVirtualTree, VFSSettings, WHITEOUT_EXT},
    wildcard,
};
use camino::{Utf8Path, Utf8PathBuf};
use uncased::{AsUncased, Uncased};
use windows::{
    Wdk::Storage::FileSystem::{
        FILE_ALLOCATION_INFORMATION, FILE_DIRECTORY_FILE, FileAllocationInformation,
        NtQuerySecurityObject, NtSetInformationFile, NtSetSecurityObject,
    },
    Win32::{
        Foundation::{
            STATUS_ACCESS_DENIED, STATUS_CANNOT_DELETE, STATUS_DIRECTORY_NOT_EMPTY,
            STATUS_FILE_IS_A_DIRECTORY, STATUS_NOT_A_DIRECTORY, STATUS_NOT_SUPPORTED,
            STATUS_OBJECT_NAME_COLLISION, STATUS_OBJECT_NAME_NOT_FOUND,
        },
        Security::{
            DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
            PSECURITY_DESCRIPTOR,
        },
        Storage::FileSystem::{
            FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
            FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_FLAG_RANDOM_ACCESS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            FILE_WRITE_ATTRIBUTES, FileBasicInfo, MOVE_FILE_FLAGS, MOVEFILE_REPLACE_EXISTING,
            MoveFileExW, READ_CONTROL, SetFileInformationByHandle, WRITE_DAC, WRITE_OWNER,
        },
        System::IO::IO_STATUS_BLOCK,
    },
    core::HSTRING,
};
use winfsp::{
    FspError, U16CStr,
    constants::FspCleanupFlags,
    filesystem::{
        DirBuffer, DirInfo, DirMarker, FileInfo, FileSecurity, FileSystemContext, VolumeInfo,
        WideNameInfo,
    },
    host::VolumeParams,
};
use winfsp_sys::{FILE_ACCESS_RIGHTS, FILE_FLAGS_AND_ATTRIBUTES};

type Result<T> = winfsp::Result<T>;

const ALLOCATION_UNIT: u64 = 4096;

/// Default `FileInfoTimeout`/`DirInfoTimeout` from the C# `OverlayFileSystemOptions`.
const DEFAULT_INFO_TIMEOUT_MS: u32 = 60_000;

pub fn lfs_get_security(
    handle: HANDLE,
    security_information: u32,
    security_descriptor: PSECURITY_DESCRIPTOR,
    security_descriptor_length: u32,
) -> winfsp::Result<u32> {
    let mut length_needed = 0;

    unsafe {
        NtQuerySecurityObject(
            windows::Win32::Foundation::HANDLE(handle),
            security_information,
            Some(security_descriptor),
            security_descriptor_length,
            &mut length_needed,
        )
        .ok()?;
    }

    Ok(length_needed)
}

pub fn lfs_set_security(
    handle: HANDLE,
    security_information: u32,
    security_descriptor: PSECURITY_DESCRIPTOR,
) -> winfsp::Result<()> {
    unsafe {
        NtSetSecurityObject(
            windows::Win32::Foundation::HANDLE(handle),
            security_information,
            security_descriptor,
        )
        .ok()?;
    }
    Ok(())
}

pub fn lfs_set_allocation_size(handle: HANDLE, new_size: u64) -> winfsp::Result<()> {
    let mut iosb: std::mem::MaybeUninit<IO_STATUS_BLOCK> = std::mem::MaybeUninit::zeroed();
    let info = FILE_ALLOCATION_INFORMATION {
        AllocationSize: new_size as i64,
    };
    unsafe {
        NtSetInformationFile(
            windows::Win32::Foundation::HANDLE(handle),
            iosb.as_mut_ptr(),
            &info as *const _ as *const std::ffi::c_void,
            size_of::<FILE_ALLOCATION_INFORMATION>() as u32,
            FileAllocationInformation,
        )
        .ok()?;
    }
    Ok(())
}

struct CreateTarget {
    node: NodeId,
    provider: Provider,
    priority: Priority,
    root: Utf8PathBuf,
    depth: usize,
}

fn resolve_create_target(tree: &VirtualTree<Arc<DiskEntry>>, path: &str) -> Option<CreateTarget> {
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

fn open_backing(path: &Utf8Path, access: u32) -> Result<fs::File> {
    OpenOptions::new()
        .access_mode(access)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
        .custom_flags(FILE_FLAG_RANDOM_ACCESS.0)
        .open(path)
        .map_err(|io| FspError::IO(io.kind()))
}

fn set_basic_info_on_handle(
    handle: HANDLE,
    attributes: u32,
    creation_time: u64,
    last_access_time: u64,
    last_write_time: u64,
    change_time: u64,
) -> Result<()> {
    let info = FILE_BASIC_INFO {
        CreationTime: creation_time as i64,
        LastAccessTime: last_access_time as i64,
        LastWriteTime: last_write_time as i64,
        ChangeTime: change_time as i64,
        FileAttributes: attributes,
    };
    unsafe {
        SetFileInformationByHandle(
            windows::Win32::Foundation::HANDLE(handle),
            FileBasicInfo,
            &info as *const _ as *const _,
            size_of::<FILE_BASIC_INFO>() as u32,
        )
        .map_err(|e| FspError::HRESULT(e.code().0))
    }
}

fn set_basic_info_at_path(
    path: &Utf8Path,
    attributes: u32,
    creation_time: u64,
    last_access_time: u64,
    last_write_time: u64,
    change_time: u64,
) -> Result<()> {
    let file = OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES.0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path)
        .map_err(|io| FspError::IO(io.kind()))?;
    set_basic_info_on_handle(
        file.as_raw_handle(),
        attributes,
        creation_time,
        last_access_time,
        last_write_time,
        change_time,
    )
}

struct CopyState {
    replacement: Option<Utf8PathBuf>,
    faulted: bool,
}

pub struct OverlayFileSystem {
    tree: SharedVirtualTree,
    settings: VFSSettings,
    copies: Mutex<HashMap<Uncased<'static>, Arc<(Mutex<Option<CopyState>>, Condvar)>>>,
}

fn find_create_target_root(tree: &VirtualTree<Arc<DiskEntry>>) -> Option<NodeId> {
    fn visit(tree: &VirtualTree<Arc<DiskEntry>>, id: NodeId) -> Option<NodeId> {
        if tree.flags_of(id).contains(NodeFlags::CREATE_TARGET) {
            return Some(id);
        }
        tree.children_of(id).find_map(|child| visit(tree, child))
    }
    visit(tree, tree.find("")?)
}

impl OverlayFileSystem {
    pub fn new(tree: SharedVirtualTree, settings: VFSSettings) -> Self {
        Self {
            tree,
            settings,
            copies: Mutex::new(HashMap::new()),
        }
    }

    pub fn volume_params(&self) -> VolumeParams {
        let mut params = VolumeParams::new();
        params
            .sector_size(ALLOCATION_UNIT as u16)
            .sectors_per_allocation_unit(1)
            .max_component_length(255)
            .file_info_timeout(DEFAULT_INFO_TIMEOUT_MS)
            .dir_info_timeout(DEFAULT_INFO_TIMEOUT_MS)
            .case_sensitive_search(false)
            .case_preserved_names(true)
            .unicode_on_disk(true)
            .persistent_acls(true)
            .post_cleanup_when_modified_only(true)
            .pass_query_directory_pattern(true)
            .flush_and_purge_on_cleanup(true)
            .volume_serial_number(0);

        // Volume creation time comes from the create-target root, if any.
        if let Ok(tree) = self.tree.read()
            && let Some(root) = find_create_target_root(&tree)
            && let Some(entry) = tree.data_of(root)
            && let Ok(metadata) = fs::metadata(&entry.path)
        {
            params.volume_creation_time(metadata.creation_time());
        }

        params
    }

    fn materialize_placeholder(&self, vpath: &str) -> Result<Utf8PathBuf> {
        let mut tree = self
            .tree
            .write()
            .map_err(|_| FspError::IO(ErrorKind::Deadlock))?;
        let Some(target) = resolve_create_target(&tree, vpath) else {
            return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED.0));
        };

        let mut physical = target.root.clone();
        physical.extend(components(vpath).skip(target.depth));
        fs::create_dir_all(&physical).map_err(|io| FspError::IO(io.kind()))?;

        let marker = format!("{physical}.{WHITEOUT_EXT}");
        if let Err(io) = fs::remove_file(&marker)
            && io.kind() != ErrorKind::NotFound
        {
            return Err(FspError::IO(io.kind()));
        }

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

    fn copy_up(&self, path: &str, access: u32, slot: &TransferSlot) -> Result<()> {
        if !self.settings.copy_up {
            return Ok(());
        }

        let (source, target_physical, provider, priority) = {
            let tree = self
                .tree
                .read()
                .map_err(|_| FspError::IO(ErrorKind::Deadlock))?;
            let Some(node) = tree.find_resolvable(path) else {
                return Err(FspError::IO(ErrorKind::NotFound));
            };
            let Some(entry) = tree.data_of(node) else {
                return Ok(());
            };
            let Some(target) = resolve_create_target(&tree, path) else {
                return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED.0));
            };
            if entry.path.starts_with(&target.root) {
                return Ok(()); // already in the sink
            }
            let mut target_physical = target.root.clone();
            target_physical.extend(components(path).skip(target.depth));
            (
                entry.path.clone(),
                target_physical,
                target.provider,
                target.priority,
            )
        };

        let mut copies = self
            .copies
            .lock()
            .map_err(|_| FspError::IO(ErrorKind::Deadlock))?;
        if let Some(state) = copies.get(path.as_uncased()) {
            let state = state.clone();
            drop(copies);

            let (lock, cvar) = &*state;
            let mut guard = lock.lock().map_err(|_| FspError::IO(ErrorKind::Deadlock))?;
            while guard.is_none() {
                guard = cvar
                    .wait(guard)
                    .map_err(|_| FspError::IO(ErrorKind::Deadlock))?;
            }
            let (faulted, replacement) = {
                let outcome = guard.as_ref().expect("completed copy has an outcome");
                (outcome.faulted, outcome.replacement.clone())
            };
            drop(guard);

            if faulted {
                // one condvar wait, then at most one copy attempt, then return. Depth 2 max for an uncontended retry.
                return self.copy_up(path, access, slot);
            }
            let replacement = replacement.expect("successful copy has a replacement path");
            slot.swap(open_backing(&replacement, access)?)?;
            return Ok(());
        }

        copies.insert(
            Uncased::from_owned(path.to_owned()),
            Arc::new((Mutex::new(None), Condvar::new())),
        );
        drop(copies);

        let result = (|| -> Result<Utf8PathBuf> {
            if let Some(parent) = target_physical.parent() {
                fs::create_dir_all(parent).map_err(|io| FspError::IO(io.kind()))?;
            }
            fs::copy(&source, &target_physical).map_err(|io| FspError::IO(io.kind()))?;

            let marker = format!("{target_physical}.{WHITEOUT_EXT}");
            if let Err(io) = fs::remove_file(&marker)
                && io.kind() != ErrorKind::NotFound
            {
                return Err(FspError::IO(io.kind()));
            }

            slot.swap(open_backing(&target_physical, access)?)?;

            let mut tree = self
                .tree
                .write()
                .map_err(|_| FspError::IO(ErrorKind::Deadlock))?;
            tree.push_file_layer(
                path,
                Arc::new(DiskEntry {
                    path: target_physical.clone(),
                }),
                NodeFlags::NONE,
                &provider,
                priority,
            );
            Ok(target_physical)
        })();

        let mut copies = self
            .copies
            .lock()
            .map_err(|_| FspError::IO(ErrorKind::Deadlock))?;
        if let Some(state) = copies.remove(path.as_uncased()) {
            let (lock, cvar) = &*state;
            if let Ok(mut outcome) = lock.lock() {
                *outcome = Some(match &result {
                    Ok(replacement) => CopyState {
                        replacement: Some(replacement.clone()),
                        faulted: false,
                    },
                    Err(_) => CopyState {
                        replacement: None,
                        faulted: true,
                    },
                });
            }
            cvar.notify_all();
        }

        result.map(|_| ())
    }
}

fn file_info_from_metadata(metadata: &fs::Metadata) -> FileInfo {
    let file_size = if metadata.is_dir() { 0 } else { metadata.len() };
    let last_write_time = metadata.last_write_time();
    FileInfo {
        file_attributes: metadata.file_attributes(),
        file_size,
        allocation_size: file_size.div_ceil(ALLOCATION_UNIT) * ALLOCATION_UNIT,
        creation_time: metadata.creation_time(),
        last_access_time: metadata.last_access_time(),
        last_write_time,
        change_time: last_write_time,
        ..Default::default()
    }
}

pub struct TransferSlot(RwLock<Arc<fs::File>>);

impl TransferSlot {
    fn new(file: fs::File) -> Self {
        Self(RwLock::new(Arc::new(file)))
    }

    fn begin_transfer(&self) -> Result<Arc<fs::File>> {
        Ok(self
            .0
            .read()
            .map_err(|_| FspError::IO(ErrorKind::Deadlock))?
            .clone())
    }

    fn swap(&self, file: fs::File) -> Result<Arc<fs::File>> {
        let mut guard = self
            .0
            .write()
            .map_err(|_| FspError::IO(ErrorKind::Deadlock))?;
        Ok(std::mem::replace(&mut *guard, Arc::new(file)))
    }
}

fn file_info_for_node(tree: &VirtualTree<Arc<DiskEntry>>, id: NodeId) -> winfsp::Result<FileInfo> {
    match tree.data_of(id) {
        Some(entry) => {
            let metadata = fs::metadata(&entry.path).map_err(|io| FspError::IO(io.kind()))?;
            Ok(file_info_from_metadata(&metadata))
        }
        None => Ok(FileInfo {
            file_attributes: FILE_ATTRIBUTE_DIRECTORY.0,
            ..Default::default()
        }),
    }
}

pub enum OpenHandle {
    File {
        path: RwLock<String>,
        access: u32,
        file: TransferSlot,
        pending_delete: AtomicBool,
    },
    Directory {
        vpath: RwLock<String>,
        node: NodeId,
        path: RwLock<Option<Utf8PathBuf>>,
        dir_buffer: DirBuffer,
        pending_delete: AtomicBool,
    },
}

impl OpenHandle {
    fn pending_delete(&self) -> &AtomicBool {
        match self {
            OpenHandle::File { pending_delete, .. } => pending_delete,
            OpenHandle::Directory { pending_delete, .. } => pending_delete,
        }
    }
}

impl FileSystemContext for OverlayFileSystem {
    type FileContext = OpenHandle;

    fn get_volume_info(&self, out_volume_info: &mut VolumeInfo) -> Result<()> {
        out_volume_info.set_volume_label("Ariadne");
        Ok(())
    }

    fn get_security_by_name(
        &self,
        file_name: &U16CStr,
        security_descriptor: Option<&mut [std::ffi::c_void]>,
        reparse_point_resolver: impl FnOnce(&U16CStr) -> Option<FileSecurity>,
    ) -> Result<FileSecurity> {
        if let Some(security) = reparse_point_resolver(file_name) {
            return Ok(security);
        }

        let path = file_name.to_string_lossy();
        let tree = self
            .tree
            .read()
            .map_err(|_| FspError::IO(ErrorKind::Deadlock))?;

        let Some(node) = tree.find_resolvable(&path) else {
            return Err(FspError::IO(ErrorKind::NotFound));
        };

        let Some(entry) = tree.data_of(node) else {
            return Ok(FileSecurity {
                reparse: false,
                sz_security_descriptor: 0,
                attributes: FILE_ATTRIBUTE_DIRECTORY.0,
            });
        };

        let file = OpenOptions::new()
            .access_mode(READ_CONTROL.0)
            .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
            .open(&entry.path)
            .map_err(|io| FspError::IO(io.kind()))?;

        let attributes = file
            .metadata()
            .map_err(|io| FspError::IO(io.kind()))?
            .file_attributes();

        let needed_size = if let Some(security_descriptor) = security_descriptor {
            lfs_get_security(
                file.as_raw_handle(),
                (OWNER_SECURITY_INFORMATION
                    | GROUP_SECURITY_INFORMATION
                    | DACL_SECURITY_INFORMATION)
                    .0,
                PSECURITY_DESCRIPTOR(security_descriptor.as_mut_ptr()),
                security_descriptor.len() as u32,
            )?
        } else {
            0
        };

        Ok(FileSecurity {
            reparse: false,
            sz_security_descriptor: needed_size as u64,
            attributes,
        })
    }

    fn open(
        &self,
        file_name: &U16CStr,
        _create_options: u32,
        granted_access: FILE_ACCESS_RIGHTS,
        file_info: &mut winfsp::filesystem::OpenFileInfo,
    ) -> winfsp::Result<Self::FileContext> {
        let path = file_name.to_string_lossy();
        let tree = self
            .tree
            .read()
            .map_err(|_| FspError::IO(ErrorKind::Deadlock))?;

        let Some(node) = tree.find_resolvable(&path) else {
            return Err(FspError::IO(ErrorKind::NotFound));
        };

        let entry = tree.data_of(node);

        let handle = if tree.is_dir_of(node) {
            match entry {
                Some(entry) => {
                    let metadata =
                        fs::metadata(&entry.path).map_err(|io| FspError::IO(io.kind()))?;
                    *file_info.as_mut() = file_info_from_metadata(&metadata);
                    OpenHandle::Directory {
                        vpath: RwLock::new(path),
                        node,
                        path: RwLock::new(Some(entry.path.clone())),
                        dir_buffer: DirBuffer::new(),
                        pending_delete: AtomicBool::new(false),
                    }
                }
                None => {
                    *file_info.as_mut() = FileInfo {
                        file_attributes: FILE_ATTRIBUTE_DIRECTORY.0,
                        ..Default::default()
                    };
                    OpenHandle::Directory {
                        vpath: RwLock::new(path),
                        node,
                        path: RwLock::new(None),
                        dir_buffer: DirBuffer::new(),
                        pending_delete: AtomicBool::new(false),
                    }
                }
            }
        } else {
            let Some(entry) = entry else {
                return Err(FspError::IO(ErrorKind::NotFound));
            };

            let file = OpenOptions::new()
                .access_mode(granted_access)
                .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
                .custom_flags(FILE_FLAG_RANDOM_ACCESS.0)
                .open(&entry.path)
                .map_err(|io| FspError::IO(io.kind()))?;

            let metadata = file.metadata().map_err(|io| FspError::IO(io.kind()))?;
            *file_info.as_mut() = file_info_from_metadata(&metadata);

            OpenHandle::File {
                path: RwLock::new(path),
                access: granted_access,
                file: TransferSlot::new(file),
                pending_delete: AtomicBool::new(false),
            }
        };

        Ok(handle)
    }

    fn create(
        &self,
        file_name: &U16CStr,
        create_options: u32,
        granted_access: FILE_ACCESS_RIGHTS,
        file_attributes: FILE_FLAGS_AND_ATTRIBUTES,
        security_descriptor: Option<&[std::ffi::c_void]>,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        _extra_buffer_is_reparse_point: bool,
        file_info: &mut winfsp::filesystem::OpenFileInfo,
    ) -> winfsp::Result<Self::FileContext> {
        use std::fmt::Write as _;

        let path = file_name.to_string_lossy();
        let mut tree = self
            .tree
            .write()
            .map_err(|_| FspError::IO(ErrorKind::Deadlock))?;

        if tree.find_resolvable(&path).is_some() {
            return Err(FspError::IO(ErrorKind::AlreadyExists));
        }

        let Some(CreateTarget {
            node: target,
            provider,
            priority,
            root: target_root,
            depth,
        }) = resolve_create_target(&tree, &path)
        else {
            return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED.0));
        };

        let mut physical = target_root.clone();
        let mut virtual_prefix: Option<String> = None;
        let mut marker = String::new();

        let mut rest = components(&path).skip(depth).peekable();
        while let Some(comp) = rest.next() {
            physical.push(comp);

            marker.clear();
            let _ = write!(marker, "{physical}.{WHITEOUT_EXT}");
            if let Err(io) = fs::remove_file(&marker)
                && io.kind() != ErrorKind::NotFound
            {
                return Err(FspError::IO(io.kind()));
            }

            if rest.peek().is_none() {
                break;
            }

            let vprefix = virtual_prefix.get_or_insert_with(|| tree.path_of(target));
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
                    &provider,
                    priority.clone(),
                );
            }
        }
        drop(rest);

        let security = |handle: HANDLE| -> winfsp::Result<()> {
            if let Some(sd) = security_descriptor {
                lfs_set_security(
                    handle,
                    (OWNER_SECURITY_INFORMATION
                        | GROUP_SECURITY_INFORMATION
                        | DACL_SECURITY_INFORMATION)
                        .0,
                    PSECURITY_DESCRIPTOR(sd.as_ptr().cast_mut()),
                )?;
            }
            Ok(())
        };

        if create_options & FILE_DIRECTORY_FILE.0 != 0 {
            if physical.exists() {
                return Err(FspError::IO(ErrorKind::AlreadyExists));
            }
            fs::create_dir_all(&physical).map_err(|io| FspError::IO(io.kind()))?;

            let dir = OpenOptions::new()
                .access_mode((READ_CONTROL | WRITE_DAC | WRITE_OWNER).0)
                .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
                .open(&physical)
                .map_err(|io| FspError::IO(io.kind()))?;
            security(dir.as_raw_handle())?;

            let node = tree.push_dir_layer(
                &path,
                Some(Arc::new(DiskEntry {
                    path: physical.clone(),
                })),
                NodeFlags::NONE,
                &provider,
                priority,
            );

            let metadata = fs::metadata(&physical).map_err(|io| FspError::IO(io.kind()))?;
            *file_info.as_mut() = file_info_from_metadata(&metadata);

            Ok(OpenHandle::Directory {
                vpath: RwLock::new(path),
                node,
                path: RwLock::new(Some(physical)),
                dir_buffer: DirBuffer::new(),
                pending_delete: AtomicBool::new(false),
            })
        } else {
            if let Some(parent) = physical.parent() {
                fs::create_dir_all(parent).map_err(|io| FspError::IO(io.kind()))?;
            }

            let mut options = OpenOptions::new();
            options
                .access_mode(granted_access | FILE_WRITE_ATTRIBUTES.0)
                .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
                .custom_flags(FILE_FLAG_RANDOM_ACCESS.0);
            if physical.exists() {
                options.create(true).truncate(true);
            } else {
                options.create_new(true);
            }
            let file = options
                .open(&physical)
                .map_err(|io| FspError::IO(io.kind()))?;
            security(file.as_raw_handle())?;
            set_basic_info_on_handle(
                file.as_raw_handle(),
                file_attributes | FILE_ATTRIBUTE_ARCHIVE.0,
                0,
                0,
                0,
                0,
            )?;

            tree.push_file_layer(
                &path,
                Arc::new(DiskEntry {
                    path: physical.clone(),
                }),
                NodeFlags::NONE,
                &provider,
                priority,
            );

            let metadata = file.metadata().map_err(|io| FspError::IO(io.kind()))?;
            *file_info.as_mut() = file_info_from_metadata(&metadata);

            Ok(OpenHandle::File {
                path: RwLock::new(path),
                access: granted_access | FILE_WRITE_ATTRIBUTES.0,
                file: TransferSlot::new(file),
                pending_delete: AtomicBool::new(false),
            })
        }
    }

    fn overwrite(
        &self,
        context: &Self::FileContext,
        file_attributes: u32,
        replace_file_attributes: bool,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        file_info: &mut FileInfo,
    ) -> Result<()> {
        match context {
            OpenHandle::File {
                path,
                access,
                file: slot,
                ..
            } => {
                let path = path.read().map_err(|_| FspError::IO(ErrorKind::Deadlock))?;
                self.copy_up(&path, *access, slot)?;
                drop(path);

                let file = slot.begin_transfer()?;
                let metadata = file.metadata().map_err(|io| FspError::IO(io.kind()))?;

                let attributes = if replace_file_attributes {
                    file_attributes | FILE_ATTRIBUTE_ARCHIVE.0
                } else if file_attributes != 0 {
                    metadata.file_attributes() | file_attributes | FILE_ATTRIBUTE_ARCHIVE.0
                } else {
                    0
                };
                if attributes != 0 {
                    set_basic_info_on_handle(file.as_raw_handle(), attributes, 0, 0, 0, 0)?;
                }

                file.set_len(0).map_err(|io| FspError::IO(io.kind()))?;

                let metadata = file.metadata().map_err(|io| FspError::IO(io.kind()))?;
                *file_info = file_info_from_metadata(&metadata);
                Ok(())
            }
            OpenHandle::Directory { path, .. } => {
                let guard = path.read().map_err(|_| FspError::IO(ErrorKind::Deadlock))?;
                if let Some(path) = guard.as_ref()
                    && file_attributes != 0
                {
                    let metadata = fs::metadata(path).map_err(|io| FspError::IO(io.kind()))?;
                    let attributes = if replace_file_attributes {
                        file_attributes | FILE_ATTRIBUTE_ARCHIVE.0
                    } else {
                        metadata.file_attributes() | file_attributes | FILE_ATTRIBUTE_ARCHIVE.0
                    };
                    set_basic_info_at_path(path, attributes, 0, 0, 0, 0)?;
                }
                drop(guard);
                self.get_file_info(context, file_info)
            }
        }
    }

    fn set_file_size(
        &self,
        context: &Self::FileContext,
        new_size: u64,
        set_allocation_size: bool,
        file_info: &mut FileInfo,
    ) -> Result<()> {
        let OpenHandle::File {
            path,
            access,
            file: slot,
            ..
        } = context
        else {
            return Err(FspError::NTSTATUS(STATUS_FILE_IS_A_DIRECTORY.0));
        };

        let path = path.read().map_err(|_| FspError::IO(ErrorKind::Deadlock))?;
        self.copy_up(&path, *access, slot)?;
        drop(path);

        let file = slot.begin_transfer()?;
        let len = file.metadata().map_err(|io| FspError::IO(io.kind()))?.len();

        if !set_allocation_size || len > new_size {
            file.set_len(new_size)
                .map_err(|io| FspError::IO(io.kind()))?;
        } else {
            // allocation-only grow: reserve without moving EOF for games that prealloc?
            lfs_set_allocation_size(file.as_raw_handle(), new_size)?;
        }

        let metadata = file.metadata().map_err(|io| FspError::IO(io.kind()))?;
        *file_info = file_info_from_metadata(&metadata);
        Ok(())
    }

    fn set_basic_info(
        &self,
        context: &Self::FileContext,
        file_attributes: u32,
        creation_time: u64,
        last_access_time: u64,
        last_write_time: u64,
        last_change_time: u64,
        file_info: &mut FileInfo,
    ) -> Result<()> {
        let attributes = if file_attributes == u32::MAX {
            0
        } else if file_attributes == 0 {
            FILE_ATTRIBUTE_NORMAL.0
        } else {
            file_attributes
        };

        match context {
            OpenHandle::File { file: slot, .. } => {
                let file = slot.begin_transfer()?;
                set_basic_info_on_handle(
                    file.as_raw_handle(),
                    attributes,
                    creation_time,
                    last_access_time,
                    last_write_time,
                    last_change_time,
                )?;
                let metadata = file.metadata().map_err(|io| FspError::IO(io.kind()))?;
                *file_info = file_info_from_metadata(&metadata);
                Ok(())
            }
            OpenHandle::Directory { vpath, path, .. } => {
                let mut guard = path
                    .write()
                    .map_err(|_| FspError::IO(ErrorKind::Deadlock))?;
                if guard.is_none() {
                    let vpath = vpath
                        .read()
                        .map_err(|_| FspError::IO(ErrorKind::Deadlock))?;
                    *guard = Some(self.materialize_placeholder(&vpath)?);
                }
                let physical = guard.as_ref().expect("placeholder was materialized");
                set_basic_info_at_path(
                    physical,
                    attributes,
                    creation_time,
                    last_access_time,
                    last_write_time,
                    last_change_time,
                )?;
                let metadata = fs::metadata(physical).map_err(|io| FspError::IO(io.kind()))?;
                *file_info = file_info_from_metadata(&metadata);
                Ok(())
            }
        }
    }

    fn flush(&self, context: Option<&Self::FileContext>, file_info: &mut FileInfo) -> Result<()> {
        let Some(context) = context else {
            // no whole-volume flush
            *file_info = FileInfo::default();
            return Ok(());
        };
        if let OpenHandle::File { file: slot, .. } = context {
            slot.begin_transfer()?
                .sync_data()
                .map_err(|io| FspError::IO(io.kind()))?;
        }
        self.get_file_info(context, file_info)
    }

    fn set_delete(
        &self,
        context: &Self::FileContext,
        file_name: &U16CStr,
        delete_file: bool,
    ) -> Result<()> {
        let pending = context.pending_delete();

        if !delete_file {
            pending.store(false, Ordering::Relaxed);
            return Ok(());
        }

        let path = file_name.to_string_lossy();
        let tree = self
            .tree
            .read()
            .map_err(|_| FspError::IO(ErrorKind::Deadlock))?;

        let Some(node) = tree.find_resolvable(&path) else {
            return Err(FspError::NTSTATUS(STATUS_CANNOT_DELETE.0));
        };
        if tree.is_dir_of(node) && tree.visible_children_of(node).next().is_some() {
            return Err(FspError::NTSTATUS(STATUS_DIRECTORY_NOT_EMPTY.0));
        }

        pending.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn cleanup(&self, context: &Self::FileContext, file_name: Option<&U16CStr>, flags: u32) {
        if !FspCleanupFlags::FspCleanupDelete.is_flagged(flags) {
            return;
        }
        let Some(file_name) = file_name else {
            return;
        };
        context.pending_delete().store(false, Ordering::Relaxed);

        let _ = (|| -> Result<()> {
            let path = file_name.to_string_lossy();
            let mut tree = self
                .tree
                .write()
                .map_err(|_| FspError::IO(ErrorKind::Deadlock))?;

            let Some(target) = resolve_create_target(&tree, &path) else {
                return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED.0));
            };

            let mut whiteout = target.root.clone();
            whiteout.extend(components(&path).skip(target.depth));
            let whiteout = format!("{whiteout}.{WHITEOUT_EXT}");

            if let Some(parent) = Utf8Path::new(&whiteout).parent() {
                fs::create_dir_all(parent).map_err(|io| FspError::IO(io.kind()))?;
            }
            fs::File::create(&whiteout).map_err(|io| FspError::IO(io.kind()))?;

            tree.push_delete_layer(&path, &target.provider, target.priority);
            Ok(())
        })();
    }

    fn rename(
        &self,
        context: &Self::FileContext,
        file_name: &U16CStr,
        new_file_name: &U16CStr,
        replace_if_exists: bool,
    ) -> Result<()> {
        let old_path = file_name.to_string_lossy();
        let new_path = new_file_name.to_string_lossy();

        match context {
            OpenHandle::File {
                path,
                access,
                file: slot,
                ..
            } => {
                {
                    let guard = path.read().map_err(|_| FspError::IO(ErrorKind::Deadlock))?;
                    self.copy_up(&guard, *access, slot)?;
                }

                let mut tree = self
                    .tree
                    .write()
                    .map_err(|_| FspError::IO(ErrorKind::Deadlock))?;

                let Some(src_node) = tree.find_resolvable(&old_path) else {
                    return Err(FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND.0));
                };
                let Some(src_entry) = tree.data_of(src_node) else {
                    return Err(FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND.0));
                };
                let src_physical = src_entry.path.clone();

                let Some(target) = resolve_create_target(&tree, &new_path) else {
                    return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED.0));
                };
                let mut dest_physical = target.root.clone();
                dest_physical.extend(components(&new_path).skip(target.depth));

                if let Some(parent) = dest_physical.parent() {
                    fs::create_dir_all(parent).map_err(|io| FspError::IO(io.kind()))?;
                }
                let marker = format!("{dest_physical}.{WHITEOUT_EXT}");
                if let Err(io) = fs::remove_file(&marker)
                    && io.kind() != ErrorKind::NotFound
                {
                    return Err(FspError::IO(io.kind()));
                }

                unsafe {
                    MoveFileExW(
                        &HSTRING::from(src_physical.as_str()),
                        &HSTRING::from(dest_physical.as_str()),
                        if replace_if_exists {
                            MOVEFILE_REPLACE_EXISTING
                        } else {
                            MOVE_FILE_FLAGS(0)
                        },
                    )
                    .map_err(|e| FspError::HRESULT(e.code().0))?;
                }

                tree.push_file_layer(
                    &new_path,
                    Arc::new(DiskEntry {
                        path: dest_physical,
                    }),
                    NodeFlags::NONE,
                    &target.provider,
                    target.priority.clone(),
                );
                tree.push_delete_layer(&old_path, &target.provider, target.priority);
                drop(tree);

                *path
                    .write()
                    .map_err(|_| FspError::IO(ErrorKind::Deadlock))? = new_path;
                Ok(())
            }
            OpenHandle::Directory { vpath, path, .. } => {
                let (src_physical, dest_physical, provider, priority) = {
                    let tree = self
                        .tree
                        .read()
                        .map_err(|_| FspError::IO(ErrorKind::Deadlock))?;

                    let Some(src_node) = tree.find_resolvable(&old_path) else {
                        return Err(FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND.0));
                    };

                    let Some(sink_root) =
                        find_create_target_root(&tree).and_then(|root| tree.data_of(root))
                    else {
                        return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED.0));
                    };

                    let mut stack = vec![src_node];
                    while let Some(id) = stack.pop() {
                        if let Some(entry) = tree.data_of(id)
                            && !entry.path.starts_with(&sink_root.path)
                        {
                            return Err(FspError::NTSTATUS(STATUS_NOT_SUPPORTED.0));
                        }
                        stack.extend(tree.visible_children_of(id));
                    }

                    let Some(src_entry) = tree.data_of(src_node) else {
                        return Err(FspError::NTSTATUS(STATUS_NOT_SUPPORTED.0));
                    };

                    let Some(target) = resolve_create_target(&tree, &new_path) else {
                        return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED.0));
                    };
                    let mut dest_physical = target.root.clone();
                    dest_physical.extend(components(&new_path).skip(target.depth));

                    (
                        src_entry.path.clone(),
                        dest_physical,
                        target.provider,
                        target.priority,
                    )
                };

                if let Some(parent) = dest_physical.parent() {
                    fs::create_dir_all(parent).map_err(|io| FspError::IO(io.kind()))?;
                }
                let marker = format!("{dest_physical}.{WHITEOUT_EXT}");
                if let Err(io) = fs::remove_file(&marker)
                    && io.kind() != ErrorKind::NotFound
                {
                    return Err(FspError::IO(io.kind()));
                }

                if dest_physical.exists() {
                    if !replace_if_exists {
                        return Err(FspError::NTSTATUS(STATUS_OBJECT_NAME_COLLISION.0));
                    }
                    fs::remove_dir_all(&dest_physical).map_err(|io| FspError::IO(io.kind()))?;
                }

                unsafe {
                    MoveFileExW(
                        &HSTRING::from(src_physical.as_str()),
                        &HSTRING::from(dest_physical.as_str()),
                        MOVE_FILE_FLAGS(0),
                    )
                    .map_err(|e| FspError::HRESULT(e.code().0))?;
                }

                let mut tree = self
                    .tree
                    .write()
                    .map_err(|_| FspError::IO(ErrorKind::Deadlock))?;
                link_dir(
                    &mut tree,
                    &dest_physical,
                    &new_path,
                    LinkFlags::RECURSIVE | LinkFlags::WHITEOUTS,
                    &provider,
                    priority.clone(),
                )
                .map_err(|io| FspError::IO(io.kind()))?;
                tree.push_delete_layer(&old_path, &provider, priority);
                drop(tree);

                *vpath
                    .write()
                    .map_err(|_| FspError::IO(ErrorKind::Deadlock))? = new_path;
                *path
                    .write()
                    .map_err(|_| FspError::IO(ErrorKind::Deadlock))? = Some(dest_physical);
                Ok(())
            }
        }
    }

    fn get_security(
        &self,
        context: &Self::FileContext,
        security_descriptor: Option<&mut [std::ffi::c_void]>,
    ) -> Result<u64> {
        let Some(security_descriptor) = security_descriptor else {
            return Ok(0);
        };

        let mask =
            (OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION).0;
        let len = security_descriptor.len() as u32;
        let ptr = PSECURITY_DESCRIPTOR(security_descriptor.as_mut_ptr());

        let needed = match context {
            OpenHandle::File { file: slot, .. } => {
                lfs_get_security(slot.begin_transfer()?.as_raw_handle(), mask, ptr, len)?
            }
            OpenHandle::Directory { vpath, path, .. } => {
                let mut guard = path
                    .write()
                    .map_err(|_| FspError::IO(ErrorKind::Deadlock))?;
                if guard.is_none() {
                    let vpath = vpath
                        .read()
                        .map_err(|_| FspError::IO(ErrorKind::Deadlock))?;
                    *guard = Some(self.materialize_placeholder(&vpath)?);
                }
                let physical = guard.as_ref().expect("placeholder was materialized");

                let dir = OpenOptions::new()
                    .access_mode(READ_CONTROL.0)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
                    .open(physical)
                    .map_err(|io| FspError::IO(io.kind()))?;
                lfs_get_security(dir.as_raw_handle(), mask, ptr, len)?
            }
        };

        Ok(needed as u64)
    }

    fn close(&self, context: Self::FileContext) {
        drop(context);
    }

    fn read(&self, context: &Self::FileContext, buffer: &mut [u8], offset: u64) -> Result<u32> {
        match context {
            OpenHandle::File { file, .. } => {
                let file = file.begin_transfer()?;

                // past-EOF yields 0 bytes, WinFSP treats as end-of-file
                let bytes_read = file
                    .seek_read(buffer, offset)
                    .map_err(|io| FspError::IO(io.kind()))?;
                Ok(bytes_read as u32)
            }
            OpenHandle::Directory { .. } => Err(FspError::NTSTATUS(STATUS_FILE_IS_A_DIRECTORY.0)),
        }
    }

    fn write(
        &self,
        context: &Self::FileContext,
        mut buffer: &[u8],
        offset: u64,
        write_to_eof: bool,
        constrained_io: bool,
        file_info: &mut FileInfo,
    ) -> Result<u32> {
        let OpenHandle::File {
            path,
            access,
            file: slot,
            ..
        } = context
        else {
            return Err(FspError::NTSTATUS(STATUS_FILE_IS_A_DIRECTORY.0));
        };

        let path = path.read().map_err(|_| FspError::IO(ErrorKind::Deadlock))?;
        self.copy_up(&path, *access, slot)?;
        drop(path);

        let file = slot.begin_transfer()?;
        let len = file.metadata().map_err(|io| FspError::IO(io.kind()))?.len();

        if constrained_io {
            if offset >= len {
                *file_info = FileInfo::default();
                return Ok(0);
            }
            if offset + buffer.len() as u64 > len {
                buffer = &buffer[..(len - offset) as usize];
            }
        }

        let target = if write_to_eof { len } else { offset };
        let written = file
            .seek_write(buffer, target)
            .map_err(|io| FspError::IO(io.kind()))?;

        let metadata = file.metadata().map_err(|io| FspError::IO(io.kind()))?;
        *file_info = file_info_from_metadata(&metadata);
        Ok(written as u32)
    }

    fn read_directory(
        &self,
        context: &Self::FileContext,
        pattern: Option<&U16CStr>,
        marker: DirMarker,
        buffer: &mut [u8],
    ) -> Result<u32> {
        let OpenHandle::Directory {
            node, dir_buffer, ..
        } = context
        else {
            return Err(FspError::NTSTATUS(STATUS_NOT_A_DIRECTORY.0));
        };

        if let Ok(dirlock) = dir_buffer.acquire(marker.is_none(), None) {
            let tree = self
                .tree
                .read()
                .map_err(|_| FspError::IO(ErrorKind::Deadlock))?;

            let pattern = pattern.map(|p| {
                let p = p.to_string_lossy();
                if p.contains('"') {
                    p.replace('"', ".")
                } else {
                    p
                }
            });

            let mut dirinfo = DirInfo::<255>::new();
            let mut name_buf: Vec<u16> = Vec::new();

            for (name, id) in [(".", *node), ("..", tree.parent_of(*node).unwrap_or(*node))] {
                dirinfo.reset();
                name_buf.clear();
                name_buf.extend(name.encode_utf16());
                dirinfo.set_name_raw(name_buf.as_slice())?;
                *dirinfo.file_info_mut() = file_info_for_node(&tree, id)?;
                dirlock.write(&mut dirinfo)?;
            }

            for child in tree.visible_children_of(*node) {
                let name = tree.name_of(child);
                if let Some(pattern) = &pattern
                    && !wildcard::is_match(name, pattern)
                {
                    continue;
                }

                dirinfo.reset();
                name_buf.clear();
                name_buf.extend(name.encode_utf16());
                dirinfo.set_name_raw(name_buf.as_slice())?;
                *dirinfo.file_info_mut() = file_info_for_node(&tree, child)?;
                dirlock.write(&mut dirinfo)?;
            }
        }

        Ok(dir_buffer.read(marker, buffer))
    }

    fn get_file_info(&self, context: &Self::FileContext, file_info: &mut FileInfo) -> Result<()> {
        match context {
            OpenHandle::File { file, .. } => {
                let metadata = file
                    .begin_transfer()?
                    .metadata()
                    .map_err(|io| FspError::IO(io.kind()))?;
                *file_info = file_info_from_metadata(&metadata);
            }
            OpenHandle::Directory { path, .. } => {
                let guard = path.read().map_err(|_| FspError::IO(ErrorKind::Deadlock))?;
                *file_info = match guard.as_ref() {
                    Some(path) => {
                        let metadata = fs::metadata(path).map_err(|io| FspError::IO(io.kind()))?;
                        file_info_from_metadata(&metadata)
                    }
                    None => FileInfo {
                        file_attributes: FILE_ATTRIBUTE_DIRECTORY.0,
                        ..Default::default()
                    },
                };
            }
        }
        Ok(())
    }
}
