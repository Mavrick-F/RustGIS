//! Version 2 B-trees: links and attributes stored densely, large heap objects, and the chunks of
//! datasets that grow in several dimensions.

use super::btree1::Budget;
use super::bytes::{checked, width_of};
use super::file::Shared;
use crate::{Result, Source, format_error};

/// Whether to visit the records after `before` and before `after` (the tree's records are in
/// order; none is where the tree starts or ends).
pub(crate) type Between<'a> = dyn FnMut(Option<&[u8]>, Option<&[u8]>) -> Result<bool> + 'a;

pub(crate) struct Tree<'a> {
    shared: &'a Shared,
    src: &'a dyn Source,
    pub kind: u8,
    pub record: usize,
    node: u64,
    root: Option<(u64, u64)>,
    /// For each depth: the most records in a node, and in a node with all below it.
    capacity: Vec<(u64, u64)>,
}

struct Todo {
    address: u64,
    records: u64,
    depth: usize,
    before: Option<Vec<u8>>,
    after: Option<Vec<u8>>,
}

impl<'a> Tree<'a> {
    pub fn open(shared: &'a Shared, src: &'a dyn Source, address: u64) -> Result<Self> {
        let size = 16 + u64::from(shared.widths.offset) + 2 + u64::from(shared.widths.length) + 4;
        let block = shared.metadata(src, address, size)?;
        let mut c = shared.cursor(checked(&block, "a B-tree")?);
        c.expect(b"BTHD")?;
        c.version("B-tree", 0)?;
        let kind = c.u8()?;
        let node = u64::from(c.u32()?);
        let record = usize::from(c.u16()?);
        let depth = usize::from(c.u16()?);
        c.skip(2)?;
        let root = c.address()?;
        let records = u64::from(c.u16()?);
        if record == 0 || node < 10 + record as u64 || depth > 32 {
            return format_error("a B-tree's node or record size can't be right");
        }
        let mut capacity = vec![((node - 10) / record as u64, (node - 10) / record as u64)];
        let mut tree = Self { shared, src, kind, record, node, root: root.map(|at| (at, records)), capacity: Vec::new() };
        for depth in 1..=depth {
            let below = capacity.last().map_or(0, |c| c.1);
            let leaf = capacity.first().map_or(0, |c| c.0);
            let pointer = tree.pointer(depth, leaf, below) as u64;
            let most = (node - 10).saturating_sub(pointer) / (record as u64 + pointer);
            if most == 0 {
                return format_error("a B-tree's nodes are too small for its records");
            }
            capacity.push((most, (most + 1).saturating_mul(below).saturating_add(most)));
        }
        tree.capacity = capacity;
        Ok(tree)
    }

    /// The size of what a node of this depth holds for each child: its address, its number of
    /// records, and above the lowest inner nodes the number of all records below it.
    fn pointer(&self, depth: usize, leaf: u64, below: u64) -> usize {
        let total = if depth > 1 { width_of(below) } else { 0 };
        usize::from(self.shared.widths.offset) + width_of(leaf) + total
    }

    /// Calls `visit` with the records in order, passing over the subtrees `wanted` refuses. The
    /// records of inner nodes on the way are all visited.
    pub fn walk(&self, wanted: &mut Between<'_>, visit: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()> {
        enum Step {
            Node(Todo),
            Record(Vec<u8>),
        }
        let mut budget = Budget::new(self.src);
        let Some((address, records)) = self.root else { return Ok(()) };
        let depth = self.capacity.len() - 1;
        let mut todo = vec![Step::Node(Todo { address, records, depth, before: None, after: None })];
        while let Some(step) = todo.pop() {
            let Todo { address, records, depth, before, after } = match step {
                Step::Node(node) => node,
                Step::Record(record) => {
                    visit(&record)?;
                    continue;
                }
            };
            let (leaf, _) = self.capacity.first().copied().unwrap_or_default();
            if self.capacity.get(depth).is_none_or(|c| records > c.0) {
                return format_error("a B-tree node says it holds more records than fit");
            }
            let below = if depth > 0 { self.capacity.get(depth - 1).map_or(0, |c| c.1) } else { 0 };
            let children = if depth > 0 { (records + 1) * self.pointer(depth, leaf, below) as u64 } else { 0 };
            let size = 6 + records * self.record as u64 + children + 4;
            if size > self.node {
                return format_error("a B-tree node says it holds more records than fit");
            }
            budget.spend(size)?;
            let block = self.shared.metadata(self.src, address, size)?;
            let mut c = self.shared.cursor(checked(&block, "a B-tree node")?);
            c.expect(if depth == 0 { b"BTLF" } else { b"BTIN" })?;
            c.version("B-tree node", 0)?;
            if c.u8()? != self.kind {
                return format_error("a B-tree node isn't the kind its tree is");
            }
            let held: Vec<&[u8]> = (0..records).map(|_| c.bytes(self.record)).collect::<Result<_>>()?;
            if depth == 0 {
                held.into_iter().try_for_each(&mut *visit)?;
                continue;
            }
            let mut steps = Vec::new();
            let mut near = Vec::new();
            for i in 0..=held.len() {
                let child = c.address()?;
                let records = c.uint(width_of(leaf))?;
                if depth > 1 {
                    c.skip(width_of(below))?;
                }
                let left = if i == 0 { before.as_deref() } else { held.get(i - 1).copied() };
                let right = held.get(i).copied().or(after.as_deref());
                if let Some(address) = child
                    && records > 0
                    && wanted(left, right)?
                {
                    let (before, after) = (left.map(<[u8]>::to_vec), right.map(<[u8]>::to_vec));
                    near.push((address, 4 + records * self.record as u64));
                    steps.push(Step::Node(Todo { address, records, depth: depth - 1, before, after }));
                }
                if let Some(record) = held.get(i) {
                    steps.push(Step::Record(record.to_vec()));
                }
            }
            self.shared.prepare(self.src, near)?;
            todo.extend(steps.into_iter().rev());
        }
        Ok(())
    }

    /// Every record.
    pub fn records(&self) -> Result<Vec<Vec<u8>>> {
        let mut all = Vec::new();
        self.walk(&mut |_, _| Ok(true), &mut |record| {
            all.push(record.to_vec());
            Ok(())
        })?;
        Ok(all)
    }
}
