//! The frame around every page people open, and the names it shows for stored codes (ADR-164).
use crate::pycompat::web::html_escape;

pub const STYLE_PATH: &str = "/style.css";
pub const STYLE: &str = include_str!("page.css");

/// `title` is plain text; `body` is HTML with its own `main`.
pub fn frame(title: &str, class: &str, body: &str) -> String {
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>{}</title>
  <link rel="stylesheet" href="{STYLE_PATH}" />
</head>
<body class="{class}">
{body}
</body>
</html>"#,
        html_escape(title)
    )
}

/// A page outside HR Admin: the name of the system, then one column.
pub fn simple(title: &str, main: &str) -> String {
    let body =
        format!("<header><div class=\"brand\">Teamstead</div></header>\n<main>\n{main}\n</main>");
    frame(title, "", &body)
}

/// A stored code in words. Any other text prints as it is.
pub fn label(code: &str) -> &str {
    match code {
        "PENDING_DOCUMENT" => "Waiting for document",
        "PENDING_APPROVAL" => "Waiting for approval",
        "APPROVED" => "Approved",
        "REJECTED" => "Rejected",
        "CANCELLED" => "Cancelled",
        "MISSING" => "Missing",
        "RECEIVED" => "Received",
        "ACTIVE" => "Active",
        "SUSPENDED" => "Suspended",
        "TERMINATED" => "Terminated",
        other => other,
    }
}
