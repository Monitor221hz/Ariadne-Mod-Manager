use std::{fs, io, sync::Arc};

use crate::{
    layer::{Priority, Provider},
    tree::{NodeFlags, NodeId, VirtualTree},
    vfs::{DiskEntry, WHITEOUT_EXT},
};
use bitflags::bitflags;
use camino::{Utf8Path, Utf8PathBuf};
use uncased::UncasedStr;

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct LinkFlags: u8
    {
        const NONE = 0;
        const CREATE_TARGET = 0x1;
        const RECURSIVE = 0x4;
        const WHITEOUTS = 0x8;
    }
}

pub fn link_file(
    tree: &mut VirtualTree<Arc<DiskEntry>>,
    physical_path: &Utf8Path,
    virtual_path: &str,
    provider: &Provider,
    priority: Priority,
) -> NodeId {
    tree.push_file_layer(
        virtual_path,
        DiskEntry {
            path: physical_path.to_path_buf(),
        }
        .into(),
        NodeFlags::NONE,
        provider,
        priority,
    )
}

pub fn link_dir(
    tree: &mut VirtualTree<DiskEntry>,
    physical_path: &Utf8Path,
    virtual_path: &str,
    flags: LinkFlags,
    provider: &Provider,
    priority: Priority,
) -> io::Result<NodeId> {
    let dir = tree.pseudo_dir_all(virtual_path);

    let dir_entries = fs::read_dir(physical_path)?;
    for entry in dir_entries {
        let entry = entry?;
        let Ok(entry) = Utf8PathBuf::from_path_buf(entry.path()) else {
            continue; // handle non utf-8 on mod archive extraction, where it's most common? otherwise, yagni
        };
        let virtual_entry_path = if virtual_path.is_empty() {
            entry.to_string()
        } else {
            format!("{virtual_path}/{entry}")
        };
        if flags.contains(LinkFlags::WHITEOUTS) {
            if let Some(extension) = entry.extension()
                && UncasedStr::new(extension) == WHITEOUT_EXT
                && let Some(dot_separator) = virtual_entry_path.rfind('.')
            {
                let whiteout_path = &virtual_entry_path[..dot_separator];
                tree.push_delete_layer(whiteout_path, provider, priority.clone());
                continue;
            }

            if entry.is_dir() {
                if flags.contains(LinkFlags::RECURSIVE) {
                    link_dir(
                        tree,
                        &entry,
                        &virtual_entry_path,
                        flags,
                        provider,
                        priority.clone(),
                    )?;
                } else {
                    tree.push_dir_layer(
                        &virtual_entry_path,
                        Some(
                            DiskEntry {
                                path: entry.to_path_buf(),
                            }
                            .into(),
                        ),
                        if flags.contains(LinkFlags::CREATE_TARGET) {
                            NodeFlags::CREATE_TARGET
                        } else {
                            NodeFlags::NONE
                        },
                        provider,
                        priority.clone(),
                    );
                }
            } else {
                tree.push_file_layer(
                    &virtual_entry_path,
                    DiskEntry {
                        path: entry.to_path_buf(),
                    }
                    .into(),
                    NodeFlags::NONE,
                    provider,
                    priority.clone(),
                );
            }
        }
    }
    tree.push_dir_layer(
        virtual_path,
        Some(DiskEntry {
            path: physical_path.to_path_buf(),
        })
        .into(),
        if flags.contains(LinkFlags::CREATE_TARGET) {
            NodeFlags::CREATE_TARGET
        } else {
            NodeFlags::NONE
        },
        provider,
        priority,
    );
    Ok(dir)
}
