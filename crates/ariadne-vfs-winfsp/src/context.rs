use std::{
    fs::{self, OpenOptions},
    io::ErrorKind,
    os::windows::{
        fs::{FileExt, MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
        raw::HANDLE,
    },
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use parking_lot::RwLock;

use ariadne_vfs::{
    layer::Provider,
    tree::{
        NodeFlags, NodeId, VirtualTree,
        link::{LinkFlags, link_dir},
        writeback::{
            self, CopyUpCoordinator, CopyUpOutcome, CopyUpRole, TransferSlot, remove_whiteout,
        },
    },
    vfs::{DiskEntry, SharedDiskEntry, SharedVirtualTree, VFSSettings},
    wildcard,
};
use camino::{Utf8Path, Utf8PathBuf};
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

fn open_backing(path: &Utf8Path, access: u32) -> Result<fs::File> {
    OpenOptions::new()
        .access_mode(access)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
        .custom_flags(FILE_FLAG_RANDOM_ACCESS.0)
        .open(path)
        .map_err(|io| FspError::IO(io.kind()))
}

fn open_for_security(path: &Utf8Path) -> Result<fs::File> {
    OpenOptions::new()
        .access_mode(READ_CONTROL.0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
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

pub struct OverlayFileSystem<P: Provider> {
    tree: SharedVirtualTree<P>,
    settings: VFSSettings<P>,
    copies: CopyUpCoordinator,
}

impl<P: Provider> OverlayFileSystem<P> {
    pub fn new(tree: SharedVirtualTree<P>, settings: VFSSettings<P>) -> Self {
        Self {
            tree,
            settings,
            copies: CopyUpCoordinator::new(),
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

        let tree = self.tree.read();
        if let Some(root) = writeback::find_create_target_root(&tree)
            && let Some(entry) = tree.data_of(root)
            && let Ok(metadata) = fs::metadata(&entry.path)
        {
            params.volume_creation_time(metadata.creation_time());
        }

        params
    }

    fn materialize_placeholder(&self, vpath: &str) -> Result<Utf8PathBuf> {
        let mut tree = self.tree.write();
        let Some(provider) = writeback::resolve_create_target(&tree, vpath).map(|t| t.provider)
        else {
            return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED.0));
        };
        let physical = writeback::materialize_dir(&mut tree, vpath)?;
        drop(tree);
        self.notify_writeback(provider, vpath);
        Ok(physical)
    }

    fn notify_writeback(&self, provider: P, path: &str) {
        if let Some(events) = &self.settings.writeback_events {
            events.send(provider, path);
        }
    }

    fn copy_up(&self, path: &str, access: u32, slot: &TransferSlot) -> Result<()> {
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
                let result = (|| -> Result<Utf8PathBuf> {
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
                        target.provider,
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
                    self.notify_writeback(target.provider, path);
                }
                result.map(|_| ())
            }
        }
    }

    fn open_path(&self, path: &str, granted_access: u32) -> Result<(OpenHandle, FileInfo)> {
        let tree = self.tree.read();

        let Some(node) = tree.find_resolvable(path) else {
            return Err(FspError::IO(ErrorKind::NotFound));
        };

        let entry = tree.data_of(node);

        if tree.is_dir_of(node) {
            match entry {
                Some(entry) => {
                    let metadata =
                        fs::metadata(&entry.path).map_err(|io| FspError::IO(io.kind()))?;
                    Ok((
                        OpenHandle::Directory {
                            vpath: RwLock::new(path.to_owned()),
                            node,
                            path: RwLock::new(Some(entry.path.clone())),
                            dir_buffer: DirBuffer::new(),
                            pending_delete: AtomicBool::new(false),
                        },
                        file_info_from_metadata(&metadata),
                    ))
                }
                None => Ok((
                    OpenHandle::Directory {
                        vpath: RwLock::new(path.to_owned()),
                        node,
                        path: RwLock::new(None),
                        dir_buffer: DirBuffer::new(),
                        pending_delete: AtomicBool::new(false),
                    },
                    FileInfo {
                        file_attributes: FILE_ATTRIBUTE_DIRECTORY.0,
                        ..Default::default()
                    },
                )),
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
            Ok((
                OpenHandle::File {
                    path: RwLock::new(path.to_owned()),
                    access: granted_access,
                    file: TransferSlot::new(file, entry.path.clone()),
                    pending_delete: AtomicBool::new(false),
                },
                file_info_from_metadata(&metadata),
            ))
        }
    }

    fn create_path(
        &self,
        path: &str,
        create_options: u32,
        granted_access: u32,
        file_attributes: u32,
        security_descriptor: Option<&[std::ffi::c_void]>,
    ) -> Result<(OpenHandle, FileInfo)> {
        let mut tree = self.tree.write();

        if tree.find_resolvable(path).is_some() {
            return Err(FspError::IO(ErrorKind::AlreadyExists));
        }

        let (target, physical) = writeback::prepare_create_path(&mut tree, path)?;
        let provider = target.provider;
        let priority = &target.priority;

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

        let result = if create_options & FILE_DIRECTORY_FILE.0 != 0 {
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
                path,
                Some(Arc::new(DiskEntry {
                    path: physical.clone(),
                })),
                NodeFlags::NONE,
                provider,
                priority.clone(),
            );

            let metadata = fs::metadata(&physical).map_err(|io| FspError::IO(io.kind()))?;
            (
                OpenHandle::Directory {
                    vpath: RwLock::new(path.to_owned()),
                    node,
                    path: RwLock::new(Some(physical)),
                    dir_buffer: DirBuffer::new(),
                    pending_delete: AtomicBool::new(false),
                },
                file_info_from_metadata(&metadata),
            )
        } else {
            if let Some(parent) = physical.parent() {
                fs::create_dir_all(parent).map_err(|io| FspError::IO(io.kind()))?;
            }

            let mut options = OpenOptions::new();
            options
                .write(true)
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
                path,
                Arc::new(DiskEntry {
                    path: physical.clone(),
                }),
                NodeFlags::NONE,
                provider,
                priority.clone(),
            );

            let metadata = file.metadata().map_err(|io| FspError::IO(io.kind()))?;
            (
                OpenHandle::File {
                    path: RwLock::new(path.to_owned()),
                    access: granted_access | FILE_WRITE_ATTRIBUTES.0,
                    file: TransferSlot::new(file, physical.clone()),
                    pending_delete: AtomicBool::new(false),
                },
                file_info_from_metadata(&metadata),
            )
        };
        drop(tree);
        self.notify_writeback(provider, path);
        Ok(result)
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

fn file_info_for_node<P: Provider>(
    tree: &VirtualTree<P, SharedDiskEntry>,
    id: NodeId,
) -> winfsp::Result<FileInfo> {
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

fn for_each_dir_entry<P: Provider>(
    tree: &VirtualTree<P, SharedDiskEntry>,
    node: NodeId,
    pattern: Option<&str>,
    sink: &mut dyn FnMut(&str, FileInfo) -> Result<()>,
) -> Result<()> {
    for (name, id) in [(".", node), ("..", tree.parent_of(node).unwrap_or(node))] {
        sink(name, file_info_for_node(tree, id)?)?;
    }

    for child in tree.visible_children_of(node) {
        let name = tree.name_of(child);
        if let Some(pattern) = pattern
            && !wildcard::is_match(name, pattern)
        {
            continue;
        }
        sink(name, file_info_for_node(tree, child)?)?;
    }
    Ok(())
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

impl<P: Provider> FileSystemContext for OverlayFileSystem<P> {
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
        let tree = self.tree.read();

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

        let file = open_for_security(&entry.path)?;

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
        let (handle, info) = self.open_path(&file_name.to_string_lossy(), granted_access)?;
        *file_info.as_mut() = info;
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
        let (handle, info) = self.create_path(
            &file_name.to_string_lossy(),
            create_options,
            granted_access,
            file_attributes,
            security_descriptor,
        )?;
        *file_info.as_mut() = info;
        Ok(handle)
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
                let path = path.read();
                self.copy_up(&path, *access, slot)?;
                drop(path);

                let file = slot.begin_transfer();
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
                let guard = path.read();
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

        let path = path.read();
        self.copy_up(&path, *access, slot)?;
        drop(path);

        let file = slot.begin_transfer();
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
                let file = slot.begin_transfer();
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
                let mut guard = path.write();
                if guard.is_none() {
                    let vpath = vpath.read();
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
            slot.begin_transfer()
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
        let tree = self.tree.read();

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

        let path = file_name.to_string_lossy();
        let result = (|| -> Result<P> {
            let mut tree = self.tree.write();

            let Some(target) = writeback::resolve_create_target(&tree, &path) else {
                return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED.0));
            };

            let whiteout = writeback::whiteout_path(&target.physical_path(&path));

            if let Some(parent) = whiteout.parent() {
                fs::create_dir_all(parent).map_err(|io| FspError::IO(io.kind()))?;
            }
            fs::File::create(&whiteout).map_err(|io| FspError::IO(io.kind()))?;

            tree.push_delete_layer(&path, target.provider, target.priority.clone());
            Ok(target.provider)
        })();

        if let Ok(provider) = result {
            self.notify_writeback(provider, &path);
        }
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
                    let guard = path.read();
                    self.copy_up(&guard, *access, slot)?;
                }

                let mut tree = self.tree.write();

                let Some(src_node) = tree.find_resolvable(&old_path) else {
                    return Err(FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND.0));
                };
                let Some(src_entry) = tree.data_of(src_node) else {
                    return Err(FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND.0));
                };
                let src_physical = src_entry.path.clone();

                let Some(target) = writeback::resolve_create_target(&tree, &new_path) else {
                    return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED.0));
                };
                let dest_physical = target.physical_path(&new_path);

                if let Some(parent) = dest_physical.parent() {
                    fs::create_dir_all(parent).map_err(|io| FspError::IO(io.kind()))?;
                }
                remove_whiteout(&dest_physical)?;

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
                    target.provider,
                    target.priority.clone(),
                );
                tree.push_delete_layer(&old_path, target.provider, target.priority);
                drop(tree);

                *path.write() = new_path;
                self.notify_writeback(target.provider, &old_path);
                Ok(())
            }
            OpenHandle::Directory { vpath, path, .. } => {
                let (src_physical, dest_physical, provider, priority) = {
                    let tree = self.tree.read();

                    let Some(src_node) = tree.find_resolvable(&old_path) else {
                        return Err(FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND.0));
                    };

                    let Some(sink_root) = writeback::find_create_target_root(&tree)
                        .and_then(|root| tree.data_of(root))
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

                    let Some(target) = writeback::resolve_create_target(&tree, &new_path) else {
                        return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED.0));
                    };
                    let dest_physical = target.physical_path(&new_path);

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
                remove_whiteout(&dest_physical)?;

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

                let mut tree = self.tree.write();
                link_dir(
                    &mut tree,
                    &dest_physical,
                    &new_path,
                    LinkFlags::RECURSIVE | LinkFlags::WHITEOUTS,
                    provider,
                    priority.clone(),
                )
                .map_err(|io| FspError::IO(io.kind()))?;
                tree.push_delete_layer(&old_path, provider, priority);
                drop(tree);

                *vpath.write() = new_path;
                *path.write() = Some(dest_physical);
                self.notify_writeback(provider, &old_path);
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
            OpenHandle::File { path, .. } => {
                // the I/O handle may lack READ_CONTROL so query by path
                let path = path.read();
                let tree = self.tree.read();
                let Some(node) = tree.find_resolvable(&path) else {
                    return Err(FspError::IO(ErrorKind::NotFound));
                };
                let Some(entry) = tree.data_of(node) else {
                    return Err(FspError::IO(ErrorKind::NotFound));
                };
                let file = open_for_security(&entry.path)?;
                lfs_get_security(file.as_raw_handle(), mask, ptr, len)?
            }
            OpenHandle::Directory { vpath, path, .. } => {
                let mut guard = path.write();
                if guard.is_none() {
                    let vpath = vpath.read();
                    *guard = Some(self.materialize_placeholder(&vpath)?);
                }
                let physical = guard.as_ref().expect("placeholder was materialized");

                let dir = open_for_security(physical)?;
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
                let file = file.begin_transfer();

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

        let path = path.read();
        self.copy_up(&path, *access, slot)?;
        drop(path);

        let file = slot.begin_transfer();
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
            let tree = self.tree.read();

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

            for_each_dir_entry(&tree, *node, pattern.as_deref(), &mut |name, info| {
                dirinfo.reset();
                name_buf.clear();
                name_buf.extend(name.encode_utf16());
                dirinfo.set_name_raw(name_buf.as_slice())?;
                *dirinfo.file_info_mut() = info;
                dirlock.write(&mut dirinfo)
            })?;
        }

        Ok(dir_buffer.read(marker, buffer))
    }

    fn get_file_info(&self, context: &Self::FileContext, file_info: &mut FileInfo) -> Result<()> {
        match context {
            OpenHandle::File { file, .. } => {
                let metadata = file
                    .begin_transfer()
                    .metadata()
                    .map_err(|io| FspError::IO(io.kind()))?;
                *file_info = file_info_from_metadata(&metadata);
            }
            OpenHandle::Directory { path, .. } => {
                let guard = path.read();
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

#[cfg(test)]
mod tests {
    use super::*;
    use ariadne_vfs::layer::{Priority, ProviderId};
    use ariadne_vfs::tree::link::{LinkFlags, link_dir, link_file};
    use widestring::U16CString;
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_READONLY, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    };

    struct Fixture {
        _tmp: tempfile::TempDir,
        overwrite_dir: Utf8PathBuf,
        overwrite_provider: ProviderId,
        mod_b_dir: Utf8PathBuf,
        fs: OverlayFileSystem<ProviderId>,
        tree: SharedVirtualTree<ProviderId>,
    }

    fn write_file(dir: &Utf8Path, rel: &str, content: &str) {
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
    }

    fn fixture() -> Fixture {
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            winfsp::winfsp_init().expect("WinFsp must be installed to run these tests");
        });

        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let base = root.join("base");
        let mod_a = root.join("modA");
        let mod_b = root.join("modB");
        let overwrite = root.join("overwrite");
        fs::create_dir_all(&overwrite).unwrap();

        write_file(&base, "readme.txt", "base-readme");
        write_file(&base, "textures/armor.dds", "base-armor");
        write_file(&mod_a, "textures/armor.dds", "modA-armor");
        write_file(&mod_a, "meshes/sword.nif", "modA-mesh");
        write_file(&mod_b, "textures/armor.dds", "modB-armor");
        write_file(&mod_b, "scripts/deep/only.txt", "modB-script");

        let mut providers = Vec::new();
        let mut prio = Priority::first();
        for _ in 0..4 {
            providers.push((ProviderId::new(), prio.clone()));
            prio = prio.after();
        }

        let mut tree = VirtualTree::new();
        for (dir, i) in [(&base, 0), (&mod_a, 1), (&mod_b, 2)] {
            link_dir(
                &mut tree,
                dir,
                "",
                LinkFlags::RECURSIVE,
                providers[i].0,
                providers[i].1.clone(),
            )
            .unwrap();
        }
        link_dir(
            &mut tree,
            &overwrite,
            "",
            LinkFlags::RECURSIVE | LinkFlags::CREATE_TARGET | LinkFlags::WHITEOUTS,
            providers[3].0,
            providers[3].1.clone(),
        )
        .unwrap();
        link_file(
            &mut tree,
            &mod_b.join("scripts/deep/only.txt"),
            "virtual/deep/only.txt",
            providers[2].0,
            providers[2].1.clone(),
        );

        let tree = Arc::new(RwLock::new(tree));
        let settings = VFSSettings {
            copy_up: true,
            mount_point: "X:\\".into(),
            output: None,
            in_place_path: None,
            writeback_events: None,
        };
        let fs = OverlayFileSystem::new(tree.clone(), settings);
        Fixture {
            _tmp: tmp,
            overwrite_dir: overwrite,
            overwrite_provider: providers[3].0,
            mod_b_dir: mod_b,
            fs,
            tree,
        }
    }

    fn open(fx: &Fixture, path: &str, access: u32) -> OpenHandle {
        fx.fs.open_path(path, access).unwrap().0
    }

    fn read_all(fx: &Fixture, path: &str) -> Vec<u8> {
        let h = open(fx, path, FILE_GENERIC_READ.0);
        let mut info = FileInfo::default();
        fx.fs.get_file_info(&h, &mut info).unwrap();
        let mut buf = vec![0u8; info.file_size as usize];
        let n = fx.fs.read(&h, &mut buf, 0).unwrap();
        buf.truncate(n as usize);
        buf
    }

    fn u16c(s: &str) -> U16CString {
        U16CString::from_str(s).unwrap()
    }

    fn dir_names(fx: &Fixture, path: &str, pattern: Option<&str>) -> Vec<String> {
        let tree = fx.tree.read();
        let node = tree.find_resolvable(path).unwrap();
        let mut names = Vec::new();
        for_each_dir_entry(&tree, node, pattern, &mut |name, _| {
            names.push(name.to_string());
            Ok(())
        })
        .unwrap();
        names
    }

    fn overwrite_is_empty(fx: &Fixture) -> bool {
        fs::read_dir(&fx.overwrite_dir).unwrap().next().is_none()
    }

    #[test]
    fn open_resolves_to_highest_priority_layer() {
        let fx = fixture();
        assert_eq!(read_all(&fx, "textures/armor.dds"), b"modB-armor");
    }

    #[test]
    fn open_resolves_base_only_file() {
        let fx = fixture();
        assert_eq!(read_all(&fx, "readme.txt"), b"base-readme");
    }

    #[test]
    fn open_readonly_never_copies_to_overwrite() {
        let fx = fixture();
        let _ = read_all(&fx, "meshes/sword.nif");
        assert!(overwrite_is_empty(&fx));
    }

    #[test]
    fn open_write_access_without_writing_copies_nothing() {
        let fx = fixture();
        let _h = open(
            &fx,
            "textures/armor.dds",
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
        );
        assert!(overwrite_is_empty(&fx));
    }

    #[test]
    fn write_triggers_copy_up_into_overwrite() {
        let fx = fixture();
        let h = open(
            &fx,
            "textures/armor.dds",
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
        );
        let mut info = FileInfo::default();
        let n = fx.fs.write(&h, b"Z", 0, false, false, &mut info).unwrap();
        assert_eq!(n, 1);

        let sink = fx.overwrite_dir.join("textures/armor.dds");
        assert_eq!(fs::read(&sink).unwrap(), b"ZodB-armor");
        assert_eq!(
            fs::read(fx.mod_b_dir.join("textures/armor.dds")).unwrap(),
            b"modB-armor"
        );
        assert_eq!(read_all(&fx, "textures/armor.dds"), b"ZodB-armor");
    }

    #[test]
    fn create_new_file_lands_in_overwrite() {
        let fx = fixture();
        let (h, info) = fx
            .fs
            .create_path(
                "saves/slot1.sav",
                0,
                FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                0,
                None,
            )
            .unwrap();
        assert!(matches!(h, OpenHandle::File { .. }));
        assert_eq!(
            info.file_attributes & FILE_ATTRIBUTE_ARCHIVE.0,
            FILE_ATTRIBUTE_ARCHIVE.0
        );
        assert!(fx.overwrite_dir.join("saves/slot1.sav").exists());
        assert!(fx.tree.read().find_resolvable("saves/slot1.sav").is_some());
    }

    #[test]
    fn create_deep_path_makes_placeholders_and_physical_dirs() {
        let fx = fixture();
        fx.fs
            .create_path("newdir/deep/file.txt", 0, FILE_GENERIC_WRITE.0, 0, None)
            .unwrap();
        assert!(fx.overwrite_dir.join("newdir/deep/file.txt").exists());
        let tree = fx.tree.read();
        let dir = tree.find("newdir").unwrap();
        assert!(tree.is_dir_of(dir));
        assert!(tree.data_of(dir).is_none());
    }

    #[test]
    fn create_existing_returns_collision() {
        let fx = fixture();
        assert!(
            fx.fs
                .create_path("readme.txt", 0, FILE_GENERIC_WRITE.0, 0, None)
                .is_err()
        );
    }

    #[test]
    fn create_directory_in_overwrite() {
        let fx = fixture();
        let (h, info) = fx
            .fs
            .create_path("saves", FILE_DIRECTORY_FILE.0, FILE_GENERIC_READ.0, 0, None)
            .unwrap();
        assert!(matches!(h, OpenHandle::Directory { .. }));
        assert_eq!(
            info.file_attributes & FILE_ATTRIBUTE_DIRECTORY.0,
            FILE_ATTRIBUTE_DIRECTORY.0
        );
        assert!(fx.overwrite_dir.join("saves").is_dir());
    }

    #[test]
    fn delete_masks_file_with_marker_and_hides_tree_entry() {
        let fx = fixture();
        let h = open(&fx, "readme.txt", FILE_GENERIC_READ.0);
        fx.fs.set_delete(&h, &u16c("readme.txt"), true).unwrap();
        fx.fs.cleanup(&h, Some(&u16c("readme.txt")), 0x01);

        assert!(fx.overwrite_dir.join("readme.txt.snip").exists());
        assert!(fx.tree.read().find_resolvable("readme.txt").is_none());
        assert!(fx.tree.read().find("readme.txt").is_some());

        assert!(fx._tmp.path().join("base/readme.txt").exists());
    }

    #[test]
    fn set_delete_nonempty_dir_refused() {
        let fx = fixture();
        let h = open(&fx, "textures", FILE_GENERIC_READ.0);
        let err = fx.fs.set_delete(&h, &u16c("textures"), true).unwrap_err();
        assert_eq!(err.to_ntstatus(), STATUS_DIRECTORY_NOT_EMPTY.0);
    }

    #[test]
    fn rename_moves_into_sink_and_rekeys_tree() {
        let fx = fixture();
        let h = open(
            &fx,
            "meshes/sword.nif",
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
        );
        fx.fs
            .rename(
                &h,
                &u16c("meshes/sword.nif"),
                &u16c("meshes/blade.nif"),
                false,
            )
            .unwrap();

        assert_eq!(
            fs::read(fx.overwrite_dir.join("meshes/blade.nif")).unwrap(),
            b"modA-mesh"
        );
        assert!(fx.tree.read().find_resolvable("meshes/sword.nif").is_none());
        assert!(fx.tree.read().find_resolvable("meshes/blade.nif").is_some());

        let mut buf = [0u8; 9];
        let n = fx.fs.read(&h, &mut buf, 0).unwrap();
        assert_eq!(&buf[..n as usize], b"modA-mesh");

        assert!(fx.mod_b_dir.join("meshes").exists() == false);
    }

    #[test]
    fn rename_mod_directory_refused() {
        let fx = fixture();
        let h = open(&fx, "textures", FILE_GENERIC_READ.0);
        let err = fx
            .fs
            .rename(&h, &u16c("textures"), &u16c("textures2"), false)
            .unwrap_err();
        assert_eq!(err.to_ntstatus(), STATUS_NOT_SUPPORTED.0);
    }

    #[test]
    fn copy_up_consumes_stale_marker() {
        let fx = fixture();
        let stale = fx.overwrite_dir.join("textures/armor.dds.snip");
        fs::create_dir_all(stale.parent().unwrap()).unwrap();
        fs::write(&stale, b"").unwrap();

        let h = open(
            &fx,
            "textures/armor.dds",
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
        );
        let mut info = FileInfo::default();
        fx.fs.write(&h, b"Z", 0, false, false, &mut info).unwrap();
        assert!(!stale.exists());
    }

    #[test]
    fn create_at_hidden_path_overwrites_physical_remnant() {
        let fx = fixture();
        let h = open(&fx, "readme.txt", FILE_GENERIC_READ.0);
        fx.fs.set_delete(&h, &u16c("readme.txt"), true).unwrap();
        fx.fs.cleanup(&h, Some(&u16c("readme.txt")), 0x01);
        drop(h);

        let (h, _) = fx
            .fs
            .create_path(
                "readme.txt",
                0,
                FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                0,
                None,
            )
            .unwrap();
        assert!(fx.tree.read().find_resolvable("readme.txt").is_some());
        assert!(!fx.overwrite_dir.join("readme.txt.snip").exists());
        drop(h);
    }

    #[test]
    fn read_beyond_eof_returns_zero() {
        let fx = fixture();
        let h = open(&fx, "readme.txt", FILE_GENERIC_READ.0);
        let mut buf = [0u8; 4];
        assert_eq!(fx.fs.read(&h, &mut buf, 10_000).unwrap(), 0);
    }

    #[test]
    fn get_security_works_without_read_control_on_handle() {
        let fx = fixture();
        let h = open(&fx, "readme.txt", FILE_GENERIC_READ.0);
        let mut buf = vec![0u8; 4096];
        let needed = {
            let sd = unsafe { &mut *(buf.as_mut_slice() as *mut [u8] as *mut [std::ffi::c_void]) };
            fx.fs.get_security(&h, Some(sd)).unwrap()
        };
        assert!(needed > 0);
        assert!(needed as usize <= buf.len());
    }

    #[test]
    fn get_security_by_name_returns_attributes() {
        let fx = fixture();
        let sec = fx
            .fs
            .get_security_by_name(&u16c("textures"), None, |_| None)
            .unwrap();
        assert_eq!(
            sec.attributes & FILE_ATTRIBUTE_DIRECTORY.0,
            FILE_ATTRIBUTE_DIRECTORY.0
        );
    }

    #[test]
    fn get_security_by_name_missing_path_returns_notfound() {
        let fx = fixture();
        assert!(
            fx.fs
                .get_security_by_name(&u16c("missing.txt"), None, |_| None)
                .is_err()
        );
    }

    #[test]
    fn open_missing_path_returns_notfound() {
        let fx = fixture();
        assert!(fx.fs.open_path("missing.txt", FILE_GENERIC_READ.0).is_err());
    }

    #[test]
    fn read_directory_enumerates_union() {
        let fx = fixture();
        let names = dir_names(&fx, "", None);
        assert!(names.contains(&"readme.txt".to_string()));
        assert!(names.contains(&"textures".to_string()));
        assert!(names.contains(&"meshes".to_string()));
    }

    #[test]
    fn read_directory_dot_entries_first() {
        let fx = fixture();
        let names = dir_names(&fx, "", None);
        assert_eq!(&names[..2], [".", ".."]);
    }

    #[test]
    fn read_directory_pattern_filters() {
        let fx = fixture();
        let names = dir_names(&fx, "textures", Some("*.dds"));
        assert!(names.contains(&"armor.dds".to_string()));
        assert!(!names.contains(&"readme.txt".to_string()));
    }

    #[test]
    fn set_basic_info_on_mod_file_applies_in_place_without_copy_up() {
        let fx = fixture();
        let h = open(
            &fx,
            "textures/armor.dds",
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
        );
        let mut info = FileInfo::default();
        fx.fs
            .set_basic_info(&h, FILE_ATTRIBUTE_READONLY.0, 0, 0, 0, 0, &mut info)
            .unwrap();
        assert!(overwrite_is_empty(&fx));
        let attrs = fs::metadata(fx.mod_b_dir.join("textures/armor.dds"))
            .unwrap()
            .file_attributes();
        assert_eq!(attrs & FILE_ATTRIBUTE_READONLY.0, FILE_ATTRIBUTE_READONLY.0);

        fx.fs
            .set_basic_info(&h, FILE_ATTRIBUTE_NORMAL.0, 0, 0, 0, 0, &mut info)
            .unwrap();
    }

    #[test]
    fn set_basic_info_on_placeholder_dir_materializes_it() {
        let fx = fixture();
        let h = open(&fx, "virtual", FILE_GENERIC_READ.0);
        let mut info = FileInfo::default();
        fx.fs
            .set_basic_info(&h, FILE_ATTRIBUTE_NORMAL.0, 0, 0, 0, 0, &mut info)
            .unwrap();
        assert!(fx.overwrite_dir.join("virtual").is_dir());
        let tree = fx.tree.read();
        let node = tree.find("virtual").unwrap();
        assert_eq!(
            tree.data_of(node).unwrap().path,
            fx.overwrite_dir.join("virtual")
        );
    }

    #[test]
    fn get_file_info_survives_backing_deleted_after_open() {
        let fx = fixture();
        let h = open(&fx, "readme.txt", FILE_GENERIC_READ.0);
        let mut before = FileInfo::default();
        fx.fs.get_file_info(&h, &mut before).unwrap();
        fs::remove_file(fx.overwrite_dir.parent().unwrap().join("base/readme.txt")).unwrap();
        let mut after = FileInfo::default();
        fx.fs.get_file_info(&h, &mut after).unwrap();
        assert_eq!(before.file_size, after.file_size);
    }

    #[test]
    fn concurrent_writes_copy_up_exactly_once() {
        let fx = fixture();
        std::thread::scope(|s| {
            for _ in 0..2 {
                s.spawn(|| {
                    let h = open(
                        &fx,
                        "textures/armor.dds",
                        FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                    );
                    let mut info = FileInfo::default();
                    fx.fs.write(&h, b"Z", 0, false, false, &mut info).unwrap();
                });
            }
        });
        let sink = fx.overwrite_dir.join("textures/armor.dds");
        assert_eq!(fs::read(&sink).unwrap(), b"ZodB-armor");
        assert_eq!(
            fs::read(fx.mod_b_dir.join("textures/armor.dds")).unwrap(),
            b"modB-armor"
        );
    }

    #[test]
    fn write_after_copy_up_completed_redirects_stale_handle() {
        let fx = fixture();
        let a = open(
            &fx,
            "textures/armor.dds",
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
        );
        let b = open(
            &fx,
            "textures/armor.dds",
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
        );

        let mut info = FileInfo::default();
        fx.fs.write(&a, b"Z", 0, false, false, &mut info).unwrap();
        // b was opened before the copy-up: its handle must be rebound, not write to the mod's file
        fx.fs.write(&b, b"Y", 1, false, false, &mut info).unwrap();

        assert_eq!(
            fs::read(fx.overwrite_dir.join("textures/armor.dds")).unwrap(),
            b"ZYdB-armor"
        );
        assert_eq!(
            fs::read(fx.mod_b_dir.join("textures/armor.dds")).unwrap(),
            b"modB-armor"
        );
    }

    #[test]
    fn writeback_listener_fires_on_create_copyup_delete_and_rename() {
        let mut fx = fixture();
        let (events, rx) = ariadne_vfs::vfs::writeback_channel();
        fx.fs.settings.writeback_events = Some(events);

        fx.fs
            .create_path(
                "new.txt",
                0,
                FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                0,
                None,
            )
            .unwrap();

        let h = open(
            &fx,
            "meshes/sword.nif",
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
        );
        let mut info = FileInfo::default();
        fx.fs.write(&h, b"Z", 0, false, false, &mut info).unwrap();

        fx.fs
            .set_delete(&h, &u16c("meshes/sword.nif"), true)
            .unwrap();
        fx.fs.cleanup(&h, Some(&u16c("meshes/sword.nif")), 0x01);

        let h2 = open(
            &fx,
            "readme.txt",
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
        );
        fx.fs
            .rename(&h2, &u16c("readme.txt"), &u16c("renamed.txt"), false)
            .unwrap();

        let events: Vec<_> = rx.try_iter().collect();
        let paths: Vec<&str> = events.iter().map(|e| e.path.as_str()).collect();

        assert_eq!(
            paths,
            [
                "new.txt",
                "meshes/sword.nif",
                "meshes/sword.nif",
                "readme.txt",
                "readme.txt"
            ]
        );
        assert!(events.iter().all(|e| e.provider == fx.overwrite_provider));
    }

    #[test]
    fn copy_up_fault_surfaces_error_instead_of_hanging() {
        let fx = fixture();
        let h = open(
            &fx,
            "textures/armor.dds",
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
        );

        fs::remove_file(fx.mod_b_dir.join("textures/armor.dds")).unwrap();

        let mut info = FileInfo::default();
        assert!(fx.fs.write(&h, b"Z", 0, false, false, &mut info).is_err());
    }

    #[test]
    fn copy_up_in_flight_does_not_deadlock_other_ops() {
        let fx = fixture();
        std::thread::scope(|s| {
            s.spawn(|| {
                let h = open(
                    &fx,
                    "textures/armor.dds",
                    FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                );
                let mut info = FileInfo::default();
                fx.fs.write(&h, b"Z", 0, false, false, &mut info).unwrap();
            });
            s.spawn(|| {
                let h = open(
                    &fx,
                    "textures/armor.dds",
                    FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                );
                let mut info = FileInfo::default();
                fx.fs.set_file_size(&h, 4, false, &mut info).unwrap();
            });
            s.spawn(|| {
                let h = open(
                    &fx,
                    "meshes/sword.nif",
                    FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                );
                let mut info = FileInfo::default();
                fx.fs.overwrite(&h, 0, false, 0, None, &mut info).unwrap();
            });
        });
    }
}
