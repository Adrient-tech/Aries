//! A minimal binary codec. Integers are little endian; strings and byte
//! strings carry a `u32` length; `Vec<T>` carries a `u32` count.

use std::fmt;

/// Why a message could not be decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// The message ended before the value was complete.
    Short,
    /// A length or count is larger than the data that follows it.
    TooLong,
    /// A string was not valid UTF-8.
    Utf8,
    /// An enum tag this version does not know.
    BadTag(u8),
    /// Bytes were left over after the message.
    Trailing,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Short => write!(f, "message too short"),
            Self::TooLong => write!(f, "length larger than the message"),
            Self::Utf8 => write!(f, "invalid UTF-8"),
            Self::BadTag(tag) => write!(f, "unknown tag {tag}"),
            Self::Trailing => write!(f, "unexpected trailing bytes"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Appends values to a buffer.
#[derive(Default)]
pub struct Encoder {
    buf: Vec<u8>,
}

impl Encoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts a buffer that already holds a 4-byte length slot, filled in by
    /// [`Encoder::finish_framed`]. Used by `Channel` to send header and body in one write.
    pub(crate) fn framed() -> Self {
        Self { buf: vec![0; 4] }
    }

    pub fn u8(&mut self, value: u8) -> &mut Self {
        self.buf.push(value);
        self
    }

    pub fn bool(&mut self, value: bool) -> &mut Self {
        self.u8(u8::from(value))
    }

    pub fn u32(&mut self, value: u32) -> &mut Self {
        self.buf.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn u64(&mut self, value: u64) -> &mut Self {
        self.buf.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn i32(&mut self, value: i32) -> &mut Self {
        self.buf.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn i64(&mut self, value: i64) -> &mut Self {
        self.buf.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn f64(&mut self, value: f64) -> &mut Self {
        self.buf.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn bytes(&mut self, value: &[u8]) -> &mut Self {
        self.u32(value.len() as u32);
        self.buf.extend_from_slice(value);
        self
    }

    pub fn str(&mut self, value: &str) -> &mut Self {
        self.bytes(value.as_bytes())
    }

    pub fn put<T: Wire>(&mut self, value: &T) -> &mut Self {
        value.encode(self);
        self
    }

    pub fn finish(self) -> Vec<u8> {
        self.buf
    }

    pub(crate) fn finish_framed(mut self) -> Vec<u8> {
        let body = (self.buf.len() - 4) as u32;
        self.buf[..4].copy_from_slice(&body.to_le_bytes());
        self.buf
    }
}

/// Reads values from a received message.
pub struct Decoder<'a> {
    data: &'a [u8],
}

impl<'a> Decoder<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data }
    }

    /// Bytes not read yet.
    pub fn remaining(&self) -> usize {
        self.data.len()
    }

    /// The next byte without consuming it (for messages that branch on a tag).
    pub fn peek_u8(&self) -> Option<u8> {
        self.data.first().copied()
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8], DecodeError> {
        if self.data.len() < count {
            return Err(DecodeError::Short);
        }
        let (head, tail) = self.data.split_at(count);
        self.data = tail;
        Ok(head)
    }

    pub fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }

    pub fn bool(&mut self) -> Result<bool, DecodeError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(DecodeError::BadTag(other)),
        }
    }

    pub fn u32(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    pub fn u64(&mut self) -> Result<u64, DecodeError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    pub fn i32(&mut self) -> Result<i32, DecodeError> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    pub fn i64(&mut self) -> Result<i64, DecodeError> {
        Ok(i64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    pub fn f64(&mut self) -> Result<f64, DecodeError> {
        Ok(f64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    /// A length-prefixed byte string, borrowed from the message.
    pub fn bytes(&mut self) -> Result<&'a [u8], DecodeError> {
        let length = self.u32()? as usize;
        if length > self.data.len() {
            return Err(DecodeError::TooLong);
        }
        self.take(length)
    }

    pub fn string(&mut self) -> Result<String, DecodeError> {
        std::str::from_utf8(self.bytes()?)
            .map(str::to_owned)
            .map_err(|_| DecodeError::Utf8)
    }

    pub fn get<T: Wire>(&mut self) -> Result<T, DecodeError> {
        T::decode(self)
    }

    /// Fails when bytes remain. Call after the last field of a message.
    pub fn finish(&self) -> Result<(), DecodeError> {
        if self.data.is_empty() {
            Ok(())
        } else {
            Err(DecodeError::Trailing)
        }
    }
}

/// A type that can be written to and read from a message.
pub trait Wire: Sized {
    fn encode(&self, out: &mut Encoder);
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError>;

    /// Encodes into a fresh buffer (mostly for tests).
    fn to_bytes(&self) -> Vec<u8> {
        let mut out = Encoder::new();
        self.encode(&mut out);
        out.finish()
    }

    /// Decodes one value and requires the whole slice to be used.
    fn from_bytes(data: &[u8]) -> Result<Self, DecodeError> {
        let mut input = Decoder::new(data);
        let value = Self::decode(&mut input)?;
        input.finish()?;
        Ok(value)
    }
}

macro_rules! wire_scalar {
    ($ty:ty, $put:ident, $get:ident) => {
        impl Wire for $ty {
            fn encode(&self, out: &mut Encoder) {
                out.$put(*self);
            }
            fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
                input.$get()
            }
        }
    };
}

wire_scalar!(u8, u8, u8);
wire_scalar!(bool, bool, bool);
wire_scalar!(u32, u32, u32);
wire_scalar!(u64, u64, u64);
wire_scalar!(i32, i32, i32);
wire_scalar!(i64, i64, i64);
wire_scalar!(f64, f64, f64);

impl Wire for String {
    fn encode(&self, out: &mut Encoder) {
        out.str(self);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        input.string()
    }
}

/// Owned byte string, written as one length-prefixed block (a plain
/// `Vec<u8>` would be written element by element).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bytes(pub Vec<u8>);

impl Wire for Bytes {
    fn encode(&self, out: &mut Encoder) {
        out.bytes(&self.0);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(Self(input.bytes()?.to_vec()))
    }
}

impl<T: Wire> Wire for Option<T> {
    fn encode(&self, out: &mut Encoder) {
        match self {
            None => {
                out.u8(0);
            }
            Some(value) => {
                out.u8(1);
                value.encode(out);
            }
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        match input.u8()? {
            0 => Ok(None),
            1 => Ok(Some(T::decode(input)?)),
            other => Err(DecodeError::BadTag(other)),
        }
    }
}

impl<T: Wire> Wire for Vec<T> {
    fn encode(&self, out: &mut Encoder) {
        out.u32(self.len() as u32);
        for item in self {
            item.encode(out);
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        let count = input.u32()? as usize;
        // Every element takes at least one byte, so a bigger count is a lie.
        if count > input.remaining() {
            return Err(DecodeError::TooLong);
        }
        let mut items = Vec::with_capacity(count);
        for _ in 0..count {
            items.push(T::decode(input)?);
        }
        Ok(items)
    }
}

impl<A: Wire, B: Wire> Wire for (A, B) {
    fn encode(&self, out: &mut Encoder) {
        self.0.encode(out);
        self.1.encode(out);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok((A::decode(input)?, B::decode(input)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_nested_values() {
        let value: (String, Vec<(String, Option<u64>)>) = (
            "héllo".into(),
            vec![("a".into(), Some(7)), ("b".into(), None)],
        );
        let bytes = value.to_bytes();
        assert_eq!(<(String, Vec<(String, Option<u64>)>)>::from_bytes(&bytes).unwrap(), value);
    }

    #[test]
    fn rejects_lying_lengths() {
        // A string that claims 1 GiB but carries 2 bytes.
        let mut bad = Vec::new();
        bad.extend_from_slice(&(1u32 << 30).to_le_bytes());
        bad.extend_from_slice(b"ab");
        assert_eq!(String::from_bytes(&bad), Err(DecodeError::TooLong));
        // A vector count larger than the bytes left.
        let mut bad = Vec::new();
        bad.extend_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Vec::<u8>::from_bytes(&bad), Err(DecodeError::TooLong));
    }

    #[test]
    fn rejects_trailing_bytes_and_short_input() {
        assert_eq!(u32::from_bytes(&[1, 0, 0, 0, 9]), Err(DecodeError::Trailing));
        assert_eq!(u32::from_bytes(&[1, 0]), Err(DecodeError::Short));
    }
}
