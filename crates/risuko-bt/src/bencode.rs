use std::collections::{BTreeMap, HashSet};
use std::io::{self, Write};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("unexpected end of input at byte {0}")]
    UnexpectedEof(usize),
    #[error("unexpected byte {byte:#x} at position {pos}")]
    UnexpectedByte { byte: u8, pos: usize },
    #[error("integer parse error at position {pos}: {reason}")]
    BadInteger { pos: usize, reason: &'static str },
    #[error("byte string length parse error at position {pos}: {reason}")]
    BadLength { pos: usize, reason: &'static str },
    #[error("byte string too long at position {pos}: len={len}")]
    StringTooLong { pos: usize, len: u64 },
    #[error("dict keys out of order or duplicated at position {0}")]
    BadDictOrder(usize),
    #[error("dict key is not a byte string at position {0}")]
    NonStringDictKey(usize),
    #[error("trailing bytes after decoded value")]
    TrailingBytes,
    #[error("bencode input exceeds limit: len={len}, max={max}")]
    InputLimit { len: usize, max: usize },
    #[error("bencode nesting exceeds limit at position {pos}: max depth={max}")]
    DepthLimit { pos: usize, max: usize },
    #[error("bencode value count exceeds limit: max values={max}")]
    ValueLimit { max: usize },
    #[error("io error: {0}")]
    Io(#[from] io::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Int(i64),
    Bytes(Vec<u8>),
    List(Vec<Value>),
    Dict(Vec<(Vec<u8>, Value)>),
}

impl Value {
    pub fn as_int(&self) -> Option<i64> {
        if let Value::Int(v) = self {
            Some(*v)
        } else {
            None
        }
    }
    pub fn as_bytes(&self) -> Option<&[u8]> {
        if let Value::Bytes(v) = self {
            Some(v)
        } else {
            None
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        self.as_bytes().and_then(|b| std::str::from_utf8(b).ok())
    }
    pub fn as_list(&self) -> Option<&[Value]> {
        if let Value::List(v) = self {
            Some(v)
        } else {
            None
        }
    }
    pub fn as_dict(&self) -> Option<&[(Vec<u8>, Value)]> {
        if let Value::Dict(v) = self {
            Some(v)
        } else {
            None
        }
    }
    pub fn get(&self, key: &[u8]) -> Option<&Value> {
        self.as_dict()
            .and_then(|items| items.iter().find(|(k, _)| k == key).map(|(_, v)| v))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeLimits {
    pub max_input_len: usize,
    pub max_depth: usize,
    pub max_values: usize,
}

impl DecodeLimits {
    pub const fn new(max_input_len: usize, max_depth: usize, max_values: usize) -> Self {
        Self {
            max_input_len,
            max_depth,
            max_values,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Decoded {
    pub value: Value,
    pub span: std::ops::Range<usize>,
}

pub fn decode(input: &[u8]) -> Result<Decoded, Error> {
    let mut p = Parser::strict(input);
    p.parse_value(0)
}

pub fn decode_all(input: &[u8]) -> Result<Value, Error> {
    let d = decode(input)?;
    if d.span.end != input.len() {
        return Err(Error::TrailingBytes);
    }
    Ok(d.value)
}

// The value and the bytes of its `info` entry, for a torrent file
pub(crate) fn decode_torrent(
    input: &[u8],
) -> Result<(Value, Option<std::ops::Range<usize>>), Error> {
    let mut parser = Parser::strict(input);
    let decoded = parser.parse_value(0)?;
    if decoded.span.end != input.len() {
        return Err(Error::TrailingBytes);
    }
    Ok((decoded.value, parser.info_span))
}

pub fn decode_external(input: &[u8], limits: DecodeLimits) -> Result<Decoded, Error> {
    if input.len() > limits.max_input_len {
        return Err(Error::InputLimit {
            len: input.len(),
            max: limits.max_input_len,
        });
    }
    let mut p = Parser::external(input, limits);
    p.parse_value(0)
}

pub fn decode_all_external(input: &[u8], limits: DecodeLimits) -> Result<Value, Error> {
    let d = decode_external(input, limits)?;
    if !input[d.span.end..]
        .iter()
        .all(|byte| byte.is_ascii_whitespace())
    {
        return Err(Error::TrailingBytes);
    }
    Ok(d.value)
}

const MAX_STRICT_DEPTH: usize = 256;
const MAX_STRICT_VALUES: usize = 4_194_304;
const STRICT: DecodeLimits = DecodeLimits::new(usize::MAX, MAX_STRICT_DEPTH, MAX_STRICT_VALUES);

#[derive(Clone, Copy, PartialEq, Eq)]
enum DictMode {
    Canonical,
    Relaxed,
}

struct Parser<'a> {
    buf: &'a [u8],
    pos: usize,
    dict_mode: DictMode,
    limits: DecodeLimits,
    values: usize,
    // Where the value of the outermost `info` key lies, the info hash is over those bytes
    info_span: Option<std::ops::Range<usize>>,
}

impl<'a> Parser<'a> {
    fn strict(buf: &'a [u8]) -> Self {
        Self {
            buf,
            pos: 0,
            dict_mode: DictMode::Canonical,
            limits: STRICT,
            values: 0,
            info_span: None,
        }
    }

    fn external(buf: &'a [u8], limits: DecodeLimits) -> Self {
        Self {
            buf,
            pos: 0,
            dict_mode: DictMode::Relaxed,
            limits,
            values: 0,
            info_span: None,
        }
    }

    fn peek(&self) -> Result<u8, Error> {
        self.buf
            .get(self.pos)
            .copied()
            .ok_or(Error::UnexpectedEof(self.pos))
    }

    fn note_value(&mut self, depth: usize) -> Result<(), Error> {
        if depth > self.limits.max_depth {
            return Err(Error::DepthLimit {
                pos: self.pos,
                max: self.limits.max_depth,
            });
        }
        if self.values >= self.limits.max_values {
            return Err(Error::ValueLimit {
                max: self.limits.max_values,
            });
        }
        self.values = self.values.saturating_add(1);
        Ok(())
    }

    fn parse_value(&mut self, depth: usize) -> Result<Decoded, Error> {
        self.note_value(depth)?;
        let start = self.pos;
        let b = self.peek()?;
        let value = match b {
            b'i' => self.parse_int()?,
            b'l' => self.parse_list(depth)?,
            b'd' => self.parse_dict(depth)?,
            b'0'..=b'9' => self.parse_bytes()?,
            other => {
                return Err(Error::UnexpectedByte {
                    byte: other,
                    pos: self.pos,
                });
            }
        };
        Ok(Decoded {
            value,
            span: start..self.pos,
        })
    }

    fn parse_int(&mut self) -> Result<Value, Error> {
        debug_assert_eq!(self.buf[self.pos], b'i');
        self.pos += 1;
        let start = self.pos;
        while self.peek()? != b'e' {
            self.pos += 1;
        }
        let digits = &self.buf[start..self.pos];
        self.pos += 1;
        if digits.is_empty() {
            return Err(Error::BadInteger {
                pos: start,
                reason: "empty",
            });
        }
        if digits[0] == b'+' {
            return Err(Error::BadInteger {
                pos: start,
                reason: "leading plus",
            });
        }
        if digits == b"-0" {
            return Err(Error::BadInteger {
                pos: start,
                reason: "negative zero",
            });
        }
        if digits.len() > 1 {
            let leading = if digits[0] == b'-' {
                &digits[1..]
            } else {
                digits
            };
            if leading.starts_with(b"0") {
                return Err(Error::BadInteger {
                    pos: start,
                    reason: "leading zero",
                });
            }
        }
        let s = std::str::from_utf8(digits).map_err(|_| Error::BadInteger {
            pos: start,
            reason: "non-ascii",
        })?;
        let n: i64 = s.parse().map_err(|_| Error::BadInteger {
            pos: start,
            reason: "out of range",
        })?;
        Ok(Value::Int(n))
    }

    fn parse_bytes(&mut self) -> Result<Value, Error> {
        let start = self.pos;
        while self.peek()? != b':' {
            self.pos += 1;
        }
        let digits = &self.buf[start..self.pos];
        self.pos += 1;
        if digits.len() > 1 && digits[0] == b'0' {
            return Err(Error::BadLength {
                pos: start,
                reason: "leading zero",
            });
        }
        let s = std::str::from_utf8(digits).map_err(|_| Error::BadLength {
            pos: start,
            reason: "non-ascii",
        })?;
        let len: u64 = s.parse().map_err(|_| Error::BadLength {
            pos: start,
            reason: "parse",
        })?;
        if len > (isize::MAX as u64) {
            return Err(Error::StringTooLong { pos: start, len });
        }
        let len = len as usize;
        let end = self.pos.checked_add(len).ok_or(Error::StringTooLong {
            pos: start,
            len: len as u64,
        })?;
        if end > self.buf.len() {
            return Err(Error::UnexpectedEof(self.buf.len()));
        }
        let bytes = self.buf[self.pos..end].to_vec();
        self.pos = end;
        Ok(Value::Bytes(bytes))
    }

    fn parse_list(&mut self, depth: usize) -> Result<Value, Error> {
        debug_assert_eq!(self.buf[self.pos], b'l');
        self.pos += 1;
        let mut items = Vec::new();
        while self.peek()? != b'e' {
            items.push(self.parse_value(depth.saturating_add(1))?.value);
        }
        self.pos += 1;
        Ok(Value::List(items))
    }

    fn parse_dict(&mut self, depth: usize) -> Result<Value, Error> {
        debug_assert_eq!(self.buf[self.pos], b'd');
        self.pos += 1;
        let mut items: Vec<(Vec<u8>, Value)> = Vec::new();
        let mut seen: Option<HashSet<Vec<u8>>> = None;
        while self.peek()? != b'e' {
            let key_pos = self.pos;
            let key_val = self.parse_value(depth.saturating_add(1))?.value;
            let key = match key_val {
                Value::Bytes(b) => b,
                _ => return Err(Error::NonStringDictKey(key_pos)),
            };
            if self.dict_mode == DictMode::Canonical {
                if let Some(set) = seen.as_mut() {
                    if !set.insert(key.clone()) {
                        return Err(Error::BadDictOrder(key_pos));
                    }
                } else if let Some((prev, _)) = items.last() {
                    if prev.as_slice() >= key.as_slice() {
                        let mut set: HashSet<Vec<u8>> =
                            items.iter().map(|(k, _)| k.clone()).collect();
                        if !set.insert(key.clone()) {
                            return Err(Error::BadDictOrder(key_pos));
                        }
                        seen = Some(set);
                    }
                }
            }
            let value = self.parse_value(depth.saturating_add(1))?;
            if depth == 0 && key == b"info" && self.info_span.is_none() {
                self.info_span = Some(value.span);
            }
            items.push((key, value.value));
        }
        self.pos += 1;
        Ok(Value::Dict(items))
    }
}

pub fn encode_to_vec(v: &Value) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    encode_to_writer(v, &mut out).expect("Vec write is infallible");
    out
}

fn encode_to_writer<W: Write>(v: &Value, w: &mut W) -> Result<(), Error> {
    match v {
        Value::Int(n) => {
            write!(w, "i{n}e")?;
        }
        Value::Bytes(b) => {
            write!(w, "{}:", b.len())?;
            w.write_all(b)?;
        }
        Value::List(items) => {
            w.write_all(b"l")?;
            for item in items {
                encode_to_writer(item, w)?;
            }
            w.write_all(b"e")?;
        }
        Value::Dict(items) => {
            let mut sorted: BTreeMap<&[u8], &Value> = BTreeMap::new();
            for (k, vv) in items {
                if sorted.insert(k.as_slice(), vv).is_some() {
                    return Err(Error::BadDictOrder(0));
                }
            }
            w.write_all(b"d")?;
            for (k, vv) in sorted {
                write!(w, "{}:", k.len())?;
                w.write_all(k)?;
                encode_to_writer(vv, w)?;
            }
            w.write_all(b"e")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
