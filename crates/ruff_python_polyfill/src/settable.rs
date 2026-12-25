//! The hash table of a CPython `set`, as far as it decides the order in which
//! a set gives its items.
//!
//! A set has no order that a program may rely on, yet a program gets one, and
//! for integers it is the same on every run: `hash(n)` is `n`, so the place of
//! an item follows from the items that were put in and taken out before. Odoo
//! reads records in that order, as in `self.browse(ids)` of a set of ids, and
//! what it writes then is in that order too. This is that table: its size, how
//! it is probed, what a removal leaves behind and when it is made anew.

use crate::value::{Key, Value};

/// How many slots after the first are looked at before the next jump.
const LINEAR_PROBES: usize = 9;
const PERTURB_SHIFT: u32 = 5;
/// The slots of an empty set.
const SMALLEST: usize = 8;

/// What `hash()` gives for a value whose hash is the same on every run of
/// CPython 3.12: an integer, and a float that is one. A text hashes
/// differently on every run, so a set that holds one has no order to follow.
pub(crate) fn hash_of(value: &Value) -> Option<i64> {
    // `hash(n)` is `n` modulo 2**61 - 1 with the sign of `n`, and never -1.
    const MODULUS: i128 = (1 << 61) - 1;
    let number = match value {
        Value::Int(i) => i128::from(*i),
        Value::Bool(b) => i128::from(*b),
        #[expect(
            clippy::cast_possible_truncation,
            reason = "checked: the value is integral and in range"
        )]
        Value::Float(f)
            if f.fract() == 0.0
                && (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(f) =>
        {
            i128::from(*f as i64)
        }
        _ => return None,
    };
    let hash = number.signum() * (number.abs() % MODULUS);
    i64::try_from(if hash == -1 { -2 } else { hash }).ok()
}

#[derive(Debug, Clone)]
enum Slot {
    /// Never used.
    Empty,
    /// An item was here and was removed: a search goes on past it.
    Dummy,
    Full(i64, Key),
}

/// What putting an item into the table did to the order of the others.
pub(crate) enum Added {
    /// It was there already.
    Known,
    /// It took a slot, and so many items are before it now.
    At(usize),
    /// The table was made anew: every item may have another place.
    Moved,
}

#[derive(Debug, Clone)]
pub(crate) struct Table {
    slots: Vec<Slot>,
    /// The slots that are full or were.
    fill: usize,
    /// The slots that are full.
    used: usize,
}

impl Default for Table {
    fn default() -> Self {
        Self {
            slots: vec![Slot::Empty; SMALLEST],
            fill: 0,
            used: 0,
        }
    }
}

/// The slots in the order in which CPython looks at them for a hash.
struct Probe {
    mask: usize,
    perturb: u64,
    at: usize,
    /// How many of the slots right after `at` are still to be looked at.
    left: usize,
    next: usize,
}

impl Probe {
    fn new(hash: i64, mask: usize) -> Self {
        let perturb = hash.cast_unsigned();
        #[expect(
            clippy::cast_possible_truncation,
            reason = "only the low bits are kept, as the mask says"
        )]
        let at = perturb as usize & mask;
        let mut probe = Self {
            mask,
            perturb,
            at,
            left: 0,
            next: at,
        };
        probe.run_from(at);
        probe
    }

    fn run_from(&mut self, at: usize) {
        self.at = at;
        self.next = at;
        self.left = if at + LINEAR_PROBES <= self.mask {
            LINEAR_PROBES + 1
        } else {
            1
        };
    }
}

impl Iterator for Probe {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        if self.left == 0 {
            self.perturb >>= PERTURB_SHIFT;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "only the low bits are kept, as the mask says"
            )]
            let jump = self.perturb as usize;
            let at = self.at.wrapping_mul(5).wrapping_add(1).wrapping_add(jump) & self.mask;
            self.run_from(at);
        }
        self.left -= 1;
        self.next += 1;
        Some(self.next - 1)
    }
}

impl Table {
    fn mask(&self) -> usize {
        self.slots.len() - 1
    }

    /// The items in the order of the table.
    pub(crate) fn keys(&self) -> impl Iterator<Item = &Key> {
        self.slots.iter().filter_map(|slot| match slot {
            Slot::Full(_, key) => Some(key),
            _ => None,
        })
    }

    fn full(&self) -> Vec<(i64, Key)> {
        let full = self.slots.iter().filter_map(|slot| match slot {
            Slot::Full(hash, key) => Some((*hash, key.clone())),
            _ => None,
        });
        full.collect()
    }

    /// The slot of an item, if it is there.
    fn find(&self, hash: i64, key: &Key) -> Option<usize> {
        for at in Probe::new(hash, self.mask()) {
            match &self.slots[at] {
                Slot::Empty => return None,
                Slot::Full(other, known) if *other == hash && known == key => return Some(at),
                _ => {}
            }
        }
        None
    }

    pub(crate) fn contains(&self, hash: i64, key: &Key) -> bool {
        self.find(hash, key).is_some()
    }

    /// How many items are before a slot.
    fn before(&self, at: usize) -> usize {
        let full = |slot: &&Slot| matches!(slot, Slot::Full(..));
        self.slots[..at].iter().filter(full).count()
    }

    pub(crate) fn add(&mut self, hash: i64, key: Key) -> Added {
        // The last slot that an item was removed from, on the way to the
        // first one that was never used, is taken before that one.
        let mut freed = None;
        let mut unused = 0;
        for at in Probe::new(hash, self.mask()) {
            match &self.slots[at] {
                Slot::Empty => {
                    unused = at;
                    break;
                }
                Slot::Dummy => freed = Some(at),
                Slot::Full(other, known) if *other == hash && *known == key => {
                    return Added::Known;
                }
                Slot::Full(..) => {}
            }
        }
        self.used += 1;
        if let Some(at) = freed {
            self.slots[at] = Slot::Full(hash, key);
            return Added::At(self.before(at));
        }
        self.fill += 1;
        self.slots[unused] = Slot::Full(hash, key);
        if self.fill * 5 < self.mask() * 3 {
            return Added::At(self.before(unused));
        }
        self.resize(self.grown());
        Added::Moved
    }

    /// The size that a table which is too full asks for.
    fn grown(&self) -> usize {
        if self.used > 50_000 {
            self.used * 2
        } else {
            self.used * 4
        }
    }

    /// Put an item into a table that does not have it and has no removed ones.
    fn place(&mut self, hash: i64, key: Key) {
        let at = Probe::new(hash, self.mask()).find(|at| matches!(self.slots[*at], Slot::Empty));
        if let Some(at) = at {
            self.slots[at] = Slot::Full(hash, key);
        }
    }

    /// A new table for more than `least` items, with the items of the old one
    /// in the order of its slots.
    fn resize(&mut self, least: usize) {
        let mut size = SMALLEST;
        while size <= least {
            size <<= 1;
        }
        let old = self.full();
        self.slots = vec![Slot::Empty; size];
        self.fill = self.used;
        for (hash, key) in old {
            self.place(hash, key);
        }
    }

    /// Whether the item was there.
    pub(crate) fn discard(&mut self, hash: i64, key: &Key) -> bool {
        let Some(at) = self.find(hash, key) else {
            return false;
        };
        self.slots[at] = Slot::Dummy;
        self.used -= 1;
        true
    }

    /// `set.update(other)` for another set: one new table at the start if it
    /// may get too full, not one after the other.
    pub(crate) fn merge(&mut self, other: &Self) {
        if other.used == 0 {
            return;
        }
        if (self.fill + other.used) * 5 >= self.mask() * 3 {
            self.resize((self.used + other.used) * 2);
        }
        if self.fill == 0 && self.mask() == other.mask() && other.fill == other.used {
            self.slots.clone_from(&other.slots);
            self.fill = other.fill;
            self.used = other.used;
            return;
        }
        if self.fill == 0 {
            for (hash, key) in other.full() {
                self.place(hash, key);
            }
            self.fill = other.used;
            self.used = other.used;
            return;
        }
        for (hash, key) in other.full() {
            self.add(hash, key);
        }
    }

    /// `set.update(d)` for a dictionary of so many keys, before they are put
    /// in: room for all of them at once.
    pub(crate) fn expect(&mut self, more: usize) {
        if (self.fill + more) * 5 >= self.mask() * 3 {
            self.resize((self.used + more) * 2);
        }
    }

    /// `set(other)`.
    pub(crate) fn copy(&self) -> Self {
        let mut new = Self::default();
        new.merge(self);
        new
    }

    /// `a & b`: the items of the smaller one that the other has, put in one
    /// after the other; of `b` when both are as large.
    pub(crate) fn intersection(&self, other: &Self) -> Self {
        let (walked, asked) = if other.used > self.used {
            (self, other)
        } else {
            (other, self)
        };
        let mut new = Self::default();
        for (hash, key) in walked.full() {
            if asked.contains(hash, &key) {
                new.add(hash, key);
            }
        }
        new
    }

    /// `a - b`.
    pub(crate) fn difference(&self, other: &Self) -> Self {
        // Of a set much larger than the other, a copy that loses items.
        if (self.used >> 2) > other.used {
            let mut new = self.copy();
            new.difference_update(other);
            return new;
        }
        let mut new = Self::default();
        for (hash, key) in self.full() {
            if !other.contains(hash, &key) {
                new.add(hash, key);
            }
        }
        new
    }

    /// `a -= b`, for another set than `a`.
    pub(crate) fn difference_update(&mut self, other: &Self) {
        let fewer;
        // Of a set much larger than this one, only what the two share.
        let other = if (other.used >> 3) > self.used {
            fewer = self.intersection(other);
            &fewer
        } else {
            other
        };
        for (hash, key) in other.full() {
            self.discard(hash, &key);
        }
        // More than a quarter of removed items are cleared away.
        if self.fill - self.used > self.mask() / 4 {
            self.resize(self.grown());
        }
    }

    /// `a ^= b`: each item of `b` is taken out, or put in if it was not there.
    pub(crate) fn symmetric_difference_update(&mut self, other: &Self) {
        for (hash, key) in other.full() {
            if !self.discard(hash, &key) {
                self.add(hash, key);
            }
        }
    }
}
