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
