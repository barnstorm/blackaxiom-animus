//! The kernel's per-subject tables: what it holds for each actor (and each collective), a row for each, found by
//! the subject's label.
//!
//! A subject's label is its row number. A table is an array of rows in label order, in short runs: finding a
//! subject's row is two array steps, with no text compared. Text comes in only at the edge, where a caller names a
//! subject by its id: the id is hashed once to its label.
//!
//! A table is copied in the time it takes to copy the list of its runs, and a copy shares every row until one of
//! the two writes it. That is what a prepared transaction rests on (spec 3: a cycle that is aborted leaves no
//! trace): the kernel keeps the tables as they were, and a tick pays for the rows it wrote.
//!
//! A table gives its subjects in the order of their ids' text, which is the order every listing, snapshot and hash
//! uses.

use nexus::{Label, Labels};
use std::fmt;
use std::ops::Index;
use std::sync::Arc;

/// Rows to a run. A write copies the run its row is in: sixteen references.
const RUN: usize = 16;

#[derive(Clone)]
struct Row<T> {
    id: String,
    value: T,
}

type Run<T> = [Option<Arc<Row<T>>>; RUN];

/// A row as it stood when it was taken hold of: read through it, with nothing copied. The table copies the row
/// before its next write to it, as it does for any copy of the table.
pub struct Held<T>(Arc<Row<T>>);

impl<T> std::ops::Deref for Held<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0.value
    }
}

impl<T> Clone for Held<T> {
    fn clone(&self) -> Self {
        Held(self.0.clone())
    }
}

impl<T> From<T> for Held<T> {
    /// A value of no table, held alike.
    fn from(value: T) -> Self {
        Held(Arc::new(Row { id: String::new(), value }))
    }
}

impl<T: PartialEq> PartialEq for Held<T> {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.0.value == other.0.value
    }
}

impl<T: Eq> Eq for Held<T> {}

impl<T: fmt::Debug> fmt::Debug for Held<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.value.fmt(f)
    }
}

/// One table: a `T` for each subject that has one.
pub struct Subjects<T> {
    labels: Labels,
    runs: Vec<Option<Arc<Run<T>>>>,
    /// Who has a row, in the order of their ids' text.
    present: Arc<Vec<Label>>,
    /// Which table this is: every table, and every copy of one, has its own number. What is derived from a table
    /// remembers the number, and knows by it when the table it sees is another (a transaction put back, a restore).
    serial: u64,
    /// The rows written since the log was last taken, when the table keeps one: what an index over the table reads
    /// to follow it, in place of looking at every row.
    written: Option<Vec<Label>>,
}

fn next_serial() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl<T> Clone for Subjects<T> {
    /// A copy is another table: it has its own number, and its log starts empty.
    fn clone(&self) -> Self {
        Subjects { labels: self.labels.clone(), runs: self.runs.clone(), present: self.present.clone(), serial: next_serial(), written: self.written.as_ref().map(|_| Vec::new()) }
    }
}

impl<T> Subjects<T> {
    /// An empty table whose subjects are named in `labels`.
    pub fn new(labels: Labels) -> Self {
        Subjects { labels, runs: Vec::new(), present: Arc::new(Vec::new()), serial: next_serial(), written: None }
    }

    /// As [`new`](Self::new), keeping a log of the rows written.
    pub fn logged(labels: Labels) -> Self {
        Subjects { written: Some(Vec::new()), ..Subjects::new(labels) }
    }

    pub fn serial(&self) -> u64 {
        self.serial
    }

    /// Keeps a log from now on, when the table kept none. It counts as another table: what followed it starts again.
    pub fn keep_log(&mut self) {
        if self.written.is_none() {
            self.written = Some(Vec::new());
            self.serial = next_serial();
        }
    }

    /// The id of the subject with this label, when it has a row.
    pub fn id_at(&self, label: Label) -> Option<&String> {
        self.row(label).map(|row| &row.id)
    }

    /// The rows written (given, changed or taken away) since this was last asked; a row may be named more than once.
    pub fn take_written(&mut self) -> Vec<Label> {
        self.written.as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// Hands an emptied log back, so the next tick's writes need no new room.
    pub fn give_back_log(&mut self, mut log: Vec<Label>) {
        log.clear();
        if let Some(written) = &mut self.written {
            if written.is_empty() && written.capacity() < log.capacity() {
                *written = log;
            }
        }
    }

    pub fn labels(&self) -> &Labels {
        &self.labels
    }

    pub fn len(&self) -> usize {
        self.present.len()
    }

    pub fn is_empty(&self) -> bool {
        self.present.is_empty()
    }

    fn row(&self, label: Label) -> Option<&Row<T>> {
        let i = label.index();
        self.runs.get(i / RUN)?.as_ref()?[i % RUN].as_deref()
    }

    /// The subject's row, by its label.
    pub fn at(&self, label: Label) -> Option<&T> {
        self.row(label).map(|row| &row.value)
    }

    pub fn has(&self, label: Label) -> bool {
        self.row(label).is_some()
    }

    /// The label of the subject with this id, when the table could hold it.
    pub fn label_of(&self, id: &str) -> Option<Label> {
        self.labels.find(id)
    }

    /// The subject's row, by its id.
    /// The subject's row as it stands, held without a copy.
    pub fn hold(&self, id: &str) -> Option<Held<T>> {
        let label = self.labels.find(id)?;
        self.runs.get(label.index() / RUN)?.as_ref()?[label.index() % RUN].clone().filter(|_| self.has(label)).map(Held)
    }

    pub fn get(&self, id: &str) -> Option<&T> {
        self.at(self.labels.find(id)?)
    }

    pub fn contains_key(&self, id: &str) -> bool {
        self.labels.find(id).is_some_and(|label| self.has(label))
    }

    /// The labels of the subjects with a row, in the order of their ids' text.
    pub fn present(&self) -> &[Label] {
        &self.present
    }

    /// Each subject's id and row, in the order of the ids' text.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&String, &T)> + '_ {
        self.present.iter().map(|label| {
            let row = self.row(*label).expect("present");
            (&row.id, &row.value)
        })
    }

    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &String> + '_ {
        self.iter().map(|(id, _)| id)
    }

    pub fn values(&self) -> impl DoubleEndedIterator<Item = &T> + '_ {
        self.iter().map(|(_, value)| value)
    }

    pub fn first_key_value(&self) -> Option<(&String, &T)> {
        self.iter().next()
    }

    /// The first subject whose id comes after `id` in text order (the first of all for none), whether or not `id`
    /// itself has a row: where a walk that may be changed under it goes next.
    pub fn next_after(&self, id: Option<&str>) -> Option<&String> {
        let from = match id {
            None => 0,
            Some(id) => {
                let space = self.labels.read();
                match space.find(id) {
                    Some(label) => {
                        let rank = space.rank(label);
                        self.present.partition_point(|l| space.rank(*l) <= rank)
                    }
                    // An id nobody has used: found by its text.
                    None => self.present.partition_point(|l| space.name(*l) <= id),
                }
            }
        };
        self.present.get(from).map(|label| &self.row(*label).expect("present").id)
    }

    /// Where `label` is, or would go, among those present.
    fn place(&self, label: Label) -> Result<usize, usize> {
        let space = self.labels.read();
        let rank = space.rank(label);
        self.present.binary_search_by(|l| space.rank(*l).cmp(&rank))
    }

    fn slot_mut(&mut self, label: Label) -> &mut Option<Arc<Row<T>>> {
        if let Some(written) = &mut self.written {
            if written.len() >= 4096 + 4 * self.present.len() {
                // Nobody has read the log for a long while: it is let go, and whoever follows the table starts again.
                written.clear();
                self.serial = next_serial();
            }
            // One actor is usually written several times running: it is named once.
            if written.last() != Some(&label) {
                written.push(label);
            }
        }
        let i = label.index();
        if self.runs.len() <= i / RUN {
            self.runs.resize_with(i / RUN + 1, || None);
        }
        let run = self.runs[i / RUN].get_or_insert_with(|| Arc::new(std::array::from_fn(|_| None)));
        &mut Arc::make_mut(run)[i % RUN]
    }

    /// Gives the subject `label`, whose id is `id`, the row `value`; what it had.
    pub fn put(&mut self, label: Label, id: &str, value: T) -> Option<Held<T>> {
        let old = self.slot_mut(label).replace(Arc::new(Row { id: id.to_string(), value }));
        if old.is_none() {
            let at = self.place(label).unwrap_or_else(|at| at);
            Arc::make_mut(&mut self.present).insert(at, label);
        }
        old.map(Held)
    }

    /// Gives the subject with this id the row `value`; what it had.
    pub fn insert(&mut self, id: String, value: T) -> Option<Held<T>> {
        let label = self.labels.intern(&id);
        self.put(label, &id, value)
    }

    /// Takes the subject's row away, by its label.
    pub fn take_at(&mut self, label: Label) -> Option<T>
    where
        T: Clone,
    {
        if !self.has(label) {
            return None;
        }
        let row = self.slot_mut(label).take()?;
        if let Ok(at) = self.place(label) {
            Arc::make_mut(&mut self.present).remove(at);
        }
        Some(Arc::try_unwrap(row).map_or_else(|shared| shared.value.clone(), |row| row.value))
    }

    pub fn remove(&mut self, id: &str) -> Option<T>
    where
        T: Clone,
    {
        self.take_at(self.labels.find(id)?)
    }

    pub fn clear(&mut self) {
        self.runs.clear();
        self.present = Arc::new(Vec::new());
        // Whatever followed the table starts again.
        self.serial = next_serial();
    }
}

impl<T: Clone> Subjects<T> {
    /// A table of these subjects.
    pub fn from_pairs(labels: Labels, pairs: impl IntoIterator<Item = (String, T)>) -> Self {
        let mut table = Subjects::new(labels);
        table.extend(pairs);
        table
    }

    pub fn extend(&mut self, pairs: impl IntoIterator<Item = (String, T)>) {
        let table = self;
        for (id, value) in pairs {
            table.insert(id, value);
        }
    }

    /// The subject's row, to write, by its label. The row is copied first when a copy of the table shares it.
    pub fn at_mut(&mut self, label: Label) -> Option<&mut T> {
        if !self.has(label) {
            return None;
        }
        self.slot_mut(label).as_mut().map(|row| &mut Arc::make_mut(row).value)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut T> {
        self.at_mut(self.labels.find(id)?)
    }

    pub fn get_or_insert_with(&mut self, id: String, make: impl FnOnce() -> T) -> &mut T {
        let label = self.labels.intern(&id);
        if !self.has(label) {
            self.put(label, &id, make());
        }
        self.at_mut(label).expect("held")
    }

    /// Every row, to write, in the order of the ids' text.
    pub fn values_mut(&mut self) -> std::vec::IntoIter<&mut T> {
        if let Some(written) = &mut self.written {
            written.extend(self.present.iter().copied());
        }
        let labels = self.labels.clone();
        let space = labels.read();
        let mut rows: Vec<(u64, &mut T)> = Vec::with_capacity(self.present.len());
        for (r, run) in self.runs.iter_mut().enumerate() {
            let Some(run) = run else { continue };
            if run.iter().all(Option::is_none) {
                continue;
            }
            for (i, slot) in Arc::make_mut(run).iter_mut().enumerate() {
                if let Some(row) = slot {
                    rows.push((space.rank(Label::from_index(r * RUN + i)), &mut Arc::make_mut(row).value));
                }
            }
        }
        rows.sort_by_key(|(rank, _)| *rank);
        rows.into_iter().map(|(_, value)| value).collect::<Vec<_>>().into_iter()
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&String, &T) -> bool) {
        let gone: Vec<Label> = self.present.iter().copied().filter(|label| self.row(*label).is_some_and(|row| !keep(&row.id, &row.value))).collect();
        for label in gone {
            self.take_at(label);
        }
    }
}

impl<T> Index<&str> for Subjects<T> {
    type Output = T;

    fn index(&self, id: &str) -> &T {
        self.get(id).unwrap_or_else(|| panic!("no row for {id}"))
    }
}

impl<T> Index<&String> for Subjects<T> {
    type Output = T;

    fn index(&self, id: &String) -> &T {
        &self[id.as_str()]
    }
}

impl<T: PartialEq> PartialEq for Subjects<T> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().zip(other.iter()).all(|(a, b)| a == b)
    }
}

impl<T: Eq> Eq for Subjects<T> {}

impl<T: fmt::Debug> fmt::Debug for Subjects<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

impl<'a, T> IntoIterator for &'a Subjects<T> {
    type Item = (&'a String, &'a T);
    type IntoIter = Box<dyn DoubleEndedIterator<Item = (&'a String, &'a T)> + 'a>;

    fn into_iter(self) -> Self::IntoIter {
        Box::new(self.iter())
    }
}
