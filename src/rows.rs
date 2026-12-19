//! Rows that come and go during play: an intent, an outcome, a receipt, a reservation.
//!
//! Such a row is found by the id a message carries, and that id is not a declared name: it is made when the row is,
//! and nothing declares it. So it has no number in the label space, which holds declared names only and never
//! forgets one. A row has a row number here instead, kept for as long as the row is, and handed to the next row
//! when it goes. Something that points at a row (an actor's list of open intents) holds the row number.
//!
//! The id text is found through a hash index. A copy of the table shares its rows, sixteen to a run, until one of
//! them is written, so the copy a cycle keeps to undo itself costs one count per run and not one per row.
//!
//! Nothing a kernel does may depend on which row number a row has: the numbers are not the same after a restore.
//! Reading every row in order of id ([`Rows::iter`]) sorts them, and is for the edges: a snapshot, the state hash,
//! a host's question. Play reads a row by its id or its number, or reads them all in no promised order
//! ([`Rows::each`]) for a result that does not depend on the order.

use std::fmt;
use std::ops::Index;
use std::sync::Arc;

/// Which row of its table a row is. It means nothing outside that table, and nothing after the row is removed.
pub type RowNo = u32;

const RUN: usize = 16;
/// Rows per index bucket before the index doubles.
const LOAD: usize = 4;

#[derive(Clone)]
struct Entry<T> {
    hash: u64,
    id: String,
    value: T,
}

struct Run<T>([Option<Arc<Entry<T>>>; RUN]);

impl<T> Clone for Run<T> {
    fn clone(&self) -> Self {
        Run(std::array::from_fn(|i| self.0[i].clone()))
    }
}

type Bucket = Option<Arc<Vec<(u64, RowNo)>>>;

pub struct Rows<T> {
    runs: Arc<Vec<Arc<Run<T>>>>,
    /// Row numbers handed out so far; those from here up in the last run were never used.
    next: RowNo,
    /// Row numbers whose rows are gone, the latest last.
    free: Arc<Vec<RowNo>>,
    /// The rows under each hash, by its low bits. Empty, or a power of two long.
    index: Arc<Vec<Bucket>>,
    len: usize,
}

impl<T> Clone for Rows<T> {
    fn clone(&self) -> Self {
        Rows { runs: self.runs.clone(), next: self.next, free: self.free.clone(), index: self.index.clone(), len: self.len }
    }
}

impl<T> Default for Rows<T> {
    fn default() -> Self {
        Rows { runs: Arc::new(Vec::new()), next: 0, free: Arc::new(Vec::new()), index: Arc::new(Vec::new()), len: 0 }
    }
}

/// The hash an id is filed under: eight bytes at a time, then its length, with the high half folded into the low
/// bits the buckets are chosen by.
fn hash_of(id: &str) -> u64 {
    const K: u64 = 0x517c_c1b7_2722_0a95;
    let bytes = id.as_bytes();
    let mut h = 0u64;
    let mut words = bytes.chunks_exact(8);
    for w in &mut words {
        h = (h.rotate_left(5) ^ u64::from_le_bytes(w.try_into().expect("eight bytes"))).wrapping_mul(K);
    }
    let rest = words.remainder();
    if !rest.is_empty() {
        let mut w = [0u8; 8];
        w[..rest.len()].copy_from_slice(rest);
        h = (h.rotate_left(5) ^ u64::from_le_bytes(w)).wrapping_mul(K);
    }
    h = (h.rotate_left(5) ^ bytes.len() as u64).wrapping_mul(K);
    h ^ (h >> 32)
}

impl<T> Rows<T> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn entry(&self, row: RowNo) -> Option<&Entry<T>> {
        self.runs.get(row as usize / RUN)?.0[row as usize % RUN].as_deref()
    }

    fn find(&self, hash: u64, id: &str) -> Option<RowNo> {
        if self.index.is_empty() {
            return None;
        }
        let bucket = self.index[hash as usize & (self.index.len() - 1)].as_ref()?;
        bucket.iter().find(|(h, row)| *h == hash && self.entry(*row).map_or(false, |e| e.id == id)).map(|(_, row)| *row)
    }

    /// The row an id names, if there is one.
    pub fn row_of(&self, id: &str) -> Option<RowNo> {
        self.find(hash_of(id), id)
    }

    pub fn at(&self, row: RowNo) -> Option<&T> {
        self.entry(row).map(|e| &e.value)
    }

    pub fn id_at(&self, row: RowNo) -> Option<&String> {
        self.entry(row).map(|e| &e.id)
    }

    pub fn get(&self, id: &str) -> Option<&T> {
        self.at(self.row_of(id)?)
    }

    pub fn contains_key(&self, id: &str) -> bool {
        self.row_of(id).is_some()
    }

    /// Every row, in no order that may be relied on: for a result that is the same whatever the order.
    pub fn each(&self) -> impl Iterator<Item = (RowNo, &String, &T)> + '_ {
        self.runs.iter().enumerate().flat_map(|(r, run)| {
            run.0.iter().enumerate().filter_map(move |(i, slot)| slot.as_deref().map(|e| ((r * RUN + i) as RowNo, &e.id, &e.value)))
        })
    }

    /// Every row in order of id. This sorts them: it is for a snapshot, the state hash and a host's question.
    pub fn iter(&self) -> std::vec::IntoIter<(&String, &T)> {
        let mut rows: Vec<(&String, &T)> = self.each().map(|(_, id, value)| (id, value)).collect();
        rows.sort_unstable_by(|a, b| a.0.cmp(b.0));
        rows.into_iter()
    }

    /// Every id in order. Sorted for the asking, as [`Rows::iter`] is.
    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &String> + '_ {
        self.iter().map(|(id, _)| id)
    }

    /// Every row's value in order of id. Sorted for the asking, as [`Rows::iter`] is.
    pub fn values(&self) -> impl DoubleEndedIterator<Item = &T> + '_ {
        self.iter().map(|(_, value)| value)
    }

    fn slot_mut(&mut self, row: RowNo) -> &mut Option<Arc<Entry<T>>> {
        let runs = Arc::make_mut(&mut self.runs);
        &mut Arc::make_mut(&mut runs[row as usize / RUN]).0[row as usize % RUN]
    }

    fn file(index: &mut Vec<Bucket>, hash: u64, row: RowNo) {
        let at = hash as usize & (index.len() - 1);
        match &mut index[at] {
            Some(bucket) => Arc::make_mut(bucket).push((hash, row)),
            empty => *empty = Some(Arc::new(vec![(hash, row)])),
        }
    }

    fn grow(&mut self) {
        let buckets = (self.index.len() * 2).max(16);
        let mut index: Vec<Bucket> = vec![None; buckets];
        for (r, run) in self.runs.iter().enumerate() {
            for (i, slot) in run.0.iter().enumerate() {
                if let Some(e) = slot {
                    Self::file(&mut index, e.hash, (r * RUN + i) as RowNo);
                }
            }
        }
        self.index = Arc::new(index);
    }

    /// Writes the row `id` names, making it if there is none, and says which row it is.
    pub fn insert(&mut self, id: String, value: T) -> RowNo {
        let hash = hash_of(&id);
        if let Some(row) = self.find(hash, &id) {
            *self.slot_mut(row) = Some(Arc::new(Entry { hash, id, value }));
            return row;
        }
        let row = match Arc::make_mut(&mut self.free).pop() {
            Some(row) => row,
            None => {
                if self.next as usize == self.runs.len() * RUN {
                    Arc::make_mut(&mut self.runs).push(Arc::new(Run(std::array::from_fn(|_| None))));
                }
                self.next += 1;
                self.next - 1
            }
        };
        *self.slot_mut(row) = Some(Arc::new(Entry { hash, id, value }));
        self.len += 1;
        if self.len > self.index.len() * LOAD {
            self.grow();
        } else {
            Self::file(Arc::make_mut(&mut self.index), hash, row);
        }
        row
    }

    fn vacate(&mut self, row: RowNo) -> Option<Arc<Entry<T>>> {
        let entry = self.slot_mut(row).take()?;
        let index = Arc::make_mut(&mut self.index);
        let at = entry.hash as usize & (index.len() - 1);
        if index[at].as_ref().map_or(false, |bucket| bucket.len() == 1) {
            index[at] = None;
        } else if let Some(bucket) = &mut index[at] {
            Arc::make_mut(bucket).retain(|(_, r)| *r != row);
        }
        Arc::make_mut(&mut self.free).push(row);
        self.len -= 1;
        Some(entry)
    }

    /// Removes the row `id` names, and says whether there was one.
    pub fn discard(&mut self, id: &str) -> bool {
        match self.row_of(id) {
            Some(row) => self.vacate(row).is_some(),
            None => false,
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

impl<T: Clone> Rows<T> {
    pub fn from_pairs(pairs: impl IntoIterator<Item = (String, T)>) -> Self {
        let mut rows = Self::default();
        for (id, value) in pairs {
            rows.insert(id, value);
        }
        rows
    }

    pub fn at_mut(&mut self, row: RowNo) -> Option<&mut T> {
        self.entry(row)?;
        self.slot_mut(row).as_mut().map(|e| &mut Arc::make_mut(e).value)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut T> {
        let row = self.row_of(id)?;
        self.at_mut(row)
    }

    /// Removes the row at `row` and gives what it held.
    pub fn take_at(&mut self, row: RowNo) -> Option<T> {
        self.entry(row)?;
        let entry = self.vacate(row)?;
        Some(Arc::try_unwrap(entry).map(|e| e.value).unwrap_or_else(|shared| shared.value.clone()))
    }

    /// Removes the row `id` names and gives what it held.
    pub fn remove(&mut self, id: &str) -> Option<T> {
        let row = self.row_of(id)?;
        self.take_at(row)
    }
}

impl<T> Index<&str> for Rows<T> {
    type Output = T;
    fn index(&self, id: &str) -> &T {
        self.get(id).expect("a row is kept under the id")
    }
}

impl<T> Index<&String> for Rows<T> {
    type Output = T;
    fn index(&self, id: &String) -> &T {
        self.get(id).expect("a row is kept under the id")
    }
}

/// The same rows under the same ids, whatever their row numbers.
impl<T: PartialEq> PartialEq for Rows<T> {
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len && self.each().all(|(_, id, value)| other.get(id) == Some(value))
    }
}

impl<T: Eq> Eq for Rows<T> {}

impl<T: fmt::Debug> fmt::Debug for Rows<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

impl<T: Clone> FromIterator<(String, T)> for Rows<T> {
    fn from_iter<I: IntoIterator<Item = (String, T)>>(pairs: I) -> Self {
        Self::from_pairs(pairs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_is_found_by_its_id_and_its_number_is_reused_when_it_goes() {
        let mut rows: Rows<u32> = Rows::new();
        let a = rows.insert("intent.1".into(), 1);
        let b = rows.insert("intent.2".into(), 2);
        assert_ne!(a, b);
        assert_eq!(rows.get("intent.1"), Some(&1));
        assert_eq!(rows.at(b), Some(&2));
        assert_eq!(rows.insert("intent.1".into(), 10), a, "writing a row again keeps its number");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows.remove("intent.1"), Some(10));
        assert_eq!(rows.get("intent.1"), None);
        assert_eq!(rows.at(a), None);
        assert_eq!(rows.insert("intent.3".into(), 3), a, "a vacated number goes to the next row");
        assert_eq!(rows.keys().cloned().collect::<Vec<_>>(), ["intent.2", "intent.3"]);
    }

    #[test]
    fn the_table_stays_the_size_of_what_it_holds() {
        let mut rows: Rows<u64> = Rows::new();
        for n in 0..100_000u64 {
            rows.insert(format!("life:land1:belief:agent:v{}:agent:content:{n}", n % 97), n);
            if n >= 500 {
                let old = n - 500;
                assert_eq!(rows.remove(&format!("life:land1:belief:agent:v{}:agent:content:{old}", old % 97)), Some(old));
            }
        }
        assert_eq!(rows.len(), 500);
        assert!(rows.next <= 501, "{} row numbers for 501 rows at most", rows.next);
        assert!(rows.index.len() <= 256);
        for n in 99_500..100_000u64 {
            assert_eq!(rows.get(&format!("life:land1:belief:agent:v{}:agent:content:{n}", n % 97)), Some(&n));
        }
    }

    #[test]
    fn a_copy_keeps_what_it_had_when_the_table_is_written() {
        let mut rows: Rows<String> = (0..40).map(|n| (format!("r{n}"), n.to_string())).collect();
        let before = rows.clone();
        *rows.get_mut("r7").unwrap() = "changed".into();
        rows.remove("r8");
        rows.insert("r99".into(), "new".into());
        assert_eq!(before.get("r7").map(String::as_str), Some("7"));
        assert_eq!(before.get("r8").map(String::as_str), Some("8"));
        assert_eq!(before.get("r99"), None);
        assert_eq!(before.len(), 40);
        assert_eq!(rows.get("r7").map(String::as_str), Some("changed"));
        assert_ne!(rows, before);
        let again: Rows<String> = before.iter().rev().map(|(id, v)| (id.clone(), v.clone())).collect();
        assert_eq!(again, before, "the same rows in other row numbers are the same table");
    }
}
