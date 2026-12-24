//! A small map: a list of pairs in the order of their keys.
//!
//! What this workspace keeps by a key are a few dozen sessions, tasks and entries of an object. For so few a list is as
//! fast as the library's maps, and takes a tenth of their code, which is compiled again for each type.

use std::cmp::Ordering;

use crate::lists;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table<K, V> {
    all: Vec<(K, V)>,
}

/// What a key can be looked up by: a reference to one, or a text for a `String`.
pub trait Sought<K> {
    fn order(&self, key: &K) -> Ordering;
}

impl<K: Ord> Sought<K> for &K {
    fn order(&self, key: &K) -> Ordering {
        (*self).cmp(key)
    }
}

impl Sought<String> for &str {
    fn order(&self, key: &String) -> Ordering {
        (*self).cmp(key.as_str())
    }
}

impl<K, V> Default for Table<K, V> {
    fn default() -> Table<K, V> {
        Table::new()
    }
}

impl<K, V> Table<K, V> {
    #[must_use]
    pub const fn new() -> Table<K, V> {
        Table { all: Vec::new() }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.all.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    pub fn clear(&mut self) {
        self.all.clear();
    }

    /// In the order of the keys, as everything here that gives several.
    pub fn iter(&self) -> Iter<'_, K, V> {
        Iter(self.all.iter())
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&K, &mut V)> {
        self.all.iter_mut().map(|it| (&it.0, &mut it.1))
    }

    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.all.iter().map(|it| &it.0)
    }

    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.all.iter().map(|it| &it.1)
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&K, &V) -> bool) {
        lists::keep(&mut self.all, |it| keep(&it.0, &it.1));
    }
}

impl<K: Ord, V> Table<K, V> {
    /// Where the key is, or where it would go.
    fn place(&self, key: impl Sought<K>) -> Result<usize, usize> {
        self.all.binary_search_by(|it| key.order(&it.0).reverse())
    }

    pub fn get(&self, key: impl Sought<K>) -> Option<&V> {
        let at = self.place(key).ok()?;
        Some(&self.all[at].1)
    }

    pub fn get_mut(&mut self, key: impl Sought<K>) -> Option<&mut V> {
        let at = self.place(key).ok()?;
        Some(&mut self.all[at].1)
    }

    pub fn contains_key(&self, key: impl Sought<K>) -> bool {
        self.place(key).is_ok()
    }

    /// Gives what the key had before.
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        match self.place(&key) {
            Ok(at) => Some(std::mem::replace(&mut self.all[at].1, value)),
            Err(at) => {
                self.all.insert(at, (key, value));
                None
            }
        }
    }

    pub fn remove(&mut self, key: impl Sought<K>) -> Option<V> {
        let at = self.place(key).ok()?;
        Some(self.all.remove(at).1)
    }

    /// The value of the key, which is the usual one if it had none.
    pub fn of(&mut self, key: K) -> &mut V
    where
        V: Default,
    {
        let at = match self.place(&key) {
            Ok(at) => at,
            Err(at) => {
                self.all.insert(at, (key, V::default()));
                at
            }
        };
        &mut self.all[at].1
    }
}

/// What [`Table::iter`] gives.
pub struct Iter<'a, K, V>(std::slice::Iter<'a, (K, V)>);

impl<'a, K, V> Iterator for Iter<'a, K, V> {
    type Item = (&'a K, &'a V);

    fn next(&mut self) -> Option<(&'a K, &'a V)> {
        self.0.next().map(|it| (&it.0, &it.1))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl<K, V> IntoIterator for Table<K, V> {
    type Item = (K, V);
    type IntoIter = std::vec::IntoIter<(K, V)>;

    fn into_iter(self) -> Self::IntoIter {
        self.all.into_iter()
    }
}

/// Of pairs with the same key the last one counts.
impl<K: Ord, V> FromIterator<(K, V)> for Table<K, V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(pairs: I) -> Table<K, V> {
        let mut table = Table::new();
        for (key, value) in pairs {
            table.insert(key, value);
        }
        table
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::collections::BTreeMap;

    proptest! {
        #[test]
        fn it_does_what_a_btree_map_does(steps in prop::collection::vec((0..4_u8, 0..12_u8, any::<u16>()), 0..60)) {
            let mut table: Table<String, u16> = Table::new();
            let mut map: BTreeMap<String, u16> = BTreeMap::new();
            for (what, key, value) in steps {
                let key = key.to_string();
                match what {
                    0 => prop_assert_eq!(table.insert(key.clone(), value), map.insert(key.clone(), value)),
                    1 => prop_assert_eq!(table.remove(key.as_str()), map.remove(key.as_str())),
                    2 => {
                        *table.of(key.clone()) = value;
                        *map.entry(key.clone()).or_default() = value;
                    }
                    _ => {
                        table.retain(|_, it| it % 3 != value % 3);
                        map.retain(|_, it| *it % 3 != value % 3);
                    }
                }
                prop_assert_eq!(table.get(key.as_str()), map.get(key.as_str()));
                prop_assert_eq!(table.contains_key(key.as_str()), map.contains_key(key.as_str()));
                prop_assert!(table.iter().eq(map.iter()) && table.len() == map.len());
            }
        }
    }
}
