//! The frame around every page people open, and the names it shows for stored codes (ADR-164).
use crate::pycompat::web::html_escape;
use crate::settings::Settings;
use std::sync::OnceLock;

pub const STYLE_PATH: &str = "/style.css";
pub const STYLE: &str = include_str!("page.css");
pub const LOGO_PATH: &str = "/logo";
const LOGO_LIMIT: usize = 512 * 1024;

/// browser_routes.py:49 `"text/html" in accept.lower()`. Python lowers the
/// latin-1 decoded header; no non-ASCII latin-1 letter lowers to ASCII.
pub fn wants_html(accept: Option<&axum::http::HeaderValue>) -> bool {
    accept.is_some_and(|v| {
        v.as_bytes()
            .to_ascii_lowercase()
            .windows(9)
            .any(|w| w == b"text/html")
    })
}

/// Pages and emails share the name and accent. Only pages use the logo.
pub struct Brand {
    /// Plain text.
    pub name: String,
    pub accent: String,
    pub style: String,
    /// The content type and the file.
    pub logo: Option<(&'static str, Vec<u8>)>,
}

static BRAND: OnceLock<Brand> = OnceLock::new();

/// Teamstead's own look, unless the process started with another one.
pub fn brand() -> &'static Brand {
    BRAND.get_or_init(|| Brand::new("Teamstead", None))
}

impl Brand {
    pub fn new(name: &str, color: Option<[u8; 3]>) -> Self {
        let mut style = STYLE.to_owned();
        let accent = match color {
            None => "#1c654a".into(),
            Some(color) => {
                let accent = accent(color);
                style.push_str(&palette(&accent));
                accent
            }
        };
        Self {
            name: name.into(),
            accent,
            style,
            logo: None,
        }
    }

    pub fn install(self) -> Result<(), String> {
        BRAND
            .set(self)
            .map_err(|_| "the brand is already set".into())
    }
}

/// Reads the logo once, so a wrong file stops the start and not a page.
pub fn install_brand(settings: &Settings) -> Result<(), String> {
    let mut brand = Brand::new(&settings.company_name, settings.company_color);
    brand.logo = match settings.company_logo.as_str() {
        "" => None,
        path => logo(std::fs::read(path).map_err(|e| format!("cannot read COMPANY_LOGO: {e}"))?)?,
    };
    brand.install()
}

/// An empty file means no logo: Compose mounts /dev/null when none is given.
fn logo(file: Vec<u8>) -> Result<Option<(&'static str, Vec<u8>)>, String> {
    if file.is_empty() {
        return Ok(None);
    }
    if file.len() > LOGO_LIMIT {
        return Err("COMPANY_LOGO is larger than 512 KB".into());
    }
    let kind = if file.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if std::str::from_utf8(&file).is_ok_and(|text| text.contains("<svg")) {
        "image/svg+xml"
    } else {
        return Err("COMPANY_LOGO must be a PNG or SVG file".into());
    };
    Ok(Some((kind, file)))
}

/// WCAG contrast with `--panel`, the darkest ground that accent text stands on.
fn contrast(color: [u8; 3]) -> f64 {
    let luminance = |color: [u8; 3]| {
        let [r, g, b] = color.map(|c| {
            let c = f64::from(c) / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    };
    (luminance([0xf3, 0xf6, 0xf4]) + 0.05) / (luminance(color) + 0.05)
}

/// Darken the accent until text in this colour is readable.
fn accent(mut color: [u8; 3]) -> String {
    while contrast(color) < 4.5 {
        color = color.map(|c| (f64::from(c) * 0.97) as u8);
    }
    let [r, g, b] = color;
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn palette(accent: &str) -> String {
    let mix = |share: u8, with: &str| format!("color-mix(in srgb, {accent} {share}%, {with})");
    format!(
        ":root {{ --accent: {accent}; --accent-down: {}; --accent-deep: {}; \
         --accent-line: {}; --accent-light: {}; --accent-pale: {}; }}\n",
        mix(75, "#000"),
        mix(62, "#000"),
        mix(55, "#fff"),
        mix(35, "#fff"),
        mix(20, "#fff"),
    )
}

/// HTML for the top of a page.
pub fn brand_name() -> String {
    let brand = brand();
    let name = html_escape(&brand.name);
    match brand.logo {
        // The name stands next to it, so a screen reader skips the picture.
        Some(_) => {
            format!("<div class=\"name\"><img src=\"{LOGO_PATH}\" alt=\"\" />{name}</div>")
        }
        None => name,
    }
}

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
    let body = format!(
        "<header><div class=\"brand\">{}</div></header>\n<main>\n{main}\n</main>",
        brand_name()
    );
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_stay_readable() {
        let luminance = |color: [u8; 3]| {
            let [r, g, b] = color.map(|c| {
                let c = f64::from(c) / 255.0;
                if c <= 0.04045 {
                    c / 12.92
                } else {
                    ((c + 0.055) / 1.055).powf(2.4)
                }
            });
            0.2126 * r + 0.7152 * g + 0.0722 * b
        };
        let ratio = |a: [u8; 3], b: [u8; 3]| {
            let (la, lb) = (luminance(a), luminance(b));
            (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
        };
        let mix = |a: [u8; 3], pct: f64, b: [u8; 3]| -> [u8; 3] {
            [0, 1, 2].map(|i| (f64::from(a[i]) * pct + f64::from(b[i]) * (1.0 - pct)).round() as u8)
        };

        assert!(palette(&accent([0x0b, 0x5c, 0xad])).starts_with(":root { --accent: #0b5cad;"));
        for color in [
            [255, 255, 255],
            [255, 210, 0],
            [0, 255, 255],
            [255, 0, 0],
            [0, 0, 255],
            [0, 0, 0],
            [255, 0, 255],
        ] {
            let css = palette(&accent(color));
            let hex = css.split_once('#').map_or("", |(_, rest)| &rest[..6]);
            let used = [0, 2, 4].map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or(255));
            let deep = mix(used, 0.62, [0, 0, 0]);
            let light = mix(used, 0.35, [255, 255, 255]);
            let pale = mix(used, 0.20, [255, 255, 255]);
            assert!(contrast(used) >= 4.5, "{css}");
            assert!(ratio([255, 255, 255], used) >= 4.5, "{css}");
            assert!(ratio([255, 255, 255], deep) >= 4.5, "{css}");
            assert!(ratio(light, deep) >= 4.5, "{css}");
            assert!(ratio(pale, deep) >= 4.5, "{css}");
        }
        // Each shade in the override must exist in the stylesheet, or it does nothing.
        for name in palette("#000000").split("--").skip(1) {
            let name = name.split(':').next().unwrap_or("");
            assert!(STYLE.contains(&format!("var(--{name})")), "{name}");
        }
    }

    #[test]
    fn stylesheet_keeps_mobile_and_a11y_rules() {
        for rule in [
            ":focus-visible { outline: 3px solid var(--accent);",
            "dl { display: grid; grid-template-columns: max-content minmax(0, 1fr);",
            "dl { grid-template-columns: 1fr; gap: 2px; }",
            ".fields label.check { padding: 10px 0; }",
            "header nav a, .pager a { padding: 11px 0 10px; }",
            "tbody tr:hover td:has(> button) { background: var(--panel);",
            "@media (prefers-reduced-motion: reduce)",
        ] {
            assert!(STYLE.contains(rule), "missing rule in page.css: {rule}");
        }
    }

    #[test]
    fn logo_files() {
        assert!(matches!(logo(Vec::new()), Ok(None)));
        let kind = |file: &[u8]| logo(file.to_vec()).ok().flatten().map(|(kind, _)| kind);
        assert_eq!(kind(b"\x89PNG\r\n\x1a\n..."), Some("image/png"));
        assert_eq!(
            kind(b"<?xml version=\"1.0\"?><svg/>"),
            Some("image/svg+xml")
        );
        assert_eq!(kind(b"<script>1</script>"), None);
        assert!(logo([b"<svg>".to_vec(), vec![b' '; LOGO_LIMIT]].concat()).is_err());
    }
}
