//! The timeline with a source-control provider that has no history (ADR 0015).

use std::collections::BTreeSet;
use std::path::Path;

use brok_core::Workspace;
use brok_core::provider::{CONTRACT_VERSION, ProviderInfo, SourceControl};
use brok_index::{HistoryState, TimelineRequest, timeline_with};

struct NoHistory(ProviderInfo);

impl SourceControl for NoHistory {
    fn info(&self) -> &ProviderInfo {
        &self.0
    }
    fn is_repository(&self, _dir: &Path) -> bool {
        true
    }
    fn nested_repositories(&self, _root: &Path, _max_depth: usize) -> Vec<String> {
        Vec::new()
    }
}

#[test]
fn a_provider_without_history_says_unsupported() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join(".brokspace")).unwrap();
    // Shared memories and records need no history.
    std::fs::write(root.join(".brokspace/brok.yml"), "version: 1\nmemory:\n  global: false\n").unwrap();
    std::fs::create_dir_all(root.join("docs/adr")).unwrap();
    std::fs::write(root.join("docs/adr/0001-x.md"), "# Use x\n\n- Status: accepted\n- Date: 2026-01-02\n").unwrap();
    let workspace = Workspace::discover(root).unwrap();
    let info = ProviderInfo { id: "plain".into(), contract_version: CONTRACT_VERSION, capabilities: BTreeSet::new() };
    let found = timeline_with(&workspace, &TimelineRequest::default(), &NoHistory(info)).unwrap();
    assert_eq!(found.history.state, HistoryState::Unsupported);
    assert_eq!(found.entries.len(), 1);
    assert_eq!(found.entries[0].sources[0].reference, "adr:0001-x");
    let notes = found.notes.join("\n");
    assert!(notes.contains("source control provider `plain` does not support `history`"), "{notes}");
}
