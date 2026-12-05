use crate::browser::chromium::Cookie;
use crate::utils::host::cookie_covers_host;
use crate::utils::{paths, time};
use eyre::{bail, Result};

pub fn is_available() -> bool {
    find_cookie_file().is_some()
}

fn find_cookie_file() -> Option<std::path::PathBuf> {
    paths::find_first_existing(&[
        "~/Library/Cookies/Cookies.binarycookies",
        "~/Library/Containers/com.apple.Safari/Data/Library/Cookies/Cookies.binarycookies",
    ])
}

pub fn extract_cookies(host: Option<&str>) -> Result<Vec<Cookie>> {
    let cookie_db = match find_cookie_file() {
        Some(p) => p,
        None => bail!("safari cookie file not found"),
    };
    tracing::debug!(target: "risuko_cookies", "safari: using db path {}", cookie_db.display());

    let data = std::fs::read(&cookie_db)?;
    let raw_cookies = parse_binary_cookies(&data)?;

    tracing::debug!(target: "risuko_cookies", "safari: total cookies parsed = {}", raw_cookies.len());

    let mut cookies = Vec::new();
    let mut skipped_domain = 0usize;

    for raw in raw_cookies {
        if let Some(request_host) = host {
            if !cookie_covers_host(request_host, &raw.domain) {
                tracing::trace!(target: "risuko_cookies", "safari: skip cookie '{}' domain={} (does not cover {})", raw.name, raw.domain, request_host);
                skipped_domain += 1;
                continue;
            }
        }
        tracing::trace!(target: "risuko_cookies", "safari: keep cookie '{}' domain={} value_len={}", raw.name, raw.domain, raw.value.len());
        cookies.push(Cookie {
            name: raw.name,
            value: raw.value,
            domain: raw.domain,
            path: raw.path,
            secure: raw.secure,
            http_only: raw.http_only,
            expires: raw.expires,
        });
    }

    tracing::debug!(target: "risuko_cookies",
        "safari: host_filter={:?} -> kept={} skipped_domain={}",
        host, cookies.len(), skipped_domain
    );

    Ok(cookies)
}

struct RawSafariCookie {
    name: String,
    value: String,
    domain: String,
    path: String,
    secure: bool,
    http_only: bool,
    expires: Option<u64>,
}

fn parse_binary_cookies(data: &[u8]) -> Result<Vec<RawSafariCookie>> {
    if data.len() < 8 {
        bail!("binary cookies file too short");
    }

    if &data[..4] != b"cook" {
        bail!("invalid binary cookies magic");
    }

    let num_pages = u32::from_be_bytes(data[4..8].try_into().unwrap()) as usize;
    if num_pages == 0 {
        return Ok(Vec::new());
    }

    let header_size = 8usize
        .checked_add(
            num_pages
                .checked_mul(4)
                .ok_or_else(|| eyre::eyre!("page count overflow"))?,
        )
        .ok_or_else(|| eyre::eyre!("header size overflow"))?;
    if data.len() < header_size {
        bail!("binary cookies header truncated");
    }

    let mut cookies = Vec::new();
    let mut page_offset = header_size;
    for i in 0..num_pages {
        let off = 8 + i * 4;
        let page_size = u32::from_be_bytes(data[off..off + 4].try_into().unwrap()) as usize;
        let page_end = page_offset
            .checked_add(page_size)
            .ok_or_else(|| eyre::eyre!("page end overflow"))?;
        if page_end > data.len() {
            bail!("page out of bounds");
        }
        parse_page(&data[page_offset..page_end], &mut cookies)?;
        page_offset = page_end;
    }

    Ok(cookies)
}

fn parse_page(page: &[u8], cookies: &mut Vec<RawSafariCookie>) -> Result<()> {
    if page.len() < 8 {
        bail!("page too short");
    }
    if &page[0..4] != b"\x00\x00\x01\x00" {
        bail!("invalid page header magic");
    }

    let num_cookies = u32::from_le_bytes(page[4..8].try_into().unwrap()) as usize;
    if num_cookies == 0 {
        return Ok(());
    }

    let header_size = 8usize
        .checked_add(
            num_cookies
                .checked_mul(4)
                .ok_or_else(|| eyre::eyre!("cookie count overflow"))?,
        )
        .ok_or_else(|| eyre::eyre!("page header size overflow"))?;
    if page.len() < header_size {
        bail!("page header truncated");
    }

    for i in 0..num_cookies {
        let off = 8 + i * 4;
        let cookie_offset = u32::from_le_bytes(page[off..off + 4].try_into().unwrap()) as usize;
        if cookie_offset >= page.len() {
            continue;
        }
        if let Err(e) = parse_cookie(&page[cookie_offset..], cookies) {
            tracing::debug!(target: "risuko_cookies", "safari: skipping cookie record: {}", e);
        }
    }

    Ok(())
}

fn parse_cookie(cookie: &[u8], cookies: &mut Vec<RawSafariCookie>) -> Result<()> {
    if cookie.len() < 56 {
        bail!("cookie record too short");
    }

    let record_size = u32::from_le_bytes(cookie[0..4].try_into().unwrap()) as usize;
    let slice = if record_size >= 56 && record_size <= cookie.len() {
        &cookie[..record_size]
    } else {
        cookie
    };

    let flags = u32::from_le_bytes(slice[8..12].try_into().unwrap());
    let url_offset = u32::from_le_bytes(slice[16..20].try_into().unwrap()) as usize;
    let name_offset = u32::from_le_bytes(slice[20..24].try_into().unwrap()) as usize;
    let path_offset = u32::from_le_bytes(slice[24..28].try_into().unwrap()) as usize;
    let value_offset = u32::from_le_bytes(slice[28..32].try_into().unwrap()) as usize;

    let expiry_bytes: [u8; 8] = slice[40..48].try_into().unwrap();
    let expiry = f64::from_le_bytes(expiry_bytes);

    let domain = read_cstr(slice, url_offset)?;
    let name = read_cstr(slice, name_offset)?;
    let path = read_cstr(slice, path_offset)?;
    let value = read_cstr(slice, value_offset)?;

    cookies.push(RawSafariCookie {
        name,
        value,
        domain,
        path,
        secure: (flags & 0x01) != 0,
        http_only: (flags & 0x04) != 0,
        expires: time::safari_to_unix(expiry),
    });

    Ok(())
}

fn read_cstr(data: &[u8], offset: usize) -> Result<String> {
    if offset >= data.len() {
        bail!("string offset out of bounds");
    }
    let end = data[offset..]
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(data.len() - offset);
    Ok(String::from_utf8_lossy(&data[offset..offset + end]).to_string())
}

#[cfg(test)]
mod tests {
    use super::{parse_binary_cookies, parse_page};

    fn build_cookie_record(
        domain: &str,
        name: &str,
        path: &str,
        value: &str,
        flags: u32,
        expiry_mac: f64,
    ) -> Vec<u8> {
        let mut rec = vec![0u8; 56];
        let url_off = rec.len() as u32;
        rec.extend_from_slice(domain.as_bytes());
        rec.push(0);
        let name_off = rec.len() as u32;
        rec.extend_from_slice(name.as_bytes());
        rec.push(0);
        let path_off = rec.len() as u32;
        rec.extend_from_slice(path.as_bytes());
        rec.push(0);
        let value_off = rec.len() as u32;
        rec.extend_from_slice(value.as_bytes());
        rec.push(0);

        let size = rec.len() as u32;
        rec[0..4].copy_from_slice(&size.to_le_bytes());
        rec[8..12].copy_from_slice(&flags.to_le_bytes());
        rec[16..20].copy_from_slice(&url_off.to_le_bytes());
        rec[20..24].copy_from_slice(&name_off.to_le_bytes());
        rec[24..28].copy_from_slice(&path_off.to_le_bytes());
        rec[28..32].copy_from_slice(&value_off.to_le_bytes());
        rec[40..48].copy_from_slice(&expiry_mac.to_le_bytes());
        rec
    }

    fn build_page(records: &[Vec<u8>]) -> Vec<u8> {
        let mut page = Vec::new();
        page.extend_from_slice(&[0x00, 0x00, 0x01, 0x00]);
        page.extend_from_slice(&(records.len() as u32).to_le_bytes());
        let mut offset = (8 + records.len() * 4 + 4) as u32;
        for rec in records {
            page.extend_from_slice(&offset.to_le_bytes());
            offset += rec.len() as u32;
        }
        page.extend_from_slice(&0u32.to_le_bytes());
        for rec in records {
            page.extend_from_slice(rec);
        }
        page
    }

    #[test]
    fn bad_record_does_not_abort_page() {
        let mut page = vec![0x00, 0x00, 0x01, 0x00];
        page.extend_from_slice(&2u32.to_le_bytes());
        page.extend_from_slice(&999u32.to_le_bytes());
        page.extend_from_slice(&16u32.to_le_bytes());
        page.extend_from_slice(&[0u8; 4]);
        let mut out = Vec::new();
        assert!(parse_page(&page, &mut out).is_ok());
        assert!(out.is_empty());
    }

    #[test]
    fn parses_multi_page_binary_cookies() {
        let p1 = build_page(&[build_cookie_record(
            ".example.com",
            "sid",
            "/",
            "abc",
            0x05,
            1_000_000_000.0,
        )]);
        let p2 = build_page(&[build_cookie_record(
            "cdn.example.com",
            "tok",
            "/dl",
            "xyz",
            0x01,
            2_000_000_000.0,
        )]);
        let mut data = Vec::new();
        data.extend_from_slice(b"cook");
        data.extend_from_slice(&2u32.to_be_bytes());
        data.extend_from_slice(&(p1.len() as u32).to_be_bytes());
        data.extend_from_slice(&(p2.len() as u32).to_be_bytes());
        data.extend_from_slice(&p1);
        data.extend_from_slice(&p2);

        let parsed = parse_binary_cookies(&data).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].domain, ".example.com");
        assert_eq!(parsed[0].name, "sid");
        assert_eq!(parsed[0].value, "abc");
        assert!(parsed[0].secure && parsed[0].http_only);
        assert_eq!(parsed[0].expires, Some(1_978_307_200));
        assert_eq!(parsed[1].domain, "cdn.example.com");
        assert_eq!(parsed[1].name, "tok");
        assert_eq!(parsed[1].path, "/dl");
        assert!(parsed[1].secure && !parsed[1].http_only);
    }
}
