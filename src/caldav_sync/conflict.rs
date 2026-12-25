use crate::events::EventFields;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictStrategy {
    #[default]
    FieldLevelThreeWay,
    PreferHigherSequence,
    PreferNewerTimestamp,
    PreferLocal,
    PreferRemote,
    ForkConflictCopy,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SyncEventSnapshot {
    pub uid: String,
    pub fields: EventFields,
    pub status: String,
    pub sequence: i64,
    pub updated_at_ms: i64,
    pub etag: Option<String>,
}

impl SyncEventSnapshot {
    pub fn content_equals(&self, other: &Self) -> bool {
        self.fields == other.fields && self.status == other.status
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldWinner {
    Unchanged,
    LocalOnly,
    RemoteOnly,
    Converged,
    TieBrokenLocal,
    TieBrokenRemote,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FieldDecision {
    pub field_name: &'static str,
    pub winner: FieldWinner,
    pub had_true_collision: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeAction {
    NoOp,
    ApplyRemoteToLocal,
    PushLocalToRemote,
    ApplyMergedAndPushRemote,
    ApplyRemoteAndForkLocalProposal,
}

#[derive(Clone, Debug, Serialize)]
pub struct MergeOutcome {
    pub action: MergeAction,
    pub merged: SyncEventSnapshot,
    pub forked_local_proposal: Option<SyncEventSnapshot>,
    pub field_decisions: Vec<FieldDecision>,
    pub collision_count: usize,
}

/// Perform 3-way conflict resolution between a common ancestor (`base`, if known),
/// current `local` state, and incoming `remote` CalDAV state.
pub fn resolve_three_way(
    base: Option<&SyncEventSnapshot>,
    local: &SyncEventSnapshot,
    remote: &SyncEventSnapshot,
    strategy: ConflictStrategy,
) -> MergeOutcome {
    if local.content_equals(remote) {
        let mut merged = local.clone();
        merged.etag = remote.etag.clone().or_else(|| local.etag.clone());
        merged.sequence = local.sequence.max(remote.sequence);
        return MergeOutcome {
            action: MergeAction::NoOp,
            merged,
            forked_local_proposal: None,
            field_decisions: Vec::new(),
            collision_count: 0,
        };
    }

    if let Some(ancestor) = base {
        let local_changed = !local.content_equals(ancestor);
        let remote_changed = !remote.content_equals(ancestor);
        match (local_changed, remote_changed) {
            (false, false) => {
                return MergeOutcome {
                    action: MergeAction::NoOp,
                    merged: remote.clone(),
                    forked_local_proposal: None,
                    field_decisions: Vec::new(),
                    collision_count: 0,
                };
            }
            (false, true) => {
                return MergeOutcome {
                    action: MergeAction::ApplyRemoteToLocal,
                    merged: remote.clone(),
                    forked_local_proposal: None,
                    field_decisions: Vec::new(),
                    collision_count: 0,
                };
            }
            (true, false) => {
                let mut outbound = local.clone();
                outbound.etag = remote.etag.clone().or_else(|| local.etag.clone());
                outbound.sequence = local.sequence.max(remote.sequence + 1);
                return MergeOutcome {
                    action: MergeAction::PushLocalToRemote,
                    merged: outbound,
                    forked_local_proposal: None,
                    field_decisions: Vec::new(),
                    collision_count: 0,
                };
            }
            (true, true) => {}
        }
    }

    // Both sides diverged (or no ancestor exists on initial UID match).
    let local_wins_tie = compute_tie_winner(local, remote, strategy);

    if matches!(
        strategy,
        ConflictStrategy::PreferLocal
            | ConflictStrategy::PreferRemote
            | ConflictStrategy::PreferHigherSequence
            | ConflictStrategy::PreferNewerTimestamp
    ) && base.is_none()
    {
        return whole_record_decision(local, remote, local_wins_tie);
    }

    if strategy == ConflictStrategy::ForkConflictCopy {
        let mut forked = local.clone();
        forked.status = "tentative".to_owned();
        forked.etag = None;
        return MergeOutcome {
            action: MergeAction::ApplyRemoteAndForkLocalProposal,
            merged: remote.clone(),
            forked_local_proposal: Some(forked),
            field_decisions: vec![FieldDecision {
                field_name: "*",
                winner: FieldWinner::TieBrokenRemote,
                had_true_collision: true,
            }],
            collision_count: 1,
        };
    }

    // Field-by-field 3-way merge against `base` (falling back to tie-breaker per colliding field).
    let mut decisions = Vec::with_capacity(10);
    let mut collisions = 0usize;
    let mut used_local_unique = false;
    let mut used_remote_unique = false;

    let title = merge_field(
        "title",
        base.map(|b| &b.fields.title),
        &local.fields.title,
        &remote.fields.title,
        local_wins_tie,
        &mut decisions,
        &mut collisions,
        &mut used_local_unique,
        &mut used_remote_unique,
    );
    let description = merge_field(
        "description",
        base.map(|b| &b.fields.description),
        &local.fields.description,
        &remote.fields.description,
        local_wins_tie,
        &mut decisions,
        &mut collisions,
        &mut used_local_unique,
        &mut used_remote_unique,
    );
    let location = merge_field(
        "location",
        base.map(|b| &b.fields.location),
        &local.fields.location,
        &remote.fields.location,
        local_wins_tie,
        &mut decisions,
        &mut collisions,
        &mut used_local_unique,
        &mut used_remote_unique,
    );
    let category = merge_field(
        "category",
        base.map(|b| &b.fields.category),
        &local.fields.category,
        &remote.fields.category,
        local_wins_tie,
        &mut decisions,
        &mut collisions,
        &mut used_local_unique,
        &mut used_remote_unique,
    );
    let rrule = merge_field(
        "rrule",
        base.map(|b| &b.fields.rrule),
        &local.fields.rrule,
        &remote.fields.rrule,
        local_wins_tie,
        &mut decisions,
        &mut collisions,
        &mut used_local_unique,
        &mut used_remote_unique,
    );
    let reminders = merge_field(
        "reminders",
        base.map(|b| &b.fields.reminders),
        &local.fields.reminders,
        &remote.fields.reminders,
        local_wins_tie,
        &mut decisions,
        &mut collisions,
        &mut used_local_unique,
        &mut used_remote_unique,
    );
    let status = merge_field(
        "status",
        base.map(|b| &b.status),
        &local.status,
        &remote.status,
        local_wins_tie,
        &mut decisions,
        &mut collisions,
        &mut used_local_unique,
        &mut used_remote_unique,
    );

    // Keep temporal schedule span atomic (`all_day`, `start`, `end`, `timezone`, `event_kind`)
    // so merging never produces an inverted `end < start` interval.
    let base_span = base.map(extract_temporal_tuple);
    let local_span = extract_temporal_tuple(local);
    let remote_span = extract_temporal_tuple(remote);
    let chosen_span = merge_field(
        "temporal_span",
        base_span.as_ref(),
        &local_span,
        &remote_span,
        local_wins_tie,
        &mut decisions,
        &mut collisions,
        &mut used_local_unique,
        &mut used_remote_unique,
    );

    let merged_fields = EventFields {
        title,
        description,
        location,
        category,
        event_kind: chosen_span.0,
        all_day: chosen_span.1,
        start_at_ms: chosen_span.2,
        end_at_ms: chosen_span.3,
        start_date: chosen_span.4,
        end_date: chosen_span.5,
        timezone: chosen_span.6,
        rrule,
        priority: if local_wins_tie {
            local.fields.priority
        } else {
            remote.fields.priority
        },
        confidence: local.fields.confidence.or(remote.fields.confidence),
        reminders,
    };

    let next_seq = if used_local_unique {
        local.sequence.max(remote.sequence) + 1
    } else {
        remote.sequence.max(local.sequence)
    };
    let merged = SyncEventSnapshot {
        uid: local.uid.clone(),
        fields: merged_fields,
        status,
        sequence: next_seq,
        updated_at_ms: local.updated_at_ms.max(remote.updated_at_ms),
        etag: remote.etag.clone(),
    };

    let action = if merged.content_equals(remote) {
        MergeAction::ApplyRemoteToLocal
    } else if merged.content_equals(local) && !used_remote_unique {
        MergeAction::PushLocalToRemote
    } else {
        MergeAction::ApplyMergedAndPushRemote
    };

    MergeOutcome {
        action,
        merged,
        forked_local_proposal: None,
        field_decisions: decisions,
        collision_count: collisions,
    }
}

type TemporalTuple = (
    String,
    bool,
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn extract_temporal_tuple(snap: &SyncEventSnapshot) -> TemporalTuple {
    let f = &snap.fields;
    (
        f.event_kind.clone(),
        f.all_day,
        f.start_at_ms,
        f.end_at_ms,
        f.start_date.clone(),
        f.end_date.clone(),
        f.timezone.clone(),
    )
}

#[allow(clippy::too_many_arguments)]
fn merge_field<T: Clone + PartialEq>(
    field_name: &'static str,
    base: Option<&T>,
    local: &T,
    remote: &T,
    local_wins_tie: bool,
    decisions: &mut Vec<FieldDecision>,
    collisions: &mut usize,
    used_local_unique: &mut bool,
    used_remote_unique: &mut bool,
) -> T {
    if local == remote {
        let winner = if base.is_some_and(|b| b == local) {
            FieldWinner::Unchanged
        } else {
            FieldWinner::Converged
        };
        decisions.push(FieldDecision {
            field_name,
            winner,
            had_true_collision: false,
        });
        return local.clone();
    }

    if let Some(b) = base {
        if local == b {
            *used_remote_unique = true;
            decisions.push(FieldDecision {
                field_name,
                winner: FieldWinner::RemoteOnly,
                had_true_collision: false,
            });
            return remote.clone();
        }
        if remote == b {
            *used_local_unique = true;
            decisions.push(FieldDecision {
                field_name,
                winner: FieldWinner::LocalOnly,
                had_true_collision: false,
            });
            return local.clone();
        }
    }

    *collisions += 1;
    if local_wins_tie {
        *used_local_unique = true;
        decisions.push(FieldDecision {
            field_name,
            winner: FieldWinner::TieBrokenLocal,
            had_true_collision: true,
        });
        local.clone()
    } else {
        *used_remote_unique = true;
        decisions.push(FieldDecision {
            field_name,
            winner: FieldWinner::TieBrokenRemote,
            had_true_collision: true,
        });
        remote.clone()
    }
}

fn compute_tie_winner(
    local: &SyncEventSnapshot,
    remote: &SyncEventSnapshot,
    strategy: ConflictStrategy,
) -> bool {
    match strategy {
        ConflictStrategy::PreferLocal => true,
        ConflictStrategy::PreferRemote | ConflictStrategy::ForkConflictCopy => false,
        ConflictStrategy::PreferHigherSequence => {
            if local.sequence != remote.sequence {
                local.sequence > remote.sequence
            } else {
                local.updated_at_ms >= remote.updated_at_ms
            }
        }
        ConflictStrategy::PreferNewerTimestamp | ConflictStrategy::FieldLevelThreeWay => {
            if local.updated_at_ms != remote.updated_at_ms {
                local.updated_at_ms > remote.updated_at_ms
            } else {
                local.sequence >= remote.sequence
            }
        }
    }
}

fn whole_record_decision(
    local: &SyncEventSnapshot,
    remote: &SyncEventSnapshot,
    local_wins: bool,
) -> MergeOutcome {
    if local_wins {
        let mut merged = local.clone();
        merged.etag = remote.etag.clone();
        merged.sequence = local.sequence.max(remote.sequence) + 1;
        MergeOutcome {
            action: MergeAction::PushLocalToRemote,
            merged,
            forked_local_proposal: None,
            field_decisions: vec![FieldDecision {
                field_name: "*",
                winner: FieldWinner::TieBrokenLocal,
                had_true_collision: true,
            }],
            collision_count: 1,
        }
    } else {
        MergeOutcome {
            action: MergeAction::ApplyRemoteToLocal,
            merged: remote.clone(),
            forked_local_proposal: None,
            field_decisions: vec![FieldDecision {
                field_name: "*",
                winner: FieldWinner::TieBrokenRemote,
                had_true_collision: true,
            }],
            collision_count: 1,
        }
    }
}
