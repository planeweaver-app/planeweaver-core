//! Conflict resolution.
//!
//! The desktop client is offline-first: it works with no backend, no account
//! and no network, and a DM may edit a map for a week before ever syncing.
//! When a backend finally appears, two clients may hold divergent versions of
//! the same document and the client has to pick a winner without losing work.
//!
//! The strategy is **not** one algorithm for everything. It is chosen per data
//! kind, because the data has different semantics:
//!
//! | Data | Strategy | Why |
//! |---|---|---|
//! | Fog of war | **CRDT** (per-cell LWW-set, see `crate::fog`) | Reveals are commutative; a DM revealing a cell on a laptop and hiding it on a tablet must converge, and neither edit is "wrong". |
//! | Tokens, layers, lights | **LWW by hybrid logical clock**, divergent edits recorded as reviewable conflicts | These are ordinary "last edit wins" values, but the overwritten edit is *not* silently lost — it is kept in the conflict list. |
//! | Map images and audio | **Immutable, content-addressed** | A conflict is impossible: a new asset is a new hash. |
//! | Notes and character sheets | **CRDT (Yjs/`yrs`)**, see Phase 2 | Collaborative text needs character-level merge, not field-level LWW. |
//!
//! The rule that makes this safe: the desktop client never *requires* a merge
//! to happen. If the user would rather resolve something by hand, the conflict
//! list lets them.

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use uuid::Uuid;

use crate::fog::FogGrid;
use crate::map::{MapDocument, Revisable, Revision};

/// Which part of a document a conflict is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConflictScope {
    /// A token exists on both sides with different content.
    Token,
    /// A layer exists on both sides with different content.
    Layer,
    /// A light exists on both sides with different content.
    Light,
    /// An ambience region exists on both sides with different content.
    Ambience,
    /// The two sides disagree about the grid geometry.
    Grid,
}

/// A divergence that was resolved automatically but is worth showing the user.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Conflict {
    pub scope: ConflictScope,
    /// Id of the item in conflict.
    pub item: Uuid,
    /// Which side won.
    pub winner: Side,
    /// The revision of the winning side.
    pub winner_revision: Revision,
    /// The revision of the losing side.
    pub loser_revision: Revision,
}

/// Which side of a merge won.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    /// The local copy was kept.
    Local,
    /// The remote copy was kept.
    Remote,
}

/// What a merge did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MergeReport {
    /// Divergences that were resolved automatically.
    pub conflicts: Vec<Conflict>,
    /// How many items were taken from the remote side.
    pub taken_from_remote: usize,
    /// How many items were kept from the local side.
    pub kept_local: usize,
    /// How many fog cells changed visibility as a result of the merge.
    pub fog_cells_changed: usize,
}

impl MergeReport {
    fn empty() -> Self {
        Self {
            conflicts: Vec::new(),
            taken_from_remote: 0,
            kept_local: 0,
            fog_cells_changed: 0,
        }
    }
}

/// Order two revisions.
///
/// The hybrid logical clock decides; the counter is the tiebreaker for two
/// events on the same device in the same millisecond.
pub fn compare_revisions(a: &Revision, b: &Revision) -> Ordering {
    a.hlc.cmp(&b.hlc).then_with(|| a.counter.cmp(&b.counter))
}

/// Merge a remote map document into a local one.
///
/// The local document is updated in place. Every automatic decision is
/// recorded in the returned report so the UI can show "3 changes from
/// another device" and let the user inspect them.
pub fn merge_map(local: &mut MapDocument, remote: &MapDocument) -> MergeReport {
    let mut report = MergeReport::empty();

    // Grid geometry: the side with the newer revision wins outright, because
    // a different grid invalidates the meaning of every cell index.
    if local.grid != remote.grid {
        let local_wins = compare_revisions(&local.revision, &remote.revision) != Ordering::Less;
        report.conflicts.push(Conflict {
            scope: ConflictScope::Grid,
            item: local.id,
            winner: if local_wins {
                Side::Local
            } else {
                Side::Remote
            },
            winner_revision: if local_wins {
                local.revision
            } else {
                remote.revision
            },
            loser_revision: if local_wins {
                remote.revision
            } else {
                local.revision
            },
        });
        if local_wins {
            report.kept_local += 1;
        } else {
            local.grid = remote.grid.clone();
            report.taken_from_remote += 1;
        }
    }

    // Fog is a CRDT: merging is a per-cell maximum and never conflicts.
    // The two sides may have different resolutions, because the fog has its
    // own resolution; the coarser grid wins the shape and the finer cells
    // that fall inside it are kept.
    report.fog_cells_changed = merge_fog_shaped(&mut local.fog, &remote.fog);

    merge_by_id(
        &mut local.tokens,
        &remote.tokens,
        ConflictScope::Token,
        &mut report,
    );
    merge_by_id(
        &mut local.layers,
        &remote.layers,
        ConflictScope::Layer,
        &mut report,
    );
    merge_by_id(
        &mut local.lights,
        &remote.lights,
        ConflictScope::Light,
        &mut report,
    );
    merge_by_id(
        &mut local.ambience,
        &remote.ambience,
        ConflictScope::Ambience,
        &mut report,
    );

    // The document revision always moves forward.
    if compare_revisions(&local.revision, &remote.revision) == Ordering::Less {
        local.revision = remote.revision;
    }

    report
}

/// Merge two id-keyed collections by last-writer-wins.
fn merge_by_id<T: Revisable + Clone>(
    local: &mut Vec<T>,
    remote: &[T],
    scope: ConflictScope,
    report: &mut MergeReport,
) {
    for item in remote {
        let id = item.id();
        let remote_revision = item.revision();
        match local.iter_mut().find(|existing| existing.id() == id) {
            None => {
                // Only on the remote side: take it.
                local.push(item.clone());
                report.taken_from_remote += 1;
            }
            Some(existing) => {
                let local_revision = existing.revision();
                if local_revision == remote_revision {
                    continue;
                }
                if compare_revisions(&remote_revision, &local_revision) == Ordering::Greater {
                    *existing = item.clone();
                    report.taken_from_remote += 1;
                    report.conflicts.push(Conflict {
                        scope,
                        item: id,
                        winner: Side::Remote,
                        winner_revision: remote_revision,
                        loser_revision: local_revision,
                    });
                } else {
                    report.kept_local += 1;
                    report.conflicts.push(Conflict {
                        scope,
                        item: id,
                        winner: Side::Local,
                        winner_revision: local_revision,
                        loser_revision: remote_revision,
                    });
                }
            }
        }
    }
}

/// Merge two fog grids that may have different resolutions.
///
/// Two clients can hold the same map at different fog resolutions: one has
/// migrated to a newer recommended resolution and the other has not, or one
/// was imported at a different resolution.
///
/// Both sides are brought to the **finer** of the two lattices before the
/// merge, which is what keeps the merge convergent. Resampling is lossy, so
/// a merge that resampled only one side would depend on which side happened
/// to be local; resampling both to the same lattice makes the result
/// independent of the order.
///
/// The finer lattice wins, because it is the one that loses the least: an
/// upsampled cell carries more of the original shape than a downsampled
/// one.
pub fn merge_fog_shaped(local: &mut FogGrid, remote: &FogGrid) -> usize {
    let columns = local.columns().max(remote.columns());
    let rows = local.rows().max(remote.rows());

    if local.columns() != columns || local.rows() != rows {
        *local = local.resample(columns, rows);
    }
    let remote = if remote.columns() != columns || remote.rows() != rows {
        remote.resample(columns, rows)
    } else {
        remote.clone()
    };

    let before = local.visible_count();
    local.merge(&remote);
    local.visible_count().abs_diff(before)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::{Cell, GridSpec};
    use crate::hlc::Hlc;
    use crate::token::{Token, TokenSize};
    use crate::Point;

    fn revision(wall: u64) -> Revision {
        Revision {
            hlc: Hlc::new(wall, 0, [0; 16]),
            counter: 0,
        }
    }

    #[test]
    fn fog_merges_without_conflict() {
        let mut local = MapDocument::new("local", GridSpec::new(70, 700, 700));
        let mut remote = MapDocument::new("remote", GridSpec::new(70, 700, 700));
        local.fog.reveal(Cell::new(0, 0), Hlc::new(10, 0, [0; 16]));
        remote.fog.reveal(Cell::new(1, 1), Hlc::new(20, 0, [0; 16]));

        let report = merge_map(&mut local, &remote);
        assert!(report.conflicts.is_empty());
        assert_eq!(local.fog.visible_count(), 2);
    }

    #[test]
    fn a_newer_remote_token_wins_and_the_divergence_is_recorded() {
        let mut local = MapDocument::new("local", GridSpec::new(70, 700, 700));
        let mut remote = MapDocument::new("remote", GridSpec::new(70, 700, 700));

        let id = Uuid::nil();
        let mut local_token = Token::new(id, Point::new(10.0, 10.0), TokenSize::HALF);
        let mut remote_token = Token::new(id, Point::new(90.0, 90.0), TokenSize::HALF);

        local_token.revision = revision(100);
        remote_token.revision = revision(200);

        local.tokens.push(local_token.clone());
        remote.tokens.push(remote_token.clone());

        let report = merge_map(&mut local, &remote);
        assert_eq!(report.conflicts.len(), 1);
        assert_eq!(report.conflicts[0].winner, Side::Remote);
        assert_eq!(local.tokens[0].position, Point::new(90.0, 90.0));

        // The losing edit is not lost: it is reported, so the UI can offer it.
        assert_eq!(report.conflicts[0].loser_revision, revision(100));
    }

    #[test]
    fn a_newer_local_token_wins_and_the_divergence_is_recorded() {
        let mut local = MapDocument::new("local", GridSpec::new(70, 700, 700));
        let mut remote = MapDocument::new("remote", GridSpec::new(70, 700, 700));

        let id = Uuid::nil();
        let mut local_token = Token::new(id, Point::new(10.0, 10.0), TokenSize::HALF);
        let mut remote_token = Token::new(id, Point::new(90.0, 90.0), TokenSize::HALF);

        local_token.revision = revision(300);
        remote_token.revision = revision(200);

        local.tokens.push(local_token);
        remote.tokens.push(remote_token);

        let report = merge_map(&mut local, &remote);
        assert_eq!(report.conflicts.len(), 1);
        assert_eq!(report.conflicts[0].winner, Side::Local);
        assert_eq!(local.tokens[0].position, Point::new(10.0, 10.0));
    }

    #[test]
    fn a_token_only_on_the_remote_side_is_added() {
        let mut local = MapDocument::new("local", GridSpec::new(70, 700, 700));
        let mut remote = MapDocument::new("remote", GridSpec::new(70, 700, 700));
        remote.tokens.push(Token::new(
            Uuid::nil(),
            Point::new(5.0, 5.0),
            TokenSize::QUARTER,
        ));

        let report = merge_map(&mut local, &remote);
        assert_eq!(report.taken_from_remote, 1);
        assert_eq!(local.tokens.len(), 1);
    }
}
