use std::collections::HashMap;

use style::{Atom, LocalName, Namespace, values::AtomIdent};

use super::sync_cell::SyncRefCell;

pub(super) fn lang_matches(actual: &str, expected: &str) -> bool {
    style::servo::selector_parser::extended_filtering(actual, expected)
}

#[derive(Debug, Default)]
pub(super) struct QueryAtomCache {
    atoms: SyncRefCell<HashMap<String, Box<Atom>>>,
    atom_idents: SyncRefCell<HashMap<String, Box<AtomIdent>>>,
    local_names: SyncRefCell<HashMap<String, Box<LocalName>>>,
    namespaces: SyncRefCell<HashMap<String, Box<Namespace>>>,
}

impl QueryAtomCache {
    pub(super) fn atom(&self, value: &str) -> &Atom {
        intern_cached(value, &self.atoms, |value| Atom::from(value))
    }

    pub(super) fn atom_ident(&self, value: &str) -> &AtomIdent {
        intern_cached(value, &self.atom_idents, |value| AtomIdent::from(value))
    }

    pub(super) fn local_name(&self, value: &str) -> &LocalName {
        intern_cached(value, &self.local_names, |value| LocalName::from(value))
    }

    pub(super) fn namespace(&self, value: &str) -> &Namespace {
        intern_cached(value, &self.namespaces, |value| Namespace::from(value))
    }

    #[cfg(test)]
    fn local_name_len(&self) -> usize {
        self.local_names.borrow().len()
    }
}

fn intern_cached<'cache, T, F>(
    value: &str,
    cache: &'cache SyncRefCell<HashMap<String, Box<T>>>,
    make: F,
) -> &'cache T
where
    F: FnOnce(&str) -> T,
{
    // Aries: style threads share this cache. Almost every lookup hits an entry
    // that already exists, so serve it under a shared lock without allocating
    // a key. Only a new name takes the write lock.
    let existing = cache
        .borrow()
        .get(value)
        .map(|entry| &**entry as *const T);
    let ptr = match existing {
        Some(ptr) => ptr,
        None => {
            let mut guard = cache.borrow_mut();
            let entry = guard
                .entry(value.to_owned())
                .or_insert_with(|| Box::new(make(value)));
            &**entry as *const T
        }
    };

    // SAFETY: QueryAtomCache never removes entries. A returned reference is
    // tied to &self, so the cache cannot be dropped while callers can still use
    // the reference. HashMap rehashing may move the Box values, but the heap
    // allocation containing T remains stable. Entries are never mutated after
    // insertion, so sharing the reference between threads is sound as long as
    // `T` is `Sync` (`Atom`, `LocalName`, `Namespace` and `AtomIdent` are).
    unsafe { &*ptr }
}

#[cfg(test)]
mod tests {
    use super::QueryAtomCache;

    #[test]
    fn query_atom_cache_reuses_entries_without_global_interning() {
        let cache = QueryAtomCache::default();
        cache.local_name("custom-one");
        cache.local_name("custom-one");
        assert_eq!(cache.local_name_len(), 1);

        cache.local_name("custom-two");
        assert_eq!(cache.local_name_len(), 2);
    }
}
