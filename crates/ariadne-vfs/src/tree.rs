use bitflags::bitflags;
use indexmap::IndexMap;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeId(u32);

pub struct VirtualNode<T> {
    pub name: Box<str>,
    pub flags: NodeFlags,
    pub data: Option<T>,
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
}

pub struct VirtualTree<T> {
    nodes: Vec<VirtualNode<T>>,
}

impl<T> std::ops::Index<NodeId> for VirtualTree<T> {
    type Output = VirtualNode<T>;
    fn index(&self, id: NodeId) -> &Self::Output {
        &self.nodes[id.0 as usize]
    }
}

impl<T> std::ops::IndexMut<NodeId> for VirtualTree<T> {
    fn index_mut(&mut self, id: NodeId) -> &mut Self::Output {
        &mut self.nodes[id.0 as usize]
    }
}

impl<T> Default for VirtualTree<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> VirtualTree<T> {
    pub const ROOT: NodeId = NodeId(0);

    pub fn new() -> Self {
        Self {
            nodes: vec![VirtualNode {
                name: "".into(),
                flags: NodeFlags::DIR,
                data: None,
                parent: None,
                children: IndexMap::new(),
            }],
        }
    }

    pub fn get(&self, id: NodeId) -> Option<&VirtualNode<T>> {
        self.nodes.get(id.0 as usize)
    }
    pub fn parent_of(&self, id: NodeId) -> Option<NodeId> {
        self.get(id)?.parent
    }

    pub fn path_of(&self, id: NodeId) -> String {
        let node = &self[id];
        match node.parent {
            None => String::new(),
            Some(parent) => {
                let parent_path = self.path_of(parent);
                if parent_path.is_empty() {
                    node.name.to_string()
                } else {
                    format!("{parent_path}\\{}", node.name)
                }
            }
        }
    }

    pub fn children_of<'a>(&'a self, id: NodeId) -> impl Iterator<Item = NodeId> + 'a {
        self[id].children.values().copied()
    }

    pub fn children<'a>(&'a self) -> impl Iterator<Item = NodeId> + 'a {
        self.children_of(Self::ROOT)
    }

    pub fn push_from(&mut self, parent_id: NodeId, mut child: VirtualNode<T>) -> NodeId {
        let key = Uncased::from_owned(child.name.to_string());
        child.parent = Some(parent_id);
        let child_id = NodeId(self.nodes.len() as u32);

        self.nodes.push(child);
        self[parent_id]
            .children
            .insert_sorted_by(key, child_id, |k1, _, k2, _| k1.cmp(k2));
        child_id
    }

    pub fn push(&mut self, child: VirtualNode<T>) -> NodeId {
        self.push_from(Self::ROOT, child)
    }

    pub fn remove_from(&mut self, parent_id: NodeId, name: &str) -> Option<NodeId> {
        let node = &mut self[parent_id];
        node.children.shift_remove(name.as_uncased())
    }

    pub fn remove(&mut self, name: &str) -> Option<NodeId> {
        self.remove_from(Self::ROOT, name)
    }

    pub fn find_from(&self, id: NodeId, path: &str) -> Option<NodeId> {
        let mut current = id;
        for component in components(path) {
            current = *self[current].children.get(component.as_uncased())?;
        }
        Some(current)
    }

    pub fn find(&self, path: &str) -> Option<NodeId> {
        self.find_from(Self::ROOT, path)
    }

    pub fn walk_from<'a>(&'a self, id: NodeId, path: &'a str) -> impl Iterator<Item = NodeId> + 'a {
        let mut current = id;
        components(path).map_while(move |component| {
            current = *self[current].children.get(component.as_uncased())?;
            Some(current)
        })
    }

    pub fn walk<'a>(&'a self, path: &'a str) -> impl Iterator<Item = NodeId> + 'a {
        self.walk_from(Self::ROOT, path)
    }

    fn wildcard_inner(&self, id: NodeId, pattern: &str, output: &mut Vec<NodeId>) {
        for child in self.children_of(id) {
            let node = &self[child];
            if pattern.len() > 1
                && pattern.starts_with('*')
                && matches!(pattern.as_bytes()[1], b'/' | b'\\')
                && node.is_dir()
            {
                self.wildcard_inner(child, &pattern[2..], output);
            } else if let Some(remainder) = wildcard::partial_match(&node.name, pattern) {
                if remainder.is_empty() || remainder == "*" {
                    output.push(child);
                }
                if node.is_dir() {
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
                if let Some(node) = self.find_from(Self::ROOT, &pattern[..sep]) {
                    self.wildcard_inner(node, &pattern[sep + 1..], &mut result);
                }
            }
            None => self.wildcard_inner(Self::ROOT, pattern, &mut result),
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
            let existing = &mut self[next];
            if existing.is_dir() && !flags.contains(NodeFlags::DIR) {
                existing.children.clear();
            }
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
        self.push_file_from(Self::ROOT, path, data, flags)
    }

    pub fn create_dir_all_from(&mut self, id: NodeId, path: &str) -> NodeId {
        let mut current = id;
        for component in components(path) {
            current = self.create_dir_from(current, component);
        }
        current
    }

    pub fn create_dir_all(&mut self, path: &str) -> NodeId {
        self.create_dir_all_from(Self::ROOT, path)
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
        self.create_dir_from(Self::ROOT, name)
    }
}
