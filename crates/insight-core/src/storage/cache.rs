//! Parsed collection records, cached by the entry content hash that produced
//! them.
//!
//! A record body lives in the immutable blob store, so its content hash is the
//! identity of exactly those bytes: the same hash always parses to the same
//! record. A listing can therefore stream the collection's lightweight entries
//! and re-read only the bodies of records whose entries actually changed, which
//! is what makes a warm listing of a large collection read no record bodies at
//! all.
//!
//! The cache is memory, not storage: nothing here survives a restart, and
//! losing it only costs re-reading small records. It is bounded, and a full
//! cache is emptied rather than tracked, because the entries themselves are the
//! durable index and re-reading is cheap.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Mutex;

use crate::storage::records::{DocumentRecord, ResultRecord};

/// Largest number of parsed records held per record kind.
const MAX_CACHED_RECORDS: usize = 8192;

/// A bounded map from content hash to the record parsed from it.
struct Bounded<K, V> {
    entries: Mutex<HashMap<K, V>>,
}

impl<K, V> Default for Bounded<K, V> {
    fn default() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }
}

impl<K: Eq + Hash + Copy, V: Clone> Bounded<K, V> {
    /// The parsed value for `key`, when it is cached.
    fn get(&self, key: &K) -> Option<V> {
        self.entries
            .lock()
            .expect("record cache lock poisoned")
            .get(key)
            .cloned()
    }

    /// Cache the parsed value for `key`.
    fn put(&self, key: K, value: V) {
        let mut entries = self.entries.lock().expect("record cache lock poisoned");
        if entries.len() >= MAX_CACHED_RECORDS {
            entries.clear();
        }
        entries.insert(key, value);
    }
}

/// The records this process has already parsed, keyed by their content hash.
#[derive(Default)]
pub(crate) struct RecordCache {
    documents: Bounded<iroh_blobs::Hash, DocumentRecord>,
    results: Bounded<iroh_blobs::Hash, ResultRecord>,
}

impl RecordCache {
    /// A document's membership record, when its content hash is cached.
    pub(crate) fn document(&self, hash: &iroh_blobs::Hash) -> Option<DocumentRecord> {
        self.documents.get(hash)
    }

    /// Cache a document's membership record under its content hash.
    pub(crate) fn put_document(&self, hash: iroh_blobs::Hash, record: DocumentRecord) {
        self.documents.put(hash, record);
    }

    /// A document's result record, when its content hash is cached.
    pub(crate) fn result(&self, hash: &iroh_blobs::Hash) -> Option<ResultRecord> {
        self.results.get(hash)
    }

    /// Cache a document's result record under its content hash.
    pub(crate) fn put_result(&self, hash: iroh_blobs::Hash, record: ResultRecord) {
        self.results.put(hash, record);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::records::Membership;
    use iroh_blobs::Hash;

    fn record(name: &str) -> DocumentRecord {
        DocumentRecord {
            name: name.to_string(),
            imported_by: iroh_docs::AuthorId::default(),
            imported_at: "2026-01-01T00:00:00Z".to_string(),
            membership: Membership::Active,
        }
    }

    /// A cached record is returned for its content hash and for no other.
    #[test]
    fn records_are_keyed_by_content_hash() {
        let cache = RecordCache::default();
        let hash = Hash::new(b"record");
        assert!(cache.document(&hash).is_none());

        cache.put_document(hash, record("a.pdf"));
        assert_eq!(
            cache.document(&hash).map(|record| record.name),
            Some("a.pdf".to_string())
        );
        assert!(cache.document(&Hash::new(b"other")).is_none());
    }

    /// A full cache drops what it held instead of growing without bound; the
    /// entries themselves remain the durable index.
    #[test]
    fn cache_is_bounded() {
        let cache = RecordCache::default();
        for index in 0..=MAX_CACHED_RECORDS {
            cache.put_document(Hash::new(index.to_be_bytes()), record("f.pdf"));
        }
        assert!(
            cache
                .documents
                .entries
                .lock()
                .expect("record cache lock poisoned")
                .len()
                <= MAX_CACHED_RECORDS
        );
    }
}
