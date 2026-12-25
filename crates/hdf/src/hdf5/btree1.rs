//! Version 1 B-trees: the members of an old-style group, and the chunks of a dataset.

use super::bytes::Cursor;
use super::file::Shared;
use crate::{Result, Source, format_error};

/// Stops a damaged tree that points back at itself: the nodes of a real one are apart, so
/// together they are never longer than the file.
pub(crate) struct Budget(u64);

impl Budget {
    pub fn new(src: &dyn Source) -> Self {
        Self(src.len().unwrap_or(1 << 40).max(1 << 16))
    }

    pub fn spend(&mut self, bytes: u64) -> Result<()> {
        match self.0.checked_sub(bytes.max(1)) {
            Some(left) => {
                self.0 = left;
                Ok(())
            }
            None => format_error("an index points back at itself"),
        }
    }
}

/// Visits the leaf children of a tree. `key` is the size of a key; `wanted` says from the keys on
/// both sides of a child whether to go into it, and `visit` gets each wanted leaf's key and address.
pub(crate) struct Walk<'a> {
    pub shared: &'a Shared,
    pub src: &'a dyn Source,
    pub kind: u8,
    pub key: usize,
}

impl Walk<'_> {
    pub fn run(
        &self,
        root: u64,
        wanted: &mut dyn FnMut(&[u8], &[u8]) -> Result<bool>,
        visit: &mut dyn FnMut(&[u8], u64) -> Result<()>,
    ) -> Result<()> {
        let mut budget = Budget::new(self.src);
        // Nodes to read, the next one last, with the level each must have.
        let mut todo: Vec<(u64, Option<u8>)> = vec![(root, None)];
        while let Some((address, level)) = todo.pop() {
            let offset = usize::from(self.shared.widths.offset);
            let head_size = 8 + 2 * offset as u64;
            let head = self.shared.metadata(self.src, address, head_size)?;
            let mut c = self.shared.cursor(&head);
            c.expect(b"TREE")?;
            let kind = c.u8()?;
            let found = c.u8()?;
            if kind != self.kind || level.is_some_and(|level| level != found) {
                return format_error(format!("the index node at address {address} isn't the kind it should be"));
            }
            let count = usize::from(c.u16()?);
            let size = head_size + (count * (self.key + offset) + self.key) as u64;
            budget.spend(size)?;
            let node = self.shared.metadata(self.src, address, size)?;
            let mut c = self.shared.cursor(&node);
            c.skip(head_size as usize)?;
            let children = self.children(&mut c, count, wanted)?;
            if found == 0 {
                for (key, child) in children {
                    visit(key, child)?;
                }
            } else {
                self.shared.prepare(self.src, children.iter().map(|&(_, child)| (child, head_size)))?;
                todo.extend(children.iter().rev().map(|&(_, child)| (child, Some(found - 1))));
            }
        }
        Ok(())
    }

    fn children<'n>(
        &self,
        c: &mut Cursor<'n>,
        count: usize,
        wanted: &mut dyn FnMut(&[u8], &[u8]) -> Result<bool>,
    ) -> Result<Vec<(&'n [u8], u64)>> {
        let mut children = Vec::new();
        let mut key = c.bytes(self.key)?;
        for _ in 0..count {
            let child = c.address()?;
            let next = c.bytes(self.key)?;
            if let Some(child) = child
                && wanted(key, next)?
            {
                children.push((key, child));
            }
            key = next;
        }
        Ok(children)
    }
}
