pub mod link;
pub mod relink;
pub mod validation;
pub mod writeback;
use std::mem;

use bitflags::bitflags;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use slotmap::{SlotMap, new_key_type};
use uncased::{AsUncased, Uncased};

use crate::{
    layer::{Layer, LayerRole, LayerStack, Priority, Provider},
    wildcard,
};

pub fn components(path: &str) -> impl Iterator<Item = &str> + '_ {
    path.split(['/', '\\'])
        .filter(|c| !c.is_empty() && *c != ".")
}

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub struct NodeFlags: u8
    {
        const NONE = 0x0;
        const PLACEHOLDER = 0x2;
        const CREATE_TARGET = 0x4;
    }
}

new_key_type! {
    pub struct NodeId;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualNode<K, V> {
    name: Box<str>,
    flags: NodeFlags,
    layers: LayerStack<K, V>,
    parent: Option<NodeId>,
    children: IndexMap<Uncased<'static>, NodeId>,
}

impl<K: Provider, V> VirtualNode<K, V> {
    pub fn new_empty(name: Box<str>, flags: NodeFlags, parent: Option<NodeId>) -> Self {
        VirtualNode {
            name,
            flags,
            layers: LayerStack::new(),
            parent,
            children: IndexMap::new(),
        }
    }
    pub fn is_dir(&self) -> bool {
        self.layers().is_top_dir()
    }

    pub fn is_file(&self) -> bool {
        self.layers().is_top_file()
    }

    pub fn is_deleted(&self) -> bool {
        self.layers().is_top_deleted()
    }

    pub fn name(&self) -> &str {
        self.name.as_ref()
    }

    pub fn layers(&self) -> &LayerStack<K, V> {
        &self.layers
    }

    pub fn layers_mut(&mut self) -> &mut LayerStack<K, V> {
        &mut self.layers
    }

    pub fn data(&self) -> Option<&V> {
        self.layers().top_data()
    }
    pub fn flags(&self) -> NodeFlags {
        self.flags
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VirtualTree<K, V> {
    nodes: SlotMap<NodeId, VirtualNode<K, V>>,
    root: NodeId,
}

impl<K: Provider, V> std::ops::Index<NodeId> for VirtualTree<K, V> {
    type Output = VirtualNode<K, V>;
    fn index(&self, id: NodeId) -> &Self::Output {
        &self.nodes[id]
    }
}

impl<K: Provider, V> std::ops::IndexMut<NodeId> for VirtualTree<K, V> {
    fn index_mut(&mut self, id: NodeId) -> &mut Self::Output {
        &mut self.nodes[id]
    }
}

impl<K: Provider, V> Default for VirtualTree<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Provider, V> VirtualTree<K, V> {
    pub fn new() -> Self {
        let mut map: SlotMap<NodeId, VirtualNode<K, V>> = SlotMap::with_key();
        let root = map.insert(VirtualNode {
            name: "".into(),
            flags: NodeFlags::NONE,
            layers: LayerStack::new(),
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

    pub fn data_of(&self, id: NodeId) -> Option<&V> {
        self[id].layers().top_data()
    }

    pub fn data(&self) -> Option<&V> {
        self[self.root].layers().top_data()
    }

    pub fn layers_of(&self, id: NodeId) -> &LayerStack<K, V> {
        self[id].layers()
    }

    pub fn layers(&self) -> &LayerStack<K, V> {
        self[self.root].layers()
    }

    pub fn layers_of_mut(&mut self, id: NodeId) -> &mut LayerStack<K, V> {
        self[id].layers_mut()
    }

    pub fn provider_of(&self, id: NodeId) -> Option<K> {
        self[id].layers().top_provider()
    }

    pub fn provider_at_of(&self, id: NodeId, priority: &Priority) -> Option<K> {
        self[id].layers().provider_at(priority)
    }

    pub fn provider_at(&self, priority: &Priority) -> Option<K> {
        self.provider_at_of(self.root, priority)
    }

    pub fn role_of(&self, id: NodeId) -> Option<&LayerRole<V>> {
        self[id].layers().top_role()
    }

    pub fn role(&self) -> Option<&LayerRole<V>> {
        self.layers().top_role()
    }

    pub fn role_at_of(&self, id: NodeId, priority: &Priority) -> Option<&LayerRole<V>> {
        self[id].layers().role_at(priority)
    }

    pub fn role_at(&self, priority: &Priority) -> Option<&LayerRole<V>> {
        self.role_at_of(self.root, priority)
    }

    pub fn is_visible_of(&self, id: NodeId) -> bool {
        self[id].layers().top_visible()
    }

    pub fn layers_mut(&mut self) -> &mut LayerStack<K, V> {
        self.layers_of_mut(self.root)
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

    pub fn is_dir_at_of(&self, id: NodeId, priority: &Priority) -> bool {
        self.layers_of(id).is_dir_at(priority)
    }

    pub fn is_file_at_of(&self, id: NodeId, priority: &Priority) -> bool {
        self.layers_of(id).is_file_at(priority)
    }

    pub fn is_deleted_at_of(&self, id: NodeId, priority: &Priority) -> bool {
        self.layers_of(id).is_deleted_at(priority)
    }

    pub fn is_empty_of(&self, id: NodeId) -> bool {
        self[id].layers().is_empty()
    }

    pub fn is_empty(&self) -> bool {
        self[self.root].layers().is_empty()
    }

    pub fn is_dir_of(&self, id: NodeId) -> bool {
        self[id].is_dir()
    }

    pub fn is_file_of(&self, id: NodeId) -> bool {
        self[id].is_file()
    }

    pub fn is_deleted_of(&self, id: NodeId) -> bool {
        self[id].is_deleted()
    }

    pub fn get(&self, id: NodeId) -> Option<&VirtualNode<K, V>> {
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

    pub fn has_children_of(&self, id: NodeId) -> bool {
        !self[id].children.is_empty()
    }

    pub fn has_children(&self) -> bool {
        !self[self.root].children.is_empty()
    }

    pub fn children_of<'a>(&'a self, id: NodeId) -> impl Iterator<Item = NodeId> + 'a {
        self[id].children.values().copied()
    }

    pub fn children<'a>(&'a self) -> impl Iterator<Item = NodeId> + 'a {
        self.children_of(self.root)
    }

    pub fn children_len_of(&self, id: NodeId) -> usize {
        self[id].children.len()
    }

    pub fn children_len(&self) -> usize {
        self.children_len_of(self.root)
    }

    pub fn visible_children_of<'a>(&'a self, id: NodeId) -> impl Iterator<Item = NodeId> + 'a {
        self.children_of(id).filter(|&c| self.is_visible_of(c))
    }

    pub fn visible_children<'a>(&'a self) -> impl Iterator<Item = NodeId> + 'a {
        self.visible_children_of(self.root)
    }

    pub fn child_of(&self, id: NodeId, name: &str) -> Option<NodeId> {
        self[id].children.get(name.as_uncased()).cloned()
    }

    pub fn child(&self, name: &str) -> Option<NodeId> {
        self.child_of(self.root, name)
    }

    pub fn visible_child_of(&self, id: NodeId, name: &str) -> Option<NodeId> {
        self.child_of(id, name).filter(|&c| self.is_visible_of(c))
    }

    pub fn visible_child(&self, name: &str) -> Option<NodeId> {
        self.visible_child_of(self.root, name)
    }

    pub fn push_from(&mut self, parent_id: NodeId, mut child: VirtualNode<K, V>) -> NodeId {
        let key = Uncased::from_owned(child.name.to_string());
        child.parent = Some(parent_id);
        let child_id = self.nodes.insert(child);

        self[parent_id]
            .children
            .insert_sorted_by(key, child_id, |k1, _, k2, _| k1.cmp(k2));
        child_id
    }

    pub fn push(&mut self, child: VirtualNode<K, V>) -> NodeId {
        self.push_from(self.root, child)
    }

    pub fn remove_children_from(&mut self, id: NodeId) {
        let children = mem::take(&mut self[id].children).into_values();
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
            current = self.child_of(current, component)?;
        }
        Some(current)
    }

    pub fn find(&self, path: &str) -> Option<NodeId> {
        self.find_from(self.root, path)
    }

    pub fn find_resolvable_from(&self, id: NodeId, path: &str) -> Option<NodeId> {
        let mut current = id;
        for component in components(path) {
            let was_dir = self.is_dir_of(current);
            current = self.visible_child_of(current, component)?;
            if !was_dir {
                return None;
            }
        }
        Some(current)
    }

    pub fn find_resolvable(&self, path: &str) -> Option<NodeId> {
        self.find_resolvable_from(self.root, path)
    }

    pub fn walk_from<'a>(&'a self, id: NodeId, path: &'a str) -> impl Iterator<Item = NodeId> + 'a {
        let mut current = id;
        components(path).map_while(move |component| {
            current = self.child_of(current, component)?;
            Some(current)
        })
    }

    pub fn walk<'a>(&'a self, path: &'a str) -> impl Iterator<Item = NodeId> + 'a {
        self.walk_from(self.root, path)
    }

    pub fn walk_resolvable_from<'a>(
        &'a self,
        id: NodeId,
        path: &'a str,
    ) -> impl Iterator<Item = NodeId> + 'a {
        let mut current = id;
        components(path).map_while(move |component| {
            let was_dir = self.is_dir_of(current);
            current = self.visible_child_of(current, component)?;
            if !was_dir {
                return None;
            }
            Some(current)
        })
    }

    pub fn walk_resolvable<'a>(&'a self, path: &'a str) -> impl Iterator<Item = NodeId> + 'a {
        self.walk_resolvable_from(self.root, path)
    }

    fn wildcard_iter<'a>(
        &'a self,
        id: NodeId,
        pattern: &'a str,
    ) -> Box<dyn Iterator<Item = NodeId> + 'a> {
        Box::new(self.children_of(id).flat_map(
            move |child| -> Box<dyn Iterator<Item = NodeId> + 'a> {
                if pattern.len() > 1
                    && pattern.starts_with('*')
                    && matches!(pattern.as_bytes()[1], b'/' | b'\\')
                    && self.is_dir_of(child)
                {
                    return self.wildcard_iter(child, &pattern[2..]);
                }

                let Some(remainder) = wildcard::partial_match(self.name_of(child), pattern) else {
                    return Box::new(std::iter::empty());
                };

                let yielded = (remainder.is_empty() || remainder == "*").then_some(child);

                let descent = self
                    .is_dir_of(child)
                    .then(|| self.wildcard_iter(child, remainder.trim_start_matches(['\\', '/'])));

                Box::new(yielded.into_iter().chain(descent.into_iter().flatten()))
            },
        ))
    }

    pub fn wildcard<'a>(&'a self, pattern: &'a str) -> Box<dyn Iterator<Item = NodeId> + 'a> {
        let split = match pattern.find(['*', '?']) {
            Some(0) | None => None,
            Some(i) => pattern[..=i].rfind(['\\', '/']),
        };
        match split {
            Some(sep) => match self.find_from(self.root, &pattern[..sep]) {
                Some(node) => self.wildcard_iter(node, &pattern[sep + 1..]),
                None => Box::new(std::iter::empty()),
            },
            None => self.wildcard_iter(self.root, pattern),
        }
    }

    pub fn reprioritize_layer_from(
        &mut self,
        id: NodeId,
        old_priority: &Priority,
        new_priority: Priority,
        provider: K,
    ) {
        self[id]
            .layers_mut()
            .reprioritize(provider, old_priority, new_priority);
    }

    pub fn reprioritize_layer(
        &mut self,
        old_priority: &Priority,
        new_priority: Priority,
        provider: K,
    ) {
        self.reprioritize_layer_from(self.root, old_priority, new_priority, provider);
    }

    fn upsert_layer_from(
        &mut self,
        id: NodeId,
        path: &str,
        flags: NodeFlags,
        f: impl FnOnce(&mut LayerStack<K, V>) -> usize,
    ) -> NodeId {
        let mut current = id;
        let mut name: &str = "";
        for component in components(path) {
            if !name.is_empty() {
                current = self.pseudo_dir_from(current, name);
            }
            name = component;
        }
        if name.is_empty() {
            f(self.layers_of_mut(current));
            return current;
        }
        if let Some(&next) = self[current].children.get(name.as_uncased()) {
            f(self.layers_of_mut(next));
            next
        } else {
            let mut child = VirtualNode {
                name: name.into(),
                flags,
                layers: LayerStack::new(),
                parent: Some(current),
                children: IndexMap::new(),
            };
            f(child.layers_mut());
            self.push_from(current, child)
        }
    }

    pub fn push_layer_from(
        &mut self,
        id: NodeId,
        path: &str,
        flags: NodeFlags,
        provider: K,
        priority: Priority,
        role: LayerRole<V>,
    ) -> NodeId {
        match role {
            LayerRole::Delete => self.push_delete_layer_from(id, path, provider, priority),
            LayerRole::Dir(data) => {
                self.push_dir_layer_from(id, path, data, flags, provider, priority)
            }
            LayerRole::File(data) => {
                self.push_file_layer_from(id, path, data, flags, provider, priority)
            }
        }
    }

    pub fn push_layer(
        &mut self,
        path: &str,
        flags: NodeFlags,
        provider: K,
        priority: Priority,
        role: LayerRole<V>,
    ) -> NodeId {
        self.push_layer_from(self.root, path, flags, provider, priority, role)
    }

    pub fn push_dir_layer_from(
        &mut self,
        id: NodeId,
        path: &str,
        data: Option<V>,
        flags: NodeFlags,
        provider: K,
        priority: Priority,
    ) -> NodeId {
        self.upsert_layer_from(id, path, flags, |l| l.overlay_dir(provider, data, priority))
    }

    pub fn push_dir_layer(
        &mut self,
        path: &str,
        data: Option<V>,
        flags: NodeFlags,
        provider: K,
        priority: Priority,
    ) -> NodeId {
        self.push_dir_layer_from(self.root, path, data, flags, provider, priority)
    }

    pub fn push_file_layer_from(
        &mut self,
        id: NodeId,
        path: &str,
        data: V,
        flags: NodeFlags,
        provider: K,
        priority: Priority,
    ) -> NodeId {
        self.upsert_layer_from(id, path, flags, |l| {
            l.overlay_file(provider, data, priority)
        })
    }

    pub fn push_file_layer(
        &mut self,
        path: &str,
        data: V,
        flags: NodeFlags,
        provider: K,
        priority: Priority,
    ) -> NodeId {
        self.push_file_layer_from(self.root, path, data, flags, provider, priority)
    }

    pub fn push_delete_layer_from(
        &mut self,
        id: NodeId,
        path: &str,
        provider: K,
        priority: Priority,
    ) -> NodeId {
        self.upsert_layer_from(id, path, NodeFlags::NONE, |l| {
            l.overlay_delete(provider, priority)
        })
    }

    pub fn push_delete_layer(&mut self, path: &str, provider: K, priority: Priority) -> NodeId {
        self.push_delete_layer_from(self.root, path, provider, priority)
    }

    pub fn remove_layer_from(
        &mut self,
        id: NodeId,
        provider: K,
        priority: &Priority,
    ) -> Option<Layer<K, V>> {
        self.layers_of_mut(id).remove_layer(provider, priority)
    }

    pub fn remove_layer(&mut self, provider: K, priority: &Priority) -> Option<Layer<K, V>> {
        self.remove_layer_from(self.root, provider, priority)
    }

    pub fn pseudo_dir_all_from(&mut self, id: NodeId, path: &str) -> NodeId {
        let mut current = id;
        for component in components(path) {
            current = self.pseudo_dir_from(current, component);
        }
        current
    }

    pub fn pseudo_dir_all(&mut self, path: &str) -> NodeId {
        self.pseudo_dir_all_from(self.root, path)
    }

    pub fn pseudo_dir_from(&mut self, id: NodeId, name: &str) -> NodeId {
        let parent = &self[id];
        if let Some(&child) = parent.children.get(name.as_uncased()) {
            child
        } else {
            let child = VirtualNode {
                name: name.into(),
                flags: NodeFlags::PLACEHOLDER,
                layers: LayerStack::new(),
                parent: Some(id),
                children: IndexMap::new(),
            };
            self.push_from(id, child)
        }
    }

    pub fn pseudo_dir(&mut self, name: &str) -> NodeId {
        self.pseudo_dir_from(self.root, name)
    }
}

#[cfg(test)]
pub mod tests {
    use crate::{
        layer::{Priority, ProviderId},
        tree::{NodeFlags, VirtualTree},
    };

    type Tree = VirtualTree<ProviderId, String>;

    fn new_providers() -> Vec<(ProviderId, Priority)> {
        let mut providers = Vec::new();
        let mut priority = Priority::first();
        for _ in 0..7 {
            providers.push((ProviderId::new(), priority.clone()));
            priority = priority.after();
        }
        providers
    }

    fn new_tree(providers: &[(ProviderId, Priority)]) -> Tree {
        let mut tree: Tree = VirtualTree::new();

        tree.pseudo_dir_all("data/meshes");
        let (provider, priority) = (providers[0].0, &providers[0].1);
        let (provider_a, priority_a) = (providers[1].0, &providers[1].1);
        let (provider_b, priority_b) = (providers[2].0, &providers[2].1);
        let (provider_c, priority_c) = (providers[3].0, &providers[3].1);
        let (provider_d, priority_d) = (providers[4].0, &providers[4].1);

        tree.push_file_layer(
            "SkyrimSE.exe",
            "base".into(),
            NodeFlags::NONE,
            provider,
            priority.clone(),
        );

        tree.push_file_layer(
            "data/meshes/weapons/sword.nif",
            "modA".into(),
            NodeFlags::NONE,
            provider_a,
            priority_a.clone(),
        );

        tree.push_file_layer(
            "data/meshes/clutter.nif",
            "modB".into(),
            NodeFlags::NONE,
            provider_b,
            priority_b.clone(),
        );

        tree.push_file_layer(
            "data/meshes/weapons/axe.nif",
            "modA".into(),
            NodeFlags::NONE,
            provider_a,
            priority_a.clone(),
        );

        tree.push_delete_layer(
            "data/meshes/weapons/axe.nif",
            provider_c,
            priority_c.clone(),
        );

        tree.push_delete_layer("data/meshes/weapons/custom", provider_d, priority_d.clone());

        tree.push_dir_layer(
            "data/meshes/weapons/custom",
            Some("modD".into()),
            NodeFlags::NONE,
            provider_c,
            priority_c.clone(),
        );

        tree.push_dir_layer(
            "data/meshes/weapons/wooden",
            Some("modD".into()),
            NodeFlags::NONE,
            provider_c,
            priority_c.clone(),
        );

        tree
    }

    #[test]
    fn find_deep_resolves() {
        let providers = new_providers();
        let tree = new_tree(&providers);
        let provider_a = providers[1].0;
        assert_eq!(
            tree.layers_of(tree.find("data/meshes/weapons/sword.nif").unwrap())
                .top()
                .unwrap()
                .provider,
            provider_a.clone()
        )
    }

    #[test]
    fn find_ascii_case_insensitive() {
        let providers = new_providers();
        let tree = new_tree(&providers);
        assert_eq!(
            tree.data_of(tree.find("DATA/meshes/wEaPoNs/Sword.NIF").unwrap())
                .unwrap(),
            "modA"
        )
    }

    #[test]
    fn find_separator_agnostic() {
        let providers = new_providers();
        let tree = new_tree(&providers);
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
        let providers = new_providers();
        let tree = new_tree(&providers);
        assert!(tree.find("data/meshes/missing").is_none());
        assert!(tree.find("data/meshes/missing/sword.nif/000.bin").is_none());
        assert!(tree.find("data/meshes/weapons/mace.nif").is_none());
    }

    #[test]
    fn find_empty_returns_root() {
        let providers = new_providers();
        let tree = new_tree(&providers);
        assert_eq!(tree.find("").unwrap(), tree.root);
    }

    #[test]
    fn path_of_builds_path() {
        let providers = new_providers();
        let tree = new_tree(&providers);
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
        let providers = new_providers();
        let tree = new_tree(&providers);
        assert_eq!(
            tree.children_of(tree.find("data/meshes").unwrap())
                .map(|c| tree.name_of(c).to_string())
                .collect::<Vec<String>>(),
            vec!["clutter.nif", "weapons"]
        )
    }

    #[test]
    fn push_file_creates_pseudo_dirs() {
        let providers = new_providers();
        let mut tree: Tree = VirtualTree::new();
        let (provider, priority) = (providers[0].0, &providers[0].1);
        let file = tree.push_file_layer(
            "a/b/c/d.txt",
            "payload".into(),
            NodeFlags::NONE,
            provider,
            priority.clone(),
        );

        assert_eq!(tree.data_of(file).unwrap(), "payload");
        assert!(tree.is_file_of(file));
        let a = tree.find("a").unwrap();
        assert!(tree.is_dir_of(a));
        assert!(tree.data_of(a).is_none());
    }

    #[test]
    fn push_file_higher_priority_overwrites() {
        let providers = new_providers();
        let mut tree = new_tree(&providers);
        let (provider_c, priority_c) = (providers[3].0, &providers[3].1);
        tree.push_file_layer(
            "data/meshes/weapons/sword.nif",
            "modC".into(),
            NodeFlags::NONE,
            provider_c,
            priority_c.clone(),
        );
        assert_eq!(
            tree.data_of(tree.find("data/meshes/weapons/sword.nif").unwrap())
                .unwrap(),
            "modC"
        )
    }

    #[test]
    fn push_dir_higher_priority_overwrites() {
        let providers = new_providers();
        let mut tree = new_tree(&providers);
        let (provider_c, priority_c) = (providers[3].0, &providers[3].1);
        let (provider_d, priority_d) = (providers[4].0, &providers[4].1);
        let dir = tree.push_dir_layer(
            "data/meshes/armor",
            None,
            NodeFlags::NONE,
            provider_d,
            priority_d.clone(),
        );
        tree.push_dir_layer(
            "data/meshes/armor",
            None,
            NodeFlags::NONE,
            provider_c,
            priority_c.clone(),
        );
        assert_eq!(tree.layers_of(dir).top_provider().unwrap(), provider_d)
    }

    #[test]
    fn push_file_on_pseudo_dir_replaced() {
        let providers = new_providers();
        let mut tree = new_tree(&providers);
        let (provider, priority) = (providers[0].0, &providers[0].1);
        let file = tree.push_file_layer(
            "data/meshes",
            "now-a-file".into(),
            NodeFlags::NONE,
            provider,
            priority.clone(),
        );
        assert!(!tree.is_dir_of(file));
        assert_eq!(tree.data_of(file).unwrap(), "now-a-file");
        assert_eq!(tree.layers_of(file).top_provider().unwrap(), provider);
    }

    #[test]
    fn pseudo_dir_file_layer_stays_file() {
        let providers = new_providers();
        let mut tree: Tree = VirtualTree::new();
        let (provider, priority) = (providers[0].0, &providers[0].1);
        tree.push_file_layer(
            "x/y.txt",
            "data".into(),
            NodeFlags::NONE,
            provider,
            priority.clone(),
        );
        tree.pseudo_dir_all("x/y.txt");
        assert!(!tree.is_dir_of(tree.find("x/y.txt").unwrap()));
    }

    #[test]
    fn pseudo_dir_remains_visible() {
        let providers = new_providers();
        let mut tree = new_tree(&providers);
        let dir = tree.pseudo_dir_all("x/y/z");
        assert!(tree.is_visible_of(dir))
    }

    #[test]
    fn child_queries_direct_children_only() {
        let providers = new_providers();
        let tree = new_tree(&providers);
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
        let providers = new_providers();
        let mut tree = new_tree(&providers);
        assert!(tree.remove("data").is_some());
        assert!(tree.find("data/meshes").is_none());
        assert!(tree.find("data/meshes/weapons").is_none());
        assert!(tree.find("data/meshes/weapons/sword.nif").is_none());
        assert!(tree.find("SkyrimSE.exe").is_some());
    }

    #[test]
    fn remove_path_returns_removes() {
        let providers = new_providers();
        let mut tree = new_tree(&providers);
        assert!(tree.remove_path("data/meshes/weapons/sword.nif").is_some());
        assert!(tree.find("data/meshes/weapons/sword.nif").is_none());
    }

    #[test]
    fn walk_in_order() {
        let providers = new_providers();
        let tree = new_tree(&providers);
        let visited: Vec<&str> = tree
            .walk("data/meshes/weapons/sword.nif")
            .map(|c| tree.name_of(c))
            .collect();
        assert_eq!(visited, vec!["data", "meshes", "weapons", "sword.nif"]);
    }

    #[test]
    fn walk_stops_first_missing_component() {
        let providers = new_providers();
        let tree = new_tree(&providers);
        let visited: Vec<&str> = tree
            .walk("data/meshes/nothing/sword.nif")
            .map(|c| tree.name_of(c))
            .collect();
        assert_eq!(visited, vec!["data", "meshes"]);
    }

    #[test]
    fn remove_children_removes_all_children() {
        let providers = new_providers();
        let mut tree = new_tree(&providers);
        tree.remove_children_from(tree.find("").unwrap());
        assert_eq!(tree.children().count(), 0);
    }

    #[test]
    fn visible_child_not_deleted_file() {
        let providers = new_providers();
        let mut tree = new_tree(&providers);
        let (provider_c, priority_c) = (providers[3].0, &providers[3].1);
        tree.push_delete_layer(
            "data/meshes/weapons/sword.nif",
            provider_c,
            priority_c.clone(),
        );
        let dir = tree.find("data/meshes/weapons").unwrap();
        assert!(tree.visible_child_of(dir, "sword.nif").is_none());
    }

    #[test]
    fn visible_children_of_excludes_deleted() {
        let providers = new_providers();
        let tree = new_tree(&providers);

        let dir = tree.find("data/meshes/weapons").unwrap();
        let visited: Vec<&str> = tree
            .visible_children_of(dir)
            .map(|c| tree.name_of(c))
            .collect();
        assert_eq!(visited, vec!["sword.nif", "wooden"])
    }

    #[test]
    fn find_resolvable_ignores_missing_or_file_with_children() {
        let providers = new_providers();
        let mut tree = new_tree(&providers);
        let (provider_c, priority_c) = (providers[3].0, &providers[3].1);
        assert!(
            tree.find_resolvable("data/meshes/weapons/axe.nif")
                .is_none()
        );
        tree.push_file_layer(
            "data/meshes/weapons",
            "modC".into(),
            NodeFlags::NONE,
            provider_c,
            priority_c.clone(),
        );
        assert!(tree.is_file_of(tree.find_resolvable("data/meshes/weapons").unwrap()));
        assert!(
            tree.find_resolvable("data/meshes/weapons/sword.nif")
                .is_none()
        );
    }

    #[test]
    fn walk_resolvable_stops_at_file_with_children() {
        let providers = new_providers();
        let mut tree = new_tree(&providers);
        let (provider_c, priority_c) = (providers[3].0, &providers[3].1);
        tree.push_file_layer(
            "data/meshes/weapons",
            "modC".into(),
            NodeFlags::NONE,
            provider_c,
            priority_c.clone(),
        );
        let visited: Vec<&str> = tree
            .walk_resolvable("data/meshes/weapons/sword.nif")
            .map(|c| tree.name_of(c))
            .collect();
        assert_eq!(visited, vec!["data", "meshes", "weapons"]);
    }

    #[test]
    fn push_file_layer_multiple_providers_resolves_peels() {
        let providers = new_providers();
        let mut tree = new_tree(&providers);
        let (provider_c, priority_c) = (providers[3].0, &providers[3].1);
        let (provider_d, priority_d) = (providers[4].0, &providers[4].1);
        let (provider_e, priority_e) = (providers[5].0, &providers[5].1);
        let (provider_f, priority_f) = (providers[6].0, &providers[6].1);
        tree.push_file_layer(
            "data/meshes/weapons/sword.nif",
            "modC".into(),
            NodeFlags::NONE,
            provider_c,
            priority_c.clone(),
        );
        tree.push_delete_layer(
            "data/meshes/weapons/sword.nif",
            provider_d,
            priority_d.clone(),
        );
        tree.push_file_layer(
            "data/meshes/weapons/sword.nif",
            "modF".into(),
            NodeFlags::NONE,
            provider_f,
            priority_f.clone(),
        );
        tree.push_file_layer(
            "data/meshes/weapons/sword.nif",
            "modE".into(),
            NodeFlags::NONE,
            provider_e,
            priority_e.clone(),
        );
        let file = tree.find("data/meshes/weapons/sword.nif").unwrap();
        assert!(
            tree.remove_layer_from(file, provider_e, priority_e)
                .is_some()
        );
        assert_eq!(tree.data_of(file).unwrap(), "modF");
        assert!(
            tree.remove_layer_from(file, provider_f, priority_f)
                .is_some()
        );
        assert!(
            tree.remove_layer_from(file, provider_f, priority_f)
                .is_none()
        );
        assert!(tree.data_of(file).is_none());
        assert!(!tree.is_visible_of(file));
        assert!(
            tree.remove_layer_from(file, provider_d, priority_d)
                .is_some()
        );
        assert_eq!(tree.data_of(file).unwrap(), "modC");
    }

    fn wildcard_paths(tree: &Tree, pattern: &str) -> Vec<String> {
        tree.wildcard(pattern).map(|id| tree.path_of(id)).collect()
    }

    #[test]
    fn wildcard_matches_root_children() {
        let providers = new_providers();
        let tree = new_tree(&providers);
        assert_eq!(wildcard_paths(&tree, "*.exe"), vec!["SkyrimSE.exe"]);
    }

    #[test]
    fn wildcard_star_matches_direct_children() {
        let providers = new_providers();
        let tree = new_tree(&providers);
        assert_eq!(
            wildcard_paths(&tree, "data/meshes/*"),
            vec!["data\\meshes\\clutter.nif", "data\\meshes\\weapons"]
        );
        assert_eq!(
            wildcard_paths(&tree, "data/meshes/*.nif"),
            vec!["data\\meshes\\clutter.nif"]
        );
    }

    #[test]
    fn wildcard_matches_regardless_of_visibility() {
        let providers = new_providers();
        let tree = new_tree(&providers);
        assert_eq!(
            wildcard_paths(&tree, "data/meshes/weapons/*"),
            vec![
                "data\\meshes\\weapons\\axe.nif",
                "data\\meshes\\weapons\\custom",
                "data\\meshes\\weapons\\sword.nif",
                "data\\meshes\\weapons\\wooden"
            ]
        );
    }

    #[test]
    fn wildcard_extension_filters_files() {
        let providers = new_providers();
        let tree = new_tree(&providers);
        assert_eq!(
            wildcard_paths(&tree, "data/meshes/weapons/*.nif"),
            vec![
                "data\\meshes\\weapons\\axe.nif",
                "data\\meshes\\weapons\\sword.nif"
            ]
        );
    }

    #[test]
    fn wildcard_question_mark_matches_single_char() {
        let providers = new_providers();
        let tree = new_tree(&providers);
        assert_eq!(
            wildcard_paths(&tree, "data/meshes/?lutter.nif"),
            vec!["data\\meshes\\clutter.nif"]
        );
        assert_eq!(
            wildcard_paths(&tree, "data/meshes/weapons/swo?d.nif"),
            vec!["data\\meshes\\weapons\\sword.nif"]
        );
    }

    #[test]
    fn wildcard_prefix_star() {
        let providers = new_providers();
        let tree = new_tree(&providers);
        assert_eq!(
            wildcard_paths(&tree, "data/meshes/weapons/sword*"),
            vec!["data\\meshes\\weapons\\sword.nif"]
        );
        assert_eq!(
            wildcard_paths(&tree, "data/meshes/weapons/a*.nif"),
            vec!["data\\meshes\\weapons\\axe.nif"]
        );
    }

    #[test]
    fn wildcard_dir_star_descends_single_level() {
        let providers = new_providers();
        let tree = new_tree(&providers);
        assert_eq!(
            wildcard_paths(&tree, "data/*/clutter.nif"),
            vec!["data\\meshes\\clutter.nif"]
        );
        assert_eq!(
            wildcard_paths(&tree, "*/meshes/weapons/sword.nif"),
            vec!["data\\meshes\\weapons\\sword.nif"]
        );
        assert!(tree.wildcard("*/weapons/sword.nif").next().is_none());
    }

    #[test]
    fn wildcard_dir_star_skips_deleted_dirs() {
        let providers = new_providers();
        let mut tree = new_tree(&providers);
        assert_eq!(
            wildcard_paths(&tree, "data/meshes/*/sword.nif"),
            vec!["data\\meshes\\weapons\\sword.nif"]
        );
        let (provider_e, priority_e) = (providers[5].0, &providers[5].1);
        tree.push_delete_layer("data/meshes/weapons", provider_e, priority_e.clone());
        assert!(tree.wildcard("data/meshes/*/sword.nif").next().is_none());
    }

    #[test]
    fn wildcard_missing_literal_prefix_yields_empty() {
        let providers = new_providers();
        let tree = new_tree(&providers);
        assert_eq!(tree.wildcard("missing/*.nif").count(), 0);
        assert_eq!(tree.wildcard("data/missing/*.nif").count(), 0);
    }

    #[test]
    fn wildcard_case_insensitive_separator_agnostic() {
        let providers = new_providers();
        let tree = new_tree(&providers);
        assert_eq!(
            wildcard_paths(&tree, "DATA\\MESHES/weapons\\*.NIF"),
            vec![
                "data\\meshes\\weapons\\axe.nif",
                "data\\meshes\\weapons\\sword.nif"
            ]
        );
    }

    #[test]
    fn wildcard_without_metacharacters_resolves_exact_path() {
        let providers = new_providers();
        let tree = new_tree(&providers);
        assert_eq!(
            wildcard_paths(&tree, "data/meshes/clutter.nif"),
            vec!["data\\meshes\\clutter.nif"]
        );
        assert!(tree.wildcard("data/meshes/missing.nif").next().is_none());
    }

    // to-do: finish link.rs
}
