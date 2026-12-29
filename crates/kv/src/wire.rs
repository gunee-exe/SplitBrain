//! Bounds-checked binary primitives: little-endian integers, `u32` length prefixes.
//!
//! They live in this crate because it is the lowest one that needs bytes (snapshots);
//! `sb-storage` builds the message and log codecs on top of them.
//!
//! Every value has exactly one encoding and readers reject all others, so anything that
//! decodes re-encodes to the same bytes. Readers treat input as hostile: a length is checked
//! against the bytes actually present before anything is allocated for it.
use crate::types::Reply;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodecError {
    /// The input ends before the value does, or declares more elements than could fit in it.
    UnexpectedEnd,
    TrailingBytes,
    InvalidTag {
        what: &'static str,
        tag: u8,
    },
    InvalidUtf8,
    /// Set or map elements that are not strictly ascending.
    Unordered(&'static str),
    BadMagic,
    UnsupportedVersion(u8),
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CodecError::UnexpectedEnd => write!(f, "input ends early"),
            CodecError::TrailingBytes => write!(f, "unexpected bytes after the value"),
            CodecError::InvalidTag { what, tag } => write!(f, "invalid {what} tag {tag}"),
            CodecError::InvalidUtf8 => write!(f, "string is not UTF-8"),
            CodecError::Unordered(what) => write!(f, "{what} are not strictly ascending"),
            CodecError::BadMagic => write!(f, "wrong magic number"),
            CodecError::UnsupportedVersion(v) => write!(f, "unsupported format version {v}"),
        }
    }
}

impl std::error::Error for CodecError {}

pub type Result<T> = std::result::Result<T, CodecError>;

#[derive(Default)]
pub struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    /// For callers that know roughly how much is coming. Growing from nothing is a good part of
    /// the cost of encoding something small.
    pub fn with_capacity(bytes: usize) -> Self {
        Self {
            buf: Vec::with_capacity(bytes),
        }
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    pub fn raw(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    pub fn u32(&mut self, v: u32) {
        self.raw(&v.to_le_bytes());
    }

    pub fn u64(&mut self, v: u64) {
        self.raw(&v.to_le_bytes());
    }

    pub fn bool(&mut self, v: bool) {
        self.u8(v.into());
    }

    /// The length prefix of a sequence.
    ///
    /// # Panics
    /// If it does not fit in 32 bits. Writing a wrapped length would corrupt data silently.
    pub fn count(&mut self, n: usize) {
        self.u32(u32::try_from(n).expect("sequence longer than u32::MAX cannot be encoded"));
    }

    pub fn bytes(&mut self, v: &[u8]) {
        self.count(v.len());
        self.raw(v);
    }

    pub fn str(&mut self, v: &str) {
        self.bytes(v.as_bytes());
    }

    pub fn option<T>(&mut self, v: Option<T>, put: impl FnOnce(&mut Self, T)) {
        self.bool(v.is_some());
        if let Some(v) = v {
            put(self, v);
        }
    }

    pub fn reply(&mut self, reply: &Reply) {
        match reply {
            Reply::Value(v) => {
                self.u8(0);
                self.option(v.as_deref(), Self::str);
            }
            Reply::Done => self.u8(1),
            Reply::Swapped(swapped) => {
                self.u8(2);
                self.bool(*swapped);
            }
        }
    }
}

pub struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Reader { rest: bytes }
    }

    /// Decodes a value that must span all of `bytes`.
    pub fn decode_all<T>(
        bytes: &'a [u8],
        decode: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let mut r = Reader::new(bytes);
        let value = decode(&mut r)?;
        if r.rest.is_empty() {
            Ok(value)
        } else {
            Err(CodecError::TrailingBytes)
        }
    }

    pub fn raw(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.rest.len() {
            return Err(CodecError::UnexpectedEnd);
        }
        let (head, rest) = self.rest.split_at(n);
        self.rest = rest;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut out = [0; N];
        out.copy_from_slice(self.raw(N)?);
        Ok(out)
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(u8::from_le_bytes(self.array()?))
    }

    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    pub fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    pub fn bool(&mut self) -> Result<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            tag => Err(CodecError::InvalidTag { what: "bool", tag }),
        }
    }

    /// The length prefix of a sequence whose elements take at least `min_size` bytes each.
    /// The result is bounded by the remaining input, so it is safe to reserve memory for.
    pub fn count(&mut self, min_size: usize) -> Result<usize> {
        let n = self.u32()? as usize;
        if n > self.rest.len() / min_size {
            return Err(CodecError::UnexpectedEnd);
        }
        Ok(n)
    }

    pub fn bytes(&mut self) -> Result<&'a [u8]> {
        let n = self.count(1)?;
        self.raw(n)
    }

    pub fn string(&mut self) -> Result<String> {
        let text = std::str::from_utf8(self.bytes()?).map_err(|_| CodecError::InvalidUtf8)?;
        Ok(text.to_owned())
    }

    pub fn option<T>(&mut self, get: impl FnOnce(&mut Self) -> Result<T>) -> Result<Option<T>> {
        if self.bool()? {
            get(self).map(Some)
        } else {
            Ok(None)
        }
    }

    pub fn reply(&mut self) -> Result<Reply> {
        match self.u8()? {
            0 => Ok(Reply::Value(self.option(Self::string)?)),
            1 => Ok(Reply::Done),
            2 => Ok(Reply::Swapped(self.bool()?)),
            tag => Err(CodecError::InvalidTag { what: "reply", tag }),
        }
    }
}
