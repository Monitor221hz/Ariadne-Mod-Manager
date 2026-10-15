// use std::{fs, io};
//
// use crate::{
//     tree::{NodeFlags, NodeId, VirtualTree},
//     vfs::{DiskEntry, WHITEOUT_EXT},
// };
// use bitflags::bitflags;
// use camino::{Utf8Path, Utf8PathBuf};
// use uncased::UncasedStr;
//
// bitflags! {
//     #[derive(Debug, Clone, Copy, PartialEq, Eq)]
//     pub struct LinkFlags: u8
//     {
//         const NONE = 0;
//         const CREATE_TARGET = 0x1;
//         const RECURSIVE = 0x4;
//         const WHITEOUTS = 0x8;
//     }
// }
//
// pub fn link_file(
//     tree: &mut VirtualTree<DiskEntry>,
//     physical_path: &Utf8Path,
//     virtual_path: &str,
// ) -> NodeId {
//     tree.push_file_layer(
//         virtual_path,
//         Some(DiskEntry {
//             path: physical_path.to_path_buf(),
//         }),
//         NodeFlags::NONE,
//     )
// }
//
// pub fn link_dir(
//     tree: &mut VirtualTree<DiskEntry>,
//     physical_path: &Utf8Path,
//     virtual_path: &str,
//     flags: LinkFlags,
// ) -> io::Result<NodeId> {
//     let dir = tree.pseudo_dir_all(virtual_path);
//
//     if flags.contains(LinkFlags::CREATE_TARGET) {
//         tree.set_flags_of(dir, NodeFlags::CREATE_TARGET, true);
//     } else {
//         tree.set_data_of(
//             dir,
//             Some(DiskEntry {
//                 path: physical_path.to_path_buf(),
//             }),
//         );
//     }
//     let dir_entries = fs::read_dir(physical_path)?;
//     for entry in dir_entries {
//         let entry = entry?;
//         let Ok(entry) = Utf8PathBuf::from_path_buf(entry.path()) else {
//             continue; // handle non utf-8 on mod archive extraction, where it's most common? otherwise, yagni
//         };
//         let virtual_entry_path = if virtual_path.is_empty() {
//             entry.to_string()
//         } else {
//             format!("{virtual_path}/{entry}")
//         };
//
//         if flags.contains(LinkFlags::WHITEOUTS) {
//             if let Some(extension) = entry.extension()
//                 && UncasedStr::new(extension) == WHITEOUT_EXT
//                 && let Some(dot_separator) = virtual_entry_path.rfind('.')
//             {
//                 let whiteout_path = &virtual_entry_path[..dot_separator];
//                 if let Some(whiteout_node) = tree.find(whiteout_path) {
//                     tree.set_flags_of(whiteout_node, NodeFlags::DELETED, true);
//                 } else {
//                     tree.push_file_layer(whiteout_path, None, NodeFlags::DELETED);
//                 }
//                 continue;
//             } else if let Some(node) = tree.find(&virtual_entry_path)
//                 && tree.flags_of(node).contains(NodeFlags::DELETED)
//             {
//                 tree.set_data_of(
//                     node,
//                     Some(DiskEntry {
//                         path: entry.to_path_buf(),
//                     }),
//                 );
//                 continue;
//             }
//         }
//
//         if entry.is_dir() {
//             if flags.contains(LinkFlags::RECURSIVE) {
//                 link_dir(tree, &entry, &virtual_entry_path, flags)?;
//             } else {
//                 let dir = tree.pseudo_dir_all(&virtual_entry_path);
//                 tree.set_data_of(
//                     dir,
//                     Some(DiskEntry {
//                         path: entry.to_path_buf(),
//                     }),
//                 );
//             }
//         } else {
//             tree.push_file_layer(
//                 &virtual_entry_path,
//                 Some(DiskEntry {
//                     path: entry.to_path_buf(),
//                 }),
//                 NodeFlags::NONE,
//             );
//         }
//     }
//     Ok(dir)
// }
