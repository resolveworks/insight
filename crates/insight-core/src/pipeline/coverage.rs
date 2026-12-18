//! Per-collection differences between the catalog, indexed text and storage.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::{SearchCoverage, SearchState};
use crate::search::IndexedEntry;
use crate::storage::{MEMBERSHIP_PREFIX, SELECTION_PREFIX};

#[derive(Default)]
pub(super) struct Coverage {
    pub scanning: bool,
    pub scan_failed: bool,
    pub observing_failed: bool,
    pub checking: bool,
    // Changes arriving while a batch is running stay dirty for the next read.
    pub dirty: BTreeSet<String>,
    pub writing: bool,
    // Only active selections without indexed text. A new catalog observation
    // replaces the revision here, so no stale text jobs can outlive it.
    pub missing: BTreeMap<String, String>,
    unnamed: HashSet<String>,
    unselected: HashSet<String>,
    pub waiting: BTreeMap<String, String>,
    pub partial: HashSet<String>,
    pub catalog_failed: HashSet<String>,
    pub evidence_failed: BTreeMap<String, String>,
}

impl Coverage {
    pub fn forget(&mut self, id: &str) {
        self.unnamed.remove(id);
        self.unselected.remove(id);
        self.waiting.remove(id);
        self.partial.remove(id);
        self.missing.remove(id);
        self.catalog_failed.remove(id);
        self.evidence_failed.remove(id);
    }

    /// Compare the two inventories. A selection without a membership entry
    /// is not a file. Anything left over in milli may need removing.
    pub fn compare(
        entries: &[iroh_docs::Entry],
        mut rows: HashMap<String, IndexedEntry>,
    ) -> anyhow::Result<Self> {
        let mut selections = HashMap::new();
        let mut members = Vec::new();
        for entry in entries {
            let key = std::str::from_utf8(entry.key())?;
            if let Some(id) = key.strip_prefix(MEMBERSHIP_PREFIX) {
                members.push((id, entry.content_hash()));
            } else if let Some(id) = key.strip_prefix(SELECTION_PREFIX) {
                selections.insert(id, entry.content_hash());
            }
        }
        let mut coverage = Self::default();
        for (id, membership) in members {
            match rows.remove_entry(id) {
                Some((id, row))
                    if row.membership_hash == Some(membership)
                        && row.selection_hash == selections.get(id.as_str()).copied() =>
                {
                    coverage.record(id, row);
                }
                _ => {
                    coverage.dirty.insert(id.to_owned());
                }
            }
        }
        coverage.dirty.extend(rows.into_keys());
        Ok(coverage)
    }

    pub fn record(&mut self, id: String, row: IndexedEntry) {
        if row.membership_hash.is_none() {
            self.unnamed.insert(id);
        } else if row.active {
            match (row.selected_revision, row.indexed) {
                (None, _) => {
                    self.unselected.insert(id);
                }
                (Some(revision), None) => {
                    self.missing.insert(id, revision);
                }
                (_, Some(true)) => {
                    self.partial.insert(id);
                }
                (_, Some(false)) => {}
            }
        }
    }

    pub fn content_changed(&mut self) {
        for ids in [&self.unnamed, &self.unselected, &self.catalog_failed] {
            self.dirty.extend(ids.iter().cloned());
        }
        self.missing.append(&mut self.waiting);
        self.missing.append(&mut self.evidence_failed);
    }

    pub fn busy(&self) -> bool {
        self.scanning || self.writing || !self.dirty.is_empty() || !self.missing.is_empty()
    }

    pub fn snapshot(&mut self) -> SearchCoverage {
        let updating = self.writing || !self.dirty.is_empty();
        self.checking = self.scanning || (self.checking && updating);
        let catalog = if self.checking {
            SearchState::Checking
        } else if self.scan_failed || self.observing_failed || !self.catalog_failed.is_empty() {
            SearchState::Incomplete
        } else if updating {
            SearchState::Updating
        } else {
            SearchState::Ready
        };
        let evidence = match catalog {
            SearchState::Ready if !self.evidence_failed.is_empty() => SearchState::Incomplete,
            SearchState::Ready if !self.missing.is_empty() => SearchState::Updating,
            state => state,
        };
        SearchCoverage {
            catalog,
            evidence,
            unnamed: self.unnamed.len(),
            waiting: self.unselected.len() + self.waiting.len(),
            partial: self.partial.len(),
        }
    }
}
