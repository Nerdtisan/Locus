// SPDX-License-Identifier: AGPL-3.0-or-later
//! Where each docked pane was (#854): closing a pane and opening it again, or
//! dragging it to another side, keeps its side, its neighbours and its size.
//!
//! egui_dock reports none of this, so it is read from the tree: each pane's
//! place is noted while it is docked, and the note outlives it.

use crate::layout::Tab;
use egui_dock::{DockState, Node, NodeIndex, Split, SurfaceIndex, TabIndex, TabPath, Tree};
use serde::{Deserialize, Serialize};

/// The least a pane is given back, in points.
const LEAST: f32 = 120.0;
/// The most of the space it splits that a pane takes back.
const MOST: f32 = 0.6;

/// Which half of a split, or where of the sketch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    Left,
    Right,
    Above,
    Below,
}

impl Side {
    fn is_across(self) -> bool {
        matches!(self, Side::Left | Side::Right)
    }
}

/// A pane's place in the dock.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Place {
    pub tab: Tab,
    /// The panes tabbed with it, and where among them it was.
    stacked: Vec<Tab>,
    index: usize,
    /// The panes on the other half of its split, and which half was its own.
    beside: Vec<Tab>,
    side: Side,
    /// Where it lay of the sketch.
    of_canvas: Option<Side>,
    /// Width and height, in points.
    pub size: [f32; 2],
}

fn main(dock: &DockState<Tab>) -> &Tree<Tab> {
    dock.main_surface()
}

fn find(dock: &DockState<Tab>, tab: Tab) -> Option<TabPath> {
    dock.find_tab(&tab)
        .filter(|at| at.surface == SurfaceIndex::main())
}

/// Every pane under `node`.
fn under(tree: &Tree<Tab>, node: NodeIndex, out: &mut Vec<Tab>) {
    if node.0 >= tree.len() {
        return;
    }
    match &tree[node] {
        Node::Leaf(leaf) => out.extend(leaf.tabs()),
        Node::Horizontal(_) | Node::Vertical(_) => {
            under(tree, node.left(), out);
            under(tree, node.right(), out);
        }
        Node::Empty => {}
    }
}

fn parent(node: NodeIndex) -> Option<NodeIndex> {
    (node.0 > 0).then(|| NodeIndex((node.0 - 1) / 2))
}

/// Which half of its parent `node` is, and the other half.
fn half(tree: &Tree<Tab>, node: NodeIndex) -> Option<(Side, NodeIndex)> {
    let p = parent(node)?;
    let first = node == p.left();
    let side = match (&tree[p], first) {
        (Node::Horizontal(_), true) => Side::Left,
        (Node::Horizontal(_), false) => Side::Right,
        (_, true) => Side::Above,
        (_, false) => Side::Below,
    };
    Some((side, if first { p.right() } else { p.left() }))
}

/// Where `tab` lies of the sketch: the split that parts them.
pub fn of_canvas(dock: &DockState<Tab>, tab: Tab) -> Option<Side> {
    let tree = main(dock);
    let mut node = find(dock, tab)?.node;
    while let Some((side, other)) = half(tree, node) {
        let mut tabs = Vec::new();
        under(tree, other, &mut tabs);
        if tabs.contains(&Tab::Canvas) {
            return Some(side);
        }
        node = parent(node)?;
    }
    None
}

/// `tab`'s place now; none while it isn't docked or hasn't been drawn.
fn place(dock: &DockState<Tab>, tab: Tab) -> Option<Place> {
    let at = find(dock, tab)?;
    let tree = main(dock);
    let leaf = tree.leaf(at.node).ok()?;
    let size = [leaf.rect.width(), leaf.rect.height()];
    if !size.iter().all(|v| v.is_finite() && *v > 1.0) {
        return None;
    }
    let (side, other) = half(tree, at.node)?;
    let mut beside = Vec::new();
    under(tree, other, &mut beside);
    Some(Place {
        tab,
        stacked: leaf.tabs().iter().copied().filter(|t| *t != tab).collect(),
        index: at.tab.0,
        beside,
        side,
        of_canvas: of_canvas(dock, tab),
        size,
    })
}

/// The arrangement without its sizes: which panes are stacked where, and how
/// the splits lie.
pub fn shape(dock: &DockState<Tab>) -> Vec<(u8, Vec<Tab>)> {
    main(dock)
        .iter()
        .map(|node| match node {
            Node::Leaf(leaf) => (1, leaf.tabs().to_vec()),
            Node::Horizontal(_) => (2, Vec::new()),
            Node::Vertical(_) => (3, Vec::new()),
            Node::Empty => (0, Vec::new()),
        })
        .collect()
}

/// Note the place of every docked pane. Call once the dock has been laid out.
pub fn note(dock: &DockState<Tab>, places: &mut Vec<Place>) {
    for tab in Tab::PANES {
        let Some(now) = place(dock, tab) else {
            continue;
        };
        places.retain(|p| p.tab != tab);
        places.push(now);
    }
}

/// The share of `total` points that gives `want` of them.
fn share(want: f32, total: f32) -> f32 {
    let most = total * MOST;
    want.clamp(LEAST.min(most), most) / total
}

/// Set the split under `node` so the half on `side` has `want` points.
fn split_off(dock: &mut DockState<Tab>, node: NodeIndex, side: Side, want: f32, tab: Tab) {
    let total = main(dock)[node].rect().map_or(f32::NAN, |r| {
        if side.is_across() {
            r.width()
        } else {
            r.height()
        }
    });
    let part = if total.is_finite() && total > 1.0 {
        share(want, total)
    } else {
        0.25
    };
    let (split, fraction) = match side {
        Side::Left => (Split::Left, part),
        Side::Above => (Split::Above, part),
        Side::Right => (Split::Right, 1.0 - part),
        Side::Below => (Split::Below, 1.0 - part),
    };
    dock.main_surface_mut()
        .split(node, split, fraction, Node::leaf_with(vec![tab]));
}

/// Put `tab` back where `was` says. False when that place has gone.
pub fn restore(dock: &mut DockState<Tab>, was: &Place) -> bool {
    let tab = was.tab;
    // Back among the panes it was tabbed with.
    let mate = was.stacked.iter().find(|t| find(dock, **t).is_some());
    if let Some(&mate) = mate
        && let Some(at) = find(dock, mate)
    {
        if of_canvas(dock, mate) != was.of_canvas {
            return false;
        }
        if let Ok(leaf) = dock.main_surface_mut().leaf_mut(at.node) {
            let at = was.index.min(leaf.tabs().len());
            leaf.insert_tab(TabIndex(at), tab);
            return true;
        }
    }
    // Beside what it was beside, wherever in the tree that now is.
    let mut nodes = was
        .beside
        .iter()
        .filter_map(|t| find(dock, *t))
        .map(|p| p.node);
    let Some(first) = nodes.next() else {
        return false;
    };
    let node = nodes.fold(first, common);
    let want = was.size[usize::from(!was.side.is_across())];
    let before = dock.clone();
    split_off(dock, node, was.side, want, tab);
    // Its neighbours have moved to another side: that place has gone.
    if of_canvas(dock, tab) != was.of_canvas {
        *dock = before;
        return false;
    }
    true
}

/// The nearest node holding both.
fn common(mut a: NodeIndex, mut b: NodeIndex) -> NodeIndex {
    while a != b {
        // The larger index is never the nearer the root.
        if a.0 > b.0 {
            a = parent(a).unwrap_or(a);
        } else {
            b = parent(b).unwrap_or(b);
        }
    }
    a
}

/// A pane put back or just dragged, and the size it is to have once the dock
/// has been laid out with it: until then the space it splits isn't known.
#[derive(Clone, Copy, Debug)]
pub struct Resize {
    tab: Tab,
    size: [f32; 2],
    /// After a drag only the width is the pane's own to keep.
    width_only: bool,
}

impl Resize {
    /// A pane put back where `was` says.
    pub fn restored(was: &Place) -> Self {
        Self {
            tab: was.tab,
            size: was.size,
            width_only: false,
        }
    }

    /// A pane dragged from where `was` says.
    pub fn dragged(was: &Place) -> Self {
        Self {
            width_only: true,
            ..Self::restored(was)
        }
    }

    /// Set the split the pane is half of. A pane among others in a stack
    /// takes their size.
    pub fn apply(self, dock: &mut DockState<Tab>) {
        let Some(at) = find(dock, self.tab) else {
            return;
        };
        if main(dock)
            .leaf(at.node)
            .map_or(true, |l| l.tabs().len() != 1)
        {
            return;
        }
        let (Some((side, _)), Some(p)) = (half(main(dock), at.node), parent(at.node)) else {
            return;
        };
        if self.width_only && !side.is_across() {
            return;
        }
        let want = self.size[usize::from(!side.is_across())];
        let (Node::Horizontal(split) | Node::Vertical(split)) = &mut dock.main_surface_mut()[p]
        else {
            return;
        };
        let total = if side.is_across() {
            split.rect.width()
        } else {
            split.rect.height()
        };
        if !(total.is_finite() && total > 1.0) {
            return;
        }
        let part = share(want, total);
        split.fraction = if matches!(side, Side::Left | Side::Above) {
            part
        } else {
            1.0 - part
        };
    }
}
