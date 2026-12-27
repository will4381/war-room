//! Where the objectives stand and how the lines between them run. Work flows from left to right: whatever an objective
//! waits for is on its left. Pure, so that it can be tested without a window.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use gpui::{Path, PathBuilder, Pixels, Point, Size, point, px, size};
#[cfg(test)]
use war_core::strategy::Board;
use war_core::{
    Id, State,
    strategy::{Node, Objective, ObjectiveStatus},
};

pub const NODE: Size<Pixels> = Size {
    width: px(166.),
    height: px(82.),
};
/// The lines turn in the space between two columns.
const GUTTER: f32 = 42.;
const GAP: f32 = 24.;
/// A line that passes a column needs less room than a node.
const LANE: f32 = 10.;
/// Between groups of objectives that have nothing to do with each other.
const GROUP: f32 = 34.;
pub const EDGE: f32 = 22.;
/// Objectives without any line fill rows of at least this many.
const LONERS: usize = 3;
const BEND: f32 = 12.;
pub const NOW: &str = "now";

pub fn key(node: &Node) -> Id {
    match node {
        Node::Objective(id) => format!("o/{id}"),
        Node::Task(id) => format!("t/{id}"),
    }
}

/// Strongest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    /// Holds back the start.
    Required,
    /// A part of the objective on its left.
    #[cfg(test)]
    Branch,
    /// Informs only.
    Optional,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub from: Id,
    pub to: Id,
    pub kind: Kind,
    /// Corners, from the right edge of `from` to the left edge of `to`.
    pub path: Vec<Point<Pixels>>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    /// In reading order: column by column, from top to bottom.
    pub nodes: Vec<(Id, Point<Pixels>)>,
    pub links: Vec<Link>,
    pub size: Size<Pixels>,
}

/// Pack neighboring columns closer together before asking the reader to pan.
/// A narrow step still needs room for its title, padding and the bend in its connector.
#[derive(Clone, Copy)]
pub struct Spacing {
    scale: f32,
    pub width: Pixels,
    pub caption: Pixels,
}

impl Spacing {
    pub fn fit(original: Pixels, available: Pixels) -> Self {
        let stride = f32::from(NODE.width) + GUTTER;
        let scale = (f32::from(available) / f32::from(original).max(1.)).clamp(164. / stride, 1.);
        Self {
            scale,
            width: (original * scale).round(),
            caption: NODE.width.min(px((stride * scale - 32.).floor())),
        }
    }

    pub fn left(self, x: Pixels) -> Pixels {
        ((x + NODE.width / 2.) * self.scale - self.caption / 2.).round()
    }

    pub fn wire(self, link: &Link) -> Vec<Point<Pixels>> {
        let mut path = link.path.clone();
        if self.scale < 1. {
            let end = path.len().saturating_sub(1);
            // The boxes pack at a different rate from the bend lanes.
            let inset = (self.caption - NODE.width * self.scale) / 2.;
            for (i, p) in path.iter_mut().enumerate() {
                let adjustment = if i == 0 {
                    inset
                } else if i == end {
                    -inset
                } else {
                    px(0.)
                };
                p.x = (p.x * self.scale + adjustment).round();
            }
        }
        path
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Way {
    Up,
    Down,
    Left,
    Right,
}

impl Plan {
    pub fn at(&self, id: &str) -> Option<Point<Pixels>> {
        self.nodes.iter().find(|(n, _)| n == id).map(|(_, at)| *at)
    }

    /// The objective beside this one. Sideways, a line leads there if there is one.
    pub fn beside(&self, id: &str, way: Way) -> Option<&Id> {
        let from = self.at(id)?;
        let linked = |other: &Id| {
            self.links.iter().any(|l| match way {
                Way::Left => l.to == id && l.from == *other,
                Way::Right => l.from == id && l.to == *other,
                Way::Up | Way::Down => false,
            })
        };
        let ahead = self.nodes.iter().filter(|(_, at)| match way {
            Way::Up => at.y < from.y,
            Way::Down => at.y > from.y,
            Way::Left => at.x < from.x,
            Way::Right => at.x > from.x,
        });
        let cost = |(other, at): &&(Id, Point<Pixels>)| {
            let (dx, dy) = ((at.x - from.x).abs(), (at.y - from.y).abs());
            match way {
                // Within the column first.
                Way::Up | Way::Down => (dx > px(0.), dy + dx),
                Way::Left | Way::Right => (!linked(other), dx * 4. + dy),
            }
        };
        ahead
            .min_by(|a, b| {
                cost(a)
                    .partial_cmp(&cost(b))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(id, _)| id)
    }
}

/// Older overview layouts are still exercised with the original board fixtures.
#[cfg(test)]
fn relations(board: &Board, shown: &BTreeSet<Id>) -> BTreeMap<(Id, Id), Kind> {
    let mut out: BTreeMap<(Id, Id), Kind> = BTreeMap::new();
    for o in shown.iter().filter_map(|id| board.objectives.get(id)) {
        let mut add = |from: &Id, kind: Kind| {
            if shown.contains(from) && *from != o.id {
                let known = out.entry((from.clone(), o.id.clone())).or_insert(kind);
                *known = kind.min(*known);
            }
        };
        for d in &o.depends_on {
            let kind = if d.optional {
                Kind::Optional
            } else {
                Kind::Required
            };
            match &d.on {
                Node::Objective(id) => add(id, kind),
                // A task stands for the objective that it belongs to.
                Node::Task(id) => {
                    let plan = board.plans.get(id);
                    if let Some(id) = plan.and_then(|p| p.objective_id.as_ref()) {
                        add(id, kind);
                    }
                }
            }
        }
        if let Some(parent) = &o.parent {
            add(parent, Kind::Branch);
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Slot {
    Node(usize),
    /// A line from this node on its way through a column. Lines of one kind from one node share it.
    Lane(usize, Kind),
}

impl Slot {
    fn height(self) -> f32 {
        match self {
            Self::Node(_) => f32::from(NODE.height),
            Self::Lane(..) => LANE,
        }
    }
}

/// Only the visible objectives in creation order and the edges between them
/// affect placement. Heartbeats, claims and evidence change the workspace
/// sequence, often many times between edits to a dependency.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Topology {
    ids: Vec<Id>,
    links: Vec<(usize, usize, Kind)>,
}

impl Topology {
    /// A route through a single outcome. Keep the original task nodes even if two
    /// tasks belong to the same objective. A requirement from another objective
    /// is a link out to that step, never a copy of the other objective's roadmap.
    pub fn path(state: &State, goal: &Objective) -> Self {
        let board = &state.strategy;
        let end = Node::Objective(goal.id.clone());
        let mut steps = BTreeMap::<Node, Kind>::new();
        let mut edges = BTreeMap::<(Node, Node), Kind>::new();
        let kind = |optional| {
            if optional {
                Kind::Optional
            } else {
                Kind::Required
            }
        };
        let mut gates = BTreeMap::new();
        let mut ancestor = Some(goal);
        let mut seen = BTreeSet::new();
        while let Some(o) = ancestor.filter(|o| seen.insert(&o.id)) {
            for d in &o.depends_on {
                let k = kind(d.optional);
                gates
                    .entry(d.on.clone())
                    .and_modify(|prior: &mut Kind| *prior = (*prior).min(k))
                    .or_insert(k);
            }
            ancestor = o.parent.as_ref().and_then(|id| board.objectives.get(id));
        }
        for plan in board
            .plans
            .values()
            .filter(|p| p.objective_id.as_ref() == Some(&goal.id))
        {
            let step = Node::Task(plan.task_id.clone());
            steps.insert(step.clone(), kind(plan.optional));
            for d in &plan.depends_on {
                edges.insert((d.on.clone(), step.clone()), kind(d.optional));
            }
        }
        for child in board
            .objectives
            .values()
            .filter(|o| o.parent.as_ref() == Some(&goal.id))
        {
            if child.status == ObjectiveStatus::Abandoned {
                continue;
            }
            let branch = Node::Objective(child.id.clone());
            steps.insert(
                branch.clone(),
                kind(child.optional || child.status == ObjectiveStatus::Proposed),
            );
            for d in &child.depends_on {
                edges.insert((d.on.clone(), branch.clone()), kind(d.optional));
            }
        }

        // Every root waits on the objective's own prerequisites. Do not draw a
        // short cut to the finish if a later required step already leads there.
        let initial: BTreeSet<_> = steps
            .keys()
            .filter(|s| {
                !edges
                    .keys()
                    .any(|(from, to)| to == *s && steps.contains_key(from))
            })
            .cloned()
            .collect();
        for (gate, k) in gates {
            if initial.is_empty() {
                edges.insert((gate, end.clone()), k);
            } else {
                for root in &initial {
                    if *root != gate {
                        edges
                            .entry((gate.clone(), root.clone()))
                            .and_modify(|old| *old = (*old).min(k))
                            .or_insert(k);
                    }
                }
            }
        }
        let mut reaches = BTreeSet::new();
        for ((from, to), weight) in &edges {
            if steps.get(from) == Some(&Kind::Optional)
                || (*weight == Kind::Required && steps.get(to) == Some(&Kind::Required))
            {
                reaches.insert(from.clone());
            }
        }
        for (step, k) in &steps {
            if !reaches.contains(step) {
                edges.insert((step.clone(), end.clone()), *k);
            }
        }

        let mut nodes = BTreeSet::new();
        for (a, b) in edges.keys() {
            nodes.insert(a.clone());
            nodes.insert(b.clone());
        }
        nodes.remove(&end);
        let mut ordered: Vec<_> = nodes.into_iter().collect();
        ordered.sort_by_key(|node| match node {
            Node::Task(id) => (0, state.tasks.get(id).map_or(u64::MAX, |t| t.number as u64)),
            Node::Objective(id) => (
                1,
                board
                    .objectives
                    .get(id)
                    .map_or(u64::MAX, |o| o.number.into()),
            ),
        });
        ordered.push(end);
        let index: HashMap<_, _> = ordered
            .iter()
            .enumerate()
            .map(|(i, n)| (n, i + 1))
            .collect();
        let mut links = Vec::new();
        let mut has_parent = vec![false; ordered.len() + 1];
        for ((a, b), k) in edges {
            let (a, b) = (index[&a], index[&b]);
            if a == b {
                continue;
            }
            has_parent[b] = true;
            links.push((a, b, k));
        }
        for (i, node) in ordered.iter().enumerate() {
            if !has_parent[i + 1] {
                links.push((0, i + 1, *steps.get(node).unwrap_or(&Kind::Required)));
            }
        }
        let ids = std::iter::once(NOW.to_owned())
            .chain(ordered.iter().map(key))
            .collect();
        Self { ids, links }
    }

    #[cfg(test)]
    pub fn of(board: &Board, shown: &BTreeSet<Id>) -> Self {
        let mut ids: Vec<Id> = shown
            .iter()
            .filter(|id| board.objectives.contains_key(*id))
            .cloned()
            .collect();
        ids.sort_by_key(|id| board.objectives[id].number);
        let index: HashMap<&Id, usize> = ids.iter().enumerate().map(|(i, id)| (id, i)).collect();
        let relations = relations(board, shown);
        let links: Vec<(usize, usize, Kind)> = relations
            .iter()
            .map(|((from, to), kind)| (index[from], index[to], *kind))
            .collect();

        Self { ids, links }
    }

    pub fn layout(&self) -> Plan {
        let Self { ids, links } = self;
        let columns = columns(ids.len(), links);
        let mut top = 0.;
        let mut plan = Plan::default();
        let mut width = 0f32;
        let x = |column: usize| EDGE + column as f32 * (f32::from(NODE.width) + GUTTER);
        let mut place = |node: usize, column: usize, y: f32| {
            let at = point(px(x(column)), px(EDGE + y.round()));
            width = width.max(x(column) + f32::from(NODE.width));
            plan.nodes.push((ids[node].clone(), at));
        };

        let groups = groups(ids.len(), links);
        let mut paths = vec![];
        for group in groups.iter().filter(|g| g.len() > 1) {
            let own: Vec<_> = links
                .iter()
                .filter(|(from, ..)| group.contains(from))
                .copied()
                .collect();
            let stack = stack(group, &own, &columns);
            let y = settle(&stack, &own, &columns);
            let first = y.values().copied().fold(f32::MAX, f32::min);
            let mut bottom = top;
            for (column, slots) in stack.iter().enumerate() {
                for slot in slots {
                    let y = top + y[&(column, *slot)] - first;
                    bottom = f32::max(bottom, y + slot.height());
                    if let Slot::Node(node) = slot {
                        place(*node, column, y);
                    }
                }
            }
            let middle = |column: usize, slot: Slot| {
                EDGE + (top + y[&(column, slot)] - first).round() + slot.height() / 2.
            };
            paths.extend(route(&own, &columns, middle, x));
            top = bottom + GROUP;
        }
        let per_row = columns.iter().max().map_or(0, |last| last + 1).max(LONERS);
        let loners: Vec<usize> = groups
            .iter()
            .filter(|g| g.len() == 1)
            .map(|g| g[0])
            .collect();
        for (i, node) in loners.iter().enumerate() {
            let row = (i / per_row) as f32;
            place(
                *node,
                i % per_row,
                top + row * (f32::from(NODE.height) + GAP),
            );
        }
        if !loners.is_empty() {
            let rows = loners.len().div_ceil(per_row) as f32;
            top += rows * (f32::from(NODE.height) + GAP) - GAP + GROUP;
        }

        plan.links = paths
            .into_iter()
            .map(|((from, to, kind), path)| Link {
                from: ids[from].clone(),
                to: ids[to].clone(),
                kind,
                path,
            })
            .collect();
        plan.nodes
            .sort_by(|(_, a), (_, b)| (a.x, a.y).partial_cmp(&(b.x, b.y)).unwrap());
        if !plan.nodes.is_empty() {
            plan.size = size(px(width + EDGE), px(top - GROUP + 2. * EDGE));
        }
        plan
    }
}

/// One more than the furthest thing it follows. The rules refuse cycles; if there is one, it is simply not followed.
fn columns(count: usize, links: &[(usize, usize, Kind)]) -> Vec<usize> {
    let mut waits = vec![0; count];
    for (_, to, _) in links {
        waits[*to] += 1;
    }
    let mut column = vec![0; count];
    let mut free: Vec<usize> = (0..count).filter(|i| waits[*i] == 0).collect();
    while let Some(node) = free.pop() {
        for (_, to, _) in links.iter().filter(|(from, ..)| *from == node) {
            column[*to] = column[*to].max(column[node] + 1);
            waits[*to] -= 1;
            if waits[*to] == 0 {
                free.push(*to);
            }
        }
    }
    column
}

/// Objectives that hang together, in the order of their first member.
fn groups(count: usize, links: &[(usize, usize, Kind)]) -> Vec<Vec<usize>> {
    let mut root: Vec<usize> = (0..count).collect();
    for (from, to, _) in links {
        let (a, b) = (root[*from], root[*to]);
        for r in root.iter_mut().filter(|r| **r == a.max(b)) {
            *r = a.min(b);
        }
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (node, root) in root.into_iter().enumerate() {
        groups.entry(root).or_default().push(node);
    }
    groups.into_values().collect()
}

/// The slot that a link leaves `column` from.
fn leaves(link: (usize, usize, Kind), column: usize, columns: &[usize]) -> Slot {
    if columns[link.0] == column {
        Slot::Node(link.0)
    } else {
        Slot::Lane(link.0, link.2)
    }
}

/// The slot that a link arrives at in `column`.
fn arrives(link: (usize, usize, Kind), column: usize, columns: &[usize]) -> Slot {
    if columns[link.1] == column {
        Slot::Node(link.1)
    } else {
        Slot::Lane(link.0, link.2)
    }
}

/// The columns that a link crosses the gutter after.
fn hops(link: &(usize, usize, Kind), columns: &[usize]) -> std::ops::Range<usize> {
    columns[link.0]..columns[link.1]
}

/// What stands in each column, from top to bottom: near what it follows, so that few lines cross.
fn stack(group: &[usize], links: &[(usize, usize, Kind)], columns: &[usize]) -> Vec<Vec<Slot>> {
    let last = group.iter().map(|n| columns[*n]).max().unwrap_or(0);
    let mut stack: Vec<BTreeSet<Slot>> = vec![BTreeSet::new(); last + 1];
    for node in group {
        stack[columns[*node]].insert(Slot::Node(*node));
    }
    for link in links {
        for column in hops(link, columns).skip(1) {
            stack[column].insert(Slot::Lane(link.0, link.2));
        }
    }
    let mut stack: Vec<Vec<Slot>> = stack.into_iter().map(Vec::from_iter).collect();
    // ponytail: two sweeps of the barycenter heuristic. More of them, or swaps, if real boards look tangled.
    for sweep in 0..3 {
        let order: Vec<usize> = match sweep {
            1 => (0..last).rev().collect(),
            _ => (1..=last).collect(),
        };
        for column in order {
            let beside = if sweep == 1 { column + 1 } else { column - 1 };
            let rank: HashMap<Slot, usize> = stack[beside]
                .iter()
                .enumerate()
                .map(|(i, s)| (*s, i))
                .collect();
            let near = neighbors(links, columns, column, sweep == 1);
            let mean = |slot: &Slot| {
                let ranks = near.get(slot)?.iter().map(|s| rank[s] as f32);
                Some(ranks.clone().sum::<f32>() / ranks.count() as f32)
            };
            let mut keyed: Vec<(f32, Slot)> = stack[column]
                .iter()
                .enumerate()
                .map(|(i, slot)| (mean(slot).unwrap_or(i as f32), *slot))
                .collect();
            keyed.sort_by(|a, b| a.0.total_cmp(&b.0));
            stack[column] = keyed.into_iter().map(|(_, slot)| slot).collect();
        }
    }
    stack
}

/// For each slot in `column`, what it is linked to in the column before, or after.
fn neighbors(
    links: &[(usize, usize, Kind)],
    columns: &[usize],
    column: usize,
    after: bool,
) -> HashMap<Slot, BTreeSet<Slot>> {
    let mut near: HashMap<Slot, BTreeSet<Slot>> = HashMap::new();
    let Some(hop) = (if after {
        Some(column)
    } else {
        column.checked_sub(1)
    }) else {
        return near;
    };
    for link in links.iter().filter(|l| hops(l, columns).contains(&hop)) {
        let (from, to) = (
            leaves(*link, hop, columns),
            arrives(*link, hop + 1, columns),
        );
        let (own, other) = if after { (from, to) } else { (to, from) };
        near.entry(own).or_default().insert(other);
    }
    near
}

/// The top of every slot: as level with its neighbors as the order and the gaps allow.
fn settle(
    stack: &[Vec<Slot>],
    links: &[(usize, usize, Kind)],
    columns: &[usize],
) -> HashMap<(usize, Slot), f32> {
    let mut y = HashMap::new();
    let gap = |a: Slot, b: Slot| match (a, b) {
        (Slot::Lane(..), Slot::Lane(..)) => 0.,
        _ => GAP,
    };
    for (column, slots) in stack.iter().enumerate() {
        let mut top = 0.;
        for (i, slot) in slots.iter().enumerate() {
            y.insert((column, *slot), top);
            top += slot.height() + slots.get(i + 1).map_or(0., |next| gap(*slot, *next));
        }
    }
    let last = stack.len() - 1;
    let passes = (1..=last)
        .map(|c| (c, false))
        .chain((0..last).rev().map(|c| (c, true)));
    let passes: Vec<_> = passes.collect();
    for (column, after) in passes.iter().chain(&passes).copied() {
        let near = neighbors(links, columns, column, after);
        let beside = if after { column + 1 } else { column - 1 };
        // Least squares under a fixed order: take the offsets out, then pool whatever is out of order.
        let mut pools: Vec<(f32, usize)> = vec![];
        let mut offsets = vec![];
        let mut offset = 0.;
        let slots = &stack[column];
        for (i, slot) in slots.iter().enumerate() {
            let wish = near.get(slot).map_or(y[&(column, *slot)], |near| {
                let middles = near.iter().map(|s| y[&(beside, *s)] + s.height() / 2.);
                middles.sum::<f32>() / near.len() as f32 - slot.height() / 2.
            });
            offsets.push(offset);
            let mut pool = (wish - offset, 1);
            while let Some((mean, n)) = pools.pop_if(|(mean, _)| *mean > pool.0) {
                let total = n + pool.1;
                pool = (
                    (mean * n as f32 + pool.0 * pool.1 as f32) / total as f32,
                    total,
                );
            }
            pools.push(pool);
            offset += slot.height() + slots.get(i + 1).map_or(0., |next| gap(*slot, *next));
        }
        let tops = pools
            .iter()
            .flat_map(|(mean, n)| std::iter::repeat_n(*mean, *n));
        for ((slot, offset), top) in slots.iter().zip(offsets).zip(tops) {
            y.insert((column, *slot), top + offset);
        }
    }
    y
}

type Route = ((usize, usize, Kind), Vec<Point<Pixels>>);

/// Runs level through columns and turns in the gutters, where every line that turns has its own track.
fn route(
    links: &[(usize, usize, Kind)],
    columns: &[usize],
    middle: impl Fn(usize, Slot) -> f32,
    x: impl Fn(usize) -> f32,
) -> Vec<Route> {
    let mut tracks: BTreeMap<usize, BTreeSet<(i32, Slot)>> = BTreeMap::new();
    let turns = |link, column| {
        let from = leaves(link, column, columns);
        let (a, b) = (
            middle(column, from),
            middle(column + 1, arrives(link, column + 1, columns)),
        );
        (from, a, b)
    };
    for link in links {
        for column in hops(link, columns) {
            let (from, a, b) = turns(*link, column);
            if a != b {
                tracks.entry(column).or_default().insert((a as i32, from));
            }
        }
    }
    let path = |link: &(usize, usize, Kind)| {
        let mut path = vec![];
        for column in hops(link, columns) {
            let (from, a, b) = turns(*link, column);
            let left = x(column) + f32::from(NODE.width);
            if path.is_empty() {
                path.push(point(px(left), px(a)));
            }
            if a != b {
                let tracks = &tracks[&column];
                let track = tracks.iter().position(|(_, s)| *s == from).unwrap_or(0) + 1;
                let turn = GUTTER * track as f32 / (tracks.len() + 1) as f32;
                let turn = (left + turn).round();
                path.extend([point(px(turn), px(a)), point(px(turn), px(b))]);
            }
            if column + 1 == columns[link.1] {
                path.push(point(px(x(column + 1)), px(b)));
            }
        }
        path
    };
    links.iter().map(|link| (*link, path(link))).collect()
}

/// The first `progress` (`0..=1`) of a line, with soft corners. `None` if there is nothing to draw.
pub fn trace(
    corners: &[Point<Pixels>],
    origin: Point<Pixels>,
    kind: Kind,
    progress: f32,
) -> Option<Path> {
    let points = cut(&soften(corners), progress);
    let (first, rest) = points.split_first().filter(|(_, rest)| !rest.is_empty())?;
    let path = PathBuilder::stroke(px(1.));
    let mut path = match kind {
        Kind::Required => path,
        Kind::Optional => path.dash_array(&[px(5.), px(4.)]),
        #[cfg(test)]
        Kind::Branch => path.dash_array(&[px(1.5), px(3.)]),
    };
    path.move_to(origin + *first);
    for point in rest {
        path.line_to(origin + *point);
    }
    path.build().ok()
}

/// The points up to a part of the length.
fn cut(points: &[Point<Pixels>], progress: f32) -> Vec<Point<Pixels>> {
    let length = |a: Point<Pixels>, b: Point<Pixels>| {
        f32::from((b.x - a.x).abs()).hypot(f32::from((b.y - a.y).abs()))
    };
    let total: f32 = points.windows(2).map(|p| length(p[0], p[1])).sum();
    let mut left = total * progress.clamp(0., 1.);
    let mut out: Vec<_> = points.first().copied().into_iter().collect();
    for pair in points.windows(2) {
        if left <= 0. {
            break;
        }
        let step = length(pair[0], pair[1]);
        let part = if step > left { left / step } else { 1. };
        out.push(pair[0] + (pair[1] - pair[0]) * part);
        left -= step;
    }
    out
}

/// Replaces each corner with a few short steps along a curve.
fn soften(corners: &[Point<Pixels>]) -> Vec<Point<Pixels>> {
    let mut out: Vec<Point<Pixels>> = corners.first().copied().into_iter().collect();
    for three in corners.windows(3) {
        let [before, corner, after] = [three[0], three[1], three[2]];
        let toward = |other: Point<Pixels>| {
            let d = other - corner;
            let length = f32::from(d.x.abs() + d.y.abs());
            corner + d * (BEND.min(length / 2.) / length.max(1.))
        };
        let (a, b) = (toward(before), toward(after));
        out.extend([0., 0.25, 0.5, 0.75, 1.].map(|t: f32| {
            let u = 1. - t;
            a * (u * u) + corner * (2. * u * t) + b * (t * t)
        }));
    }
    out.extend(corners.last().filter(|_| corners.len() > 1));
    out
}

#[cfg(test)]
mod tests {
    use gpui::Bounds;
    use war_core::{
        Actor, ActorKind,
        strategy::{Dependency, Objective, ObjectiveStatus},
    };

    use super::*;

    fn layout(board: &Board, shown: &BTreeSet<Id>) -> Plan {
        Topology::of(board, shown).layout()
    }

    #[test]
    fn update_geometry_only_for_changes_that_affect_it() {
        let (mut board, shown) = board(&[(1, None, &[]), (2, None, &[1])]);
        let original = Topology::of(&board, &shown);
        let row = board.objectives.get_mut("o002").unwrap();
        row.title = "A new name".into();
        row.updated_at += 1;
        assert_eq!(Topology::of(&board, &shown), original);
        board.objectives.get_mut("o002").unwrap().depends_on[0].optional = true;
        assert_ne!(Topology::of(&board, &shown), original);
        board.objectives.get_mut("o002").unwrap().depends_on.clear();
        assert!(Topology::of(&board, &shown).layout().links.is_empty());
    }

    /// `(number, parent, depends on)`
    fn board(objectives: &[(u32, Option<u32>, &[u32])]) -> (Board, BTreeSet<Id>) {
        let id = |n: u32| format!("o{n:03}");
        let mut board = Board::default();
        for (number, parent, depends_on) in objectives {
            let objective = Objective {
                id: id(*number),
                number: *number,
                title: String::new(),
                outcome: String::new(),
                criteria: vec![],
                project_id: None,
                parent: parent.map(id),
                optional: false,
                responsible: vec![],
                depends_on: depends_on
                    .iter()
                    .map(|n| Dependency {
                        on: Node::Objective(id(*n)),
                        optional: false,
                    })
                    .collect(),
                blockers: vec![],
                status: ObjectiveStatus::Active,
                created_by: Actor {
                    member_id: "m".into(),
                    identity_id: "i".into(),
                    kind: ActorKind::Human,
                },
                created_at: 0,
                updated_at: 0,
                closed: None,
            };
            board.objectives.insert(id(*number), objective);
        }
        let shown = board.objectives.keys().cloned().collect();
        (board, shown)
    }

    fn check(plan: &Plan) {
        let boxes: Vec<_> = plan
            .nodes
            .iter()
            .map(|(id, at)| (id, Bounds::new(*at, NODE)))
            .collect();
        let whole = Bounds::new(Point::default(), plan.size);
        for (i, (id, a)) in boxes.iter().enumerate() {
            assert!(
                a.is_contained_within(&whole),
                "{id} is outside: {a:?} of {whole:?}"
            );
            for (other, b) in &boxes[i + 1..] {
                assert!(!a.intersects(b), "{id} covers {other}");
            }
        }
        for link in &plan.links {
            let (from, to) = (plan.at(&link.from).unwrap(), plan.at(&link.to).unwrap());
            assert!(from.x < to.x, "{link:?} runs backwards");
            assert_eq!(link.path[0], from + point(NODE.width, NODE.height / 2.));
            assert_eq!(
                *link.path.last().unwrap(),
                to + point(px(0.), NODE.height / 2.)
            );
            for pair in link.path.windows(2) {
                assert!(
                    pair[0].x == pair[1].x || pair[0].y == pair[1].y,
                    "{link:?} is slanted"
                );
                let run = Bounds::from_corners(
                    point(pair[0].x.min(pair[1].x), pair[0].y.min(pair[1].y)),
                    point(pair[0].x.max(pair[1].x), pair[0].y.max(pair[1].y)),
                );
                for (id, node) in &boxes {
                    let inside = run.left() < node.right()
                        && run.right() > node.left()
                        && run.top() < node.bottom()
                        && run.bottom() > node.top();
                    assert!(!inside, "{link:?} runs through {id}");
                }
            }
        }
    }

    #[test]
    fn lines_run_forward_around_everything_else() {
        let (board, shown) = board(&[
            (1, None, &[]),
            (2, None, &[1]),
            (3, None, &[1]),
            (4, None, &[2, 3]),
            // Past two columns.
            (5, None, &[4, 1]),
            (6, Some(5), &[]),
            (7, Some(5), &[2]),
            // A second group, and two on their own.
            (8, None, &[]),
            (9, None, &[8]),
            (10, None, &[]),
            (11, None, &[]),
        ]);
        let plan = layout(&board, &shown);
        assert_eq!((plan.nodes.len(), plan.links.len()), (11, 10));
        check(&plan);
        // A chain is a straight line.
        assert_eq!(plan.at("o008").unwrap().y, plan.at("o009").unwrap().y);
        let kinds = plan.links.iter().filter(|l| l.kind == Kind::Branch).count();
        assert_eq!(kinds, 2);

        assert_eq!(plan.beside("o008", Way::Right).unwrap(), "o009");
        assert_eq!(plan.beside("o009", Way::Left).unwrap(), "o008");
        assert_eq!(plan.beside("o004", Way::Right).unwrap(), "o005");
        assert_eq!(plan.beside("o001", Way::Left), None);
        let below = plan
            .beside("o002", Way::Down)
            .or(plan.beside("o002", Way::Up));
        assert_eq!(below.unwrap(), "o003");
    }

    #[test]
    fn a_full_board_and_a_broken_one_still_have_a_layout() {
        let spec: Vec<(u32, Option<u32>, Vec<u32>)> = (1..=200u32)
            .map(|n| {
                let on = [n / 2, n / 3, n.saturating_sub(17)];
                let on: BTreeSet<u32> = on.into_iter().filter(|d| *d > 0 && *d < n).collect();
                (n, None, on.into_iter().collect())
            })
            .collect();
        let spec: Vec<_> = spec
            .iter()
            .map(|(n, p, on)| (*n, *p, on.as_slice()))
            .collect();
        let (full, shown) = board(&spec);
        let begun = std::time::Instant::now();
        let topology = Topology::of(&full, &shown);
        let matched = begun.elapsed();
        let plan = topology.layout();
        let laid_out = begun.elapsed();
        eprintln!(
            "200 nodes, {} links: compare {matched:?}, full layout {laid_out:?}",
            plan.links.len()
        );
        check(&plan);
        assert!(laid_out.as_secs() < 5);

        // The rules refuse this. It must not hang or lose anything.
        let (cycle, shown) = board(&[(1, None, &[2]), (2, None, &[1])]);
        assert_eq!(layout(&cycle, &shown).nodes.len(), 2);
        assert_eq!(layout(&Board::default(), &BTreeSet::new()), Plan::default());
        // What is filtered out leaves no line behind.
        let (some, _) = board(&[(1, None, &[]), (2, None, &[1])]);
        assert!(
            layout(&some, &BTreeSet::from(["o002".into()]))
                .links
                .is_empty()
        );
    }

    #[test]
    fn a_line_grows_from_its_start() {
        let corners =
            [(0., 0.), (20., 0.), (20., 30.), (60., 30.)].map(|(x, y)| point(px(x), px(y)));
        let soft = soften(&corners);
        assert_eq!((soft[0], *soft.last().unwrap()), (corners[0], corners[3]));
        assert!(trace(&corners, Point::default(), Kind::Required, 0.).is_none());
        assert!(trace(&corners, Point::default(), Kind::Branch, 0.5).is_some());
        let end = |progress| *cut(&corners, progress).last().unwrap();
        assert_eq!(end(1.), corners[3]);
        assert_eq!(end(0.5), point(px(20.), px(25.)));
        assert_eq!(end(0.), corners[0]);
    }
}
