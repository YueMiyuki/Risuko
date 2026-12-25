use std::fmt;
use std::io;
use std::net::Ipv4Addr;

use tokio::io::{AsyncBufRead, AsyncBufReadExt};

use super::client::{FtpError, FtpResult};

const MAX_REPLY_LINE_BYTES: usize = 8 * 1024;
const MAX_REPLY_LINES: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Response {
    pub code: u16,
    pub body: Vec<u8>,
}

impl Response {
    #[cfg(test)]
    pub fn new(code: u16, body: Vec<u8>) -> Self {
        Self { code, body }
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).trim().to_string()
    }
}

impl fmt::Display for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.text())
    }
}

pub(super) async fn read_reply(reader: &mut (impl AsyncBufRead + Unpin)) -> FtpResult<Response> {
    let mut body = read_line(reader).await?;
    let code = parse_code(&body).ok_or(FtpError::BadResponse)?;
    if body.get(3) != Some(&b'-') {
        return Ok(Response { code, body });
    }
    let end = format!("{code:03} ");
    for _ in 0..MAX_REPLY_LINES {
        let line = read_line(reader).await?;
        body.extend_from_slice(&line);
        if line.starts_with(end.as_bytes()) {
            return Ok(Response { code, body });
        }
    }
    Err(FtpError::BadResponse)
}

async fn read_line(reader: &mut (impl AsyncBufRead + Unpin)) -> FtpResult<Vec<u8>> {
    let mut line = Vec::new();
    loop {
        let buffered = reader.fill_buf().await?;
        if buffered.is_empty() {
            return Err(FtpError::ConnectionError(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "FTP control connection closed",
            )));
        }
        let end = buffered.iter().position(|&b| b == b'\n');
        let take = end.map_or(buffered.len(), |end| end + 1);
        if line.len() + take > MAX_REPLY_LINE_BYTES {
            return Err(FtpError::BadResponse);
        }
        line.extend_from_slice(&buffered[..take]);
        reader.consume(take);
        if end.is_some() {
            return Ok(line);
        }
    }
}

fn parse_code(line: &[u8]) -> Option<u16> {
    let digits = line.get(..3).filter(|d| d.iter().all(u8::is_ascii_digit))?;
    std::str::from_utf8(digits).ok()?.parse().ok()
}

fn in_parentheses(text: &str) -> FtpResult<&str> {
    text.split_once('(')
        .and_then(|(_, rest)| rest.split_once(')'))
        .map(|(inside, _)| inside)
        .ok_or(FtpError::BadResponse)
}

pub(super) fn parse_pasv(text: &str) -> FtpResult<(Ipv4Addr, u16)> {
    let inside = in_parentheses(text)?;
    let bad = || FtpError::InvalidAddress(inside.to_string());
    let numbers: Vec<u8> = inside
        .split(',')
        .map(|number| number.trim().parse())
        .collect::<Result<_, _>>()
        .map_err(|_| bad())?;
    let [a, b, c, d, high, low] = numbers[..] else {
        return Err(bad());
    };
    let port = u16::from_be_bytes([high, low]);
    if port == 0 {
        return Err(bad());
    }
    Ok((Ipv4Addr::new(a, b, c, d), port))
}

// "(|||6446|)" with any one delimiter
pub(super) fn parse_epsv(text: &str) -> FtpResult<u16> {
    let inside = in_parentheses(text)?;
    let port = inside.chars().next().and_then(|delimiter| {
        let port = inside
            .strip_prefix(&delimiter.to_string().repeat(3))?
            .strip_suffix(delimiter)?;
        port.parse().ok().filter(|port| *port != 0)
    });
    port.ok_or_else(|| FtpError::InvalidAddress(inside.to_string()))
}

pub(super) fn parse_size(text: &str) -> FtpResult<u64> {
    text.strip_prefix("213")
        .unwrap_or(text)
        .split_whitespace()
        .next()
        .and_then(|size| size.parse().ok())
        .ok_or(FtpError::BadResponse)
}

pub(super) fn parse_mdtm(text: &str) -> FtpResult<i64> {
    let token = text
        .strip_prefix("213")
        .unwrap_or(text)
        .split_whitespace()
        .next()
        .unwrap_or_default();
    let digits = token.split('.').next().unwrap_or_default();
    if digits.len() != 14 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(FtpError::BadResponse);
    }
    let field = |range: std::ops::Range<usize>| {
        digits[range]
            .parse::<i64>()
            .map_err(|_| FtpError::BadResponse)
    };
    let (year, month, day) = (field(0..4)?, field(4..6)?, field(6..8)?);
    let (hour, minute, second) = (field(8..10)?, field(10..12)?, field(12..14)?);
    let in_range = (1..=12).contains(&month) && (1..=31).contains(&day);
    if !in_range || hour > 23 || minute > 59 || second > 60 {
        return Err(FtpError::BadResponse);
    }
    Ok(days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests;
