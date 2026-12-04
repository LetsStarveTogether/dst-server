use std::borrow::Borrow;

/// The hash part of a Lua 5.1 table, traversed in native slot order.
/// Linear lookup avoids maintaining collision links. Setting a Lua value to nil retains its key.
#[derive(Debug, Clone)]
pub(super) struct LuaTable<K, V>(Vec<Option<Entry<K, V>>>);

#[derive(Debug, Clone)]
struct Entry<K, V> {
    key: K,
    value: Option<V>,
}

pub(super) trait LuaKey {
    fn slot(&self, capacity: usize) -> usize;
}

impl LuaKey for str {
    fn slot(&self, capacity: usize) -> usize {
        hash(self) & (capacity - 1)
    }
}

impl LuaKey for String {
    fn slot(&self, capacity: usize) -> usize {
        self.as_str().slot(capacity)
    }
}

impl<T: LuaKey + ?Sized> LuaKey for &T {
    fn slot(&self, capacity: usize) -> usize {
        (**self).slot(capacity)
    }
}

/// Sparse DataGrid indices stay in the hash part. Contiguous Lua arrays use vectors.
impl LuaKey for u32 {
    fn slot(&self, capacity: usize) -> usize {
        let bits = f64::from(*self).to_bits();
        let hash = (bits as u32).wrapping_add((bits >> 32) as u32);
        (hash as usize) % ((capacity - 1) | 1)
    }
}

impl<K: LuaKey + Eq, V> LuaTable<K, V> {
    pub(super) fn new() -> Self {
        Self(Vec::new())
    }

    /// Lua's table literal reserves its known number of named fields before inserting any.
    pub(super) fn with_capacity(count: usize) -> Self {
        let mut table = Self::new();
        if count > 0 {
            table.0.resize_with(count.next_power_of_two(), || None);
        }
        table
    }

    pub(super) fn entries(self) -> impl Iterator<Item = (K, V)> {
        self.0
            .into_iter()
            .flatten()
            .filter_map(|e| Some((e.key, e.value?)))
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.0
            .iter()
            .flatten()
            .filter_map(|e| Some((&e.key, e.value.as_ref()?)))
    }

    pub(super) fn get_mut<Q: Eq + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        self.value_slot(key)?.as_mut()
    }

    fn value_slot<Q: Eq + ?Sized>(&mut self, key: &Q) -> Option<&mut Option<V>>
    where
        K: Borrow<Q>,
    {
        self.0
            .iter_mut()
            .flatten()
            .find(|e| e.key.borrow() == key)
            .map(|e| &mut e.value)
    }

    pub(super) fn remove<Q: Eq + ?Sized>(&mut self, key: &Q)
    where
        K: Borrow<Q>,
    {
        if let Some(slot) = self.value_slot(key) {
            *slot = None;
        }
    }

    pub(super) fn insert(&mut self, key: K, value: V) {
        if let Some(slot) = self.value_slot(&key) {
            *slot = Some(value);
        } else {
            self.insert_new(key, value);
        }
    }

    pub(super) fn insert_new(&mut self, key: K, value: V) {
        if self.0.is_empty() {
            self.0.push(None);
        }
        let capacity = self.0.len();
        let pos = key.slot(capacity);
        let Some(resident) = self.0[pos].as_ref().filter(|e| e.value.is_some()) else {
            self.0[pos] = Some(Entry {
                key,
                value: Some(value),
            });
            return;
        };
        if let Some(free) = self.0.iter().rposition(Option::is_none) {
            let entry = Entry {
                key,
                value: Some(value),
            };
            if resident.key.slot(capacity) == pos {
                self.0[free] = Some(entry);
            } else {
                self.0[free] = self.0[pos].replace(entry);
            }
            return;
        }
        let size = self.iter().count() + 1;
        let old = std::mem::replace(self, Self::with_capacity(size));
        // luaH_resize reinserts occupied hash nodes from highest to lowest.
        for e in old.0.into_iter().rev().flatten() {
            if let Some(value) = e.value {
                self.insert_new(e.key, value);
            }
        }
        self.insert_new(key, value);
    }
}

fn hash(key: &str) -> usize {
    let bytes = key.as_bytes();
    let mut hash = bytes.len() as u32;
    let step = (bytes.len() >> 5) + 1;
    let mut remaining = bytes.len();
    while remaining >= step {
        hash ^= (hash << 5)
            .wrapping_add(hash >> 2)
            .wrapping_add(u32::from(bytes[remaining - 1]));
        remaining -= step;
    }
    hash as usize
}
