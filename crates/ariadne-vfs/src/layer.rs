use smallvec::SmallVec;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct ProviderId(pub u32);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayerRole<T> {
    File(T),
    Dir(Option<T>), // only need T for COW backing (create target), metadata, linkdir head
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layer<T> {
    pub provider: ProviderId,
    pub role: LayerRole<T>,
}

impl<T> Layer<T> {
    pub fn is_file(&self) -> bool {
        matches!(self.role, LayerRole::File(_))
    }

    pub fn is_dir(&self) -> bool {
        matches!(self.role, LayerRole::Dir(_))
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
    pub fn top(&self) -> Option<&Layer<T>> {
        self.layers.last()
    }

    pub fn top_role(&self) -> Option<&LayerRole<T>> {
        Some(&self.top()?.role)
    }

    pub fn top_provider(&self) -> Option<ProviderId> {
        Some(self.top()?.provider)
    }

    pub fn is_top_dir(&self) -> bool {
        self.top().map_or(true, |l| l.is_dir())
    }

    pub fn is_top_file(&self) -> bool {
        self.top().map_or(false, |l| l.is_file())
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
    // backend refactor?
    // providers: SlotMap<ProviderId, Provider>,
    // load_order: Vec<ProviderId>,                     // user-visible order?
    // rank_of:    SecondaryMap<ProviderId, u32>,       // fn rank of
    fn upsert_layer(
        &mut self,
        provider: ProviderId,
        role: LayerRole<T>,
        rank: impl Fn(ProviderId) -> u32,
    ) -> usize {
        let new_rank = rank(provider);

        match self
            .layers
            .binary_search_by(|l| rank(l.provider).cmp(&new_rank))
        {
            Ok(i) => {
                self.layers[i].role = role;
                i
            }
            Err(i) => {
                self.layers.insert(i, Layer { provider, role });
                i
            }
        }
        // match self.layers.binary_search_by_key(&priority, |l| l.priority) {
        //     Ok(i) if self.layers[i].provider == provider => {
        //         self.layers[i].role = role;
        //         return Ok(i);
        //     }
        //     Ok(i) => return Err(self.layers[i].provider),
        //     Err(i) => {
        //         self.layers.insert(
        //             i,
        //             Layer {
        //                 provider,
        //                 priority,
        //                 role,
        //             },
        //         );
        //         return Ok(i);
        //     }
        // }
    }

    pub fn overlay_file(
        &mut self,
        provider: ProviderId,
        data: T,
        rank: impl Fn(ProviderId) -> usize,
    ) -> usize {
        self.upsert_layer(provider, LayerRole::File(data), rank)
    }

    pub fn overlay_dir(
        &mut self,
        provider: ProviderId,
        data: Option<T>,
        rank: impl Fn(ProviderId) -> usize,
    ) -> usize {
        self.upsert_layer(provider, LayerRole::Dir(data), rank)
    }

    pub fn overlay_delete(
        &mut self,
        provider: ProviderId,
        priority: u32,
    ) -> Result<usize, ProviderId> {
        self.upsert_layer(provider, priority, LayerRole::Delete)
    }

    pub fn remove_layer(&mut self, provider: ProviderId, priority: u32) -> Result<(), ProviderId> {
        match self.layers.binary_search_by_key(&priority, |l| l.priority) {
            Ok(i) if self.layers[i].provider == provider => {
                self.layers.remove(i);
                return Ok(());
            }
            Ok(i) => return Err(self.layers[i].provider),
            Err(_) => {
                return Ok(());
            }
        }
    }
}

impl<T> Default for LayerStack<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use crate::layer::{LayerStack, ProviderId};

    fn new_stack() -> LayerStack<String> {
        let mut stack = LayerStack::new();
        stack
            .overlay_file(ProviderId(0), 0, "modA".into())
            .expect("invalid");
        stack.overlay_delete(ProviderId(1), 1).expect("invalid");
        stack
            .overlay_file(ProviderId(2), 2, "modB".into())
            .expect("invalid");
        stack
    }

    #[test]
    fn overlay_different_providers_same_priority_errs() {
        let mut stack = new_stack();
        assert!(
            stack
                .overlay_file(ProviderId(3), 2, "modC".into())
                .is_err_and(|c| c == ProviderId(2))
        );
    }

    #[test]
    fn overlay_same_providers_same_priority_replaces() {
        let mut stack = new_stack();
        stack
            .overlay_file(ProviderId(2), 2, "modB_NEW".into())
            .expect("invalid");
        assert_eq!(stack.len(), 3);
        assert_eq!(stack.top_data().unwrap(), "modB_NEW");
    }

    #[test]
    fn overlay_priorities_out_of_order_stay_sorted() {
        let mut stack = new_stack();
        stack
            .overlay_file(ProviderId(999), 999, "999".into())
            .expect("invalid");
        stack
            .overlay_file(ProviderId(42), 42, "The answer of life".into())
            .expect("invalid");
        stack
            .overlay_file(ProviderId(67), 67, "sixSEVEN".into())
            .expect("invalid");
        assert_eq!(stack.top_data().unwrap(), "999");
        assert_eq!(stack.top_provider().unwrap(), ProviderId(999));
    }

    #[test]
    fn peel_layers_remains_hidden_or_visible() {
        let mut stack = new_stack();
        assert!(stack.top_visible());
        stack.remove_layer(ProviderId(2), 2).expect("invalid");
        assert!(!stack.top_visible());
        stack.remove_layer(ProviderId(1), 1).expect("invalid");
        assert!(stack.top_visible());
    }

    #[test]
    fn peel_layers_data_consistent() {
        let mut stack = new_stack();
        assert_eq!(stack.top_data().unwrap(), "modB");
        stack.remove_layer(ProviderId(2), 2).expect("invalid");
        assert!(stack.top_data().is_none());
        stack.remove_layer(ProviderId(1), 1).expect("invalid");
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
