use fractional_index::FractionalIndex;
use std::hash::Hash;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use smallvec::SmallVec;
use std::fmt::Debug;
pub trait Provider:
    Debug + PartialEq + Eq + Hash + Copy + Send + Sync + 'static + Serialize + for<'a> Deserialize<'a>
{
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProviderId(xid::Id);

impl ProviderId {
    pub fn new() -> Self {
        Self(xid::new())
    }
}

impl Provider for ProviderId {}

impl Serialize for ProviderId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ProviderId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map(Self).map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub struct Priority {
    index: Arc<FractionalIndex>,
}

impl Hash for Priority {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.index.as_bytes().hash(state);
    }
}

impl From<Arc<FractionalIndex>> for Priority {
    fn from(value: Arc<FractionalIndex>) -> Self {
        Priority { index: value }
    }
}
impl From<FractionalIndex> for Priority {
    fn from(value: FractionalIndex) -> Self {
        Priority {
            index: value.into(),
        }
    }
}
impl Default for Priority {
    fn default() -> Self {
        Self::first()
    }
}
impl Priority {
    pub fn first() -> Self {
        FractionalIndex::default().into()
    }
    pub fn after(&self) -> Self {
        FractionalIndex::new_after(&self.index).into()
    }
    pub fn before(&self) -> Self {
        FractionalIndex::new_before(&self.index).into()
    }
    pub fn between(a: &Self, b: &Self) -> Self {
        FractionalIndex::new_between(&a.index, &b.index)
            .expect("a < b")
            .into()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LayerRole<V> {
    File(V),
    Dir(Option<V>), // only need T for COW backing (create target), metadata, linkdir head
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layer<K, V> {
    pub provider: K,
    pub priority: Priority,
    pub role: LayerRole<V>,
}

impl<K: Provider, V> Layer<K, V> {
    pub fn is_file(&self) -> bool {
        matches!(self.role, LayerRole::File(_))
    }

    pub fn is_dir(&self) -> bool {
        matches!(self.role, LayerRole::Dir(_))
    }

    pub fn is_deleted(&self) -> bool {
        matches!(self.role, LayerRole::Delete)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerStack<K, V> {
    layers: SmallVec<[Layer<K, V>; 1]>,
}

impl<K: Provider, V> LayerStack<K, V> {
    pub fn new() -> LayerStack<K, V> {
        LayerStack {
            layers: SmallVec::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.layers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.layers.is_empty()
    }

    pub fn top(&self) -> Option<&Layer<K, V>> {
        self.layers.last()
    }

    pub fn top_role(&self) -> Option<&LayerRole<V>> {
        Some(&self.top()?.role)
    }

    pub fn top_provider(&self) -> Option<K> {
        Some(self.top()?.provider)
    }

    pub fn top_priority(&self) -> Option<&Priority> {
        Some(&self.top()?.priority)
    }

    pub fn top_provider_owned(&self) -> Option<K> {
        Some(self.top()?.provider.clone())
    }

    pub fn top_priority_owned(&self) -> Option<Priority> {
        Some(self.top()?.priority.clone())
    }

    pub fn at(&self, priority: &Priority) -> Option<&Layer<K, V>> {
        Some(
            &self.layers[self
                .layers
                .binary_search_by(|l| l.priority.cmp(priority))
                .ok()?],
        )
    }

    pub fn role_at(&self, priority: &Priority) -> Option<&LayerRole<V>> {
        Some(&self.at(priority)?.role)
    }

    pub fn provider_at(&self, priority: &Priority) -> Option<K> {
        Some(self.at(priority)?.provider)
    }

    pub fn is_top_dir(&self) -> bool {
        self.top().map_or(true, |l| l.is_dir())
    }

    pub fn is_top_file(&self) -> bool {
        self.top().map_or(false, |l| l.is_file())
    }

    pub fn is_top_deleted(&self) -> bool {
        self.top().map_or(false, |l| l.is_deleted())
    }

    pub fn is_dir_at(&self, priority: &Priority) -> bool {
        self.at(priority).map_or(true, |l| l.is_dir())
    }

    pub fn is_file_at(&self, priority: &Priority) -> bool {
        self.at(priority).map_or(false, |l| l.is_file())
    }

    pub fn is_deleted_at(&self, priority: &Priority) -> bool {
        self.at(priority).map_or(false, |l| l.is_deleted())
    }

    pub fn top_data(&self) -> Option<&V> {
        let role = self.top_role()?;
        match role {
            LayerRole::Delete => None,
            LayerRole::Dir(data) => data.as_ref(),
            LayerRole::File(data) => Some(data),
        }
    }

    pub fn top_visible(&self) -> bool {
        !matches!(self.top_role(), Some(LayerRole::Delete))
    }

    fn upsert_layer(&mut self, provider: K, role: LayerRole<V>, priority: Priority) -> usize {
        match self.layers.binary_search_by(|l| l.priority.cmp(&priority)) {
            Ok(i) => {
                assert_eq!(self.layers[i].provider, provider);
                self.layers[i].role = role;
                i
            }
            Err(i) => {
                self.layers.insert(
                    i,
                    Layer {
                        provider: provider.clone(),
                        role,
                        priority,
                    },
                );
                i
            }
        }
    }

    pub fn overlay_file(&mut self, provider: K, data: V, priority: Priority) -> usize {
        self.upsert_layer(provider, LayerRole::File(data), priority)
    }

    pub fn overlay_dir(&mut self, provider: K, data: Option<V>, priority: Priority) -> usize {
        self.upsert_layer(provider, LayerRole::Dir(data), priority)
    }

    pub fn overlay_delete(&mut self, provider: K, priority: Priority) -> usize {
        self.upsert_layer(provider, LayerRole::Delete, priority)
    }

    pub fn remove_layer(&mut self, provider: K, priority: &Priority) -> Option<Layer<K, V>> {
        match self.layers.binary_search_by(|l| l.priority.cmp(priority)) {
            Ok(i) => {
                assert_eq!(self.layers[i].provider, provider);
                Some(self.layers.remove(i))
            }
            Err(_) => None,
        }
    }

    pub fn reprioritize(&mut self, provider: K, old_priority: &Priority, new_priority: Priority) {
        match self
            .layers
            .binary_search_by(|l| l.priority.cmp(old_priority))
        {
            Ok(i) => {
                assert_eq!(self.layers[i].provider, provider);
                self.layers[i].priority = new_priority;
                self.layers
                    .sort_unstable_by(|a, b| a.priority.cmp(&b.priority));
            }
            Err(_) => {}
        }
    }

    #[cfg(test)]
    pub fn remove_top_layer(&mut self) -> Layer<K, V> {
        self.layers.remove(self.layers.len() - 1)
    }
}

impl<K: Provider, V> Default for LayerStack<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use crate::layer::{LayerStack, Priority, ProviderId};

    type TestStack = LayerStack<ProviderId, String>;

    fn new_stack() -> TestStack {
        let mut stack = TestStack::new();
        let mod_a = ProviderId::new();
        let mod_b = ProviderId::new();
        stack.overlay_file(mod_a, "modA".into(), Priority::first());
        stack.overlay_delete(mod_b, stack.top_priority().unwrap().after());
        stack.overlay_file(mod_b, "modB".into(), stack.top_priority().unwrap().after());
        stack
    }

    #[test]
    fn overlay_same_providers_same_priority_replaces() {
        let mut stack = new_stack();
        let mod_b = stack.top_provider_owned().unwrap();
        stack.overlay_file(
            mod_b,
            "modB_NEW".into(),
            stack.top_priority_owned().unwrap(),
        );
        assert_eq!(stack.len(), 3);
        assert_eq!(stack.top_data().unwrap(), "modB_NEW");
    }

    #[test]
    fn overlay_priorities_out_of_order_stay_sorted() {
        let mut stack = new_stack();
        let mod999 = ProviderId::new();
        let mod42 = ProviderId::new();
        let mod67 = ProviderId::new();
        let prio42 = stack.top_priority().unwrap().after();
        let prio67 = prio42.after();
        let prio999 = prio67.after();
        stack.overlay_file(mod999, "999".into(), prio999);
        stack.overlay_file(mod42, "The answer of life".into(), prio42);
        stack.overlay_file(mod67, "sixSEVEN".into(), prio67);
        assert_eq!(stack.top_data().unwrap(), "999");
        assert_eq!(stack.top_provider_owned().unwrap(), mod999);
    }

    #[test]
    fn peel_layers_remains_hidden_or_visible() {
        let mut stack = new_stack();
        assert!(stack.top_visible());
        stack.remove_top_layer();
        assert!(!stack.top_visible());
        stack.remove_top_layer();
        assert!(stack.top_visible());
    }

    #[test]
    fn peel_layers_data_consistent() {
        let mut stack = new_stack();
        assert_eq!(stack.top_data().unwrap(), "modB");
        stack.remove_top_layer();
        assert!(stack.top_data().is_none());
        stack.remove_top_layer();
        assert_eq!(stack.top_data().unwrap(), "modA");
    }

    #[test]
    fn empty_stack_visible_not_file() {
        let stack: TestStack = LayerStack::new();
        assert!(stack.is_top_dir());
        assert!(stack.top_visible());
        assert!(!stack.is_top_file());
    }
}
