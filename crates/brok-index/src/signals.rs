//! Which memories should be looked at again, and why (brok#373).
//!
//! The reasons ([`Signal`]) are worked out when a memory is read, from what its
//! evidence leads to now, what replaced it, what its file states and how long
//! ago it was written or checked. Nothing is written to a memory file, and
//! nothing about a check is stored. What the user decides is kept in their own
//! record ([`ReviewLog`]).
//!
//! The cost is that of the memories read: a search checks its hits only, and
//! [`needing_review`] reads the files the memories are linked to, never the
//! whole repository.

use std::collections::BTreeMap;
use std::path::PathBuf;

use brok_core::knowledge::{Evidence, EvidenceState, MAX_EVIDENCE, Standing, Status, parse_reference};
use brok_core::memory::{Kind, Memory, Scope, now_rfc3339};
use brok_core::signals::{Checked, ItemRecord, ReviewLog, Signal, SignalKind, day_of, text_digest};
use brok_core::{CoreError, MemoryDirs, Workspace};
use serde::Serialize;

use crate::evidence::{Budget, Resolver, known};

/// What looking up a `memory:` reference says when only a shared memory has it.
const NOW_SHARED: &str = "now a shared memory";

/// Works out the signals of the memories of one workspace.
pub(crate) struct Assessor {
    today: i64,
    /// `memory.review_after`, `None` when off.
    period: Option<u32>,
    records: BTreeMap<String, ItemRecord>,
}

impl Assessor {
    pub(crate) fn of(workspace: &Workspace) -> Self {
        Self {
            today: day_of(&now_rfc3339()).unwrap_or_default(),
            period: workspace.config().memory.review_after_days(),
            records: ReviewLog::user().map(|log| log.items(workspace.root())).unwrap_or_default(),
        }
    }

    /// Sets the signals of `memory` that the user has not dismissed, and the
    /// status they suggest. Its evidence must have been looked up; a `quick`
    /// look, without the index, cannot tell gone from renamed.
    pub(crate) fn apply(&self, memory: &mut Memory, quick: bool) {
        if memory.knowledge.standing.is_none() {
            return;
        }
        let text = text_digest(&memory.title, &memory.body);
        let record = self.records.get(&item(memory));
        let mut signals = self.raised(memory, quick);
        signals.retain(|signal| !self.dismissed(record, signal, &text));
        let worst = signals.iter().map(|signal| signal.status).max();
        memory.knowledge.status = memory.knowledge.status.max(worst);
        memory.knowledge.signals = signals;
        memory.knowledge.verified_here = checked(record, &text).map(str::to_owned);
    }

    /// Every reason to review `memory`, dismissed or not.
    fn raised(&self, memory: &Memory, quick: bool) -> Vec<Signal> {
        let knowledge = &memory.knowledge;
        let mut signals = Vec::new();
        if knowledge.standing.is_none() {
            return signals;
        }
        let mut add = |kind, status, reason: String, evidence: Option<String>, observed: &str| {
            signals.push(Signal { kind, status, reason, evidence, observed: observed.to_owned() });
        };
        for by in &knowledge.superseded_by {
            let by = if by.contains(':') { by.clone() } else { format!("{}:{by}", memory.scope.as_str()) };
            let reason = format!("replaced by `{by}`");
            add(SignalKind::Superseded, Status::Superseded, reason, Some(format!("memory:{by}")), "");
        }
        let stated = knowledge.stated();
        if knowledge.broken {
            let reason = "its front matter is invalid: fix the file in an editor".to_owned();
            add(SignalKind::Marked, Status::NeedsReview, reason, None, "invalid");
        } else if stated != Status::Active {
            let reason = format!("its file says `brok_status: {}`", stated.as_str());
            add(SignalKind::Marked, stated, reason, None, stated.as_str());
        }
        // What replaced it is what matters then, not what it is linked to.
        if !knowledge.superseded_by.is_empty() || stated == Status::Superseded {
            return signals;
        }
        // A global or vault memory may be about another project.
        let here = match memory.scope {
            Scope::Global | Scope::Obsidian => " (read in this workspace)",
            Scope::Private | Scope::Shared => "",
        };
        for link in knowledge.evidence.iter().take(MAX_EVIDENCE) {
            let found = &link.resolution;
            let reference = || Some(link.reference());
            if found.state == Some(EvidenceState::Unresolved) && !found.unknown && absence_counts(memory.scope, link) {
                let why = found.detail.as_deref().map(|why| format!(": {why}")).unwrap_or_default();
                let status = if quick { Status::NeedsReview } else { Status::Stale };
                let fingerprint = link.fingerprint.as_deref().unwrap_or_default();
                let reason = format!("linked evidence is gone{why}");
                add(SignalKind::EvidenceUnresolved, status, reason, reference(), fingerprint);
            }
            // A committed file of the same id must not stand in unnoticed for a
            // memory of the user's that is gone.
            if memory.scope != Scope::Shared
                && link.kind == "memory"
                && found.state == Some(EvidenceState::Moved)
                && found.detail.as_deref() == Some(NOW_SHARED)
            {
                let reason = "the memory it refers to is gone: only a shared one has that id now".to_owned();
                add(SignalKind::EvidenceUnresolved, Status::NeedsReview, reason, reference(), NOW_SHARED);
            }
            if found.changed == Some(true) {
                let reason = format!("linked evidence changed since it was linked{here}");
                let now = found.found.as_deref().unwrap_or_default();
                add(SignalKind::EvidenceChanged, Status::NeedsReview, reason, reference(), now);
            }
            if found.off_branch {
                let reason = format!("the commit is not in the history of the current branch{here}");
                add(SignalKind::CommitNotOnBranch, Status::NeedsReview, reason, reference(), "");
            }
        }
        if let Some(reason) = self.expired(memory) {
            add(SignalKind::NotVerified, Status::NeedsReview, reason, None, "");
        }
        signals
    }

    /// Why `memory` is due, when nobody wrote or checked it for the period.
    /// `brok_verified` counts only in a file that is the user's own, and no
    /// date in the future counts: a file cannot put off its own review so.
    fn expired(&self, memory: &Memory) -> Option<String> {
        let period = self.period?;
        let text = text_digest(&memory.title, &memory.body);
        let confirmed = memory.knowledge.standing == Some(Standing::Confirmed);
        let verified = memory.knowledge.verified.as_deref().filter(|_| confirmed);
        let dates = [Some(memory.updated.as_str()), verified, checked(self.records.get(&item(memory)), &text)];
        let latest = dates
            .into_iter()
            .flatten()
            .filter_map(|date| day_of(date).filter(|day| *day <= self.today + 1).map(|day| (day, date)))
            .max();
        match latest {
            Some((day, _)) if self.today - day <= i64::from(period) => None,
            Some((_, date)) => Some(format!(
                "not verified since {} (memory.review_after is {period} days)",
                date.get(..10).unwrap_or_default()
            )),
            None => Some("not verified, and its date is not one or is in the future".to_owned()),
        }
    }

    fn dismissed(&self, record: Option<&ItemRecord>, signal: &Signal, text: &str) -> bool {
        let Some(at) = record.and_then(|record| record.dismissed.get(&signal.key(text))) else { return false };
        // Age is dismissed for one more period, not for ever.
        signal.kind != SignalKind::NotVerified
            || day_of(at).zip(self.period).is_some_and(|(day, period)| self.today - day <= i64::from(period))
    }
}

/// How a memory is named in the user's record.
fn item(memory: &Memory) -> String {
    format!("{}:{}", memory.scope.as_str(), memory.id)
}

/// When the user checked the text a memory has now.
fn checked<'r>(record: Option<&'r ItemRecord>, text: &str) -> Option<&'r str> {
    record?.verified.as_ref().filter(|checked| checked.text == text).map(|checked| checked.at.as_str())
}

/// Whether not finding `link` says something. For a global or vault memory only
/// a missing memory of those scopes does: the rest may be in another project.
fn absence_counts(scope: Scope, link: &Evidence) -> bool {
    let everywhere = |scope| matches!(scope, Scope::Global | Scope::Obsidian);
    !everywhere(scope)
        || (link.kind == "memory"
            && parse_reference(&link.target).is_some_and(|(named, _)| named.is_none_or(everywhere)))
}

/// Looks up the evidence of `memories`, all of `workspace`, and says which
/// should be reviewed (their `signals` and `status`).
pub fn check_memories<'m>(workspace: &Workspace, memories: impl IntoIterator<Item = &'m mut Memory>) {
    let mut memories: Vec<&mut Memory> = memories.into_iter().collect();
    resolve(workspace, &mut memories, &mut Budget::default());
    let assessor = Assessor::of(workspace);
    for memory in memories {
        assessor.apply(memory, false);
    }
}

fn resolve(workspace: &Workspace, memories: &mut [&mut Memory], budget: &mut Budget) {
    let items: Vec<(Scope, &mut Vec<Evidence>)> = memories
        .iter_mut()
        .filter(|memory| !memory.knowledge.evidence.is_empty())
        .map(|memory| (memory.scope, &mut memory.knowledge.evidence))
        .collect();
    if items.is_empty() {
        return;
    }
    let dirs = MemoryDirs::of(workspace.paths(), workspace.config());
    Resolver::of(workspace, known(&dirs)).resolve(items, budget);
}

/// A memory that should be reviewed.
#[derive(Debug, Clone, Serialize)]
pub struct ReviewItem {
    /// `<scope>:<id>`.
    #[serde(rename = "ref")]
    pub reference: String,
    /// The memory id.
    pub id: String,
    /// Where it lives.
    pub scope: Scope,
    /// One line.
    pub title: String,
    /// What it records.
    pub kind: Kind,
    /// How far it can be relied on.
    pub standing: Standing,
    /// The most cautious of what its file states and its signals suggest.
    pub status: Status,
    /// Last change.
    pub updated: String,
    /// The file.
    pub path: PathBuf,
    /// `brok_verified` of the file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified: Option<String>,
    /// When this user last checked it here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_here: Option<String>,
    /// Why.
    pub signals: Vec<Signal>,
    /// What it is linked to, with what looking it up found.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<Evidence>,
}

/// What [`needing_review`] found.
#[derive(Debug, Clone, Serialize)]
pub struct ReviewList {
    /// Most urgent first, then the longest unchanged.
    pub items: Vec<ReviewItem>,
    /// Memories looked at.
    pub checked: usize,
    /// The age limit in days; absent when age is not checked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_after: Option<u32>,
    /// Pieces of evidence left unchecked: there were too many for one run.
    pub not_checked: usize,
}

/// The memories of `workspace` (of `scope` only, when given) that should be
/// reviewed. Linked workspaces review their own.
pub fn needing_review(workspace: &Workspace, scope: Option<Scope>) -> ReviewList {
    let mut all = MemoryDirs::of(workspace.paths(), workspace.config()).list();
    all.retain(|m| m.knowledge.standing.is_some() && scope.is_none_or(|scope| scope == m.scope));
    // The user's own first: however much a repository links, it cannot use up
    // what checking them takes.
    all.sort_by_key(|memory| memory.scope == Scope::Shared);
    let mut budget = Budget::review();
    resolve(workspace, &mut all.iter_mut().collect::<Vec<_>>(), &mut budget);
    let assessor = Assessor::of(workspace);
    let checked = all.len();
    let mut items: Vec<ReviewItem> = all
        .into_iter()
        .filter_map(|mut memory| {
            assessor.apply(&mut memory, false);
            let knowledge = memory.knowledge;
            if knowledge.signals.is_empty() {
                return None;
            }
            Some(ReviewItem {
                reference: format!("{}:{}", memory.scope.as_str(), memory.id),
                standing: knowledge.standing?,
                status: knowledge.status?,
                id: memory.id,
                scope: memory.scope,
                title: memory.title,
                kind: memory.kind,
                updated: memory.updated,
                path: memory.path,
                verified: knowledge.verified,
                verified_here: knowledge.verified_here,
                signals: knowledge.signals,
                evidence: knowledge.evidence,
            })
        })
        .collect();
    items.sort_by(|a, b| {
        b.status.cmp(&a.status).then_with(|| a.updated.cmp(&b.updated)).then_with(|| a.reference.cmp(&b.reference))
    });
    ReviewList { items, checked, review_after: assessor.period, not_checked: budget.skipped }
}

fn log() -> Result<ReviewLog, CoreError> {
    ReviewLog::user().ok_or_else(|| CoreError::Config("cannot locate the user config directory".into()))
}

/// Records that the user dismisses `signals` of `memory`, as they were shown.
/// For this user on this machine; the memory file is not touched.
pub fn dismiss_signals(workspace: &Workspace, memory: &Memory, signals: &[Signal]) -> Result<(), CoreError> {
    let text = text_digest(&memory.title, &memory.body);
    let now = now_rfc3339();
    log()?.update(workspace.root(), &item(memory), |record| {
        record.dismissed.extend(signals.iter().map(|signal| (signal.key(&text), now.clone())));
    })
}

/// Takes back every dismissal of `memory`, and returns how many there were.
pub fn restore_dismissed(workspace: &Workspace, memory: &Memory) -> Result<usize, CoreError> {
    let mut restored = 0;
    log()?.update(workspace.root(), &item(memory), |record| {
        restored = std::mem::take(&mut record.dismissed).len();
    })?;
    Ok(restored)
}

/// What a person is about to accept.
#[derive(Debug, Clone, Default)]
pub struct Findings {
    /// Every reason there is to review it, dismissed or not.
    raised: Vec<Signal>,
    /// The new fingerprints of evidence that changed, for `Review::renew`.
    pub renew: Vec<String>,
}

/// Checks the memory a person is asked to confirm, which will be saved in
/// `scope`: fills its evidence, signals and status for showing.
pub fn before_confirm(workspace: &Workspace, memory: &mut Memory, scope: Scope) -> Findings {
    check_memories(workspace, [&mut *memory]);
    let assessor = Assessor::of(workspace);
    let mut resolver = Resolver::of(workspace, Default::default());
    let mut budget = Budget::default();
    // A global or vault memory may be about another project, whose file of the
    // same name this is not: its fingerprints stay, and only this one is told.
    let this_project = matches!(memory.scope, Scope::Private | Scope::Shared);
    let changed = memory.knowledge.evidence.iter().filter(|link| this_project && link.resolution.changed == Some(true));
    let renew = changed.filter_map(|link| resolver.renewed(scope, link, &mut budget)).collect();
    Findings { raised: assessor.raised(memory, false), renew }
}

/// Records that the user checked `confirmed`, having been shown `findings`:
/// what they accepted is not reported again until it changes. What replaced the
/// memory stays reported.
pub fn after_confirm(workspace: &Workspace, confirmed: &Memory, findings: &Findings) -> Result<(), CoreError> {
    let text = text_digest(&confirmed.title, &confirmed.body);
    let now = now_rfc3339();
    let accepted = findings.raised.iter().filter(|signal| match signal.kind {
        SignalKind::EvidenceUnresolved | SignalKind::CommitNotOnBranch => true,
        SignalKind::EvidenceChanged => {
            !findings.renew.iter().any(|entry| signal.evidence.as_deref() == entry.split(" @").next())
        }
        SignalKind::Superseded | SignalKind::Marked | SignalKind::NotVerified => false,
    });
    log()?.update(workspace.root(), &item(confirmed), |record| {
        record.verified = Some(Checked { at: now.clone(), text: text.clone() });
        record.dismissed.extend(accepted.map(|signal| (signal.key(&text), now.clone())));
    })
}
