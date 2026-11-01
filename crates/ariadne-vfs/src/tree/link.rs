use std::{fs, io};

use crate::{
    layer::{Priority, Provider},
    tree::{NodeFlags, NodeId, VirtualTree},
    vfs::{DiskEntry, SharedDiskEntry, WHITEOUT_EXT},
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

pub fn link_file<P: Provider>(
    tree: &mut VirtualTree<P, SharedDiskEntry>,
    physical_path: &Utf8Path,
    virtual_path: &str,
    provider: P,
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

pub fn link_dir<P: Provider>(
    tree: &mut VirtualTree<P, SharedDiskEntry>,
    physical_path: &Utf8Path,
    virtual_path: &str,
    flags: LinkFlags,
    provider: P,
    priority: Priority,
) -> io::Result<NodeId> {
    let dir_entries = fs::read_dir(physical_path)?; // rayon walk in the future?
    let dir = tree.pseudo_dir_all(virtual_path);
    for entry in dir_entries {
        let entry = entry?;
        let Ok(entry) = Utf8PathBuf::from_path_buf(entry.path()) else {
            continue; // handle non utf-8 on mod archive extraction, where it's most common? otherwise, yagni
        };
        let Some(file_name) = entry.file_name() else {
            continue;
        };
        let virtual_entry_path = if virtual_path.is_empty() {
            file_name.to_string()
        } else {
            format!("{virtual_path}/{file_name}")
        };
        if flags.contains(LinkFlags::WHITEOUTS) {
            if let Some(extension) = entry.extension()
                && UncasedStr::new(extension) == WHITEOUT_EXT
                && let Some(dot_separator) = virtual_entry_path.rfind('.')
            {
                let whiteout_path = &virtual_entry_path[..dot_separator];
                tree.push_delete_layer(whiteout_path, provider, priority.clone());
                continue;
            } else if let Some(node) = tree.find(&virtual_entry_path)
                && tree.is_deleted_at_of(node, &priority)
                && let Some(deleter) = tree.provider_at_of(node, &priority)
                && provider == deleter
            {
                continue;
            }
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
                let subdir = tree.push_dir_layer(
                    &virtual_entry_path,
                    Some(
                        DiskEntry {
                            path: entry.to_path_buf(),
                        }
                        .into(),
                    ),
                    NodeFlags::NONE,
                    provider,
                    priority.clone(),
                );
                // upsert ignores flags on pre-existing nodes
                if flags.contains(LinkFlags::CREATE_TARGET) {
                    tree.set_flags_of(subdir, NodeFlags::CREATE_TARGET, true);
                }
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
    tree.push_dir_layer(
        virtual_path,
        Some(
            DiskEntry {
                path: physical_path.to_path_buf(),
            }
            .into(),
        ),
        NodeFlags::NONE,
        provider,
        priority,
    );
    // upsert ignores flags on pre-existing nodes
    if flags.contains(LinkFlags::CREATE_TARGET) {
        tree.set_flags_of(dir, NodeFlags::CREATE_TARGET, true);
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use camino::{Utf8Path, Utf8PathBuf};
    use tempfile::tempdir;

    use super::{LinkFlags, link_dir, link_file};
    use crate::{
        layer::{LayerRole, Priority, ProviderId},
        tree::{NodeFlags, NodeId, VirtualTree},
        vfs::{SharedDiskEntry, WHITEOUT_EXT},
    };

    type Tree = VirtualTree<ProviderId, SharedDiskEntry>;

    fn new_providers() -> Vec<(ProviderId, Priority)> {
        let mut providers = Vec::new();
        let mut priority = Priority::first();
        for _ in 0..3 {
            providers.push((ProviderId::new(), priority.clone()));
            priority = priority.after();
        }
        providers
    }

    fn write_file(root: &Utf8Path, rel: &str) -> Utf8PathBuf {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"x").unwrap();
        path
    }

    fn whiteout(rel: &str) -> String {
        format!("{rel}.{WHITEOUT_EXT}")
    }

    fn norm(path: &Utf8Path) -> String {
        path.as_str().replace('\\', "/")
    }

    fn assert_backing(tree: &Tree, id: NodeId, expected: &Utf8Path) {
        let data = tree.data_of(id).expect("node should have backing data");
        assert_eq!(norm(&data.path), norm(expected));
    }

    #[test]
    fn link_file_resolves_at_virtual_path() {
        let providers = new_providers();
        let (provider, priority) = (providers[0].0, &providers[0].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let physical = write_file(root, "mod/foo.txt");

        let mut tree = Tree::new();
        let id = link_file(
            &mut tree,
            &physical,
            "data/foo.txt",
            provider,
            priority.clone(),
        );

        let found = tree.find("data/foo.txt").unwrap();
        assert_eq!(found, id);
        assert!(tree.is_file_of(found));
        assert_backing(&tree, found, &physical);
    }

    #[test]
    fn link_dir_non_recursive_links_top_level_only() {
        let providers = new_providers();
        let (provider, priority) = (providers[0].0, &providers[0].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let mod_dir = root.join("mod");
        write_file(root, "mod/top.txt");
        write_file(root, "mod/sub/nested.txt");

        let mut tree = Tree::new();
        let head = link_dir(
            &mut tree,
            &mod_dir,
            "data",
            LinkFlags::NONE,
            provider,
            priority.clone(),
        )
        .unwrap();

        assert_eq!(head, tree.find("data").unwrap());
        assert!(tree.is_dir_of(head));
        assert_backing(&tree, head, &mod_dir);

        let top = tree.find("data/top.txt").unwrap();
        assert!(tree.is_file_of(top));
        assert_backing(&tree, top, &mod_dir.join("top.txt"));

        let sub = tree.find("data/sub").unwrap();
        assert!(tree.is_dir_of(sub));
        assert_backing(&tree, sub, &mod_dir.join("sub"));
        assert!(tree.find("data/sub/nested.txt").is_none());
    }

    #[test]
    fn link_dir_recursive_links_full_depth() {
        let providers = new_providers();
        let (provider, priority) = (providers[0].0, &providers[0].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let mod_dir = root.join("mod");
        write_file(root, "mod/top.txt");
        write_file(root, "mod/sub/nested.txt");

        let mut tree = Tree::new();
        link_dir(
            &mut tree,
            &mod_dir,
            "data",
            LinkFlags::RECURSIVE,
            provider,
            priority.clone(),
        )
        .unwrap();

        let sub = tree.find("data/sub").unwrap();
        assert!(tree.is_dir_of(sub));
        assert_backing(&tree, sub, &mod_dir.join("sub"));

        let nested = tree.find("data/sub/nested.txt").unwrap();
        assert!(tree.is_file_of(nested));
        assert_backing(&tree, nested, &mod_dir.join("sub/nested.txt"));
    }

    #[test]
    fn whiteout_on_existing_file_hides_preserving_backing() {
        let providers = new_providers();
        let (provider_a, priority_a) = (providers[0].0, &providers[0].1);
        let (provider_b, priority_b) = (providers[1].0, &providers[1].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let physical = write_file(root, "mod/foo.txt");
        let wh_dir = root.join("wh");
        write_file(root, &whiteout("wh/foo.txt"));

        let mut tree = Tree::new();
        let file_id = link_file(
            &mut tree,
            &physical,
            "data/foo.txt",
            provider_a,
            priority_a.clone(),
        );
        link_dir(
            &mut tree,
            &wh_dir,
            "data",
            LinkFlags::WHITEOUTS,
            provider_b,
            priority_b.clone(),
        )
        .unwrap();

        let node = tree.find("data/foo.txt").unwrap();
        assert_eq!(node, file_id);
        assert!(tree.is_deleted_of(node));
        assert!(!tree.is_visible_of(node));
        assert!(tree.find_resolvable("data/foo.txt").is_none());

        assert!(tree.find(&whiteout("data/foo.txt")).is_none());

        let layers = tree.layers_of(node);
        assert_eq!(layers.len(), 2);
        assert!(layers.top().unwrap().is_deleted());
        match layers.role_at(priority_a).unwrap() {
            LayerRole::File(data) => assert_eq!(norm(&data.path), norm(&physical)),
            other => panic!("expected original File layer underneath, got {other:?}"),
        }
    }

    #[test]
    fn whiteout_on_absent_path_creates_bare_delete_layer() {
        let providers = new_providers();
        let (provider, priority) = (providers[0].0, &providers[0].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let wh_dir = root.join("wh");
        write_file(root, &whiteout("wh/ghost.txt"));

        let mut tree = Tree::new();
        link_dir(
            &mut tree,
            &wh_dir,
            "data",
            LinkFlags::WHITEOUTS,
            provider,
            priority.clone(),
        )
        .unwrap();

        let node = tree.find("data/ghost.txt").unwrap();
        assert!(tree.is_deleted_of(node));
        assert!(!tree.is_visible_of(node));
        assert!(tree.data_of(node).is_none());
        assert_eq!(tree.layers_of(node).len(), 1);
        assert!(tree.find(&whiteout("data/ghost.txt")).is_none());
    }

    #[test]
    fn whiteout_scan_order_is_irrelevant() {
        let providers = new_providers();
        let (provider, priority) = (providers[0].0, &providers[0].1);

        let tmp_a = tempdir().unwrap();
        let root_a = Utf8Path::from_path(tmp_a.path()).unwrap();
        let mod_a = root_a.join("mod");
        write_file(root_a, "mod/foo.txt");
        let mut tree_a = Tree::new();
        link_dir(
            &mut tree_a,
            &mod_a,
            "data",
            LinkFlags::WHITEOUTS,
            provider,
            priority.clone(),
        )
        .unwrap();
        assert!(tree_a.is_visible_of(tree_a.find("data/foo.txt").unwrap()));
        write_file(root_a, &whiteout("mod/foo.txt"));
        link_dir(
            &mut tree_a,
            &mod_a,
            "data",
            LinkFlags::WHITEOUTS,
            provider,
            priority.clone(),
        )
        .unwrap();

        let tmp_b = tempdir().unwrap();
        let root_b = Utf8Path::from_path(tmp_b.path()).unwrap();
        let mod_b = root_b.join("mod");
        write_file(root_b, &whiteout("mod/foo.txt"));
        let mut tree_b = Tree::new();
        link_dir(
            &mut tree_b,
            &mod_b,
            "data",
            LinkFlags::WHITEOUTS,
            provider,
            priority.clone(),
        )
        .unwrap();
        assert!(tree_b.is_deleted_of(tree_b.find("data/foo.txt").unwrap()));
        write_file(root_b, "mod/foo.txt");
        link_dir(
            &mut tree_b,
            &mod_b,
            "data",
            LinkFlags::WHITEOUTS,
            provider,
            priority.clone(),
        )
        .unwrap();

        for tree in [&tree_a, &tree_b] {
            let node = tree.find("data/foo.txt").unwrap();
            assert!(tree.is_deleted_of(node));
            assert!(!tree.is_visible_of(node));
            assert!(tree.find_resolvable("data/foo.txt").is_none());

            assert_eq!(tree.layers_of(node).len(), 1);
            assert!(tree.data_of(node).is_none());
        }
    }

    #[test]
    fn higher_priority_provider_overrides_whiteout() {
        let providers = new_providers();
        let (provider_a, priority_a) = (providers[0].0, &providers[0].1);
        let (provider_b, priority_b) = (providers[1].0, &providers[1].1);
        let (provider_c, priority_c) = (providers[2].0, &providers[2].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let physical_a = write_file(root, "mod_a/foo.txt");
        let wh_dir = root.join("wh_b");
        write_file(root, &whiteout("wh_b/foo.txt"));
        let physical_c = write_file(root, "mod_c/foo.txt");

        let mut tree = Tree::new();
        link_file(
            &mut tree,
            &physical_a,
            "data/foo.txt",
            provider_a,
            priority_a.clone(),
        );
        link_dir(
            &mut tree,
            &wh_dir,
            "data",
            LinkFlags::WHITEOUTS,
            provider_b,
            priority_b.clone(),
        )
        .unwrap();

        let node = tree.find("data/foo.txt").unwrap();
        assert!(!tree.is_visible_of(node));

        link_file(
            &mut tree,
            &physical_c,
            "data/foo.txt",
            provider_c,
            priority_c.clone(),
        );

        let node = tree.find("data/foo.txt").unwrap();
        assert!(tree.is_visible_of(node));
        assert!(tree.is_file_of(node));
        assert_backing(&tree, node, &physical_c);

        let layers = tree.layers_of(node);
        assert_eq!(layers.len(), 3);
        match layers.role_at(priority_a).unwrap() {
            LayerRole::File(data) => assert_eq!(norm(&data.path), norm(&physical_a)),
            other => panic!("expected A's File layer at the bottom, got {other:?}"),
        }
        assert!(layers.at(priority_b).unwrap().is_deleted());
    }

    #[test]
    fn create_target_flag_lands_on_head_and_nested_dirs() {
        let providers = new_providers();
        let (provider, priority) = (providers[0].0, &providers[0].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let out_dir = root.join("out");
        write_file(root, "out/file.txt");
        write_file(root, "out/sub/nested.txt");

        let mut tree = Tree::new();
        let head = link_dir(
            &mut tree,
            &out_dir,
            "data/out",
            LinkFlags::CREATE_TARGET | LinkFlags::RECURSIVE,
            provider,
            priority.clone(),
        )
        .unwrap();

        assert_eq!(head, tree.find("data/out").unwrap());
        assert!(tree.flags_of(head).contains(NodeFlags::CREATE_TARGET));
        assert_backing(&tree, head, &out_dir);

        let sub = tree.find("data/out/sub").unwrap();
        assert!(tree.is_dir_of(sub));
        assert!(tree.flags_of(sub).contains(NodeFlags::CREATE_TARGET));
        assert_backing(&tree, sub, &out_dir.join("sub"));

        let file = tree.find("data/out/sub/nested.txt").unwrap();
        assert!(!tree.flags_of(file).contains(NodeFlags::CREATE_TARGET));
        assert_backing(&tree, file, &out_dir.join("sub/nested.txt"));

        let data = tree.find("data").unwrap();
        assert!(!tree.flags_of(data).contains(NodeFlags::CREATE_TARGET));
    }

    #[test]
    fn link_dir_on_nonexistent_path_errs_without_partial_tree() {
        let providers = new_providers();
        let (provider, priority) = (providers[0].0, &providers[0].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let missing = root.join("does-not-exist");

        let mut tree = Tree::new();
        let result = link_dir(
            &mut tree,
            &missing,
            "data/missing",
            LinkFlags::NONE,
            provider,
            priority.clone(),
        );

        assert!(result.is_err());
        assert!(tree.find("data").is_none());
        assert!(tree.find("data/missing").is_none());
    }
}
