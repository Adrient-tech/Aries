use std::collections::HashSet;
use std::ops::{Index, IndexMut};

use slotmap::DenseSlotMap;

use super::{LayoutBox, LayoutBoxId};

/// Stable handles identify boxes across passes. Dense indices belong to the
/// current storage arrangement and index both working and published geometry.
#[derive(Debug)]
pub(crate) struct LayoutBoxes<N> {
    entries: DenseSlotMap<LayoutBoxId, LayoutBox<N>>,
    storage_revision: u64,
    /// Every live box whose style is floated. A box can only change its float
    /// state through `insert`, `pop`, `retain`, `set_style`, `swap_style`
    /// or an explicit `refresh_float` after a direct style write, so float
    /// passes read this set instead of scanning all boxes.
    floats: HashSet<LayoutBoxId>,
    /// Every live box of kind `InlineContinuation`. Kind and owner are fixed
    /// at construction, so only `insert`, `pop`, `retain` and a wholesale
    /// replacement (`refresh_float`) can change membership.
    continuations: HashSet<LayoutBoxId>,
}

impl<N> Default for LayoutBoxes<N> {
    fn default() -> Self {
        Self {
            entries: DenseSlotMap::with_key(),
            storage_revision: 0,
            floats: HashSet::new(),
            continuations: HashSet::new(),
        }
    }
}

impl<N> LayoutBoxes<N> {
    pub(crate) fn insert(&mut self, value: LayoutBox<N>) -> LayoutBoxId {
        self.storage_revision += 1;
        let floated = value.style.is_floated();
        let continuation = value.kind == super::LayoutBoxKind::InlineContinuation;
        let id = self.entries.insert(value);
        if floated {
            self.floats.insert(id);
        }
        if continuation {
            self.continuations.insert(id);
        }
        id
    }

    /// Live floated boxes, in no particular order. Ids whose box is gone are
    /// skipped, so a missed index update can never hand out a dead key.
    pub(crate) fn floats(&self) -> std::vec::IntoIter<LayoutBoxId> {
        self.floats
            .iter()
            .copied()
            .filter(|id| self.entries.contains_key(*id))
            .collect::<Vec<_>>()
            .into_iter()
    }

    pub(crate) fn has_floats(&self) -> bool {
        self.floats.iter().any(|id| self.entries.contains_key(*id))
    }

    /// Live `InlineContinuation` boxes, in no particular order.
    pub(crate) fn continuations(&self) -> std::vec::IntoIter<LayoutBoxId> {
        self.continuations
            .iter()
            .copied()
            .filter(|id| self.entries.contains_key(*id))
            .collect::<Vec<_>>()
            .into_iter()
    }

    /// Re-reads the indexed state (float, continuation) of one box after its
    /// style was written or the box was replaced through `IndexMut`.
    pub(crate) fn refresh_float(&mut self, id: LayoutBoxId) {
        let (floated, continuation) = match self.entries.get(id) {
            Some(value) => (
                value.style.is_floated(),
                value.kind == super::LayoutBoxKind::InlineContinuation,
            ),
            None => (false, false),
        };
        if floated {
            self.floats.insert(id);
        } else {
            self.floats.remove(&id);
        }
        if continuation {
            self.continuations.insert(id);
        } else {
            self.continuations.remove(&id);
        }
    }

    /// Rebuilds both indexes from the stored boxes when they disagree with
    /// them. Writes through `IndexMut`, `get_mut`, `values_mut` or `keyed_mut`
    /// cannot be observed, so every consumer that needs exact membership calls
    /// this first. One pass over the boxes checks a single flag per box and
    /// allocates only when a mismatch is found.
    pub(crate) fn resync_indexes(&mut self) {
        let mut floats = 0usize;
        let mut continuations = 0usize;
        let mut consistent = true;
        for (id, value) in self.entries.iter() {
            if value.style.is_floated() {
                floats += 1;
                consistent &= self.floats.contains(&id);
            }
            if value.kind == super::LayoutBoxKind::InlineContinuation {
                continuations += 1;
                consistent &= self.continuations.contains(&id);
            }
        }
        // Equal counts plus every live entry present means no dead ids remain.
        if consistent && floats == self.floats.len() && continuations == self.continuations.len() {
            return;
        }
        self.floats.clear();
        self.continuations.clear();
        for (id, value) in self.entries.iter() {
            if value.style.is_floated() {
                self.floats.insert(id);
            }
            if value.kind == super::LayoutBoxKind::InlineContinuation {
                self.continuations.insert(id);
            }
        }
    }

    /// Replaces the style of a box and keeps the float index current.
    pub(crate) fn set_style(&mut self, id: LayoutBoxId, style: crate::ResolvedLayoutStyle) {
        if let Some(value) = self.entries.get_mut(id) {
            value.style = style;
        }
        self.refresh_float(id);
    }

    /// Swaps a box's style with `other` and keeps the float index current.
    pub(crate) fn swap_style(&mut self, id: LayoutBoxId, other: &mut crate::ResolvedLayoutStyle) {
        if let Some(value) = self.entries.get_mut(id) {
            std::mem::swap(&mut value.style, other);
        }
        self.refresh_float(id);
    }

    /// True when the float and continuation indexes equal a full scan.
    #[cfg(test)]
    pub(crate) fn float_index_is_consistent(&self) -> bool {
        let continuations: HashSet<LayoutBoxId> = self
            .entries
            .iter()
            .filter(|(_, value)| value.kind == super::LayoutBoxKind::InlineContinuation)
            .map(|(id, _)| id)
            .collect();
        if continuations != self.continuations {
            return false;
        }
        let scanned: HashSet<LayoutBoxId> = self
            .entries
            .iter()
            .filter(|(_, value)| value.style.is_floated())
            .map(|(id, _)| id)
            .collect();
        scanned == self.floats
    }

    #[cfg(test)]
    pub(crate) fn push(&mut self, value: LayoutBox<N>) {
        self.insert(value);
    }

    pub(crate) fn pop(&mut self) -> Option<LayoutBox<N>> {
        let id = *self.entries.keys_as_slice().last()?;
        self.storage_revision += 1;
        self.floats.remove(&id);
        self.continuations.remove(&id);
        self.entries.remove(id)
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn capacity(&self) -> usize {
        self.entries.capacity()
    }

    #[inline]
    pub(crate) fn index_of(&self, id: impl std::borrow::Borrow<LayoutBoxId>) -> usize {
        // A stale id sorts after every live box instead of panicking.
        self.try_index_of(id).unwrap_or(usize::MAX)
    }

    /// Dense index of a live box, or `None` for a stale handle.
    #[inline]
    pub(crate) fn try_index_of(&self, id: impl std::borrow::Borrow<LayoutBoxId>) -> Option<usize> {
        let value = self.entries.get(*id.borrow())?;
        self.entries.values_as_slice().element_offset(value)
    }

    #[inline]
    pub(crate) fn id_at(&self, index: usize) -> LayoutBoxId {
        self.entries.keys_as_slice()[index]
    }

    #[inline]
    pub(crate) fn keys(
        &self,
    ) -> impl DoubleEndedIterator<Item = LayoutBoxId> + ExactSizeIterator + '_ {
        self.entries.keys_as_slice().iter().copied()
    }

    #[inline]
    pub(crate) fn get(&self, id: LayoutBoxId) -> Option<&LayoutBox<N>> {
        self.entries.get(id)
    }

    #[inline]
    pub(crate) fn get_mut(&mut self, id: LayoutBoxId) -> Option<&mut LayoutBox<N>> {
        self.entries.get_mut(id)
    }

    #[inline]
    pub(crate) fn values(&self) -> std::slice::Iter<'_, LayoutBox<N>> {
        self.entries.values_as_slice().iter()
    }

    pub(crate) fn values_mut(&mut self) -> impl Iterator<Item = &mut LayoutBox<N>> {
        self.entries.values_mut()
    }

    pub(crate) fn keyed(&self) -> impl Iterator<Item = (LayoutBoxId, &LayoutBox<N>)> {
        self.entries.iter()
    }

    pub(crate) fn keyed_mut(&mut self) -> impl Iterator<Item = (LayoutBoxId, &mut LayoutBox<N>)> {
        self.entries.iter_mut()
    }

    #[cfg(test)]
    pub(crate) fn storage_revision(&self) -> u64 {
        self.storage_revision
    }

    pub(crate) fn retain(&mut self, mut keep: impl FnMut(LayoutBoxId) -> bool) {
        let previous_len = self.entries.len();
        self.entries.retain(|id, _| keep(id));
        if self.entries.len() != previous_len {
            self.storage_revision += 1;
            let entries = &self.entries;
            self.floats.retain(|id| entries.contains_key(*id));
            self.continuations.retain(|id| entries.contains_key(*id));
        }
    }
}

impl<N> Index<LayoutBoxId> for LayoutBoxes<N> {
    type Output = LayoutBox<N>;

    #[inline]
    fn index(&self, id: LayoutBoxId) -> &Self::Output {
        &self.entries[id]
    }
}

impl<N> IndexMut<LayoutBoxId> for LayoutBoxes<N> {
    #[inline]
    fn index_mut(&mut self, id: LayoutBoxId) -> &mut Self::Output {
        &mut self.entries[id]
    }
}

impl<N> Index<usize> for LayoutBoxes<N> {
    type Output = LayoutBox<N>;

    #[inline]
    fn index(&self, index: usize) -> &Self::Output {
        &self.entries.values_as_slice()[index]
    }
}

impl<N> IndexMut<usize> for LayoutBoxes<N> {
    #[inline]
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        &mut self.entries.values_as_mut_slice()[index]
    }
}

#[cfg(test)]
impl<N> Extend<LayoutBox<N>> for LayoutBoxes<N> {
    fn extend<T: IntoIterator<Item = LayoutBox<N>>>(&mut self, values: T) {
        for value in values {
            self.insert(value);
        }
    }
}

#[cfg(test)]
mod tests;
