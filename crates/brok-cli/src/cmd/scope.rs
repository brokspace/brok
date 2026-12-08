//! Scoped search across a Meta Workspace (ADR 0014), shared by `brok search`
//! and the MCP `brok_search` tool.

use brok_core::Workspace;
use brok_core::knowledge::Evidence;
use brok_core::members::Member;
use brok_index::{Access, Index, SearchQuery};

/// Where `brok search` looks (ADR 0014).
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Scope {
    /// This workspace only (the default; unchanged behavior).
    Repository,
    /// This workspace and its Meta Workspace members that have a Brokspace.
    Workspace,
}

/// A hit and the member it comes from (`None`: this workspace).
pub struct Found {
    pub member: Option<String>,
    pub hit: brok_sdk::prelude::SearchHit,
    /// Rank score: the hit's score relative to the best of its own index, so
    /// indexes with different score scales compete fairly.
    pub rank: f32,
}

/// Counts the memories of this workspace among `hits` as returned, when the
/// user turned insights on ([`brok_core::insights`]). Those of a link or a
/// member are counted nowhere.
pub fn count_hits<'h>(
    workspace: &Workspace,
    hits: impl IntoIterator<Item = (&'h brok_sdk::prelude::SearchHit, Option<&'h str>)>,
) {
    let own = hits.into_iter().filter(|(hit, member)| member.is_none() && hit.partition == "memory");
    let references = own.filter_map(|(hit, _)| hit.chunk_id.strip_prefix("memory::").map(str::to_owned));
    brok_core::insights::record_retrieved(workspace, references);
}

/// What to say about a member whose index needs converting, and how.
pub fn conversion_hint(workspace: &Workspace, member: &Member) -> String {
    let fix = if member.as_link(workspace.root()).is_some() {
        format!("run `brok workspace sync --rebuild {}`", member.id)
    } else {
        format!("run `brok index --rebuild` in {}", member.root.display())
    };
    format!("{UNREADABLE} ({fix})")
}

/// Why an index made with LanceDB is not searched by a build without it.
pub const UNREADABLE: &str = "index made with LanceDB, which this brok cannot read";

/// Whether `member` has an index this build cannot read: the one brok keeps
/// for it, or its own.
pub fn member_needs_conversion(workspace: &Workspace, member: &Member) -> bool {
    match member.managed_databases(workspace.root()) {
        Some(databases) => brok_index::needs_conversion(&databases),
        None => {
            member.is_workspace()
                && matches!(member.searchable(workspace), Some(Ok(ws)) if brok_index::needs_conversion(&ws.paths().databases))
        }
    }
}

/// Searches the members of `workspace` that have their own index, read-only.
/// Returns the hits and a note for each member that was skipped.
pub async fn search_members(workspace: &Workspace, text: &str, limit: usize) -> (Vec<Found>, Vec<String>) {
    let mut found = Vec::new();
    let mut skipped = Vec::new();
    for member in Member::all(workspace) {
        let opened = match member.searchable(workspace) {
            Some(opened) => opened,
            None => {
                // A directory inside this workspace was searched as part of it.
                if member.is_git() {
                    skipped.push(format!("{}: not cloned yet (run `brok workspace sync {}`)", member.id, member.id));
                } else if !member.root.is_dir() {
                    skipped.push(format!("{}: {} does not exist", member.id, member.root.display()));
                }
                continue;
            }
        };
        if member.as_link(workspace.root()).is_some() && !member.is_indexed(workspace.root()) {
            skipped.push(format!("{}: not indexed yet (run `brok workspace sync {}`)", member.id, member.id));
            continue;
        }
        if let Ok(ws) = &opened
            && brok_index::needs_conversion(&ws.paths().databases)
        {
            skipped.push(format!("{}: {}", member.id, conversion_hint(workspace, &member)));
            continue;
        }
        let results = match opened {
            // The workspace that searches decides about the user's own
            // memories: a member's settings must not bring them back.
            Ok(ws) => {
                let ws = ws.visited();
                match Index::open(&ws, super::embedder_for_search(&ws), Access::ReadOnly).await {
                    Ok(index) => index.search(&SearchQuery { text: text.to_owned(), limit, focus: None }).await,
                    Err(e) => Err(e),
                }
            }
            Err(e) => {
                skipped.push(format!("{}: {e:#}", member.id));
                continue;
            }
        };
        match results {
            Ok(r) => found.extend(rank(r.hits, Some(member.id))),
            Err(e) => skipped.push(format!("{}: {e:#}", member.id)),
        }
    }
    (found, skipped)
}

/// The evidence of each memory hit, looked up in the workspace it comes from:
/// `owners` names the member of each hit (`None`: this workspace), and what a
/// member's evidence finds is named `member:path` like its hits.
pub fn hit_evidence(
    workspace: &Workspace,
    hits: &mut [brok_sdk::prelude::SearchHit],
    owners: &[Option<String>],
) -> Vec<Vec<Evidence>> {
    let mut found = vec![Vec::new(); hits.len()];
    let memory = |hit: &brok_sdk::prelude::SearchHit| hit.kind == "memory";
    if !workspace.config().memory.enabled || !hits.iter().any(memory) {
        return found;
    }
    let members: std::collections::BTreeSet<Option<&str>> = owners.iter().map(Option::as_deref).collect();
    for owner in members {
        let asked: Vec<usize> = (0..hits.len())
            .filter(|&i| memory(&hits[i]) && owners.get(i).map(Option::as_deref) == Some(owner))
            .collect();
        if asked.is_empty() {
            continue;
        }
        let visited = match owner {
            None => None,
            Some(id) => {
                let member = Member::all(workspace).into_iter().find(|member| member.id == id);
                let Some(Ok(visited)) = member.and_then(|member| member.searchable(workspace)) else { continue };
                Some(visited.visited())
            }
        };
        let mut theirs: Vec<_> = asked.iter().map(|&i| hits[i].clone()).collect();
        let evidence = brok_index::check_memory_hits(visited.as_ref().unwrap_or(workspace), &mut theirs);
        for (i, checked) in asked.into_iter().zip(theirs) {
            hits[i].signature = checked.signature;
            hits[i].content = checked.content;
            hits[i].end_line = checked.end_line;
            found[i] = evidence.get(&hits[i].chunk_id).cloned().unwrap_or_default();
            if let Some(id) = owner {
                for path in found[i].iter_mut().filter_map(|link| link.resolution.path.as_mut()) {
                    *path = format!("{id}:{path}");
                }
            }
        }
    }
    found
}

/// `results` of `workspace` merged with those of its members: member hits are
/// named `member:path`. The member of each hit and the notes about members
/// that were skipped are returned separately.
pub async fn widen(
    workspace: &Workspace,
    text: &str,
    limit: usize,
    results: brok_sdk::prelude::SearchResults,
) -> (brok_sdk::prelude::SearchResults, Vec<Option<String>>, Vec<String>) {
    let mut all = rank(results.hits, None);
    let (members, skipped) = search_members(workspace, text, limit).await;
    all.extend(members);
    let mut merged = brok_sdk::prelude::SearchResults { hits: Vec::new(), semantic: results.semantic };
    let mut owners = Vec::new();
    for found in merge(all, limit) {
        let mut hit = found.hit;
        if let Some(member) = &found.member {
            hit.path = format!("{member}:{}", hit.path);
        }
        owners.push(found.member);
        merged.hits.push(hit);
    }
    (merged, owners, skipped)
}

/// The hook `brok run` gives the index service for `scope: workspace` requests.
pub fn widener(workspace: Workspace) -> brok_index::service::Widen {
    std::sync::Arc::new(move |text, limit, results| {
        let workspace = workspace.clone();
        Box::pin(async move {
            let (merged, _, skipped) = widen(&workspace, &text, limit, results).await;
            for note in skipped {
                tracing::debug!(%note, "member skipped in a workspace search");
            }
            merged
        })
    })
}

/// Scores `hits` relative to the best one.
pub fn rank(hits: Vec<brok_sdk::prelude::SearchHit>, member: Option<String>) -> Vec<Found> {
    let best = hits.iter().map(|h| h.score).fold(0.0f32, f32::max);
    hits.into_iter()
        .map(|hit| {
            let rank = if best > 0.0 { hit.score / best } else { 0.0 };
            Found { member: member.clone(), hit, rank }
        })
        .collect()
}

/// Best first; on a tie this workspace comes before its members.
pub fn merge(mut all: Vec<Found>, limit: usize) -> Vec<Found> {
    all.sort_by(|a, b| {
        b.rank
            .total_cmp(&a.rank)
            .then_with(|| a.member.is_some().cmp(&b.member.is_some()))
            .then_with(|| b.hit.score.total_cmp(&a.hit.score))
    });
    all.truncate(limit);
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(path: &str, score: f32) -> brok_sdk::prelude::SearchHit {
        brok_sdk::prelude::SearchHit {
            chunk_id: path.into(),
            partition: "root".into(),
            path: path.into(),
            language: "rust".into(),
            kind: "function".into(),
            symbol: None,
            signature: None,
            start_line: 1,
            end_line: 2,
            score,
            content: String::new(),
        }
    }

    #[test]
    fn indexes_with_different_score_scales_compete_fairly() {
        let mut all = rank(vec![hit("own-1", 12.0), hit("own-2", 3.0)], None);
        all.extend(rank(vec![hit("api-1", 0.9), hit("api-2", 0.8)], Some("api".into())));
        let order: Vec<_> = merge(all, 3).into_iter().map(|f| f.hit.path).collect();
        // Each index's best hit first (this workspace wins the tie), then the next best.
        assert_eq!(order, ["own-1", "api-1", "api-2"]);
    }

    #[test]
    fn empty_results_rank_without_dividing_by_zero() {
        assert!(rank(Vec::new(), None).is_empty());
        assert_eq!(rank(vec![hit("a", 0.0)], None)[0].rank, 0.0);
    }
}
