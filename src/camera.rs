use std::fmt;
use std::str::FromStr;

const MAGIC: &[u8] = b"RENT";

/// `RENT <seq> <timestamp> <camera_id> <rent_seconds>\n`
#[derive(Debug, PartialEq)]
pub struct Message {
    pub seq: u64,
    pub timestamp: u64,
    pub camera_id: u32,
    pub rent_seconds: u16,
}

// Display gives you to_string() for free, and also works with write!/writeln!
// straight into a `&mut [u8]` (via io::Write) without allocating.
// It writes no newline: use writeln! on the wire.
impl fmt::Display for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "RENT {} {} {} {}",
            self.seq, self.timestamp, self.camera_id, self.rent_seconds
        )
    }
}

#[derive(Debug, PartialEq)]
pub enum ParseError {
    BadMagic,
    Missing(&'static str),
    Invalid(&'static str),
    TrailingData,
}

pub struct NaiveMessageParser<'a> {
    data: &'a [u8],
}

impl<'a> NaiveMessageParser<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data }
    }

    pub fn parse(&mut self) -> Option<Result<Message, ParseError>> {
        if self.data.is_empty() {
            return None;
        }

        // Take one line and move past it *before* parsing it, so a bad
        // message can never stop the following ones from being read
        // (and can never make parse() return the same error forever).
        let line = match self.data.iter().position(|&b| b == b'\n') {
            Some(i) => {
                let line = &self.data[..i];
                self.data = &self.data[i + 1..];
                line
            }
            None => core::mem::take(&mut self.data),
        };

        Some(Self::message(line))
    }

    fn message(line: &[u8]) -> Result<Message, ParseError> {
        let mut fields = line.split(|&b| b == b' ');

        if fields.next() != Some(MAGIC) {
            return Err(ParseError::BadMagic);
        }
        let msg = Message {
            seq: field(&mut fields, "seq")?,
            timestamp: field(&mut fields, "timestamp")?,
            camera_id: field(&mut fields, "camera_id")?,
            rent_seconds: field(&mut fields, "rent_seconds")?,
        };
        if fields.next().is_some() {
            return Err(ParseError::TrailingData);
        }
        Ok(msg)
    }
}

fn field<'a, T: FromStr>(
    fields: &mut impl Iterator<Item = &'a [u8]>,
    name: &'static str,
) -> Result<T, ParseError> {
    let raw = fields.next().ok_or(ParseError::Missing(name))?;
    std::str::from_utf8(raw)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or(ParseError::Invalid(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn rent(seq: u64, timestamp: u64, camera_id: u32, rent_seconds: u16) -> Message {
        Message {
            seq,
            timestamp,
            camera_id,
            rent_seconds,
        }
    }

    #[test]
    fn test_roundtrip() {
        let msg = rent(0, 1, 12, 100);
        let parsed = NaiveMessageParser::new(msg.to_string().as_bytes())
            .parse()
            .unwrap()
            .unwrap();
        assert_eq!(msg, parsed);
    }

    #[test]
    fn test_roundtrip_into_buffer_without_allocating() {
        let msg = rent(7, 8, 9, 10);
        let mut buf = [0u8; 64];
        let mut cursor = &mut buf[..];
        writeln!(cursor, "{msg}").unwrap();
        let written = 64 - cursor.len();
        assert_eq!(&buf[..written], b"RENT 7 8 9 10\n");
    }

    #[test]
    fn test_parse() {
        let mut p = NaiveMessageParser::new(b"RENT 0 1 12 100\nRENT 1 3 34 102\n");
        assert_eq!(p.parse(), Some(Ok(rent(0, 1, 12, 100))));
        assert_eq!(p.parse(), Some(Ok(rent(1, 3, 34, 102))));
        assert_eq!(p.parse(), None);
    }

    #[test]
    fn test_bad_lines() {
        let mut p = NaiveMessageParser::new(b"RE\nRENT x 1 2 3\nRENT 1 2 3\nRENT 1 2 3 4 5\nRENT 1 2 3 4");
        assert_eq!(p.parse(), Some(Err(ParseError::BadMagic)));
        assert_eq!(p.parse(), Some(Err(ParseError::Invalid("seq"))));
        assert_eq!(p.parse(), Some(Err(ParseError::Missing("rent_seconds"))));
        assert_eq!(p.parse(), Some(Err(ParseError::TrailingData)));
        assert_eq!(p.parse(), Some(Ok(rent(1, 2, 3, 4))));
        assert_eq!(p.parse(), None);
    }
}
