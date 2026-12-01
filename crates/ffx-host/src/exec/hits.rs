//! How often each import was called ([`crate::exec::Stats::imports`]).
//!
//! The executor counts at every import call (a game frame makes thousands),
//! so the counts are an array by the import's index, not a map keyed by
//! its `DLL!name` text (a string comparison down a `BTreeMap` was most of
//! an import call's cost). It reads as the `BTreeMap<String, u64>` it was:
//! a name is present once it has a count, and the names come out sorted.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// The bound imports' names by index ([`ImportHits`]).
#[derive(Debug, Default)]
pub struct ImportNames {
    names: Vec<String>,
    /// Each name's first index (the count of the name lives there).
    index: HashMap<String, usize>,
    /// Each index's name's first index.
    first: Vec<usize>,
}

impl ImportNames {
    /// The names, import `i` named `names[i]` (an unbound index: empty).
    /// An import of the same name at two indexes (`FFX.exe`'s and a
    /// DLL's) is one count, as the map by name it replaced had it: see
    /// [`ImportNames::first`].
    #[must_use]
    pub fn new(names: Vec<String>) -> Self {
        let mut index = HashMap::new();
        let mut first = Vec::with_capacity(names.len());
        for (i, n) in names.iter().enumerate() {
            if n.is_empty() {
                first.push(i);
            } else {
                first.push(*index.entry(n.clone()).or_insert(i));
            }
        }
        Self {
            names,
            index,
            first,
        }
    }

    /// The index import `i` counts at ([`ImportHits::hit`]): the first
    /// index of its name.
    #[must_use]
    pub fn first(&self, i: usize) -> usize {
        self.first.get(i).copied().unwrap_or(i)
    }
}

/// Call counts by import ([`Stats::imports`](crate::exec::Stats)).
#[derive(Debug, Default, Clone)]
pub struct ImportHits {
    names: Arc<ImportNames>,
    /// The counts by import index (zero: never called).
    dense: Vec<u64>,
    /// Counts of names that are no import of these names (merged in from
    /// another run's stats).
    extra: BTreeMap<String, u64>,
}

impl ImportHits {
    /// Counts by `names`' indexes.
    #[must_use]
    pub fn new(names: Arc<ImportNames>) -> Self {
        Self {
            dense: vec![0; names.names.len()],
            names,
            extra: BTreeMap::new(),
        }
    }

    /// One call of the import counted at `i`: an index
    /// [`ImportNames::first`] gave (two indexes of one name count at the
    /// first).
    #[inline]
    pub fn hit(&mut self, i: usize) {
        if let Some(n) = self.dense.get_mut(i) {
            *n += 1;
        }
    }

    /// `n` calls of the import named `name`.
    pub fn add(&mut self, name: &str, n: u64) {
        match self
            .names
            .index
            .get(name)
            .and_then(|&i| self.dense.get_mut(i))
        {
            Some(c) => *c += n,
            None => *self.extra.entry(name.to_string()).or_default() += n,
        }
    }

    /// The calls of the import named `name`, once it has any.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&u64> {
        let n = match self.names.index.get(name).and_then(|&i| self.dense.get(i)) {
            Some(n) => n,
            None => self.extra.get(name)?,
        };
        (*n != 0).then_some(n)
    }

    /// The imports with calls and their counts, by name.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &u64)> {
        let mut all: BTreeMap<&String, &u64> = self
            .names
            .names
            .iter()
            .zip(&self.dense)
            .filter(|(n, c)| **c != 0 && !n.is_empty())
            .collect();
        for (n, c) in &self.extra {
            if *c != 0 {
                all.insert(n, c);
            }
        }
        all.into_iter()
    }

    /// The counts of the imports with calls, by name.
    pub fn values(&self) -> impl Iterator<Item = &u64> {
        self.iter().map(|(_, n)| n)
    }

    /// How many imports have calls.
    #[must_use]
    pub fn len(&self) -> usize {
        self.iter().count()
    }

    /// Whether none has.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.dense.iter().all(|&n| n == 0) && self.extra.values().all(|&n| n == 0)
    }

    /// Keeps the imports `keep` says to (it may change a count), as
    /// `BTreeMap::retain`.
    pub fn retain(&mut self, mut keep: impl FnMut(&String, &mut u64) -> bool) {
        let Self {
            names,
            dense,
            extra,
        } = self;
        // (in name order, as the map's)
        let mut order: Vec<usize> = (0..dense.len())
            .filter(|&i| dense[i] != 0 && !names.names[i].is_empty())
            .collect();
        order.sort_by(|&a, &b| names.names[a].cmp(&names.names[b]));
        for i in order {
            if !keep(&names.names[i], &mut dense[i]) {
                dense[i] = 0;
            }
        }
        extra.retain(|k, v| *v == 0 || keep(k, v));
    }
}

impl PartialEq for ImportHits {
    fn eq(&self, other: &Self) -> bool {
        self.iter().eq(other.iter())
    }
}

impl<'a> IntoIterator for &'a ImportHits {
    type Item = (&'a String, &'a u64);
    type IntoIter = Box<dyn Iterator<Item = (&'a String, &'a u64)> + 'a>;
    fn into_iter(self) -> Self::IntoIter {
        Box::new(self.iter())
    }
}

impl std::ops::Index<&str> for ImportHits {
    type Output = u64;
    fn index(&self, name: &str) -> &u64 {
        self.get(name).expect("an import with calls")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rng(seed: u32) -> impl FnMut() -> u32 {
        let mut x = seed | 1;
        move || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x
        }
    }

    /// The counts against the `BTreeMap<String, u64>` they replaced:
    /// hits by index, adds by name (also of names no import has), merges,
    /// `retain`, and every read.
    #[test]
    fn import_hits_match_a_btree_map() {
        let mut next = rng(0xdead_beef);
        let names: Vec<String> = (0..120)
            .map(|i| match i % 3 {
                0 => format!("KERNEL32.dll!Fn{}", 119 - i),
                // (the same name at several indexes: `FFX.exe`'s import and
                // a DLL's of it)
                1 => format!("MSVCR110.dll!f{}", i % 20),
                _ => format!("MSVCR110.dll!memcpy{i}"),
            })
            .collect();
        let table = Arc::new(ImportNames::new(names.clone()));
        let mut hits = ImportHits::new(Arc::clone(&table));
        let mut model: BTreeMap<String, u64> = BTreeMap::new();
        for step in 0..30_000u32 {
            match next() % 8 {
                0..=4 => {
                    let i = (next() % 120) as usize;
                    hits.hit(table.first(i));
                    *model.entry(names[i].clone()).or_default() += 1;
                }
                5 => {
                    let name = if next().is_multiple_of(4) {
                        format!("OTHER.dll!x{}", next() % 9)
                    } else {
                        names[(next() % 120) as usize].clone()
                    };
                    let n = u64::from(next() % 4);
                    hits.add(&name, n);
                    if n != 0 {
                        *model.entry(name).or_default() += n;
                    }
                }
                6 => {
                    // a merged-in copy
                    let mut other = ImportHits::new(Arc::clone(&table));
                    other.hit(table.first(3));
                    other.add("OTHER.dll!x1", 2);
                    for (k, v) in &other {
                        hits.add(k, *v);
                    }
                    *model.entry(names[3].clone()).or_default() += 1;
                    *model.entry("OTHER.dll!x1".into()).or_default() += 2;
                }
                _ => {
                    if step % 5000 == 7 {
                        let mut a = hits.clone();
                        let mut b = model.clone();
                        let drop_it = |k: &String, v: &mut u64| {
                            *v += 1;
                            !k.ends_with('3')
                        };
                        a.retain(drop_it);
                        b.retain(drop_it);
                        let got: Vec<_> = a.iter().map(|(k, v)| (k.clone(), *v)).collect();
                        let want: Vec<_> = b.iter().map(|(k, v)| (k.clone(), *v)).collect();
                        assert_eq!(got, want);
                    }
                }
            }
            if step % 499 == 0 {
                let got: Vec<_> = hits.iter().map(|(k, v)| (k.clone(), *v)).collect();
                let want: Vec<_> = model.iter().map(|(k, v)| (k.clone(), *v)).collect();
                assert_eq!(got, want, "step {step}");
                assert_eq!(hits.len(), model.len());
                assert_eq!(hits.is_empty(), model.is_empty());
                assert_eq!(hits.values().sum::<u64>(), model.values().sum::<u64>());
                for n in names
                    .iter()
                    .map(String::as_str)
                    .chain(["OTHER.dll!x1", "zz"])
                {
                    assert_eq!(hits.get(n), model.get(n), "{n}");
                    if let Some(c) = model.get(n) {
                        assert_eq!(hits[n], *c);
                    }
                }
            }
        }
        // two runs' counts compare as the maps do
        assert_eq!(hits, hits.clone());
        let mut more = hits.clone();
        more.hit(0);
        assert_ne!(hits, more);
        assert!(ImportHits::default().is_empty());
        // the names that came twice have one first index
        assert!((0..120).any(|i| table.first(i) != i));
        assert!((0..120).all(|i| names[table.first(i)] == names[i]));
    }
}
