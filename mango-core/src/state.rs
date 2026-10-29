//! Save states (M4-DESIGN): the machine as bytes and back.
//!
//! Layout, little-endian: the magic `MNGOCORE`, the version, the game (the disc's six-byte ID, or
//! zeros for a DOL), then sections, each a four-byte tag, a u32 length and its fields in a fixed
//! order. A state from another version or another game, or one whose sections do not parse to
//! their exact lengths, is refused and the machine left as it was. The renderer's part (its EFB,
//! side state and pictures) is a section the renderer writes itself. Not kept: what only probes
//! read (I/O traces and logs), and what loading rebuilds (the RAM fast-path bound, the written
//! pages, which loading marks all written).

use std::collections::VecDeque;

/// Bumped whenever any section's layout changes.
pub const VERSION: u32 = 10;
pub const MAGIC: &[u8; 8] = b"MNGOCORE";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateError {
    NotAState,
    Version(u32),
    OtherGame([u8; 6]),
    Section([u8; 4]),
    Short,
    /// The renderer could not read its part back (saving only).
    Renderer(String),
}

impl std::fmt::Display for StateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StateError::NotAState => write!(f, "not a Mango state"),
            StateError::Version(v) => write!(f, "a state from version {v} (this is {VERSION})"),
            StateError::OtherGame(id) => write!(f, "a state for another game ({})", String::from_utf8_lossy(id)),
            StateError::Section(t) => write!(f, "section {} does not match", String::from_utf8_lossy(t)),
            StateError::Short => write!(f, "the state ends early"),
            StateError::Renderer(e) => write!(f, "the renderer's part could not be read: {e}"),
        }
    }
}

impl std::error::Error for StateError {}

pub struct Writer {
    pub buf: Vec<u8>,
}

impl Writer {
    pub fn new() -> Self {
        Writer { buf: Vec::new() }
    }

    /// A section: its tag, a length filled in after `f` writes its fields.
    pub fn section(&mut self, tag: &[u8; 4], f: impl FnOnce(&mut Writer)) {
        self.buf.extend_from_slice(tag);
        let at = self.buf.len();
        self.buf.extend_from_slice(&[0; 4]);
        f(self);
        let len = (self.buf.len() - at - 4) as u32;
        self.buf[at..at + 4].copy_from_slice(&len.to_le_bytes());
    }

    pub fn bytes(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }
}

impl Default for Writer {
    fn default() -> Self {
        Self::new()
    }
}

pub struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Reader { data, at: 0 }
    }

    pub fn take(&mut self, n: usize) -> Result<&'a [u8], StateError> {
        let end = self.at.checked_add(n).filter(|&e| e <= self.data.len()).ok_or(StateError::Short)?;
        let s = &self.data[self.at..end];
        self.at = end;
        Ok(s)
    }

    /// A section with tag `tag`, read by `f`, which must use exactly its length.
    pub fn section(&mut self, tag: &[u8; 4], f: impl FnOnce(&mut Reader<'a>) -> Result<(), StateError>) -> Result<(), StateError> {
        let bad = || StateError::Section(*tag);
        if self.take(4).map_err(|_| bad())? != tag {
            return Err(bad());
        }
        let len = u32::from_le_bytes(self.take(4).map_err(|_| bad())?.try_into().unwrap()) as usize;
        let mut inner = Reader::new(self.take(len).map_err(|_| bad())?);
        f(&mut inner).map_err(|_| bad())?;
        if inner.at != len {
            return Err(bad());
        }
        Ok(())
    }

    pub fn remaining(&self) -> usize {
        self.data.len() - self.at
    }

    pub fn done(&self) -> bool {
        self.at == self.data.len()
    }
}

/// Something a state holds: written and read back in the same order.
pub trait Field {
    fn put(&self, w: &mut Writer);
    fn get(&mut self, r: &mut Reader) -> Result<(), StateError>;

    /// A run of them (a Vec's elements): one at a time, unless the type does better (bytes).
    fn put_slice(s: &[Self], w: &mut Writer)
    where
        Self: Sized,
    {
        for x in s {
            x.put(w);
        }
    }

    fn get_vec(n: usize, r: &mut Reader) -> Result<Vec<Self>, StateError>
    where
        Self: Sized + Default,
    {
        let mut v = Vec::with_capacity(n.min(1 << 16));
        for _ in 0..n {
            let mut x = Self::default();
            x.get(r)?;
            v.push(x);
        }
        Ok(v)
    }
}

macro_rules! int_field {
    ($($t:ty),*) => {$(
        impl Field for $t {
            fn put(&self, w: &mut Writer) {
                w.buf.extend_from_slice(&self.to_le_bytes());
            }
            fn get(&mut self, r: &mut Reader) -> Result<(), StateError> {
                *self = <$t>::from_le_bytes(r.take(std::mem::size_of::<$t>())?.try_into().unwrap());
                Ok(())
            }
        }
    )*};
}
int_field!(u16, u32, u64, i8, i16, i32, i64);

impl Field for u8 {
    fn put(&self, w: &mut Writer) {
        w.buf.push(*self);
    }
    fn get(&mut self, r: &mut Reader) -> Result<(), StateError> {
        *self = r.take(1)?[0];
        Ok(())
    }
    fn put_slice(s: &[u8], w: &mut Writer) {
        w.buf.extend_from_slice(s);
    }
    fn get_vec(n: usize, r: &mut Reader) -> Result<Vec<u8>, StateError> {
        Ok(r.take(n)?.to_vec())
    }
}

impl Field for usize {
    fn put(&self, w: &mut Writer) {
        (*self as u64).put(w);
    }
    fn get(&mut self, r: &mut Reader) -> Result<(), StateError> {
        let mut v = 0u64;
        v.get(r)?;
        *self = v as usize;
        Ok(())
    }
}

impl Field for bool {
    fn put(&self, w: &mut Writer) {
        (*self as u8).put(w);
    }
    fn get(&mut self, r: &mut Reader) -> Result<(), StateError> {
        let mut v = 0u8;
        v.get(r)?;
        *self = v != 0;
        Ok(())
    }
}

impl<T: Field, const N: usize> Field for [T; N] {
    fn put(&self, w: &mut Writer) {
        for x in self {
            x.put(w);
        }
    }
    fn get(&mut self, r: &mut Reader) -> Result<(), StateError> {
        for x in self {
            x.get(r)?;
        }
        Ok(())
    }
}

impl<T: Field + Default> Field for Vec<T> {
    fn put(&self, w: &mut Writer) {
        self.len().put(w);
        T::put_slice(self, w);
    }
    fn get(&mut self, r: &mut Reader) -> Result<(), StateError> {
        let mut n = 0usize;
        n.get(r)?;
        // Every element is at least a byte: a length past the data is a bad state, not an
        // allocation.
        if n > r.data.len() - r.at {
            return Err(StateError::Short);
        }
        *self = T::get_vec(n, r)?;
        Ok(())
    }
}

impl<T: Field + Default> Field for VecDeque<T> {
    fn put(&self, w: &mut Writer) {
        self.len().put(w);
        for x in self {
            x.put(w);
        }
    }
    fn get(&mut self, r: &mut Reader) -> Result<(), StateError> {
        let mut v: Vec<T> = Vec::new();
        v.get(r)?;
        *self = v.into();
        Ok(())
    }
}

impl<T: Field + Default> Field for Option<T> {
    fn put(&self, w: &mut Writer) {
        self.is_some().put(w);
        if let Some(x) = self {
            x.put(w);
        }
    }
    fn get(&mut self, r: &mut Reader) -> Result<(), StateError> {
        let mut some = false;
        some.get(r)?;
        *self = if some {
            let mut x = T::default();
            x.get(r)?;
            Some(x)
        } else {
            None
        };
        Ok(())
    }
}

impl<A: Field, B: Field> Field for (A, B) {
    fn put(&self, w: &mut Writer) {
        self.0.put(w);
        self.1.put(w);
    }
    fn get(&mut self, r: &mut Reader) -> Result<(), StateError> {
        self.0.get(r)?;
        self.1.get(r)
    }
}

impl<A: Field, B: Field, C: Field> Field for (A, B, C) {
    fn put(&self, w: &mut Writer) {
        self.0.put(w);
        self.1.put(w);
        self.2.put(w);
    }
    fn get(&mut self, r: &mut Reader) -> Result<(), StateError> {
        self.0.get(r)?;
        self.1.get(r)?;
        self.2.get(r)
    }
}

/// `Field` for a struct, by its fields in order (private ones too: invoke it in the struct's
/// own module).
#[macro_export]
macro_rules! fields {
    ($t:ty { $($f:ident),* $(,)? }) => {
        impl $crate::state::Field for $t {
            fn put(&self, w: &mut $crate::state::Writer) {
                $( $crate::state::Field::put(&self.$f, w); )*
            }
            fn get(&mut self, r: &mut $crate::state::Reader) -> Result<(), $crate::state::StateError> {
                $( $crate::state::Field::get(&mut self.$f, r)?; )*
                Ok(())
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default, Debug, PartialEq)]
    struct T {
        a: u32,
        b: Vec<u8>,
        c: Option<(u16, bool)>,
        d: [u64; 3],
        e: VecDeque<u32>,
    }
    crate::fields!(T { a, b, c, d, e });

    #[test]
    fn fields_round_trip_and_sections_check_their_length() {
        let t = T { a: 7, b: vec![1, 2, 3], c: Some((9, true)), d: [1, 2, 3], e: [4, 5].into() };
        let mut w = Writer::new();
        w.section(b"TEST", |w| t.put(w));
        let mut u = T::default();
        let mut r = Reader::new(&w.buf);
        r.section(b"TEST", |r| u.get(r)).unwrap();
        assert!(r.done());
        assert_eq!(u, t);
        // A wrong tag, a truncation, a length past the data: refused.
        assert_eq!(Reader::new(&w.buf).section(b"NOPE", |r| u.get(r)), Err(StateError::Section(*b"NOPE")));
        assert!(Reader::new(&w.buf[..w.buf.len() - 1]).section(b"TEST", |r| u.get(r)).is_err());
        let mut bad = w.buf.clone();
        bad[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(Reader::new(&bad).section(b"TEST", |r| u.get(r)).is_err());
    }
}
