//! Append-only battle logs. A segment ends at the next segment's global start.
use serde::ser::SerializeSeq;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, OnceLock};

#[derive(Clone)]
struct Segment<T> {
    start: usize,
    items: Arc<Vec<T>>,
}

/// A live fork shares prior events and starts its own segment on the first write.
/// Slice access joins segments once; the next write promotes that buffer to the live tail.
pub struct History<T> {
    segments: Vec<Segment<T>>,
    flat: OnceLock<Vec<T>>,
}

impl<T> From<Vec<T>> for History<T> {
    fn from(items: Vec<T>) -> Self {
        Self {
            segments: vec![Segment {
                start: 0,
                items: Arc::new(items),
            }],
            flat: OnceLock::new(),
        }
    }
}

impl<T> Default for History<T> {
    fn default() -> Self {
        Vec::new().into()
    }
}

impl<T: Clone> Clone for History<T> {
    fn clone(&self) -> Self {
        Self {
            segments: self.segments.clone(),
            flat: OnceLock::new(),
        }
    }
}

impl<T> History<T> {
    pub fn len(&self) -> usize {
        let tail = self.segments.last().unwrap();
        tail.start + tail.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn last(&self) -> Option<&T> {
        self.segments.last().unwrap().items.last()
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &T> {
        self.iter_from(0)
    }

    pub(crate) fn iter_from(&self, start: usize) -> impl DoubleEndedIterator<Item = &T> {
        let first = self.segments.partition_point(|s| s.start <= start) - 1;
        (first..self.segments.len()).flat_map(move |i| {
            let segment = &self.segments[i];
            let end = self
                .segments
                .get(i + 1)
                .map_or(segment.items.len(), |next| next.start - segment.start);
            &segment.items[start.saturating_sub(segment.start)..end]
        })
    }
}

impl<T: Clone> History<T> {
    pub fn to_vec(&self) -> Vec<T> {
        let mut items = Vec::with_capacity(self.len());
        items.extend(self.iter().cloned());
        items
    }

    fn write_tail(&mut self, edit_last: bool) -> &mut Vec<T> {
        if let Some(items) = self.flat.take() {
            *self = items.into();
        }
        let tail = self.segments.last_mut().unwrap();
        let keep = tail.items.len() - usize::from(edit_last);
        if keep != 0 && Arc::get_mut(&mut tail.items).is_none() {
            // A paused receipt alone can be revised. Leave all earlier records shared.
            let start = tail.start + keep;
            // Leave room for one more hit or draw after resuming a new branch.
            let items = if edit_last {
                tail.items[keep..].to_vec()
            } else {
                Vec::with_capacity(2)
            };
            self.segments.push(Segment {
                start,
                items: Arc::new(items),
            });
        }
        Arc::make_mut(&mut self.segments.last_mut().unwrap().items)
    }

    pub fn push(&mut self, value: T) {
        self.write_tail(false).push(value);
    }

    pub fn last_mut(&mut self) -> Option<&mut T> {
        self.last()?;
        self.write_tail(true).last_mut()
    }
}

impl<T: Clone> Deref for History<T> {
    type Target = Vec<T>;

    fn deref(&self) -> &Self::Target {
        if self.segments.len() == 1 {
            &self.segments[0].items
        } else {
            self.flat.get_or_init(|| self.to_vec())
        }
    }
}

impl<T: Clone> DerefMut for History<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        if self.segments.len() > 1 {
            *self = self.flat.take().unwrap_or_else(|| self.to_vec()).into();
        }
        Arc::make_mut(&mut self.segments[0].items)
    }
}

impl<'a, T: Clone> IntoIterator for &'a History<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

impl<T: Clone> IntoIterator for History<T> {
    type Item = T;
    type IntoIter = std::vec::IntoIter<T>;

    fn into_iter(mut self) -> Self::IntoIter {
        std::mem::take(&mut *self).into_iter()
    }
}

impl<T: PartialEq> PartialEq for History<T> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl<T: PartialEq> PartialEq<Vec<T>> for History<T> {
    fn eq(&self, other: &Vec<T>) -> bool {
        self.eq(other.as_slice())
    }
}

impl<T: PartialEq> PartialEq<Vec<T>> for &History<T> {
    fn eq(&self, other: &Vec<T>) -> bool {
        (*self).eq(other.as_slice())
    }
}

impl<T: PartialEq> PartialEq<[T]> for History<T> {
    fn eq(&self, other: &[T]) -> bool {
        self.len() == other.len() && self.iter().eq(other)
    }
}

impl<T: PartialEq, const N: usize> PartialEq<[T; N]> for History<T> {
    fn eq(&self, other: &[T; N]) -> bool {
        self.eq(other.as_slice())
    }
}

impl<T: std::fmt::Debug> std::fmt::Debug for History<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl<'de, T: serde::Deserialize<'de>> serde::Deserialize<'de> for History<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Vec::deserialize(deserializer).map(Self::from)
    }
}

impl<T: serde::Serialize> serde::Serialize for History<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.len()))?;
        for item in self.iter() {
            seq.serialize_element(item)?;
        }
        seq.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fork_appends_and_revises_only_the_pending_tail() {
        let mut root: History<_> = vec![1, 2, 3].into();
        let mut branch = root.clone();
        *branch.last_mut().unwrap() = 4;
        branch.push(5);
        root.push(6);
        assert_eq!(root.segments.last().unwrap().items.capacity(), 2);
        let mut nested = branch.clone();
        *nested.last_mut().unwrap() = 7;
        nested.push(8);
        assert!(Arc::ptr_eq(
            &root.segments[0].items,
            &nested.segments[0].items
        ));
        let expected = [1, 2, 4, 7, 8];
        for start in 0..=expected.len() {
            assert!(nested
                .iter_from(start)
                .copied()
                .eq(expected[start..].iter().copied()));
        }
        assert_eq!(serde_json::to_string(&nested).unwrap(), "[1,2,4,7,8]");
        assert_eq!(&nested, &expected);
        assert_eq!(&nested, &expected[..]);
        assert_eq!(&nested, expected.to_vec());
        assert_ne!(&nested, &expected[..4]);
        assert!(nested.flat.get().is_none());
        assert_eq!(&nested[..], &expected);
        nested.push(9);
        assert_eq!(nested.segments.len(), 1);
        assert_eq!(&nested[..], &[1, 2, 4, 7, 8, 9]);
        branch[0] = 10;
        assert_eq!(branch.to_vec(), [10, 2, 4, 5]);
        assert_eq!(root.to_vec(), [1, 2, 3, 6]);
    }
}
