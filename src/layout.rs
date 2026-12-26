//! Tiling layout: an n-ary tree of rows and columns with weighted children.

use eframe::egui::{Pos2, Rect, Vec2, pos2, vec2};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub type PaneId = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Row,
    Column,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Up,
    Down,
}

impl Side {
    fn dir(self) -> Dir {
        match self {
            Side::Left | Side::Right => Dir::Row,
            Side::Up | Side::Down => Dir::Column,
        }
    }

    fn before(self) -> bool {
        matches!(self, Side::Left | Side::Up)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Leaf(PaneId),
    Split { dir: Dir, children: Vec<(f32, Node)> },
}

/// A draggable divider between child `index` and `index + 1` of the split at `path`.
#[derive(Clone, Debug)]
pub struct Handle {
    pub path: Vec<usize>,
    pub index: usize,
    pub dir: Dir,
    pub rect: Rect,
    /// Pixels shared by all children of the split.
    pub extent: f32,
}

pub const PRESETS: [&str; 4] = ["grid", "columns", "rows", "main-left"];

impl Node {
    pub fn split(dir: Dir, nodes: impl IntoIterator<Item = Node>) -> Node {
        let mut children: Vec<_> = nodes.into_iter().map(|n| (1.0, n)).collect();
        if children.len() == 1 {
            return children.remove(0).1;
        }
        Node::Split { dir, children }
    }

    pub fn panes(&self) -> Vec<PaneId> {
        match self {
            Node::Leaf(id) => vec![*id],
            Node::Split { children, .. } => children.iter().flat_map(|(_, c)| c.panes()).collect(),
        }
    }

    pub fn preset(name: &str, panes: &[PaneId]) -> Option<Node> {
        if panes.is_empty() {
            return None;
        }
        let leaves = |ids: &[PaneId]| ids.iter().map(|id| Node::Leaf(*id)).collect::<Vec<_>>();
        Some(match name {
            "columns" => Node::split(Dir::Row, leaves(panes)),
            "rows" => Node::split(Dir::Column, leaves(panes)),
            "main-left" if panes.len() > 1 => Node::Split {
                dir: Dir::Row,
                children: vec![
                    (1.4, Node::Leaf(panes[0])),
                    (1.0, Node::split(Dir::Column, leaves(&panes[1..]))),
                ],
            },
            "grid" | "main-left" => {
                let cols = (panes.len() as f32).sqrt().ceil() as usize;
                Node::split(
                    Dir::Column,
                    panes.chunks(cols).map(|row| Node::split(Dir::Row, leaves(row))),
                )
            }
            _ => return None,
        })
    }

    /// Remove a pane, collapsing splits left with a single child.
    pub fn remove(self, id: PaneId) -> Option<Node> {
        match self {
            Node::Leaf(leaf) => (leaf != id).then_some(Node::Leaf(leaf)),
            Node::Split { dir, children } => {
                let mut children: Vec<_> = children
                    .into_iter()
                    .filter_map(|(w, c)| c.remove(id).map(|c| (w, c)))
                    .collect();
                match children.len() {
                    0 => None,
                    1 => Some(children.remove(0).1),
                    _ => Some(Node::Split { dir, children }.flattened()),
                }
            }
        }
    }

    /// Insert `id` next to `target`. Returns false if `target` is not in the tree.
    pub fn insert(&mut self, target: PaneId, id: PaneId, side: Side) -> bool {
        match self {
            Node::Leaf(leaf) if *leaf == target => {
                let old = Node::Leaf(target);
                let new = Node::Leaf(id);
                let pair = if side.before() { [new, old] } else { [old, new] };
                *self = Node::split(side.dir(), pair);
                true
            }
            Node::Leaf(_) => false,
            Node::Split { dir, children } => {
                if *dir == side.dir()
                    && let Some(i) = children.iter().position(|(_, c)| *c == Node::Leaf(target))
                {
                    // Sharing the target's space keeps every other pane where it is.
                    let weight = children[i].0 / 2.0;
                    children[i].0 = weight;
                    let at = if side.before() { i } else { i + 1 };
                    children.insert(at, (weight, Node::Leaf(id)));
                    return true;
                }
                children.iter_mut().any(|(_, c)| c.insert(target, id, side))
            }
        }
    }

    pub fn swap(&mut self, a: PaneId, b: PaneId) {
        match self {
            Node::Leaf(id) if *id == a => *id = b,
            Node::Leaf(id) if *id == b => *id = a,
            Node::Leaf(_) => {}
            Node::Split { children, .. } => children.iter_mut().for_each(|(_, c)| c.swap(a, b)),
        }
    }

    pub fn equalize(&mut self) {
        if let Node::Split { children, .. } = self {
            for (w, c) in children {
                *w = 1.0;
                c.equalize();
            }
        }
    }

    /// Merge nested splits that run in the same direction.
    fn flattened(self) -> Node {
        let Node::Split { dir, children } = self else { return self };
        let mut out = Vec::new();
        for (w, c) in children {
            match c {
                Node::Split { dir: d, children: inner } if d == dir => {
                    let sum: f32 = inner.iter().map(|(w, _)| w).sum();
                    out.extend(inner.into_iter().map(|(iw, n)| (w * iw / sum, n)));
                }
                c => out.push((w, c)),
            }
        }
        Node::Split { dir, children: out }
    }

    pub fn arrange(&self, rect: Rect, gap: f32) -> (Vec<(PaneId, Rect)>, Vec<Handle>) {
        let mut panes = Vec::new();
        let mut handles = Vec::new();
        self.arrange_into(rect, gap, &mut Vec::new(), &mut panes, &mut handles);
        (panes, handles)
    }

    fn arrange_into(
        &self,
        rect: Rect,
        gap: f32,
        path: &mut Vec<usize>,
        panes: &mut Vec<(PaneId, Rect)>,
        handles: &mut Vec<Handle>,
    ) {
        let (dir, children) = match self {
            Node::Leaf(id) => return panes.push((*id, rect)),
            Node::Split { dir, children } => (*dir, children),
        };
        let length = if dir == Dir::Row { rect.width() } else { rect.height() };
        let extent = (length - gap * (children.len() - 1) as f32).max(1.0);
        let sum: f32 = children.iter().map(|(w, _)| w).sum();
        let slice = |from: f32, to: f32| match dir {
            Dir::Row => Rect::from_min_max(
                pos2(rect.min.x + from, rect.min.y),
                pos2(rect.min.x + to, rect.max.y),
            ),
            Dir::Column => Rect::from_min_max(
                pos2(rect.min.x, rect.min.y + from),
                pos2(rect.max.x, rect.min.y + to),
            ),
        };
        let mut at = 0.0;
        for (i, (w, child)) in children.iter().enumerate() {
            let size = extent * w / sum;
            path.push(i);
            child.arrange_into(slice(at, at + size), gap, path, panes, handles);
            path.pop();
            at += size;
            if i + 1 < children.len() {
                handles.push(Handle {
                    path: path.clone(),
                    index: i,
                    dir,
                    rect: slice(at, at + gap),
                    extent,
                });
                at += gap;
            }
        }
    }

    fn children_at(&mut self, path: &[usize]) -> Option<&mut Vec<(f32, Node)>> {
        let Node::Split { children, .. } = self else { return None };
        match path.split_first() {
            None => Some(children),
            Some((i, rest)) => children.get_mut(*i)?.1.children_at(rest),
        }
    }

    /// Put the divider's centre at `pointer`, given the current rects of its two neighbours.
    pub fn drag_handle(&mut self, handle: &Handle, pointer: Pos2) {
        let along = |v: Vec2| if handle.dir == Dir::Row { v.x } else { v.y };
        let delta = along(pointer - handle.rect.center());
        let Some(children) = self.children_at(&handle.path) else { return };
        if handle.index + 1 >= children.len() {
            return;
        }
        let sum: f32 = children.iter().map(|(w, _)| w).sum();
        let per_px = sum / handle.extent;
        let (a, b) = (children[handle.index].0, children[handle.index + 1].0);
        let min = (90.0 * per_px).min((a + b) / 2.0);
        let new_a = (a + delta * per_px).clamp(min, a + b - min);
        children[handle.index].0 = new_a;
        children[handle.index + 1].0 = a + b - new_a;
    }

    pub fn equalize_at(&mut self, path: &[usize]) {
        if let Some(children) = self.children_at(path) {
            children.iter_mut().for_each(|(w, _)| *w = 1.0);
        }
    }

    pub fn to_json(&self) -> Value {
        match self {
            Node::Leaf(id) => json!(id),
            Node::Split { dir, children } => {
                let sum: f32 = children.iter().map(|(w, _)| w).sum();
                let sizes: Vec<f64> = children
                    .iter()
                    .map(|(w, _)| (f64::from(w / sum) * 1000.0).round() / 1000.0)
                    .collect();
                json!({
                    "dir": if *dir == Dir::Row { "row" } else { "column" },
                    "sizes": sizes,
                    "children": children.iter().map(|(_, c)| c.to_json()).collect::<Vec<_>>(),
                })
            }
        }
    }

    /// Parse and validate a layout that must contain each of `panes` exactly once.
    pub fn from_json(value: &Value, panes: &[PaneId]) -> Result<Node, String> {
        let node = Self::parse(value, 0)?;
        let found = node.panes();
        let unique: BTreeSet<_> = found.iter().copied().collect();
        if unique.len() != found.len() {
            return Err("a pane appears more than once in the layout".into());
        }
        let expected: BTreeSet<_> = panes.iter().copied().collect();
        if unique != expected {
            return Err(format!(
                "layout must contain every open pane exactly once; open panes: {expected:?}, given: {unique:?}"
            ));
        }
        Ok(node)
    }

    fn parse(value: &Value, depth: usize) -> Result<Node, String> {
        if depth > 32 {
            return Err("layout is nested too deeply".into());
        }
        if let Some(id) = value.as_u64() {
            return Ok(Node::Leaf(id));
        }
        let dir = match value["dir"].as_str() {
            Some("row") => Dir::Row,
            Some("column") => Dir::Column,
            _ => return Err("each layout node is a pane id or {dir: row|column, children, sizes?}".into()),
        };
        let children = value["children"].as_array().ok_or("children must be an array")?;
        if children.is_empty() {
            return Err("children must not be empty".into());
        }
        let sizes: Vec<f32> = match value.get("sizes") {
            None | Some(Value::Null) => vec![1.0; children.len()],
            Some(sizes) => sizes
                .as_array()
                .ok_or("sizes must be an array")?
                .iter()
                .map(|s| s.as_f64().unwrap_or(0.0) as f32)
                .collect(),
        };
        if sizes.len() != children.len() || sizes.iter().any(|s| !s.is_finite() || *s <= 0.0) {
            return Err("sizes needs one positive number per child".into());
        }
        let sum: f32 = sizes.iter().sum();
        let mut parsed = Vec::new();
        for (size, child) in sizes.iter().zip(children) {
            parsed.push(((size / sum).max(0.02), Self::parse(child, depth + 1)?));
        }
        if parsed.len() == 1 {
            return Ok(parsed.remove(0).1);
        }
        Ok(Node::Split { dir, children: parsed }.flattened())
    }
}

/// The nearest pane in a direction, judged by rect centres.
pub fn neighbor(rects: &[(PaneId, Rect)], from: PaneId, side: Side) -> Option<PaneId> {
    let origin = rects.iter().find(|(id, _)| *id == from)?.1;
    rects
        .iter()
        .filter(|(id, r)| {
            *id != from
                && match side {
                    Side::Left => r.max.x <= origin.min.x + 1.0,
                    Side::Right => r.min.x >= origin.max.x - 1.0,
                    Side::Up => r.max.y <= origin.min.y + 1.0,
                    Side::Down => r.min.y >= origin.max.y - 1.0,
                }
        })
        .min_by(|a, b| {
            let cost = |r: Rect| {
                let d = r.center() - origin.center();
                let d = if side.dir() == Dir::Row { vec2(d.x, d.y * 2.0) } else { vec2(d.x * 2.0, d.y) };
                d.length()
            };
            cost(a.1).total_cmp(&cost(b.1))
        })
        .map(|(id, _)| *id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area() -> Rect {
        Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 600.0))
    }

    #[test]
    fn insert_remove_roundtrip() {
        let mut n = Node::Leaf(1);
        assert!(n.insert(1, 2, Side::Right));
        assert!(n.insert(2, 3, Side::Down));
        assert!(!n.insert(99, 4, Side::Down));
        assert_eq!(n.panes(), vec![1, 2, 3]);
        let n = n.remove(3).unwrap().remove(1).unwrap();
        assert_eq!(n, Node::Leaf(2));
        assert_eq!(n.remove(2), None);
    }

    #[test]
    fn drag_moves_the_divider_under_the_pointer_and_clamps() {
        let mut n = Node::preset("columns", &[1, 2, 3]).unwrap();
        let (_, handles) = n.arrange(area(), 10.0);
        n.drag_handle(&handles[0], pos2(500.0, 0.0));
        let (panes, handles) = n.arrange(area(), 10.0);
        assert!((handles[0].rect.center().x - 500.0).abs() < 0.1);
        assert!((panes[2].1.max.x - 1000.0).abs() < 0.1);
        n.drag_handle(&handles[0], pos2(-500.0, 0.0));
        assert!(n.arrange(area(), 10.0).0[0].1.width() >= 89.0);
    }

    #[test]
    fn json_roundtrip_and_validation() {
        let n = Node::preset("main-left", &[1, 2, 3]).unwrap();
        let back = Node::from_json(&n.to_json(), &[1, 2, 3]).unwrap();
        assert_eq!(back.panes(), n.panes());
        assert!(Node::from_json(&json!(1), &[1, 2]).is_err());
        assert!(Node::from_json(&json!({"dir":"row","children":[1,1]}), &[1]).is_err());
        assert!(Node::from_json(&json!({"dir":"row","children":[1,2],"sizes":[1,-1]}), &[1, 2]).is_err());
    }

    #[test]
    fn grid_and_neighbors() {
        let n = Node::preset("grid", &[1, 2, 3, 4]).unwrap();
        let (rects, _) = n.arrange(area(), 4.0);
        assert_eq!(neighbor(&rects, 1, Side::Right), Some(2));
        assert_eq!(neighbor(&rects, 1, Side::Down), Some(3));
        assert_eq!(neighbor(&rects, 4, Side::Up), Some(2));
        assert_eq!(neighbor(&rects, 1, Side::Left), None);
    }
}
