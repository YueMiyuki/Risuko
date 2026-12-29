use risuko_http::Response;

use super::super::error::HttpError;
use super::super::reply::{self, ContentRange};
use crate::engine::resume_meta::ResumeMeta;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Next {
    Finish,
    Write(u64),
    Discard,
    Refuse(HttpError),
}

pub(super) fn next_step(
    status: u16,
    existing: u64,
    range: Option<&ContentRange>,
    current_size: Option<u64>,
    is_same_file: bool,
) -> Next {
    if status == 416 && existing > 0 {
        return if current_size == Some(existing) && is_same_file {
            Next::Finish
        } else {
            Next::Discard
        };
    }
    if status >= 400 {
        return Next::Refuse(HttpError::Status(status));
    }
    if status != 206 {
        return Next::Write(0);
    }
    if existing == 0 {
        return match range {
            Some(range) if range.start != 0 => Next::Refuse(HttpError::Source(
                "Server answered with a part from the middle of the file".to_string(),
            )),
            _ => Next::Write(0),
        };
    }
    let continues_to_the_end = range.is_some_and(|range| {
        range.start == existing
            && range
                .total
                .is_none_or(|total| range.end.checked_add(1) == Some(total))
    });
    if continues_to_the_end && is_same_file {
        Next::Write(existing)
    } else {
        Next::Discard
    }
}

pub(super) fn describe(response: &Response, range: Option<&ContentRange>) -> ResumeMeta {
    let answer = response.headers();
    ResumeMeta {
        etag: reply::etag(answer),
        last_modified: reply::last_modified(answer),
        size: match response.status().as_u16() {
            200 => response.content_length(),
            206 => range.and_then(|range| range.total),
            416 => reply::unsatisfied_total(answer),
            _ => None,
        },
        ..Default::default()
    }
}

// The record also marks a part without validators as safe to resume
pub(super) fn record_to_keep(
    offset: u64,
    is_deferred: bool,
    current: ResumeMeta,
    saved: Option<ResumeMeta>,
) -> Option<ResumeMeta> {
    if offset == 0 {
        return (is_deferred || current.is_empty()).then_some(current);
    }
    current.size?;
    match saved {
        Some(mut meta) if meta.size.is_none() => {
            meta.size = current.size;
            Some(meta)
        }
        None => Some(current),
        Some(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resume_continues_only_the_same_file_to_its_end() {
        let range = |start, end, total| Some(ContentRange { start, end, total });
        let step = |status, range: Option<ContentRange>, size, is_same| {
            next_step(status, 100, range.as_ref(), size, is_same)
        };
        let rest = || range(100, 199, Some(200));
        assert_eq!(step(206, rest(), Some(200), true), Next::Write(100));
        assert_eq!(step(206, rest(), Some(200), false), Next::Discard);
        assert_eq!(
            step(206, range(100, 149, Some(200)), None, true),
            Next::Discard
        );
        assert_eq!(
            step(206, range(0, 199, Some(200)), None, true),
            Next::Discard
        );
        assert_eq!(step(200, None, Some(200), false), Next::Write(0));
        assert_eq!(step(416, None, Some(100), true), Next::Finish);
        assert_eq!(step(416, None, Some(100), false), Next::Discard);
        assert_eq!(step(416, None, Some(200), true), Next::Discard);
        assert_eq!(
            step(503, None, None, true),
            Next::Refuse(HttpError::Status(503))
        );
        let fresh = next_step(206, 0, range(5, 9, None).as_ref(), None, true);
        assert!(matches!(fresh, Next::Refuse(_)));
    }
}
