//! Only exceptions to full local coverage need to be remembered. Reconstructed
//! on every open; these sets are not an inventory or a second work queue.

use std::collections::HashSet;

use super::{SearchCoverage, SearchState};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Outcome {
    Current,
    NeedsBody,
    Unnamed,
    Waiting,
    Partial,
    CatalogFailed,
    EvidenceFailed,
}

impl Outcome {
    pub fn failed(&self) -> bool {
        matches!(self, Self::CatalogFailed | Self::EvidenceFailed)
    }
}

#[derive(Default)]
pub(super) struct Coverage {
    pub unavailable: bool,
    pub scanning: bool,
    pub scan_failed: bool,
    pub observing_failed: bool,
    checking: bool,
    pub pending: usize,
    unnamed: HashSet<String>,
    waiting: HashSet<String>,
    partial: HashSet<String>,
    catalog_failed: HashSet<String>,
    evidence_failed: HashSet<String>,
}

impl Coverage {
    pub fn record(&mut self, id: &str, outcome: Outcome) {
        for (set, condition) in [
            (&mut self.unnamed, Outcome::Unnamed),
            (&mut self.waiting, Outcome::Waiting),
            (&mut self.partial, Outcome::Partial),
            (&mut self.catalog_failed, Outcome::CatalogFailed),
            (&mut self.evidence_failed, Outcome::EvidenceFailed),
        ] {
            if outcome == condition {
                set.insert(id.to_owned());
            } else {
                set.remove(id);
            }
        }
    }

    pub fn unresolved(&self) -> impl Iterator<Item = &String> {
        self.unnamed
            .iter()
            .chain(&self.waiting)
            .chain(&self.catalog_failed)
            .chain(&self.evidence_failed)
    }

    pub fn snapshot(&mut self) -> SearchCoverage {
        // A live update queued during a scan must settle before we certify it.
        self.checking = self.scanning || (self.checking && self.pending != 0);
        let catalog = if self.unavailable {
            SearchState::Unavailable
        } else if self.checking {
            SearchState::Checking
        } else if self.scan_failed || self.observing_failed || !self.catalog_failed.is_empty() {
            SearchState::Incomplete
        } else if self.pending != 0 {
            SearchState::Updating
        } else {
            SearchState::Ready
        };
        let evidence = if catalog == SearchState::Ready && !self.evidence_failed.is_empty() {
            SearchState::Incomplete
        } else {
            catalog
        };
        SearchCoverage {
            catalog,
            evidence,
            unnamed: self.unnamed.len(),
            waiting: self.waiting.len(),
            partial: self.partial.len(),
        }
    }
}
