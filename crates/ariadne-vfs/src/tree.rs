pub mod link;

use std::mem;

use bitflags::bitflags;
use indexmap::IndexMap;
use slotmap::{SlotMap, new_key_type};
use uncased::{AsUncased, Uncased};

use crate::wildcard;

pub fn components(path: &str) -> impl Iterator<Item = &str> + '_ {
    path.split(['/', '\\'])
        .filter(|c| !c.is_empty() && *c != ".")
}

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct NodeFlags: u8
    {
        const NONE = 0x0;
        const DIR = 0x1;
        const PLACEHOLDER = 0x2;
        const CREATE_TARGET = 0x4;
    }
}

new_key_type! {
    pub struct NodeId;
}

pub struct VirtualNode<T> {
    name: Box<str>,
    flags: NodeFlags,
    data: Option<T>,
    parent: Option<NodeId>,
    children: IndexMap<Uncased<'static>, NodeId>,
}

impl<T> VirtualNode<T> {
    pub fn is_dir(&self) -> bool {
        self.flags.contains(NodeFlags::DIR)
    }
    pub fn is_file(&self) -> bool {
        !self.is_dir()
    }
    pub fn name(&self) -> &str {
        self.name.as_ref()
    }
    pub fn data(&self) -> Option<&T> {
        self.data.as_ref()
    }
    pub fn flags(&self) -> NodeFlags {
        self.flags
    }
}

pub struct VirtualTree<T> {
    nodes: SlotMap<NodeId, VirtualNode<T>>,
    root: NodeId,
}

impl<T> std::ops::Index<NodeId> for VirtualTree<T> {
    type Output = VirtualNode<T>;
    fn index(&self, id: NodeId) -> &Self::Output {
        &self.nodes[id]
    }
}

impl<T> std::ops::IndexMut<NodeId> for VirtualTree<T> {
    fn index_mut(&mut self, id: NodeId) -> &mut Self::Output {
        &mut self.nodes[id]
    }
}

impl<T> Default for VirtualTree<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> VirtualTree<T> {
    pub fn new() -> Self {
        let mut map: SlotMap<NodeId, VirtualNode<T>> = SlotMap::with_key();
        let root = map.insert(VirtualNode {
            name: "".into(),
            flags: NodeFlags::DIR,
            data: None,
            parent: None,
            children: IndexMap::new(),
        });
        Self { nodes: map, root }
    }

    pub fn name_of(&self, id: NodeId) -> &str {
        self[id].name()
    }

    pub fn name(&self) -> &str {
        ""
    }

    pub fn data_of(&self, id: NodeId) -> Option<&T> {
        self[id].data()
    }

    pub fn data(&self) -> Option<&T> {
        self[self.root].data()
    }

    pub fn set_data_of(&mut self, id: NodeId, data: Option<T>) {
        self[id].data = data;
    }

    pub fn set_data(&mut self, data: Option<T>) {
        self.set_data_of(self.root, data);
    }

    pub fn flags_of(&self, id: NodeId) -> NodeFlags {
        self[id].flags()
    }

    pub fn flags(&self) -> NodeFlags {
        self[self.root].flags()
    }

    pub fn set_flags_of(&mut self, id: NodeId, flag: NodeFlags, enable: bool) {
        self[id].flags.set(flag, enable);
    }

    pub fn set_flags(&mut self, flag: NodeFlags, enable: bool) {
        self.set_flags_of(self.root, flag, enable);
    }

    pub fn is_dir_of(&self, id: NodeId) -> bool {
        self[id].is_dir()
    }

    pub fn is_file_of(&self, id: NodeId) -> bool {
        self[id].is_file()
    }

    pub fn get(&self, id: NodeId) -> Option<&VirtualNode<T>> {
        self.nodes.get(id)
    }

    pub fn check(&self, id: NodeId) -> Option<NodeId> {
        if self.nodes.contains_key(id) {
            Some(id)
        } else {
            None
        }
    }

    pub fn parent_of(&self, id: NodeId) -> Option<NodeId> {
        self[id].parent
    }

    pub fn path_of(&self, id: NodeId) -> String {
        match self.parent_of(id) {
            None => String::new(),
            Some(parent) => {
                let parent_path = self.path_of(parent);
                if parent_path.is_empty() {
                    self.name_of(id).to_string()
                } else {
                    format!("{parent_path}\\{}", self.name_of(id))
                }
            }
        }
    }

    pub fn children_of<'a>(&'a self, id: NodeId) -> impl Iterator<Item = NodeId> + 'a {
        self[id].children.values().copied()
    }

    pub fn children<'a>(&'a self) -> impl Iterator<Item = NodeId> + 'a {
        self.children_of(self.root)
    }

    pub fn child_of(&self, id: NodeId, name: &str) -> Option<NodeId> {
        self[id].children.get(name.as_uncased()).cloned()
    }

    pub fn child(&self, name: &str) -> Option<NodeId> {
        self.child_of(self.root, name)
    }

    pub fn push_from(&mut self, parent_id: NodeId, mut child: VirtualNode<T>) -> NodeId {
        let key = Uncased::from_owned(child.name.to_string());
        child.parent = Some(parent_id);
        let child_id = self.nodes.insert(child);

        self[parent_id]
            .children
            .insert_sorted_by(key, child_id, |k1, _, k2, _| k1.cmp(k2));
        child_id
    }

    pub fn push(&mut self, child: VirtualNode<T>) -> NodeId {
        self.push_from(self.root, child)
    }

    pub fn remove_children_from(&mut self, id: NodeId) {
        let children = mem::take(&mut self[id].children).into_values();
        self[id].children.clear();
        for child in children {
            self.remove_node(child);
        }
    }

    pub fn remove_from(&mut self, id: NodeId, name: &str) -> Option<NodeId> {
        let id = self[id].children.shift_remove(name.as_uncased())?;
        self.remove_node(id);
        Some(id)
    }

    pub fn remove(&mut self, name: &str) -> Option<NodeId> {
        self.remove_from(self.root, name)
    }

    pub fn remove_path_from(&mut self, id: NodeId, path: &str) -> Option<NodeId> {
        let mut current = id;
        let mut name: &str = "";
        for component in components(path) {
            if !name.is_empty() {
                current = *self[current].children.get(name.as_uncased())?;
            }
            name = component;
        }
        self.remove_from(current, name)
    }
    pub fn remove_path(&mut self, path: &str) -> Option<NodeId> {
        self.remove_path_from(self.root, path)
    }

    fn remove_node(&mut self, id: NodeId) {
        let children = mem::take(&mut self[id].children).into_values();
        for child in children {
            self.remove_node(child);
        }
        self[id].parent = None;
        self.nodes.remove(id);
    }

    pub fn find_from(&self, id: NodeId, path: &str) -> Option<NodeId> {
        let mut current = id;
        for component in components(path) {
            current = *self[current].children.get(component.as_uncased())?;
        }
        Some(current)
    }

    pub fn find(&self, path: &str) -> Option<NodeId> {
        self.find_from(self.root, path)
    }

    pub fn walk_from<'a>(&'a self, id: NodeId, path: &'a str) -> impl Iterator<Item = NodeId> + 'a {
        let mut current = id;
        components(path).map_while(move |component| {
            current = *self[current].children.get(component.as_uncased())?;
            Some(current)
        })
    }

    pub fn walk<'a>(&'a self, path: &'a str) -> impl Iterator<Item = NodeId> + 'a {
        self.walk_from(self.root, path)
    }

    fn wildcard_inner(&self, id: NodeId, pattern: &str, output: &mut Vec<NodeId>) {
        for child in self.children_of(id) {
            if pattern.len() > 1
                && pattern.starts_with('*')
                && matches!(pattern.as_bytes()[1], b'/' | b'\\')
                && self.is_dir_of(child)
            {
                self.wildcard_inner(child, &pattern[2..], output);
            } else if let Some(remainder) = wildcard::partial_match(self.name_of(child), pattern) {
                if remainder.is_empty() || remainder == "*" {
                    output.push(child);
                }
                if self.is_dir_of(child) {
                    self.wildcard_inner(child, remainder.trim_start_matches(['\\', '/']), output);
                }
            }
        }
    }

    pub fn wildcard(&self, pattern: &str) -> Vec<NodeId> {
        let mut result = Vec::new();
        let split = match pattern.find(['*', '?']) {
            Some(0) | None => None,
            Some(i) => pattern[..=i].rfind(['\\', '/']),
        };
        match split {
            Some(sep) => {
                if let Some(node) = self.find_from(self.root, &pattern[..sep]) {
                    self.wildcard_inner(node, &pattern[sep + 1..], &mut result);
                }
            }
            None => self.wildcard_inner(self.root, pattern, &mut result),
        }
        result
    }

    pub fn push_file_from(
        &mut self,
        id: NodeId,
        path: &str,
        data: Option<T>,
        flags: NodeFlags,
    ) -> NodeId {
        let mut current = id;
        let mut name: &str = "";
        for component in components(path) {
            if !name.is_empty() {
                current = self.create_dir_from(current, name);
            }
            name = component;
        }

        if name.is_empty() {
            return current;
        }
        if let Some(&next) = self[current].children.get(name.as_uncased()) {
            if self.is_dir_of(next) && !flags.contains(NodeFlags::DIR) {
                self.remove_children_from(next)
            }
            let existing = &mut self[next];
            existing.data = data;
            existing.flags = flags;
            next
        } else {
            let child = VirtualNode {
                name: name.into(),
                flags,
                data,
                parent: Some(current),
                children: IndexMap::new(),
            };
            self.push_from(current, child)
        }
    }

    pub fn push_file(&mut self, path: &str, data: Option<T>, flags: NodeFlags) -> NodeId {
        self.push_file_from(self.root, path, data, flags)
    }

    pub fn create_dir_all_from(&mut self, id: NodeId, path: &str) -> NodeId {
        let mut current = id;
        for component in components(path) {
            current = self.create_dir_from(current, component);
        }
        current
    }

    pub fn create_dir_all(&mut self, path: &str) -> NodeId {
        self.create_dir_all_from(self.root, path)
    }

    pub fn create_dir_from(&mut self, id: NodeId, name: &str) -> NodeId {
        let parent = &self[id];
        if let Some(&child) = parent.children.get(name.as_uncased()) {
            self[child].flags.set(NodeFlags::DIR, true);
            child
        } else {
            let child = VirtualNode {
                name: name.into(),
                flags: NodeFlags::DIR,
                data: None,
                parent: Some(id),
                children: IndexMap::new(),
            };
            self.push_from(id, child)
        }
    }

    pub fn create_dir(&mut self, name: &str) -> NodeId {
        self.create_dir_from(self.root, name)
    }
}

#[cfg(test)]
pub mod tests {
    use crate::tree::{NodeFlags, VirtualTree};

    fn new_tree() -> VirtualTree<String> {
        let mut tree: VirtualTree<String> = VirtualTree::new();

        tree.create_dir_all("data/meshes");
        tree.push_file(
            "data/meshes/weapons/sword.nif",
            Some("modA".into()),
            NodeFlags::NONE,
        );
        tree.push_file(
            "data/meshes/clutter.nif",
            Some("modB".into()),
            NodeFlags::NONE,
        );
        tree.push_file("SkyrimSE.exe", Some("base".into()), NodeFlags::NONE);
        tree
    }

    #[test]
    fn find_deep_resolves() {
        let tree = new_tree();

        assert_eq!(
            tree[tree.find("data/meshes/weapons/sword.nif").unwrap()]
                .data()
                .unwrap(),
            "modA"
        )
    }

    #[test]
    fn find_ascii_case_insensitive() {
        let tree = new_tree();
        assert_eq!(
            tree.data_of(tree.find("DATA/meshes/wEaPoNs/Sword.NIF").unwrap())
                .unwrap(),
            "modA"
        )
    }

    #[test]
    fn find_separator_agnostic() {
        let tree = new_tree();
        assert_eq!(
            tree.data_of(tree.find("data\\meshes\\weapons\\sword.nif").unwrap())
                .unwrap(),
            "modA"
        );
        assert_eq!(
            tree.data_of(tree.find("data/meshes\\weapons/sword.nif").unwrap())
                .unwrap(),
            "modA"
        );
        assert_eq!(
            tree.data_of(tree.find("data\\meshes\\\\.\\\\clutter.nif").unwrap())
                .unwrap(),
            "modB"
        )
    }

    #[test]
    fn find_missing_returns_none() {
        let tree = new_tree();
        assert!(tree.find("data/meshes/missing").is_none());
        assert!(tree.find("data/meshes/missing/sword.nif/000.bin").is_none());
        assert!(tree.find("data/meshes/weapons/mace.nif").is_none());
    }

    #[test]
    fn find_empty_returns_root() {
        let tree = new_tree();
        assert_eq!(tree.find("").unwrap(), tree.root);
    }

    #[test]
    fn path_of_builds_path() {
        let tree = new_tree();
        assert_eq!(tree.path_of(tree.child("data").unwrap()), "data");
        assert_eq!(
            tree.path_of(
                tree.child_of(
                    tree.child_of(tree.child("data").unwrap(), "meshes")
                        .unwrap(),
                    "weapons"
                )
                .unwrap()
            ),
            "data\\meshes\\weapons"
        );
    }

    // missing count tests? need count/recursive count? not yet, yagni

    #[test]
    fn children_iter_sorted() {
        let tree = new_tree();
        assert_eq!(
            tree.children_of(tree.find("data/meshes").unwrap())
                .map(|c| tree[c].name.to_string())
                .collect::<Vec<String>>(),
            vec!["clutter.nif", "weapons"]
        )
    }

    #[test]
    fn push_file_creates_intermediate_dirs() {
        let mut tree: VirtualTree<String> = VirtualTree::new();
        let file = tree.push_file("a/b/c/d.txt", Some("payload".into()), NodeFlags::NONE);

        assert_eq!(tree.data_of(file).unwrap(), "payload");
        assert!(tree.is_file_of(file));
        let a = tree.find("a").unwrap();
        assert!(tree.is_dir_of(a));
        assert!(tree.data_of(a).is_none());
    }

    #[test]
    fn push_file_overwrites() {
        let mut tree = new_tree();
        tree.push_file(
            "data/meshes/weapons/sword.nif",
            Some("modC".into()),
            NodeFlags::NONE,
        );
        assert_eq!(
            tree.data_of(tree.find("data/meshes/weapons/sword.nif").unwrap())
                .unwrap(),
            "modC"
        )
    }

    #[test]
    fn push_file_type_mismatched_dir_replaced() {
        let mut tree = new_tree();
        let file = tree.push_file("meshes", Some("now-a-file".into()), NodeFlags::NONE);
        assert!(!tree.is_dir_of(file));
        assert_eq!(tree.children_of(file).count(), 0);
        assert_eq!(tree.data_of(file).unwrap(), "now-a-file");
    }

    #[test]
    fn push_directory_mismatched_file_becomes_dir() {
        let mut tree: VirtualTree<String> = VirtualTree::new();
        tree.push_file("x/y.txt", Some("data".into()), NodeFlags::NONE);
        tree.create_dir_all("x/y.txt");
        assert!(tree.is_dir_of(tree.find("x/y.txt").unwrap()));
    }

    #[test]
    fn child_queries_direct_children_only() {
        let tree = new_tree();
        let node = tree
            .child_of(
                tree.child_of(tree.child("data").unwrap(), "meshes")
                    .unwrap(),
                "weapons",
            )
            .unwrap();

        assert_eq!(tree.name_of(node), "weapons");
        assert!(tree.child("meshes").is_none());
        assert!(tree.child("SkyrimSE.exe").is_some());
        assert!(tree.child("missing").is_none());
    }

    #[test]
    fn remove_from_removes_subtree() {
        let mut tree = new_tree();
        assert!(tree.remove("data").is_some());
        assert!(tree.find("data/meshes").is_none());
        assert!(tree.find("data/meshes/weapons").is_none());
        assert!(tree.find("data/meshes/weapons/sword.nif").is_none());
        assert!(tree.find("SkyrimSE.exe").is_some());
    }

    #[test]
    fn remove_path_returns_removes() {
        let mut tree = new_tree();
        assert!(tree.remove_path("data/meshes/weapons/sword.nif").is_some());
        assert!(tree.find("data/meshes/weapons/sword.nif").is_none());
    }

    #[test]
    fn walk_in_order() {
        let tree = new_tree();
        let visited: Vec<&str> = tree
            .walk("data/meshes/weapons/sword.nif")
            .map(|c| tree.name_of(c))
            .collect();
        assert_eq!(visited, vec!["data", "meshes", "weapons", "sword.nif"]);
    }
    #[test]
    fn walk_stops_first_missing_component() {
        let tree = new_tree();
        let visited: Vec<&str> = tree
            .walk("data/meshes/nothing/sword.nif")
            .map(|c| tree.name_of(c))
            .collect();
        assert_eq!(visited, vec!["data", "meshes"]);
    }

    #[test]
    fn remove_children_removes_all_children() {
        let mut tree = new_tree();
        tree.remove_children_from(tree.find("").unwrap());
        assert_eq!(tree.children().count(), 0);
    }
}
