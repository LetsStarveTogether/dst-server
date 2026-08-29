use std::borrow::Borrow;

/// The hash part of a Lua 5.1 table, traversed in native slot order.
/// Linear lookup avoids maintaining collision links. Setting a Lua value to nil retains its key.
#[derive(Debug, Clone)]
pub(super) struct LuaTable<K, V> {
    slots: Vec<Option<Entry<K, V>>>,
    last_free: usize,
}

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
        Self {
            slots: Vec::new(),
            last_free: 0,
        }
    }

    /// Lua's table literal reserves its known number of named fields before inserting any.
    pub(super) fn with_capacity(count: usize) -> Self {
        let mut table = Self::new();
        if count > 0 {
            let cap = count.next_power_of_two();
            table.slots.resize_with(cap, || None);
            table.last_free = cap;
        }
        table
    }

    pub(super) fn entries(self) -> impl Iterator<Item = (K, V)> {
        self.slots
            .into_iter()
            .flatten()
            .filter_map(|e| Some((e.key, e.value?)))
    }

    /// Lua's pairs copy grows an empty table. Reserving slots changes the next traversal.
    pub(super) fn copy_pairs(self) -> Self {
        let mut copy = Self::new();
        for (key, value) in self.entries() {
            copy.insert_new(key, value);
        }
        copy
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.slots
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
        self.slots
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
        if self.slots.is_empty() {
            self.slots.push(None);
            self.last_free = 1;
        }
        let capacity = self.slots.len();
        let pos = key.slot(capacity);
        let Some(resident) = self.slots[pos].as_ref().filter(|e| e.value.is_some()) else {
            self.slots[pos] = Some(Entry {
                key,
                value: Some(value),
            });
            return;
        };
        while self.last_free > 0 && self.slots[self.last_free - 1].is_some() {
            self.last_free -= 1;
        }
        if self.last_free > 0 {
            self.last_free -= 1;
            let free = self.last_free;
            let entry = Entry {
                key,
                value: Some(value),
            };
            if resident.key.slot(capacity) == pos {
                self.slots[free] = Some(entry);
            } else {
                self.slots[free] = self.slots[pos].replace(entry);
            }
            return;
        }
        let size = self.iter().count() + 1;
        let old = std::mem::replace(self, Self::with_capacity(size));
        // luaH_resize reinserts occupied hash nodes from highest to lowest.
        for e in old.slots.into_iter().rev().flatten() {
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

#[test]
fn pairs_copies_follow_lua_51_order_after_deletion() {
    let mut table = LuaTable::with_capacity(5);
    for (key, value) in [("a", 1), ("b", 2), ("c", 3), ("d", 4), ("e", 5)] {
        table.insert_new(key, value);
    }
    table.remove("d");
    let first = table.copy_pairs();
    assert!(first.iter().map(|(&key, _)| key).eq(["a", "e", "c", "b"]));
    assert_eq!(
        first.copy_pairs().entries().collect::<Vec<_>>(),
        [("e", 5), ("a", 1), ("c", 3), ("b", 2)]
    );
}
