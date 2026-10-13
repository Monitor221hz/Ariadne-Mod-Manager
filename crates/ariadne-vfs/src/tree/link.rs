use std::{fs, io};

use crate::{
    tree::{NodeFlags, NodeId, VirtualTree},
    vfs::DiskEntry,
};
use bitflags::bitflags;
use camino::{Utf8Path, Utf8PathBuf};

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct LinkFlags: u8
    {
        const NONE = 0;
        const FAIL_IF_EXISTS = 0x1;
        const CREATE_TARGET = 0x4;
        const RECURSIVE = 0x8;
        const WHITEOUTS = 0x10;
    }
}

pub fn link_file(
    tree: &mut VirtualTree<DiskEntry>,
    physical_path: &Utf8Path,
    virtual_path: &str,
) -> NodeId {
    tree.push_file(
        virtual_path,
        Some(DiskEntry {
            path: physical_path.to_path_buf(),
        }),
        NodeFlags::NONE,
    )
}

pub fn link_dir(
    tree: &mut VirtualTree<DiskEntry>,
    physical_path: &Utf8Path,
    virtual_path: &str,
    flags: LinkFlags,
) -> io::Result<NodeId> {
    let dir = tree.create_dir_all(virtual_path);

    if flags.contains(LinkFlags::CREATE_TARGET) {
        tree.set_flags_of(dir, NodeFlags::CREATE_TARGET, true);
    } else {
        tree.set_data_of(
            dir,
            Some(DiskEntry {
                path: physical_path.to_path_buf(),
            }),
        );
    }
    let dir_entries = fs::read_dir(physical_path)?
        .filter_map(|e| Utf8PathBuf::from_os_string(e.ok()?.file_name()).ok());
    for entry in dir_entries {
        let virtual_entry_path;
        if virtual_path.is_empty() {
            virtual_entry_path = entry;
        } else {
            virtual_entry_path = Utf8PathBuf::from(format!("{virtual_path}/{entry}"));
        }
    }
}
