use std::str::FromStr;

const MAGIC: &[u8] = b"BIRD";

#[derive(Debug, PartialEq)]
pub enum BirdType {
    Seagull,
    Pigeon,
    Hawk,
    Crow,
    Kookaburra,
    Rosella,
    Unknown,
}

impl FromStr for BirdType {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "SEAGULL" => Ok(Self::Seagull),
            "PIGEON" => Ok(Self::Pigeon),
            "HAWK" => Ok(Self::Hawk),
            "CROW" => Ok(Self::Crow),
            "KOOKABURRA" => Ok(Self::Kookaburra),
            "ROSELLA" => Ok(Self::Rosella),
            "UNKNOWN" => Ok(Self::Unknown),
            _ => Err("Invalid BirdType"),
        }
    }
}

#[derive(Debug, PartialEq)]
pub struct Message<'a> {
    pub seq: u64,
    pub timestamp: u64,
    pub bird_type: BirdType,
    pub latitude: f32,
    pub longitude: f32,
    pub comment: &'a str,
}

#[derive(Debug, PartialEq)]
pub enum ParseError {
    BadMagic,
    Missing(&'static str),
    Invalid(&'static str),
}

/// Parses `BIRD <seq> <timestamp> <lat> <lon> <TYPE> <comment>\n` lines.
/// The comment is the rest of the line and may contain spaces.
pub struct NaiveMessageParser<'a> {
    data: &'a [u8],
}

impl<'a> NaiveMessageParser<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data }
    }

    pub fn parse(&mut self) -> Option<Result<Message<'a>, ParseError>> {
        if self.data.is_empty() {
            return None;
        }

        // Take one line and move past it *before* parsing it, so a bad
        // message can never stop the following ones from being read.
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

    fn message(line: &'a [u8]) -> Result<Message<'a>, ParseError> {
        // 7 = magic + five fixed fields, then the rest of the line is the comment
        let mut fields = line.splitn(7, |&b| b == b' ');

        if fields.next() != Some(MAGIC) {
            return Err(ParseError::BadMagic);
        }
        let seq = field(&mut fields, "seq")?;
        let timestamp = field(&mut fields, "timestamp")?;
        let latitude = field(&mut fields, "latitude")?;
        let longitude = field(&mut fields, "longitude")?;
        let bird_type = field(&mut fields, "bird_type")?;
        let comment = match fields.next() {
            Some(c) => std::str::from_utf8(c).map_err(|_| ParseError::Invalid("comment"))?,
            None => "",
        };

        Ok(Message {
            seq,
            timestamp,
            bird_type,
            latitude,
            longitude,
            comment,
        })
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

    #[test]
    fn test_parse() {
        let raw_msg = "BIRD 0 1 12.73 100.23 PIGEON flying west
BIRD 1 34 102.73 10.23 SEAGULL flying south
";

        let mut p = NaiveMessageParser::new(raw_msg.as_bytes());

        let msg1 = p.parse();
        assert_eq!(
            msg1,
            Some(Ok(Message {
                seq: 0,
                timestamp: 1,
                bird_type: BirdType::Pigeon,
                latitude: 12.73,
                longitude: 100.23,
                comment: "flying west"
            }))
        );
        let msg2 = p.parse();
        assert_eq!(
            msg2,
            Some(Ok(Message {
                seq: 1,
                timestamp: 34,
                bird_type: BirdType::Seagull,
                latitude: 102.73,
                longitude: 10.23,
                comment: "flying south"
            }))
        );
        assert_eq!(p.parse(), None);
    }

    #[test]
    fn test_bad_line_does_not_eat_the_next_one() {
        let mut p = NaiveMessageParser::new(b"BIRD 0 nope\nBI\nBIRD 2 3 1.5 2.5 PIGEON hi\n");
        assert_eq!(p.parse(), Some(Err(ParseError::Invalid("timestamp"))));
        assert_eq!(p.parse(), Some(Err(ParseError::BadMagic)));
        assert_eq!(
            p.parse(),
            Some(Ok(Message {
                seq: 2,
                timestamp: 3,
                bird_type: BirdType::Pigeon,
                latitude: 1.5,
                longitude: 2.5,
                comment: "hi"
            }))
        );
        assert_eq!(p.parse(), None);
    }

    #[test]
    fn test_missing_field_and_no_newline() {
        let mut p = NaiveMessageParser::new(b"BIRD 0 1 1.5\n");
        assert_eq!(p.parse(), Some(Err(ParseError::Missing("longitude"))));

        let mut p = NaiveMessageParser::new(b"BIRD 0 1 1.5 2.5 SEAGULL");
        assert!(matches!(p.parse(), Some(Ok(m)) if m.comment.is_empty()));
    }
}
