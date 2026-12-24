//! Lane layout algorithm for the commit history graph (ported from `src/components/git/gitGraph.ts`).
//!
//! Assigns each commit (in topological order, newest first) a column (`lane`),
//! a palette color index (`color`), and the line segments to draw inside that row.

use baton_bridge::Commit;

pub const GRAPH_PALETTE_SIZE: usize = 8;
pub const LANE_GAP: f32 = 14.0;
pub const LANE_PAD: f32 = 8.0;

pub fn lane_x(lane: usize) -> f32 {
    LANE_PAD + (lane as f32) * LANE_GAP
}

pub fn graph_width(cols: usize) -> f32 {
    LANE_PAD * 2.0 + (cols.saturating_sub(1) as f32) * LANE_GAP
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphCommitInput {
    pub hash: String,
    pub parents: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphLineKind {
    Pass,
    In,
    Out,
    MergeIn,
    BranchOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GraphLine {
    pub from_lane: usize,
    pub to_lane: usize,
    pub kind: GraphLineKind,
    pub color: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GraphLaneColor {
    pub lane: usize,
    pub color: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphRow {
    pub lane: usize,
    pub color: usize,
    pub lines: Vec<GraphLine>,
    /// Number of columns needed to draw this row (`max_lane + 1`, at least 1).
    pub width: usize,
    /// Active lanes leaving the bottom of this row (used to continue lines past expanded files).
    pub outgoing: Vec<GraphLaneColor>,
}

struct LaneSlot<'a> {
    hash: &'a str,
    color: usize,
}

fn first_free_lane(lanes: &[Option<LaneSlot<'_>>]) -> usize {
    lanes.iter().position(Option::is_none).unwrap_or(lanes.len())
}

fn trim_trailing_none(lanes: &mut Vec<Option<LaneSlot<'_>>>) {
    while matches!(lanes.last(), Some(None)) {
        lanes.pop();
    }
}

fn layout_core<'a>(
    commits: impl IntoIterator<Item = (&'a str, &'a [String])>,
    palette_size: usize,
) -> Vec<GraphRow> {
    let palette = palette_size.max(1);
    let mut active: Vec<Option<LaneSlot<'a>>> = Vec::new();
    let mut next_color = 0usize;
    let mut alloc_color = || {
        let c = next_color % palette;
        next_color += 1;
        c
    };

    let mut rows = Vec::new();

    for (hash, parents) in commits {
        let mut lines = Vec::new();

        // Find every active lane waiting for this commit.
        let matching: Vec<usize> = active
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| slot.as_ref().is_some_and(|s| s.hash == hash).then_some(i))
            .collect();

        let (lane, color) = if let Some(&first) = matching.first() {
            let color = active[first].as_ref().unwrap().color;
            lines.push(GraphLine {
                from_lane: first,
                to_lane: first,
                kind: GraphLineKind::In,
                color,
            });
            // Any additional lanes waiting for this commit converge into `first` and are freed.
            for &from in &matching[1..] {
                let from_color = active[from].as_ref().unwrap().color;
                lines.push(GraphLine {
                    from_lane: from,
                    to_lane: first,
                    kind: GraphLineKind::MergeIn,
                    color: from_color,
                });
                active[from] = None;
            }
            (first, color)
        } else {
            let lane = first_free_lane(&active);
            let color = alloc_color();
            if lane == active.len() {
                active.push(Some(LaneSlot { hash, color }));
            } else {
                active[lane] = Some(LaneSlot { hash, color });
            }
            (lane, color)
        };

        // Pass-through lines for every other active lane unaffected by this commit.
        for (i, slot) in active.iter().enumerate() {
            if let Some(s) = slot
                && i != lane
            {
                lines.push(GraphLine {
                    from_lane: i,
                    to_lane: i,
                    kind: GraphLineKind::Pass,
                    color: s.color,
                });
            }
        }

        // Route edges from this commit to its parents.
        if let Some(first_parent) = parents.first() {
            let existing_first = active
                .iter()
                .enumerate()
                .position(|(i, s)| i != lane && s.as_ref().is_some_and(|slot| slot.hash == first_parent.as_str()));
            if let Some(target) = existing_first
                && target < lane
            {
                // First parent is already tracked in a lane further left: curve into it and free `lane`.
                lines.push(GraphLine {
                    from_lane: lane,
                    to_lane: target,
                    kind: GraphLineKind::BranchOut,
                    color,
                });
                active[lane] = None;
            } else {
                // Continue first parent straight down in the same lane.
                active[lane] = Some(LaneSlot { hash: first_parent.as_str(), color });
                lines.push(GraphLine {
                    from_lane: lane,
                    to_lane: lane,
                    kind: GraphLineKind::Out,
                    color,
                });
            }

            // Secondary parents (merges / octopus merges).
            for parent_hash in &parents[1..] {
                let existing = active
                    .iter()
                    .position(|s| s.as_ref().is_some_and(|slot| slot.hash == parent_hash.as_str()));
                if let Some(target_lane) = existing {
                    let target_color = active[target_lane].as_ref().unwrap().color;
                    lines.push(GraphLine {
                        from_lane: lane,
                        to_lane: target_lane,
                        kind: if target_lane == lane { GraphLineKind::Out } else { GraphLineKind::BranchOut },
                        color: target_color,
                    });
                } else {
                    let target_lane = first_free_lane(&active);
                    let target_color = alloc_color();
                    if target_lane == active.len() {
                        active.push(Some(LaneSlot { hash: parent_hash.as_str(), color: target_color }));
                    } else {
                        active[target_lane] = Some(LaneSlot { hash: parent_hash.as_str(), color: target_color });
                    }
                    lines.push(GraphLine {
                        from_lane: lane,
                        to_lane: target_lane,
                        kind: if target_lane == lane { GraphLineKind::Out } else { GraphLineKind::BranchOut },
                        color: target_color,
                    });
                }
            }
        } else {
            active[lane] = None;
        }

        trim_trailing_none(&mut active);

        let mut max_lane = lane;
        for line in &lines {
            max_lane = max_lane.max(line.from_lane).max(line.to_lane);
        }

        let outgoing = active
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| slot.as_ref().map(|s| GraphLaneColor { lane: i, color: s.color }))
            .collect();

        rows.push(GraphRow {
            lane,
            color,
            lines,
            width: max_lane + 1,
            outgoing,
        });
    }

    rows
}

/// Compute per-row lane coordinates and edge segments for a topologically ordered list of commits.
#[cfg(test)]
pub fn layout_commit_graph(commits: &[GraphCommitInput], palette_size: usize) -> Vec<GraphRow> {
    layout_core(commits.iter().map(|c| (c.hash.as_str(), c.parents.as_slice())), palette_size)
}

/// Compute lane coordinates directly from bridge [`Commit`] records using [`GRAPH_PALETTE_SIZE`].
pub fn layout_commits(commits: &[Commit]) -> Vec<GraphRow> {
    layout_core(commits.iter().map(|c| (c.hash.as_str(), c.parents.as_slice())), GRAPH_PALETTE_SIZE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn the_text_starts_after_the_lanes_of_its_own_row() {
        assert_eq!([lane_x(0), lane_x(1)], [8., 22.]);
        assert_eq!([graph_width(0), graph_width(1), graph_width(2)], [16., 16., 30.]);
        // The side branch joins its parent's lane in its own row, so the parent is narrow again.
        let rows = layout_commit_graph(
            &[c("M", &["A", "B"]), c("A", &["Base"]), c("B", &["Base"]), c("Base", &["Root"]), c("Root", &[])],
            GRAPH_PALETTE_SIZE,
        );
        assert_eq!(rows.iter().map(|r| graph_width(r.width)).collect::<Vec<_>>(), [30., 30., 30., 16., 16.]);
    }

    fn c(hash: &str, parents: &[&str]) -> GraphCommitInput {
        GraphCommitInput {
            hash: hash.to_owned(),
            parents: parents.iter().map(|&p| p.to_owned()).collect(),
        }
    }

    fn assert_continuous(rows: &[GraphRow]) {
        for i in 0..rows.len().saturating_sub(1) {
            let out_lanes: HashSet<usize> = rows[i].outgoing.iter().map(|o| o.lane).collect();
            let next_in_lanes: HashSet<usize> = rows[i + 1]
                .lines
                .iter()
                .filter(|l| matches!(l.kind, GraphLineKind::Pass | GraphLineKind::In | GraphLineKind::MergeIn))
                .map(|l| l.from_lane)
                .collect();
            assert_eq!(next_in_lanes, out_lanes, "boundary between row {i} and {}", i + 1);
        }
    }

    #[test]
    fn handles_empty_input() {
        assert_eq!(layout_commit_graph(&[], GRAPH_PALETTE_SIZE), Vec::new());
    }

    #[test]
    fn lays_out_linear_history_in_lane_zero_with_single_color() {
        let rows = layout_commit_graph(
            &[c("c3", &["c2"]), c("c2", &["c1"]), c("c1", &[])],
            GRAPH_PALETTE_SIZE,
        );
        assert_continuous(&rows);
        assert_eq!(rows.iter().map(|r| r.lane).collect::<Vec<_>>(), [0, 0, 0]);
        assert_eq!(rows.iter().map(|r| r.color).collect::<Vec<_>>(), [0, 0, 0]);
        assert_eq!(
            rows[0].lines,
            [GraphLine { from_lane: 0, to_lane: 0, kind: GraphLineKind::Out, color: 0 }]
        );
        assert_eq!(
            rows[1].lines,
            [
                GraphLine { from_lane: 0, to_lane: 0, kind: GraphLineKind::In, color: 0 },
                GraphLine { from_lane: 0, to_lane: 0, kind: GraphLineKind::Out, color: 0 },
            ]
        );
        assert_eq!(
            rows[2].lines,
            [GraphLine { from_lane: 0, to_lane: 0, kind: GraphLineKind::In, color: 0 }]
        );
        assert_eq!(rows[2].outgoing, []);
    }

    #[test]
    fn lays_out_one_branch_and_merge_side_branch_first() {
        let rows = layout_commit_graph(
            &[c("M", &["A", "B"]), c("B", &["Base"]), c("A", &["Base"]), c("Base", &[])],
            GRAPH_PALETTE_SIZE,
        );
        assert_continuous(&rows);
        assert_eq!(rows.iter().map(|r| r.lane).collect::<Vec<_>>(), [0, 1, 0, 0]);
        assert!(rows[0].lines.contains(&GraphLine {
            from_lane: 0,
            to_lane: 1,
            kind: GraphLineKind::BranchOut,
            color: 1,
        }));
        assert!(rows[1].lines.contains(&GraphLine {
            from_lane: 0,
            to_lane: 0,
            kind: GraphLineKind::Pass,
            color: 0,
        }));
        assert!(rows[3].lines.contains(&GraphLine {
            from_lane: 1,
            to_lane: 0,
            kind: GraphLineKind::MergeIn,
            color: 1,
        }));
        assert_eq!(rows[3].outgoing, []);
    }

    #[test]
    fn lays_out_one_branch_and_merge_first_parent_first() {
        let rows = layout_commit_graph(
            &[c("M", &["A", "B"]), c("A", &["Base"]), c("B", &["Base"]), c("Base", &[])],
            GRAPH_PALETTE_SIZE,
        );
        assert_continuous(&rows);
        assert_eq!(rows.iter().map(|r| r.lane).collect::<Vec<_>>(), [0, 0, 1, 0]);
        assert!(rows[2].lines.contains(&GraphLine {
            from_lane: 1,
            to_lane: 0,
            kind: GraphLineKind::BranchOut,
            color: 1,
        }));
        assert_eq!(rows[2].outgoing, [GraphLaneColor { lane: 0, color: 0 }]);
        assert_eq!(rows[3].outgoing, []);
    }

    #[test]
    fn lays_out_two_parallel_unmerged_branches_sharing_ancestor() {
        let rows = layout_commit_graph(
            &[
                c("a2", &["a1"]),
                c("b2", &["b1"]),
                c("a1", &["base"]),
                c("b1", &["base"]),
                c("base", &[]),
            ],
            GRAPH_PALETTE_SIZE,
        );
        assert_continuous(&rows);
        assert_eq!(rows.iter().map(|r| r.lane).collect::<Vec<_>>(), [0, 1, 0, 1, 0]);
        assert_ne!(rows[0].color, rows[1].color);
        assert!(rows[3].lines.contains(&GraphLine {
            from_lane: 1,
            to_lane: 0,
            kind: GraphLineKind::BranchOut,
            color: rows[1].color,
        }));
        assert_eq!(rows[4].lane, 0);
        assert_eq!(rows[4].outgoing, []);
    }

    #[test]
    fn handles_octopus_merge_with_three_parents() {
        let rows = layout_commit_graph(
            &[
                c("oct", &["p1", "p2", "p3"]),
                c("p3", &["base"]),
                c("p2", &["base"]),
                c("p1", &["base"]),
                c("base", &[]),
            ],
            GRAPH_PALETTE_SIZE,
        );
        assert_continuous(&rows);
        assert_eq!(rows[0].lane, 0);
        assert_eq!(
            rows[0].lines,
            [
                GraphLine { from_lane: 0, to_lane: 0, kind: GraphLineKind::Out, color: 0 },
                GraphLine { from_lane: 0, to_lane: 1, kind: GraphLineKind::BranchOut, color: 1 },
                GraphLine { from_lane: 0, to_lane: 2, kind: GraphLineKind::BranchOut, color: 2 },
            ]
        );
        assert_eq!(rows[0].width, 3);
        assert_eq!(rows[1].lane, 2);
        assert_eq!(rows[2].lane, 1);
        assert_eq!(rows[3].lane, 0);
        assert_eq!(rows[4].lane, 0);
        assert_eq!(rows[4].outgoing, []);
    }

    #[test]
    fn frees_and_reuses_lanes_for_subsequent_branches() {
        let rows = layout_commit_graph(
            &[
                c("m1", &["a1", "b1"]),
                c("a1", &["mid"]),
                c("b1", &["mid"]),
                c("mid", &["m2"]),
                c("m2", &["a2", "b2"]),
                c("a2", &["root"]),
                c("b2", &["root"]),
                c("root", &[]),
            ],
            GRAPH_PALETTE_SIZE,
        );
        assert_continuous(&rows);
        assert_eq!(rows[2].lane, 1);
        assert_eq!(rows[3].lane, 0);
        assert_eq!(rows[3].width, 1);
        assert!(rows[4].lines.contains(&GraphLine {
            from_lane: 0,
            to_lane: 1,
            kind: GraphLineKind::BranchOut,
            color: 2,
        }));
        assert_eq!(rows[6].lane, 1);
        assert_eq!(rows.iter().map(|r| r.width).max(), Some(2));
    }

    #[test]
    fn reuses_middle_free_lane_while_outer_lane_stays_active() {
        let rows = layout_commit_graph(
            &[
                c("m", &["a1", "short", "long2"]),
                c("a1", &["a2"]),
                c("short", &["a2"]),
                c("newTip", &["a2"]),
                c("long2", &["a2"]),
                c("a2", &[]),
            ],
            GRAPH_PALETTE_SIZE,
        );
        assert_continuous(&rows);
        assert_eq!(rows[2].lane, 1);
        assert_eq!(rows[3].lane, 1);
        assert_eq!(rows[4].lane, 2);
        assert_eq!(rows.iter().map(|r| r.width).max(), Some(3));
    }
}
