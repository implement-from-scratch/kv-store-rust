# Chapter 03: A Hash Table That Owns Its Chains

The table is the C version's design: an array of buckets, each the head of a chain of entries; FNV-1a hashes cached in the entries; and a doubling of the bucket array whenever there are as many entries as buckets.

```rust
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
```

```rust
pub struct Entry {
    /// Cached, so growing the table does not hash keys again.
    hash: u64,
    pub key: Box<[u8]>,
    pub value: Vec<u8>,
    next: Option<Box<Entry>>,
}
```

`Option<Box<Entry>>` is the Rust spelling of a nullable owning pointer. `Box` owns its entry; `Option` makes it possible to have none, at no cost (a `None` is a null pointer). Each entry owns the next, so the whole chain belongs to its bucket. In C, the same layout relies on discipline: nothing stops two chains from pointing at one entry, or an entry from being freed while a chain still points at it. Here those are compile errors.

## Looking up

Walking a chain borrows each entry in turn:

```rust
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
```

`as_deref` turns `&Option<Box<Entry>>` into `Option<&Entry>`, so the loop variable is a plain shared reference.

## Removing: a cursor into the chain

Deleting from a singly linked list needs the *link* that points at the entry, so it can be redirected past it. The C version keeps a pointer to that pointer, `entry_t **link`, starting at the bucket and moving to each `next` field. The Rust version does the same with `&mut Option<Box<Entry>>`:

```rust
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
```

The loop advances the cursor while the current entry is not the one wanted. Then `take` removes whatever the cursor points at, leaving `None` in the link, and the removed entry's `next` goes into its place. The removed entry is dropped at the end of the block.

A single `match` with one arm that removes and one that advances also compiles with today's borrow checker; the two-step form keeps the search and the removal apart, so each reads on its own. Moving a mutable cursor through a list is the classic exercise of Rust ownership, the subject of the book *Learning Rust With Entirely Too Many Linked Lists*.

## Growing without copying

```rust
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
```

Each entry is taken out of its old chain and pushed onto the front of its new one. No entry is copied or reallocated: only the `Box` pointers move, as in C, and the cached hash means no key is hashed again.

## Dropping a chain

A `Box<Entry>` drops its `next`, which drops its `next`, and so on: dropping a chain recurses once per entry. With a load factor of at most 1, chains are short and that is harmless. But a linked list in general can be long enough to overflow the stack this way, so `clear`, which `Drop` also uses, unlinks the entries one at a time:

```rust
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
```

## Iterating

`COMPACT` needs every entry. `iter` chains each bucket's entries with `std::iter::successors`, which follows the `next` links until `None`:

```rust
    pub fn iter(&self) -> impl Iterator<Item = (&[u8], &[u8])> {
        self.buckets.iter().flat_map(|slot| {
            std::iter::successors(slot.as_deref(), |e| e.next.as_deref()).map(|e| (&*e.key, &*e.value))
        })
    }
```

The unit tests are those of the C version (set, replace, delete, binary keys with NUL bytes, growth to 100,000 entries, FNV-1a known values), plus one that finds three keys in the same bucket and deletes the middle one.
