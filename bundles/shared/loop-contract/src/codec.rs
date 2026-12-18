//! Validate field lengths against the remaining slice before consuming them.
//! Untrusted length prefixes never drive a reservation.

use std::fmt;

/// Errors are independent of the host transport and its status codes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    /// A field or item count exceeds its wire width, or allocation failed.
    TooLarge,
    /// The message violates its schema.
    Invalid,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooLarge => "Loop message is too large",
            Self::Invalid => "invalid Loop message",
        })
    }
}

impl std::error::Error for Error {}

pub(super) struct Writer(Vec<u8>);

impl Writer {
    pub fn new(capacity: usize) -> Result<Self, Error> {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(capacity)
            .map_err(|_| Error::TooLarge)?;
        Ok(Self(bytes))
    }

    // Lengths include the u16 prefixes. Validate them before reserving the buffer.
    pub fn for_texts(header: usize, fields: &[&str]) -> Result<Self, Error> {
        let mut capacity = header;
        for text in fields {
            let len = u16::try_from(text.len()).map_err(|_| Error::TooLarge)?;
            capacity += 2 + usize::from(len);
        }
        Self::new(capacity)
    }

    pub fn finish(self) -> Vec<u8> {
        self.0
    }

    fn append(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.0
            .try_reserve(bytes.len())
            .map_err(|_| Error::TooLarge)?;
        self.0.extend_from_slice(bytes);
        Ok(())
    }

    pub fn byte(&mut self, value: u8) -> Result<(), Error> {
        self.append(&[value])
    }

    fn length(&mut self, value: usize) -> Result<(), Error> {
        let length = u16::try_from(value).map_err(|_| Error::TooLarge)?;
        self.append(&length.to_le_bytes())
    }

    pub fn text(&mut self, value: &str) -> Result<(), Error> {
        self.length(value.len())?;
        self.append(value.as_bytes())
    }

    pub fn texts(&mut self, values: &[String]) -> Result<(), Error> {
        self.length(values.len())?;
        for value in values {
            self.text(value)?;
        }
        Ok(())
    }
}

pub(super) struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    pub fn decode<T>(
        bytes: &'a [u8],
        read: impl FnOnce(&mut Self) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let mut reader = Reader(bytes);
        let value = read(&mut reader)?;
        if !reader.0.is_empty() {
            return Err(Error::Invalid);
        }
        Ok(value)
    }

    fn take<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let (bytes, rest) = self.0.split_first_chunk::<N>().ok_or(Error::Invalid)?;
        self.0 = rest;
        Ok(*bytes)
    }

    pub fn byte(&mut self) -> Result<u8, Error> {
        Ok(self.take::<1>()?[0])
    }

    pub fn boolean(&mut self) -> Result<bool, Error> {
        match self.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Error::Invalid),
        }
    }

    fn length(&mut self) -> Result<usize, Error> {
        Ok(u16::from_le_bytes(self.take()?).into())
    }

    pub fn text(&mut self) -> Result<&'a str, Error> {
        let len = self.length()?;
        let (bytes, rest) = self.0.split_at_checked(len).ok_or(Error::Invalid)?;
        self.0 = rest;
        std::str::from_utf8(bytes).map_err(|_| Error::Invalid)
    }

    pub fn texts(&mut self, mut push: impl FnMut(&'a str)) -> Result<(), Error> {
        let count = self.length()?;
        // Even an empty text field needs its own length prefix.
        if count > self.0.len() / 2 {
            return Err(Error::Invalid);
        }
        for _ in 0..count {
            push(self.text()?);
        }
        Ok(())
    }
}
