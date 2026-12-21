// Derived from Starlette 1.10.0 (BSD-3-Clause); see THIRD_PARTY_NOTICES.md.
// Changes: Ported form dispatch and field limits to Rust for buffered requests.

//! Starlette's `await request.form()` (starlette/requests.py:276) for the
//! upload route (browser_routes.py:205). Any error is the route's 400.
use crate::pycompat::multipart::{self, Item, Limits, MultiPartException};
use crate::pycompat::web::form_pairs;
use axum::{extract::Request, http::header};

/// starlette/formparsers.py:72 FormParser's max_fields and max_part_size.
const MAX_FIELDS: usize = 1000;
const MAX_PART_SIZE: usize = 1024 * 1024;

/// FormData keeps every item; `get` returns the last one with the key.
pub struct Form(pub Vec<(String, Item)>);

impl Form {
    pub fn get(&self, key: &str) -> Option<&Item> {
        self.0.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
    }
}

pub async fn parse(request: Request) -> Result<Form, MultiPartException> {
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .map(|v| v.as_bytes().to_vec());
    let (media_type, _) = multipart::parse_options_header(content_type.as_deref());
    let read = async || {
        axum::body::to_bytes(request.into_body(), usize::MAX)
            .await
            .map_err(|_| MultiPartException("Invalid multipart data.".into()))
    };
    match media_type.as_slice() {
        b"multipart/form-data" => {
            let body = read().await?;
            let items = multipart::parse(
                content_type.as_deref().unwrap_or_default(),
                &body,
                &Limits::default(),
            )?;
            Ok(Form(items))
        }
        b"application/x-www-form-urlencoded" => {
            let body = read().await?;
            // FormParser counts and sizes each `&`-separated field
            // as it streams; this checks the same on the raw segments.
            let segments = body.split(|&b| b == b'&').filter(|s| !s.is_empty());
            if segments.clone().count() > MAX_FIELDS
                // FormParser sizes the name and value, not the `=` between them.
                || segments
                    .clone()
                    .any(|s| s.len() - usize::from(s.contains(&b'=')) > MAX_PART_SIZE)
            {
                return Err(MultiPartException("Invalid form data.".into()));
            }
            let pairs = form_pairs(&body).0;
            Ok(Form(
                pairs
                    .into_iter()
                    .map(|(k, v)| (k, Item::Field(v)))
                    .collect(),
            ))
        }
        _ => Ok(Form(Vec::new())),
    }
}
