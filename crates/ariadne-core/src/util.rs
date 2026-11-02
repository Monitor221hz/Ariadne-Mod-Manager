use std::ops::{Deref, DerefMut};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tokio::sync::OnceCell;

#[derive(Debug, Clone, Default)]
pub struct Cached<T>(pub OnceCell<T>);

impl<T> Deref for Cached<T> {
    type Target = OnceCell<T>;
    fn deref(&self) -> &OnceCell<T> {
        &self.0
    }
}

impl<T> DerefMut for Cached<T> {
    fn deref_mut(&mut self) -> &mut OnceCell<T> {
        &mut self.0
    }
}

impl<T: Serialize> Serialize for Cached<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.get().serialize(s)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Cached<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Option::<T>::deserialize(d).map(|v| Cached(OnceCell::new_with(v)))
    }
}
