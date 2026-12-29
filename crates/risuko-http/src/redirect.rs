use http::header::{
    HeaderMap, AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, COOKIE, HOST, LOCATION,
    TRANSFER_ENCODING,
};
use http::{Method, StatusCode};
use url::Url;

use crate::body::ReqBody;
use crate::error::{Error, Result};
use crate::response::Response;

#[derive(Clone, Debug)]
pub struct Policy {
    // Absent when redirects are handed to the caller as they are
    max: Option<usize>,
    allow: Option<fn(&Url) -> bool>,
}

impl Default for Policy {
    fn default() -> Self {
        Self::limited(10)
    }
}

impl Policy {
    pub fn limited(max: usize) -> Self {
        Self {
            max: Some(max),
            allow: None,
        }
    }

    pub fn none() -> Self {
        Self {
            max: None,
            allow: None,
        }
    }

    pub fn allow_only(mut self, allow: fn(&Url) -> bool) -> Self {
        self.allow = Some(allow);
        self
    }

    pub(crate) fn next(
        &self,
        response: &Response,
        url: &Url,
        followed: usize,
    ) -> Result<Option<Url>> {
        let is_redirect = matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308);
        let Some(max) = self.max.filter(|_| is_redirect) else {
            return Ok(None);
        };
        if followed >= max {
            return Err(Error::Redirect(format!("exceeded {max} redirects")));
        }
        let location = response
            .headers()
            .get(LOCATION)
            .and_then(|v| std::str::from_utf8(v.as_bytes()).ok())
            .ok_or_else(|| Error::Redirect("missing Location header".into()))?;
        let next = url
            .join(location)
            .map_err(|e| Error::Redirect(e.to_string()))?;
        if !matches!(next.scheme(), "http" | "https") {
            return Err(Error::Redirect(format!(
                "unsupported redirect scheme: {}",
                next.scheme()
            )));
        }
        if self.allow.is_some_and(|allow| !allow(&next)) {
            return Err(Error::Redirect(format!(
                "redirect target not allowed: {}",
                next.origin().ascii_serialization()
            )));
        }
        Ok(Some(next))
    }
}

// Adjusts the request for its next hop: credentials stay with the origin they were given for
pub(crate) fn rewrite(
    status: StatusCode,
    from: &Url,
    to: &Url,
    method: &mut Method,
    headers: &mut HeaderMap,
    body: &mut ReqBody,
) {
    let becomes_get =
        matches!(status.as_u16(), 301..=303) && *method != Method::GET && *method != Method::HEAD;
    if becomes_get {
        *method = Method::GET;
        *body = ReqBody::Empty;
        for name in [CONTENT_LENGTH, CONTENT_TYPE, TRANSFER_ENCODING] {
            headers.remove(name);
        }
    }
    if from.origin() != to.origin() {
        for name in [AUTHORIZATION, COOKIE, HOST] {
            headers.remove(name);
        }
    }
}
