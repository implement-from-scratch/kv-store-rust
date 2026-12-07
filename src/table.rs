//! A hash table from byte strings to byte strings, built by hand as in
//! kv-store-c rather than taken from `std::collections::HashMap`: buckets
//! of chained entries, FNV-1a hashes cached in the entries, and doubling
//! when the table holds as many entries as it has buckets.
//!
//! ```text
//! buckets: [ None | Some ] -> Entry { hash, key, value, next: Some } -> Entry { next: None }
//!          [ Some ]        -> Entry { next: None }
//! ```
//!
//! Each entry owns the next one (`Option<Box<Entry>>`), so a chain is freed
//! by dropping its first entry, and no entry can be in two chains.

const INITIAL_BUCKETS: usize = 16;

pub struct Entry {
    /// Cached, so growing the table does not hash keys again.
    hash: u64,
    pub key: Box<[u8]>,
    pub value: Vec<u8>,
    next: Option<Box<Entry>>,
}

pub struct Table {
    /// Always a power of two in length.
    buckets: Vec<Option<Box<Entry>>>,
    count: usize,
}

/// FNV-1a, 64-bit.
pub fn hash(key: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325; // FNV offset basis
    for &b in key {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3); // FNV prime
    }
    h
}

impl Default for Table {
    fn default() -> Self {
        Self::new()
    }
}

impl Table {
    pub fn new() -> Table {
        Table {
            buckets: (0..INITIAL_BUCKETS).map(|_| None).collect(),
            count: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn bucket_count(&self) -> usize {
        self.buckets.len()
    }

    /// The length is a power of two, so the bucket is the hash's low bits.
    fn bucket_of(&self, hash: u64) -> usize {
        (hash & (self.buckets.len() as u64 - 1)) as usize
    }

    pub fn get(&self, key: &[u8]) -> Option<&[u8]> {
        let hash = hash(key);
        let mut entry = self.buckets[self.bucket_of(hash)].as_deref();
        while let Some(e) = entry {
            if e.hash == hash && *e.key == *key {
                return Some(&e.value);
            }
            entry = e.next.as_deref();
        }
        None
    }

    /// Inserts or replaces.
    pub fn set(&mut self, key: &[u8], value: &[u8]) {
        let hash = hash(key);
        let b = self.bucket_of(hash);
        let mut entry = self.buckets[b].as_deref_mut();
        while let Some(e) = entry {
            if e.hash == hash && *e.key == *key {
                e.value = value.to_vec();
                return;
            }
            entry = e.next.as_deref_mut();
        }
        // Grow before inserting, at a load factor of 1.
        if self.count >= self.buckets.len() {
            self.grow();
        }
        let b = self.bucket_of(hash);
        let next = self.buckets[b].take();
        self.buckets[b] = Some(Box::new(Entry {
            hash,
            key: key.into(),
            value: value.to_vec(),
            next,
        }));
        self.count += 1;
    }

    /// Removes key. Returns true if it was present.
    pub fn del(&mut self, key: &[u8]) -> bool {
        let hash = hash(key);
        let b = self.bucket_of(hash);
        // `link` is the slot that holds the current entry: the bucket, then
        // each entry's `next`. Removing an entry moves its `next` into the
        // slot, as the C version's pointer to a pointer does.
        let mut link = &mut self.buckets[b];
        while link.as_ref().is_some_and(|e| !(e.hash == hash && *e.key == *key)) {
            link = &mut link.as_mut().expect("checked by the loop condition").next;
        }
        match link.take() {
            None => false,
            Some(mut removed) => {
                *link = removed.next.take(); // `removed` is dropped here
                self.count -= 1;
                true
            }
        }
    }

    /// Moves every entry into a table twice the size. Entries are relinked,
    /// not copied, and their cached hashes mean no key is hashed again.
    fn grow(&mut self) {
        let n = self.buckets.len() * 2;
        let mut buckets: Vec<Option<Box<Entry>>> = (0..n).map(|_| None).collect();
        for slot in &mut self.buckets {
            let mut entry = slot.take();
            while let Some(mut e) = entry {
                entry = e.next.take();
                let b = (e.hash & (n as u64 - 1)) as usize;
                e.next = buckets[b].take();
                buckets[b] = Some(e);
            }
        }
        self.buckets = buckets;
    }

    /// Removes every entry.
    pub fn clear(&mut self) {
        for slot in &mut self.buckets {
            // Unlink one entry at a time: dropping a long chain at once
            // would drop each entry inside the previous one's drop, and a
            // chain of a million entries would overflow the stack.
            let mut entry = slot.take();
            while let Some(mut e) = entry {
                entry = e.next.take();
            }
        }
        self.count = 0;
    }

    /// Every entry, in no particular order.
    pub fn iter(&self) -> impl Iterator<Item = (&[u8], &[u8])> {
        self.buckets.iter().flat_map(|slot| {
            std::iter::successors(slot.as_deref(), |e| e.next.as_deref()).map(|e| (&*e.key, &*e.value))
        })
    }
}

impl Drop for Table {
    fn drop(&mut self) {
        self.clear(); // chain by chain, for the reason given in clear
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_get_replace_delete() {
        let mut t = Table::new();
        assert_eq!(t.get(b"a"), None);
        t.set(b"a", b"one");
        assert_eq!(t.get(b"a"), Some(&b"one"[..]));
        t.set(b"a", b"uno"); // replace keeps one entry
        assert_eq!(t.len(), 1);
        assert_eq!(t.get(b"a"), Some(&b"uno"[..]));
        assert!(t.del(b"a"));
        assert!(!t.del(b"a"));
        assert!(t.get(b"a").is_none() && t.is_empty());
    }

    #[test]
    fn binary_keys_and_values() {
        let mut t = Table::new();
        // Keys that differ only after a NUL byte are different keys.
        t.set(b"k\0a", b"v\0\r\n");
        t.set(b"k\0b", b"");
        assert_eq!(t.len(), 2);
        assert_eq!(t.get(b"k\0a"), Some(&b"v\0\r\n"[..]));
        assert_eq!(t.get(b"k\0b"), Some(&b""[..]));
        assert_eq!(t.get(b"k"), None);
    }

    #[test]
    fn growth() {
        let mut t = Table::new();
        let n = 100_000;
        for i in 0..n {
            t.set(format!("key:{i}").as_bytes(), format!("value:{i}").as_bytes());
        }
        assert_eq!(t.len(), n);
        assert!(t.bucket_count() >= n); // grew, keeping the load factor at most 1
        for i in 0..n {
            assert_eq!(
                t.get(format!("key:{i}").as_bytes()),
                Some(format!("value:{i}").as_bytes())
            );
        }
        assert_eq!(t.iter().count(), n);
        t.clear();
        assert!(t.is_empty() && t.get(b"key:1").is_none());
    }

    #[test]
    fn deleting_from_the_middle_of_a_chain() {
        // With 16 buckets, keys whose hashes share their low 4 bits share a
        // bucket. Find three, then remove the middle one of the chain.
        let mut t = Table::new();
        let keys: Vec<Vec<u8>> = (0..1000)
            .map(|i| format!("k{i}").into_bytes())
            .filter(|k| hash(k) & 15 == 0)
            .take(3)
            .collect();
        for k in &keys {
            t.set(k, k);
        }
        assert!(t.del(&keys[1]));
        assert_eq!(t.get(&keys[0]), Some(&keys[0][..]));
        assert_eq!(t.get(&keys[1]), None);
        assert_eq!(t.get(&keys[2]), Some(&keys[2][..]));
    }

    #[test]
    fn fnv1a_known_values() {
        assert_eq!(hash(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(hash(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(hash(b"foobar"), 0x8594_4171_f739_67e8);
    }
}
