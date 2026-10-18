use std::sync::Arc;

use fractional_index::FractionalIndex;

use smallvec::SmallVec;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Provider(pub Arc<str>);

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Priority {
    index: Arc<FractionalIndex>,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayerRole<T> {
    File(T),
    Dir(Option<T>), // only need T for COW backing (create target), metadata, linkdir head
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layer<T> {
    pub provider: Provider,
    pub priority: Priority,
    pub role: LayerRole<T>,
}

impl<T> Layer<T> {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerStack<T> {
    layers: SmallVec<[Layer<T>; 1]>,
}

impl<T> LayerStack<T> {
    pub fn new() -> LayerStack<T> {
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

    pub fn top(&self) -> Option<&Layer<T>> {
        self.layers.last()
    }

    pub fn top_role(&self) -> Option<&LayerRole<T>> {
        Some(&self.top()?.role)
    }

    pub fn top_provider(&self) -> Option<&Provider> {
        Some(&self.top()?.provider)
    }

    pub fn top_priority(&self) -> Option<&Priority> {
        Some(&self.top()?.priority)
    }

    pub fn top_provider_owned(&self) -> Option<Provider> {
        Some(self.top()?.provider.clone())
    }

    pub fn top_priority_owned(&self) -> Option<Priority> {
        Some(self.top()?.priority.clone())
    }

    pub fn at(&self, priority: &Priority) -> Option<&Layer<T>> {
        Some(
            &self.layers[self
                .layers
                .binary_search_by(|l| l.priority.cmp(priority))
                .ok()?],
        )
    }

    pub fn role_at(&self, priority: &Priority) -> Option<&LayerRole<T>> {
        Some(&self.at(priority)?.role)
    }

    pub fn provider_at(&self, priority: &Priority) -> Option<&Provider> {
        Some(&self.at(priority)?.provider)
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

    pub fn top_data(&self) -> Option<&T> {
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

    fn upsert_layer(
        &mut self,
        provider: &Provider,
        role: LayerRole<T>,
        priority: Priority,
    ) -> usize {
        match self.layers.binary_search_by(|l| l.priority.cmp(&priority)) {
            Ok(i) => {
                assert_eq!(&self.layers[i].provider, provider);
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

    pub fn overlay_file(&mut self, provider: &Provider, data: T, priority: Priority) -> usize {
        self.upsert_layer(provider, LayerRole::File(data), priority)
    }

    pub fn overlay_dir(
        &mut self,
        provider: &Provider,
        data: Option<T>,
        priority: Priority,
    ) -> usize {
        self.upsert_layer(provider, LayerRole::Dir(data), priority)
    }

    pub fn overlay_delete(&mut self, provider: &Provider, priority: Priority) -> usize {
        self.upsert_layer(provider, LayerRole::Delete, priority)
    }

    pub fn remove_layer(&mut self, provider: &Provider, priority: &Priority) -> Option<Layer<T>> {
        match self.layers.binary_search_by(|l| l.priority.cmp(priority)) {
            Ok(i) => {
                assert_eq!(&self.layers[i].provider, provider);
                Some(self.layers.remove(i))
            }
            Err(_) => None,
        }
    }

    pub fn reprioritize(
        &mut self,
        provider: &Provider,
        old_priority: &Priority,
        new_priority: Priority,
    ) {
        match self
            .layers
            .binary_search_by(|l| l.priority.cmp(old_priority))
        {
            Ok(i) => {
                assert_eq!(&self.layers[i].provider, provider);
                self.layers[i].priority = new_priority;
                self.layers
                    .sort_unstable_by(|a, b| a.priority.cmp(&b.priority));
            }
            Err(_) => {}
        }
    }

    #[cfg(test)]
    pub fn remove_top_layer(&mut self) -> Layer<T> {
        self.layers.remove(self.layers.len() - 1)
    }
}

impl<T> Default for LayerStack<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use crate::layer::{LayerStack, Priority, Provider};

    fn new_stack() -> LayerStack<String> {
        let mut stack = LayerStack::new();
        let mod_a = Provider("modA".into());
        let mod_b = Provider("modB".into());
        stack.overlay_file(&mod_a, "modA".into(), Priority::first());
        stack.overlay_delete(&mod_b, stack.top_priority().unwrap().after());
        stack.overlay_file(&mod_b, "modB".into(), stack.top_priority().unwrap().after());
        stack
    }

    #[test]
    fn overlay_same_providers_same_priority_replaces() {
        let mut stack = new_stack();
        let mod_b = stack.top_provider_owned().unwrap();
        stack.overlay_file(
            &mod_b,
            "modB_NEW".into(),
            stack.top_priority_owned().unwrap(),
        );
        assert_eq!(stack.len(), 3);
        assert_eq!(stack.top_data().unwrap(), "modB_NEW");
    }

    #[test]
    fn overlay_priorities_out_of_order_stay_sorted() {
        let mut stack = new_stack();
        let mod999 = Provider("mod999".into());
        let mod42 = Provider("mod42".into());
        let mod67 = Provider("mod67".into());
        let prio42 = stack.top_priority().unwrap().after();
        let prio67 = prio42.after();
        let prio999 = prio67.after();
        stack.overlay_file(&mod999, "999".into(), prio999);
        stack.overlay_file(&mod42, "The answer of life".into(), prio42);
        stack.overlay_file(&mod67, "sixSEVEN".into(), prio67);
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
        let stack: LayerStack<String> = LayerStack::new();
        assert!(stack.is_top_dir());
        assert!(stack.top_visible());
        assert!(!stack.is_top_file());
    }
}
