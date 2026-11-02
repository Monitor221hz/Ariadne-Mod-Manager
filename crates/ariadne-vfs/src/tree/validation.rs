use std::{fs, io};

use camino::{Utf8Path, Utf8PathBuf};

use crate::{
    layer::Provider,
    tree::{NodeId, VirtualTree},
    vfs::SharedDiskEntry,
};

pub fn integral_at_against<P: Provider>(
    tree: &VirtualTree<P, SharedDiskEntry>,
    node: NodeId,
    dir: &Utf8Path,
) -> io::Result<bool> {
    let dir = fs::read_dir(dir)?;
    let mut count: usize = 0;
    for entry in dir {
        let entry = entry?;
        let Ok(path) = Utf8PathBuf::from_path_buf(entry.path()) else {
            continue;
        };
        let Some(name) = path.file_name() else {
            continue;
        };
        count += 1;
        let Some(child) = tree.child_of(node, name) else {
            return Ok(false);
        };
        let is_dir = path.is_dir();
        if tree.is_dir_of(child) != is_dir {
            return Ok(false);
        }
        if is_dir {
            return integral_at_against(tree, child, &path);
        }
    }
    if count == tree.children_len_of(node) {
        Ok(true)
    } else {
        Ok(false)
    }
}

pub fn integral_against<P: Provider>(
    tree: &VirtualTree<P, SharedDiskEntry>,
    dir: &Utf8Path,
) -> io::Result<bool> {
    integral_at_against(tree, tree.root, dir)
}
