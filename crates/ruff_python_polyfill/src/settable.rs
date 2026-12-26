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

/// SipHash-1-3 of some bytes with a key of zeros, which is how CPython 3.12
/// hashes bytes when `PYTHONHASHSEED=0` takes the randomness away.
fn siphash13(bytes: &[u8]) -> u64 {
    fn round(v: &mut [u64; 4]) {
        v[0] = v[0].wrapping_add(v[1]);
        v[2] = v[2].wrapping_add(v[3]);
        v[1] = v[1].rotate_left(13) ^ v[0];
        v[3] = v[3].rotate_left(16) ^ v[2];
        v[0] = v[0].rotate_left(32);
        v[2] = v[2].wrapping_add(v[1]);
        v[0] = v[0].wrapping_add(v[3]);
        v[1] = v[1].rotate_left(17) ^ v[2];
        v[3] = v[3].rotate_left(21) ^ v[0];
        v[2] = v[2].rotate_left(32);
    }
    let mut v = [
        0x736f_6d65_7073_6575_u64,
        0x646f_7261_6e64_6f6d,
        0x6c79_6765_6e65_7261,
        0x7465_6462_7974_6573,
    ];
    let (words, rest) = bytes.as_chunks::<8>();
    for word in words {
        let word = u64::from_le_bytes(*word);
        v[3] ^= word;
        round(&mut v);
        v[0] ^= word;
    }
    // The bytes that are left, and the length in the highest byte.
    let rest = rest.iter().rev();
    let last = rest.fold(0, |all, b| all << 8 | u64::from(*b)) | (bytes.len() as u64) << 56;
    v[3] ^= last;
    round(&mut v);
    v[0] ^= last;
    v[2] ^= 0xff;
    (0..3).for_each(|_| round(&mut v));
    (v[0] ^ v[1]) ^ (v[2] ^ v[3])
}

/// `hash(text)` of CPython 3.12 with `PYTHONHASHSEED=0`: of the characters as
/// CPython keeps them, in one, two or four bytes each, whichever the widest
/// of them needs.
fn text_hash(text: &str) -> i64 {
    if text.is_empty() {
        return 0;
    }
    let signed = |hash: u64| match i64::from_ne_bytes(hash.to_ne_bytes()) {
        -1 => -2,
        hash => hash,
    };
    // Most texts are ASCII, which CPython keeps as the bytes they are.
    if text.is_ascii() {
        return signed(siphash13(text.as_bytes()));
    }
    let widest = text.chars().map(u32::from).max().unwrap_or_default();
    let bytes: Vec<u8> = match widest {
        0..=0xff => text
            .chars()
            .map(|c| u32::from(c).to_le_bytes()[0])
            .collect(),
        0x100..=0xffff => {
            let pairs = text.chars().map(|c| u32::from(c).to_le_bytes());
            pairs.flat_map(|b| [b[0], b[1]]).collect()
        }
        _ => text
            .chars()
            .flat_map(|c| u32::from(c).to_le_bytes())
            .collect(),
    };
    signed(siphash13(&bytes))
}

/// What `hash()` gives for a value in CPython 3.12: an integer, a float that
/// is one, and a text. A text hashes differently on every run unless
/// `PYTHONHASHSEED` is set: its hash here is the one of `PYTHONHASHSEED=0`,
/// so that a set of texts has the order of a run that can be repeated.
pub(crate) fn hash_of(value: &Value) -> Option<i64> {
    // `hash(n)` is `n` modulo 2**61 - 1 with the sign of `n`, and never -1.
    const MODULUS: i128 = (1 << 61) - 1;
    let number = match value {
        Value::Str(text) | Value::Markup(text) => return Some(text_hash(text)),
        Value::Int(i) => i128::from(*i),
        Value::Bool(b) => i128::from(*b),
        // A member of an `IntEnum` is its number.
        Value::Instance(i) if i.number.is_some() => i128::from(i.number.unwrap_or_default()),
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

/// Whether an item of the table is the one asked for: the same object, as
/// CPython asks first, or one equal to it.
fn is_it(known: &Key, key: &Key) -> bool {
    crate::ops::is(&known.0, &key.0) || known == key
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
                Slot::Full(other, known) if *other == hash && is_it(known, key) => return Some(at),
                _ => {}
            }
        }
        None
    }

    pub(crate) fn contains(&self, hash: i64, key: &Key) -> bool {
        self.find(hash, key).is_some()
    }

    /// Whether the item is new.
    pub(crate) fn add(&mut self, hash: i64, key: Key) -> bool {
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
                Slot::Full(other, known) if *other == hash && is_it(known, &key) => return false,
                Slot::Full(..) => {}
            }
        }
        self.used += 1;
        if let Some(at) = freed {
            self.slots[at] = Slot::Full(hash, key);
            return true;
        }
        self.fill += 1;
        self.slots[unused] = Slot::Full(hash, key);
        if self.fill * 5 >= self.mask() * 3 {
            self.resize(self.grown());
        }
        true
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
        self.tidy();
    }

    /// A table of which more than a quarter are removed items is made anew.
    pub(crate) fn tidy(&mut self) {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// `PYTHONHASHSEED=0 python3.12 -c "print(hash(text))"`.
    #[test]
    fn a_text_hashes_as_in_cpython_without_randomness() {
        let known = [
            ("", 0),
            ("a", 4_644_417_185_603_328_019),
            ("abc", -4_594_863_902_769_663_758),
            ("payment_state", 5_904_249_261_373_346_317),
            ("exactly8", -7_020_876_967_557_843_569),
            ("nine char", 519_735_795_932_392_509),
            (
                "a longer text of more than sixteen bytes",
                2_697_759_004_767_251_095,
            ),
            // One byte for each character, then two, then four.
            ("caf\u{e9}", 137_524_001_917_817_222),
            ("\u{ff}", 3_476_900_567_878_811_119),
            ("\u{100}", 75_343_234_424_780_393),
            ("\u{20ac} uro", -3_923_655_949_318_862_083),
            ("sn\u{1F600}w", -673_307_699_730_653_730),
        ];
        for (text, hash) in known {
            assert_eq!(hash_of(&Value::str(text)), Some(hash), "{text:?}");
        }
    }
}
