use crate::{
    layer::{Priority, Provider},
    tree::{NodeId, VirtualTree},
    vfs::SharedDiskEntry,
};

fn merge<P: Provider>(
    dest_tree: &mut VirtualTree<P, SharedDiskEntry>,
    src_tree: &VirtualTree<P, SharedDiskEntry>,
    dest_node: NodeId,
    src_node: NodeId,
    provider: P,
    priority: Priority,
) {
    for src_child in src_tree.children_of(src_node) {
        let name = src_tree.name_of(src_child);
        let flags = src_tree.flags_of(src_child);
        let dest_child = match src_tree.role_of(src_child) {
            Some(role) => dest_tree.push_layer_from(
                dest_node,
                name,
                flags,
                provider,
                priority.clone(),
                role.clone(),
            ),
            None => dest_tree.pseudo_dir_from(dest_node, name),
        };

        merge(
            dest_tree,
            src_tree,
            dest_child,
            src_child,
            provider,
            priority.clone(),
        );
    }
}

fn exclude<P: Provider>(
    dest_tree: &mut VirtualTree<P, SharedDiskEntry>,
    src_tree: &VirtualTree<P, SharedDiskEntry>,
    dest_node: NodeId,
    src_node: NodeId,
    provider: P,
    priority: Priority,
) {
    for src_child in src_tree.children_of(src_node) {
        let name = src_tree.name_of(src_child);
        if let Some(dest_child) = dest_tree.child_of(dest_node, name) {
            exclude(
                dest_tree,
                src_tree,
                dest_child,
                src_child,
                provider,
                priority.clone(),
            );
            let _ = dest_tree.remove_layer_from(dest_child, provider, &priority);
            if !dest_tree.has_children_of(dest_child) && dest_tree.is_empty_of(dest_child) {
                dest_tree.remove_from(dest_node, name);
            }
        }
    }
}

fn resort<P: Provider>(
    dest_tree: &mut VirtualTree<P, SharedDiskEntry>,
    src_tree: &VirtualTree<P, SharedDiskEntry>,
    dest_node: NodeId,
    src_node: NodeId,
    provider: P,
    old_priority: &Priority,
    new_priority: Priority,
) {
    for src_child in src_tree.children_of(src_node) {
        let name = src_tree.name_of(src_child);
        if let Some(dest_child) = dest_tree.child_of(dest_node, name) {
            resort(
                dest_tree,
                src_tree,
                dest_child,
                src_child,
                provider,
                old_priority,
                new_priority.clone(),
            );
            dest_tree.reprioritize_layer_from(
                dest_child,
                old_priority,
                new_priority.clone(),
                provider,
            );
        }
    }
}

// multilayer src/mod trees later? fomod variant selection, base and hotfix composition. but still, yagni.
pub fn fold_in<P: Provider>(
    dest_tree: &mut VirtualTree<P, SharedDiskEntry>,
    src_tree: &VirtualTree<P, SharedDiskEntry>,
    provider: P,
    priority: Priority,
) {
    merge(
        dest_tree,
        src_tree,
        dest_tree.root,
        src_tree.root,
        provider,
        priority.clone(),
    );
    if let Some(role) = src_tree.role() {
        dest_tree.push_layer("", src_tree.flags(), provider, priority, role.clone());
    }
}

pub fn cut_out<P: Provider>(
    dest_tree: &mut VirtualTree<P, SharedDiskEntry>,
    src_tree: &VirtualTree<P, SharedDiskEntry>,
    provider: P,
    priority: Priority,
) {
    exclude(
        dest_tree,
        src_tree,
        dest_tree.root,
        src_tree.root,
        provider,
        priority.clone(),
    );
    if src_tree.role().is_some() {
        dest_tree.remove_layer(provider, &priority);
    }
}

pub fn reorder<P: Provider>(
    dest_tree: &mut VirtualTree<P, SharedDiskEntry>,
    src_tree: &VirtualTree<P, SharedDiskEntry>,
    provider: P,
    old_priority: &Priority,
    new_priority: Priority,
) {
    resort(
        dest_tree,
        src_tree,
        dest_tree.root,
        src_tree.root,
        provider,
        old_priority,
        new_priority.clone(),
    );
    if src_tree.role().is_some() {
        dest_tree.reprioritize_layer(old_priority, new_priority, provider);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use camino::{Utf8Path, Utf8PathBuf};
    use tempfile::tempdir;

    use super::{cut_out, fold_in, reorder};
    use crate::{
        layer::{LayerRole, Priority, ProviderId},
        tree::{
            NodeFlags, NodeId, VirtualTree,
            link::{LinkFlags, link_dir, link_file},
        },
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

    fn link_local(
        dir: &Utf8Path,
        virtual_path: &str,
        flags: LinkFlags,
        provider: ProviderId,
        priority: &Priority,
    ) -> Tree {
        let mut local = Tree::new();
        link_dir(
            &mut local,
            dir,
            virtual_path,
            flags,
            provider,
            priority.clone(),
        )
        .unwrap();
        local
    }

    #[test]
    fn fold_merges_multi_component_virtual_path() {
        let providers = new_providers();
        let (provider, priority) = (providers[0].0, &providers[0].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let mod_dir = root.join("mod");
        write_file(root, "mod/weapons/sword.nif");

        let local = link_local(
            &mod_dir,
            "data/meshes",
            LinkFlags::RECURSIVE,
            provider,
            priority,
        );
        let mut global = Tree::new();
        fold_in(&mut global, &local, provider, priority.clone());

        let sword = global
            .find_resolvable("data/meshes/weapons/sword.nif")
            .unwrap();
        assert!(global.is_file_of(sword));
        assert_backing(&global, sword, &mod_dir.join("weapons/sword.nif"));

        let meshes = global.find("data/meshes").unwrap();
        assert!(global.is_dir_of(meshes));
        assert_backing(&global, meshes, &mod_dir);
    }

    #[test]
    fn fold_conflict_layers_by_priority() {
        let providers = new_providers();
        let (provider_a, priority_a) = (providers[0].0, &providers[0].1);
        let (provider_b, priority_b) = (providers[1].0, &providers[1].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let mod_a = root.join("mod_a");
        write_file(root, "mod_a/foo.txt");
        let mod_b = root.join("mod_b");
        write_file(root, "mod_b/foo.txt");

        let local_a = link_local(&mod_a, "data", LinkFlags::NONE, provider_a, priority_a);
        let local_b = link_local(&mod_b, "data", LinkFlags::NONE, provider_b, priority_b);

        let mut global = Tree::new();
        fold_in(&mut global, &local_a, provider_a, priority_a.clone());
        fold_in(&mut global, &local_b, provider_b, priority_b.clone());

        let foo = global.find("data/foo.txt").unwrap();
        let layers = global.layers_of(foo);
        assert_eq!(layers.len(), 2);
        assert_eq!(layers.top_provider().unwrap(), provider_b);
        assert_backing(&global, foo, &mod_b.join("foo.txt"));
        match layers.role_at(priority_a).unwrap() {
            LayerRole::File(data) => assert_eq!(norm(&data.path), norm(&mod_a.join("foo.txt"))),
            other => panic!("expected A's File layer underneath, got {other:?}"),
        }
    }

    #[test]
    fn fold_places_nested_whiteout_at_nested_path() {
        let providers = new_providers();
        let (provider, priority) = (providers[0].0, &providers[0].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let wh_dir = root.join("wh");
        write_file(root, &whiteout("wh/meshes/foo.txt"));

        let local = link_local(
            &wh_dir,
            "data",
            LinkFlags::WHITEOUTS | LinkFlags::RECURSIVE,
            provider,
            priority,
        );
        let mut global = Tree::new();
        fold_in(&mut global, &local, provider, priority.clone());

        let node = global.find("data/meshes/foo.txt").unwrap();
        assert!(global.is_deleted_of(node));
        assert!(!global.is_visible_of(node));

        assert!(global.find("foo.txt").is_none());
        assert!(global.find("data/foo.txt").is_none());

        assert!(global.find(&whiteout("data/meshes/foo.txt")).is_none());
    }

    #[test]
    fn fold_delete_shadows_lower_priority_file() {
        let providers = new_providers();
        let (provider_a, priority_a) = (providers[0].0, &providers[0].1);
        let (provider_b, priority_b) = (providers[1].0, &providers[1].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let mod_a = root.join("mod_a");
        write_file(root, "mod_a/foo.txt");
        let wh_b = root.join("wh_b");
        write_file(root, &whiteout("wh_b/foo.txt"));

        let local_a = link_local(&mod_a, "data", LinkFlags::NONE, provider_a, priority_a);
        let local_b = link_local(&wh_b, "data", LinkFlags::WHITEOUTS, provider_b, priority_b);

        let mut global = Tree::new();
        fold_in(&mut global, &local_a, provider_a, priority_a.clone());
        fold_in(&mut global, &local_b, provider_b, priority_b.clone());

        let foo = global.find("data/foo.txt").unwrap();
        assert!(global.is_deleted_of(foo));
        assert!(!global.is_visible_of(foo));
        assert!(global.find_resolvable("data/foo.txt").is_none());

        let layers = global.layers_of(foo);
        assert_eq!(layers.len(), 2);
        assert_eq!(global.provider_at_of(foo, priority_b).unwrap(), provider_b);
        match layers.role_at(priority_a).unwrap() {
            LayerRole::File(data) => assert_eq!(norm(&data.path), norm(&mod_a.join("foo.txt"))),
            other => panic!("expected A's File layer underneath, got {other:?}"),
        }
    }

    #[test]
    fn fold_root_level_link_backs_global_root() {
        let providers = new_providers();
        let (provider, priority) = (providers[0].0, &providers[0].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let mod_dir = root.join("mod");
        write_file(root, "mod/foo.txt");
        write_file(root, "mod/sub/bar.txt");

        let local = link_local(&mod_dir, "", LinkFlags::RECURSIVE, provider, priority);

        assert!(matches!(local.role(), Some(LayerRole::Dir(Some(_)))));

        let mut global = Tree::new();
        fold_in(&mut global, &local, provider, priority.clone());

        let data = global.data().expect("global root should have backing data");
        assert_eq!(norm(&data.path), norm(&mod_dir));

        assert_backing(
            &global,
            global.find("foo.txt").unwrap(),
            &mod_dir.join("foo.txt"),
        );
        assert_backing(
            &global,
            global.find("sub/bar.txt").unwrap(),
            &mod_dir.join("sub/bar.txt"),
        );
    }

    #[test]
    fn fold_merges_placeholder_structure_without_layers() {
        let providers = new_providers();
        let (provider, priority) = (providers[0].0, &providers[0].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let physical = write_file(root, "mod/file.txt");

        let mut local = Tree::new();
        link_file(
            &mut local,
            &physical,
            "data/meshes/deep/file.txt",
            provider,
            priority.clone(),
        );

        let mut global = Tree::new();
        fold_in(&mut global, &local, provider, priority.clone());

        for path in ["data", "data/meshes", "data/meshes/deep"] {
            let id = global.find(path).unwrap();
            assert!(
                global.flags_of(id).contains(NodeFlags::PLACEHOLDER),
                "{path}"
            );
            assert_eq!(global.layers_of(id).len(), 0, "{path}");
            assert!(global.data_of(id).is_none(), "{path}");
            assert!(global.is_visible_of(id), "{path}");
        }

        let file = global.find("data/meshes/deep/file.txt").unwrap();
        assert!(global.is_file_of(file));
        assert_backing(&global, file, &physical);
    }

    #[test]
    fn fold_is_idempotent_on_refold() {
        let providers = new_providers();
        let (provider, priority) = (providers[0].0, &providers[0].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let mod_dir = root.join("mod");
        write_file(root, "mod/foo.txt");
        write_file(root, "mod/sub/bar.txt");

        let local = link_local(&mod_dir, "data", LinkFlags::RECURSIVE, provider, priority);
        let paths = ["data", "data/foo.txt", "data/sub", "data/sub/bar.txt"];

        let mut global = Tree::new();
        fold_in(&mut global, &local, provider, priority.clone());
        let lengths: Vec<usize> = paths
            .iter()
            .map(|p| global.layers_of(global.find(p).unwrap()).len())
            .collect();

        fold_in(&mut global, &local, provider, priority.clone());
        let lengths_after: Vec<usize> = paths
            .iter()
            .map(|p| global.layers_of(global.find(p).unwrap()).len())
            .collect();

        assert_eq!(lengths, lengths_after);
        assert!(lengths_after.iter().all(|&len| len == 1));

        let data = global.find("data").unwrap();
        assert_eq!(global.children_of(data).count(), 2);
        assert_backing(
            &global,
            global.find("data/foo.txt").unwrap(),
            &mod_dir.join("foo.txt"),
        );
    }

    #[test]
    fn fold_preserves_unrelated_content() {
        let providers = new_providers();
        let (provider_a, priority_a) = (providers[0].0, &providers[0].1);
        let (provider_b, priority_b) = (providers[1].0, &providers[1].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let mod_x = root.join("mod_x");
        write_file(root, "mod_x/foo.txt");
        let mod_y = root.join("mod_y");
        write_file(root, "mod_y/bar.txt");

        let local_x = link_local(&mod_x, "data", LinkFlags::NONE, provider_a, priority_a);
        let local_y = link_local(&mod_y, "textures", LinkFlags::NONE, provider_b, priority_b);

        let mut global = Tree::new();
        fold_in(&mut global, &local_x, provider_a, priority_a.clone());
        let foo_before = global.find("data/foo.txt").unwrap();

        fold_in(&mut global, &local_y, provider_b, priority_b.clone());

        assert_eq!(global.find("data/foo.txt").unwrap(), foo_before);
        assert_eq!(global.layers_of(foo_before).len(), 1);
        assert_eq!(
            global.provider_at_of(foo_before, priority_a).unwrap(),
            provider_a
        );
        assert_backing(&global, foo_before, &mod_x.join("foo.txt"));

        assert_backing(
            &global,
            global.find("textures/bar.txt").unwrap(),
            &mod_y.join("bar.txt"),
        );
    }

    #[test]
    fn fold_empty_local_tree_changes_nothing() {
        let providers = new_providers();
        let (provider_a, priority_a) = (providers[0].0, &providers[0].1);
        let (provider_b, priority_b) = (providers[1].0, &providers[1].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let mod_x = root.join("mod_x");
        write_file(root, "mod_x/foo.txt");

        let local_x = link_local(&mod_x, "data", LinkFlags::NONE, provider_a, priority_a);
        let mut global = Tree::new();
        fold_in(&mut global, &local_x, provider_a, priority_a.clone());
        let foo = global.find("data/foo.txt").unwrap();
        let root_children = global.children().count();

        let empty = Tree::new();
        fold_in(&mut global, &empty, provider_b, priority_b.clone());

        assert_eq!(global.children().count(), root_children);
        assert_eq!(global.find("data/foo.txt").unwrap(), foo);
        assert_eq!(global.layers_of(foo).len(), 1);
        assert_backing(&global, foo, &mod_x.join("foo.txt"));

        assert!(global.data().is_none());
        assert!(global.provider_at(priority_b).is_none());
    }

    #[test]
    fn cut_out_reveals_lower_priority_backing() {
        let providers = new_providers();
        let (provider_a, priority_a) = (providers[0].0, &providers[0].1);
        let (provider_b, priority_b) = (providers[1].0, &providers[1].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let mod_a = root.join("mod_a");
        write_file(root, "mod_a/foo.txt");
        let mod_b = root.join("mod_b");
        write_file(root, "mod_b/foo.txt");

        let local_a = link_local(&mod_a, "data", LinkFlags::NONE, provider_a, priority_a);
        let local_b = link_local(&mod_b, "data", LinkFlags::NONE, provider_b, priority_b);

        let mut global = Tree::new();
        fold_in(&mut global, &local_a, provider_a, priority_a.clone());
        fold_in(&mut global, &local_b, provider_b, priority_b.clone());
        let foo = global.find("data/foo.txt").unwrap();
        assert_eq!(global.layers_of(foo).len(), 2);
        assert_backing(&global, foo, &mod_b.join("foo.txt"));

        cut_out(&mut global, &local_b, provider_b, priority_b.clone());

        let foo = global.find("data/foo.txt").unwrap();
        assert!(global.is_visible_of(foo));
        assert!(global.is_file_of(foo));
        assert_eq!(global.layers_of(foo).len(), 1);
        assert_eq!(global.provider_of(foo).unwrap(), provider_a);
        assert_backing(&global, foo, &mod_a.join("foo.txt"));

        let data = global.find("data").unwrap();
        assert_eq!(global.layers_of(data).len(), 1);
        assert_backing(&global, data, &mod_a);
    }

    #[test]
    fn cut_out_prunes_husks_preserves_shared_dirs() {
        let providers = new_providers();
        let (provider_a, priority_a) = (providers[0].0, &providers[0].1);
        let (provider_b, priority_b) = (providers[1].0, &providers[1].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let mod_a = root.join("mod_a");
        write_file(root, "mod_a/meshes/weapons/sword.nif");
        let mod_b = root.join("mod_b");
        write_file(root, "mod_b/foo.txt");

        let local_a = link_local(&mod_a, "data", LinkFlags::RECURSIVE, provider_a, priority_a);
        let local_b = link_local(&mod_b, "data", LinkFlags::NONE, provider_b, priority_b);

        let mut sole = Tree::new();
        fold_in(&mut sole, &local_a, provider_a, priority_a.clone());
        cut_out(&mut sole, &local_a, provider_a, priority_a.clone());
        assert!(sole.find("data").is_none());
        assert_eq!(sole.children().count(), 0);

        let mut global = Tree::new();
        fold_in(&mut global, &local_a, provider_a, priority_a.clone());
        fold_in(&mut global, &local_b, provider_b, priority_b.clone());
        cut_out(&mut global, &local_a, provider_a, priority_a.clone());

        assert!(global.find("data/meshes").is_none());
        let data = global.find("data").unwrap();
        assert_eq!(global.layers_of(data).len(), 1);
        assert_backing(&global, data, &mod_b);
        let foo = global.find("data/foo.txt").unwrap();
        assert_eq!(global.layers_of(foo).len(), 1);
        assert_backing(&global, foo, &mod_b.join("foo.txt"));
    }

    #[test]
    fn cut_out_removes_root_layer() {
        let providers = new_providers();
        let (provider, priority) = (providers[0].0, &providers[0].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let mod_dir = root.join("mod");
        write_file(root, "mod/foo.txt");

        let local = link_local(&mod_dir, "", LinkFlags::NONE, provider, priority);
        let mut global = Tree::new();
        fold_in(&mut global, &local, provider, priority.clone());
        assert_eq!(norm(&global.data().unwrap().path), norm(&mod_dir));

        cut_out(&mut global, &local, provider, priority.clone());

        assert!(global.data().is_none());
        assert!(global.is_empty());
        assert!(global.find("foo.txt").is_none());
        assert_eq!(global.children().count(), 0);
    }

    #[test]
    fn cut_out_never_folded_provider_is_noop() {
        let providers = new_providers();
        let (provider_a, priority_a) = (providers[0].0, &providers[0].1);
        let (provider_b, priority_b) = (providers[1].0, &providers[1].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let mod_a = root.join("mod_a");
        write_file(root, "mod_a/foo.txt");
        let mod_b = root.join("mod_b");
        write_file(root, "mod_b/foo.txt");

        let local_a = link_local(&mod_a, "data", LinkFlags::NONE, provider_a, priority_a);
        let local_b = link_local(&mod_b, "data", LinkFlags::NONE, provider_b, priority_b);

        let mut global = Tree::new();
        fold_in(&mut global, &local_a, provider_a, priority_a.clone());
        let foo = global.find("data/foo.txt").unwrap();
        let root_children = global.children().count();

        cut_out(&mut global, &local_b, provider_b, priority_b.clone());

        assert_eq!(global.children().count(), root_children);
        assert_eq!(global.find("data/foo.txt").unwrap(), foo);
        assert_eq!(global.layers_of(foo).len(), 1);
        assert_backing(&global, foo, &mod_a.join("foo.txt"));
        let data = global.find("data").unwrap();
        assert_eq!(global.layers_of(data).len(), 1);
        assert_backing(&global, data, &mod_a);
    }

    #[test]
    fn cut_out_partial_removes_only_its_paths() {
        let providers = new_providers();
        let (provider_a, priority_a) = (providers[0].0, &providers[0].1);
        let (provider_b, priority_b) = (providers[1].0, &providers[1].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let mod_a = root.join("mod_a");
        write_file(root, "mod_a/foo.txt");
        write_file(root, "mod_a/meshes/sword.nif");
        let mod_b = root.join("mod_b");
        write_file(root, "mod_b/foo.txt");
        write_file(root, "mod_b/textures/bar.txt");

        let local_a = link_local(&mod_a, "data", LinkFlags::RECURSIVE, provider_a, priority_a);
        let local_b = link_local(&mod_b, "data", LinkFlags::RECURSIVE, provider_b, priority_b);

        let mut global = Tree::new();
        fold_in(&mut global, &local_a, provider_a, priority_a.clone());
        fold_in(&mut global, &local_b, provider_b, priority_b.clone());

        cut_out(&mut global, &local_a, provider_a, priority_a.clone());

        let foo = global.find("data/foo.txt").unwrap();
        assert_eq!(global.layers_of(foo).len(), 1);
        assert_backing(&global, foo, &mod_b.join("foo.txt"));

        assert!(global.find("data/meshes").is_none());

        let bar = global.find("data/textures/bar.txt").unwrap();
        assert_eq!(global.layers_of(bar).len(), 1);
        assert_backing(&global, bar, &mod_b.join("textures/bar.txt"));
        let data = global.find("data").unwrap();
        assert_eq!(global.layers_of(data).len(), 1);
        assert_backing(&global, data, &mod_b);
    }

    #[test]
    fn cut_out_whiteout_unshadows_file() {
        let providers = new_providers();
        let (provider_a, priority_a) = (providers[0].0, &providers[0].1);
        let (provider_b, priority_b) = (providers[1].0, &providers[1].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let mod_a = root.join("mod_a");
        write_file(root, "mod_a/foo.txt");
        let wh_b = root.join("wh_b");
        write_file(root, &whiteout("wh_b/foo.txt"));

        let local_a = link_local(&mod_a, "data", LinkFlags::NONE, provider_a, priority_a);
        let local_b = link_local(&wh_b, "data", LinkFlags::WHITEOUTS, provider_b, priority_b);

        let mut global = Tree::new();
        fold_in(&mut global, &local_a, provider_a, priority_a.clone());
        fold_in(&mut global, &local_b, provider_b, priority_b.clone());
        let foo = global.find("data/foo.txt").unwrap();
        assert!(global.is_deleted_of(foo));
        assert!(!global.is_visible_of(foo));

        cut_out(&mut global, &local_b, provider_b, priority_b.clone());

        let foo = global.find("data/foo.txt").unwrap();
        assert!(global.is_visible_of(foo));
        assert!(global.is_file_of(foo));
        assert_eq!(global.layers_of(foo).len(), 1);
        assert_backing(&global, foo, &mod_a.join("foo.txt"));
        assert_eq!(global.find_resolvable("data/foo.txt").unwrap(), foo);
    }

    #[test]
    fn fold_cut_refold_cycle_restores_state() {
        let providers = new_providers();
        let (provider, priority) = (providers[0].0, &providers[0].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let mod_dir = root.join("mod");
        write_file(root, "mod/foo.txt");
        write_file(root, "mod/meshes/sword.nif");

        let local = link_local(&mod_dir, "data", LinkFlags::RECURSIVE, provider, priority);
        let paths = [
            "data",
            "data/foo.txt",
            "data/meshes",
            "data/meshes/sword.nif",
        ];

        let snapshot = |tree: &Tree| -> Vec<(usize, Option<String>, bool, bool)> {
            paths
                .iter()
                .map(|p| {
                    let id = tree.find(p).expect("path should exist");
                    (
                        tree.layers_of(id).len(),
                        tree.data_of(id).map(|d| norm(&d.path)),
                        tree.is_file_of(id),
                        tree.is_visible_of(id),
                    )
                })
                .collect()
        };

        let mut global = Tree::new();
        fold_in(&mut global, &local, provider, priority.clone());
        let after_fold = snapshot(&global);

        cut_out(&mut global, &local, provider, priority.clone());
        assert!(paths.iter().all(|p| global.find(p).is_none()));
        assert_eq!(global.children().count(), 0);

        fold_in(&mut global, &local, provider, priority.clone());
        assert_eq!(after_fold, snapshot(&global));

        cut_out(&mut global, &local, provider, priority.clone());
        assert!(paths.iter().all(|p| global.find(p).is_none()));
        assert_eq!(global.children().count(), 0);
    }

    #[test]
    fn reorder_flips_winner() {
        let providers = new_providers();
        let (provider_a, priority_a) = (providers[0].0, &providers[0].1);
        let (provider_b, priority_b) = (providers[1].0, &providers[1].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let mod_a = root.join("mod_a");
        write_file(root, "mod_a/foo.txt");
        let mod_b = root.join("mod_b");
        write_file(root, "mod_b/foo.txt");

        let local_a = link_local(&mod_a, "data", LinkFlags::NONE, provider_a, priority_a);
        let local_b = link_local(&mod_b, "data", LinkFlags::NONE, provider_b, priority_b);

        let mut global = Tree::new();
        fold_in(&mut global, &local_a, provider_a, priority_a.clone());
        fold_in(&mut global, &local_b, provider_b, priority_b.clone());
        let foo = global.find("data/foo.txt").unwrap();
        assert_backing(&global, foo, &mod_b.join("foo.txt"));

        let above_b = priority_b.after();
        reorder(
            &mut global,
            &local_a,
            provider_a,
            priority_a,
            above_b.clone(),
        );

        let foo = global.find("data/foo.txt").unwrap();
        let layers = global.layers_of(foo);
        assert_eq!(layers.len(), 2);
        assert_eq!(layers.top_provider().unwrap(), provider_a);
        assert_backing(&global, foo, &mod_a.join("foo.txt"));
        assert_eq!(global.provider_at_of(foo, &above_b).unwrap(), provider_a);
        assert_eq!(global.provider_at_of(foo, priority_b).unwrap(), provider_b);
        assert!(layers.role_at(priority_a).is_none());
    }

    #[test]
    fn reorder_repositions_delete_layer() {
        let providers = new_providers();
        let (provider_a, priority_a) = (providers[0].0, &providers[0].1);
        let (provider_b, priority_b) = (providers[1].0, &providers[1].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let mod_a = root.join("mod_a");
        write_file(root, "mod_a/foo.txt");
        let wh_b = root.join("wh_b");
        write_file(root, &whiteout("wh_b/foo.txt"));

        let local_a = link_local(&mod_a, "data", LinkFlags::NONE, provider_a, priority_a);
        let local_b = link_local(&wh_b, "data", LinkFlags::WHITEOUTS, provider_b, priority_b);

        let mut global = Tree::new();
        fold_in(&mut global, &local_a, provider_a, priority_a.clone());
        fold_in(&mut global, &local_b, provider_b, priority_b.clone());
        let foo = global.find("data/foo.txt").unwrap();
        assert!(!global.is_visible_of(foo));

        let below_a = priority_a.before();
        reorder(
            &mut global,
            &local_b,
            provider_b,
            priority_b,
            below_a.clone(),
        );

        let foo = global.find("data/foo.txt").unwrap();
        let layers = global.layers_of(foo);
        assert_eq!(layers.len(), 2);
        assert!(global.is_visible_of(foo));
        assert!(global.is_file_of(foo));
        assert_backing(&global, foo, &mod_a.join("foo.txt"));

        assert!(global.is_deleted_at_of(foo, &below_a));
        assert_eq!(global.provider_at_of(foo, &below_a).unwrap(), provider_b);
        assert!(layers.role_at(priority_b).is_none());
        match layers.role_at(priority_a).unwrap() {
            LayerRole::File(data) => assert_eq!(norm(&data.path), norm(&mod_a.join("foo.txt"))),
            other => panic!("expected A's File layer, got {other:?}"),
        }
    }

    #[test]
    fn reorder_leaves_unrelated_providers_untouched() {
        let providers = new_providers();
        let (provider_a, priority_a) = (providers[0].0, &providers[0].1);
        let (provider_b, priority_b) = (providers[1].0, &providers[1].1);
        let (provider_c, priority_c) = (providers[2].0, &providers[2].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let mod_a = root.join("mod_a");
        write_file(root, "mod_a/foo.txt");
        let mod_b = root.join("mod_b");
        write_file(root, "mod_b/foo.txt");
        let mod_c = root.join("mod_c");
        write_file(root, "mod_c/foo.txt");
        write_file(root, "mod_c/textures/bar.txt");

        let local_a = link_local(&mod_a, "data", LinkFlags::NONE, provider_a, priority_a);
        let local_b = link_local(&mod_b, "data", LinkFlags::NONE, provider_b, priority_b);
        let local_c = link_local(&mod_c, "data", LinkFlags::RECURSIVE, provider_c, priority_c);

        let mut global = Tree::new();
        fold_in(&mut global, &local_a, provider_a, priority_a.clone());
        fold_in(&mut global, &local_b, provider_b, priority_b.clone());
        fold_in(&mut global, &local_c, provider_c, priority_c.clone());

        let foo = global.find("data/foo.txt").unwrap();
        let c_foo_layer = global.layers_of(foo).at(priority_c).unwrap().clone();
        let bar = global.find("data/textures/bar.txt").unwrap();
        let bar_layers_len = global.layers_of(bar).len();
        let root_keys: Vec<String> = global
            .children()
            .map(|c| global.name_of(c).to_string())
            .collect();
        let data_keys: Vec<String> = global
            .children_of(global.find("data").unwrap())
            .map(|c| global.name_of(c).to_string())
            .collect();

        let above_c = priority_c.after();
        reorder(&mut global, &local_b, provider_b, priority_b, above_c);

        let foo = global.find("data/foo.txt").unwrap();
        assert_eq!(global.layers_of(foo).len(), 3);
        assert_eq!(Some(&c_foo_layer), global.layers_of(foo).at(priority_c));

        assert_eq!(global.find("data/textures/bar.txt").unwrap(), bar);
        assert_eq!(global.layers_of(bar).len(), bar_layers_len);
        assert_backing(&global, bar, &mod_c.join("textures/bar.txt"));

        let root_keys_after: Vec<String> = global
            .children()
            .map(|c| global.name_of(c).to_string())
            .collect();
        let data_keys_after: Vec<String> = global
            .children_of(global.find("data").unwrap())
            .map(|c| global.name_of(c).to_string())
            .collect();
        assert_eq!(root_keys, root_keys_after);
        assert_eq!(data_keys, data_keys_after);
    }

    #[test]
    fn reorder_moves_root_layer() {
        let providers = new_providers();
        let (provider_a, priority_a) = (providers[0].0, &providers[0].1);
        let (provider_b, priority_b) = (providers[1].0, &providers[1].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let mod_a = root.join("mod_a");
        write_file(root, "mod_a/foo.txt");
        let mod_b = root.join("mod_b");
        write_file(root, "mod_b/bar.txt");

        let local_a = link_local(&mod_a, "", LinkFlags::NONE, provider_a, priority_a);
        let local_b = link_local(&mod_b, "", LinkFlags::NONE, provider_b, priority_b);

        let mut global = Tree::new();
        fold_in(&mut global, &local_a, provider_a, priority_a.clone());
        fold_in(&mut global, &local_b, provider_b, priority_b.clone());
        assert_eq!(norm(&global.data().unwrap().path), norm(&mod_b));

        let above_b = priority_b.after();
        reorder(
            &mut global,
            &local_a,
            provider_a,
            priority_a,
            above_b.clone(),
        );

        assert_eq!(global.layers().len(), 2);
        assert_eq!(norm(&global.data().unwrap().path), norm(&mod_a));
        assert_eq!(global.provider_at(&above_b).unwrap(), provider_a);
        assert_eq!(global.provider_at(priority_b).unwrap(), provider_b);
        assert!(global.role_at(priority_a).is_none());
        match global.role_at(&above_b).unwrap() {
            LayerRole::Dir(Some(data)) => assert_eq!(norm(&data.path), norm(&mod_a)),
            other => panic!("expected A's Dir layer at the new slot, got {other:?}"),
        }
    }

    #[test]
    fn reorder_is_noop_on_scaffold_placeholders() {
        let providers = new_providers();
        let (provider, priority) = (providers[0].0, &providers[0].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let physical = write_file(root, "mod/file.txt");

        let mut local = Tree::new();
        link_file(
            &mut local,
            &physical,
            "data/meshes/deep/file.txt",
            provider,
            priority.clone(),
        );

        let mut global = Tree::new();
        fold_in(&mut global, &local, provider, priority.clone());

        let new_priority = priority.after();
        reorder(
            &mut global,
            &local,
            provider,
            priority,
            new_priority.clone(),
        );

        for path in ["data", "data/meshes", "data/meshes/deep"] {
            let id = global.find(path).unwrap();
            assert_eq!(global.layers_of(id).len(), 0, "{path}");
            assert!(
                global.flags_of(id).contains(NodeFlags::PLACEHOLDER),
                "{path}"
            );
            assert!(global.role_at_of(id, &new_priority).is_none(), "{path}");
        }

        let file = global.find("data/meshes/deep/file.txt").unwrap();
        assert_eq!(global.layers_of(file).len(), 1);
        assert!(global.role_at_of(file, priority).is_none());
        assert_eq!(
            global.provider_at_of(file, &new_priority).unwrap(),
            provider
        );
        assert_backing(&global, file, &physical);
    }

    #[test]
    fn reorder_round_trip_restores_state() {
        let providers = new_providers();
        let (provider_a, priority_a) = (providers[0].0, &providers[0].1);
        let (provider_b, priority_b) = (providers[1].0, &providers[1].1);
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let mod_a = root.join("mod_a");
        write_file(root, "mod_a/foo.txt");
        let mod_b = root.join("mod_b");
        write_file(root, "mod_b/foo.txt");

        let local_a = link_local(&mod_a, "data", LinkFlags::NONE, provider_a, priority_a);
        let local_b = link_local(&mod_b, "data", LinkFlags::NONE, provider_b, priority_b);

        let snapshot = |tree: &Tree| {
            let foo = tree.find("data/foo.txt").unwrap();
            let layers = tree.layers_of(foo);
            (
                layers.len(),
                layers.top_provider_owned().unwrap(),
                layers.at(priority_a).map(|l| {
                    norm(&match &l.role {
                        LayerRole::File(data) => data.path.clone(),
                        _ => panic!("expected File layer"),
                    })
                }),
                layers.at(priority_b).map(|l| {
                    norm(&match &l.role {
                        LayerRole::File(data) => data.path.clone(),
                        _ => panic!("expected File layer"),
                    })
                }),
            )
        };

        let mut global = Tree::new();
        fold_in(&mut global, &local_a, provider_a, priority_a.clone());
        fold_in(&mut global, &local_b, provider_b, priority_b.clone());
        let original = snapshot(&global);

        let above_b = priority_b.after();
        reorder(
            &mut global,
            &local_a,
            provider_a,
            priority_a,
            above_b.clone(),
        );
        let flipped = snapshot(&global);
        assert_ne!(original, flipped);
        assert_eq!(flipped.1, provider_a.clone());

        reorder(
            &mut global,
            &local_a,
            provider_a,
            &above_b,
            priority_a.clone(),
        );
        assert_eq!(original, snapshot(&global));
    }
}
