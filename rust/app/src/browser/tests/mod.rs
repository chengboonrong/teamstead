//! Compare against values the Python original produced: `generate.py` writes
//! expected.json; pycompat's multipart_cases.py covers the form bodies.
use super::form;
use super::*;
use crate::domain::leave::Period;
use crate::domain::requests::{DocumentStatus, LeaveRequest, RequestStatus};
use crate::pycompat::multipart::{Item, UploadFile};
use crate::storage::{LocalPrivateStorage, StorageError};
use axum::{body::Body, extract::Request, http::HeaderValue};
use serde_json::Value as Json;
use std::{fs, os::unix::fs::symlink};

fn expected() -> Json {
    serde_json::from_str(include_str!("expected.json")).unwrap_or(Json::Null)
}

fn text(v: &Json) -> &str {
    v.as_str().unwrap_or_default()
}

fn item(v: &Json) -> MyLeaveRequestItem {
    let status = match text(&v["status"]) {
        "PENDING_DOCUMENT" => RequestStatus::PendingDocument,
        "PENDING_APPROVAL" => RequestStatus::PendingApproval,
        "APPROVED" => RequestStatus::Approved,
        "REJECTED" => RequestStatus::Rejected,
        _ => RequestStatus::Cancelled,
    };
    let document_status = match v["document_status"].as_str() {
        Some("MISSING") => Some(DocumentStatus::Missing),
        Some("RECEIVED") => Some(DocumentStatus::Received),
        _ => None,
    };
    let date = |k: &str| text(&v[k]).parse().unwrap_or_default();
    LeaveRequest {
        id: text(&v["request_id"]).parse().unwrap_or_default(),
        display_name: text(&v["leave_type"]).to_owned(),
        period: Period {
            start_date: date("start_date"),
            end_date: date("end_date"),
            half_day: v["half_day"].as_bool().unwrap_or_default(),
        },
        working_days: text(&v["working_days"]).parse().unwrap_or_default(),
        status,
        document_status,
        reason: v["reason"].as_str().map(str::to_owned),
    }
    .own_item(
        v["decision_note"].as_str().map(str::to_owned),
        chrono::DateTime::parse_from_rfc3339(text(&v["created_at"])).unwrap_or_default(),
    )
}

/// The page has its own frame and wording (ADR-164). It still offers the form, escapes and names
/// the request as Python does, and the JSON is the same.
#[test]
fn upload_page_and_json_follow_python() {
    let pages = expected()["pages"].as_array().cloned().unwrap_or_default();
    assert_eq!(pages.len(), 7);
    for case in pages {
        let item = item(&case["item"]);
        let page = render_upload_page(&item, case["csrf"].as_str(), case["message"].as_str());
        let python = text(&case["html"]);
        for part in ["<form", "<strong>", "value=\"", "type=\"file\""] {
            assert_eq!(page.contains(part), python.contains(part), "{part} {case}");
        }
        for fact in [
            html_escape(&item.leave_type),
            format!("{} working days", item.working_days),
            html_escape(case["message"].as_str().unwrap_or_default()),
            html_escape(
                case["csrf"]
                    .as_str()
                    .filter(|_| page.contains("<form"))
                    .unwrap_or_default(),
            ),
        ] {
            assert!(
                page.contains(&fact) && python.contains(&fact),
                "{fact} {case}"
            );
        }
        assert!(
            page.contains("name=\"viewport\"") && !page.contains("PENDING_"),
            "{page}"
        );
        assert_eq!(
            serde_json::to_string(&item).ok().as_deref(),
            case["json"].as_str()
        );
    }
}

#[test]
fn csrf_filename_redirect_and_accept_match_python() {
    let e = expected();
    for c in e["csrf"].as_array().into_iter().flatten() {
        assert_eq!(
            csrf_token(text(&c[0]), text(&c[1]), text(&c[2])),
            text(&c[3])
        );
    }
    for c in e["safe"].as_array().into_iter().flatten() {
        assert_eq!(safe_filename(text(&c[0])), text(&c[1]));
    }
    for c in e["redirects"].as_array().into_iter().flatten() {
        let response = login_redirect(text(&c[0]));
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(response.headers()["location"], text(&c[1]));
        assert_eq!(response.headers()["cache-control"], "no-store");
    }
    for c in e["wants_html"].as_array().into_iter().flatten() {
        let accept = c[0].as_str().and_then(|a| HeaderValue::from_str(a).ok());
        assert_eq!(
            wants_html(accept.as_ref()),
            c[1].as_bool().unwrap_or_default(),
            "{c}"
        );
    }
}

#[test]
fn csrf_compare_rejects_empty_and_errors_on_non_ascii() {
    assert!(matches!(check_csrf("abc", "abc"), CsrfCheck::Match));
    assert!(matches!(check_csrf("", ""), CsrfCheck::Mismatch));
    assert!(matches!(check_csrf("abd", "abc"), CsrfCheck::Mismatch));
    assert!(matches!(check_csrf("ab", "abc"), CsrfCheck::Mismatch));
    assert!(matches!(check_csrf("café", "abc"), CsrfCheck::NonAscii));
}

#[test]
fn upload_file_repr_and_csrf_match_starlette() {
    // Starlette 1.10.0 UploadFile.__repr__ and Python hmac.compare_digest.
    // Mismatch gives 403 after the audit write. NonAscii raises TypeError (500).
    let check = |headers, expected: &str| {
        let file = UploadFile {
            filename: "a.txt".into(),
            headers,
            data: b"x".to_vec(),
        };
        let submitted = file.repr();
        assert_eq!(submitted, expected);
        check_csrf(&submitted, "abc")
    };
    let header = |name: &[u8], value: &[u8]| (name.to_vec(), value.to_vec());
    let unique = check(
        vec![header(b"x-z", b"foo"), header(b"x-a", b"bar")],
        "UploadFile(filename='a.txt', size=1, headers=Headers({'x-z': 'foo', 'x-a': 'bar'}))",
    );
    assert!(matches!(unique, CsrfCheck::Mismatch));
    let repeated = check(
        vec![header(b"x-a", b"1"), header(b"x-a", b"2")],
        "UploadFile(filename='a.txt', size=1, headers=Headers(raw=[(b'x-a', b'1'), (b'x-a', b'2')]))",
    );
    assert!(matches!(repeated, CsrfCheck::Mismatch));
    let escaped = check(
        vec![header(b"x-a", b"\x85")],
        r"UploadFile(filename='a.txt', size=1, headers=Headers({'x-a': '\x85'}))",
    );
    assert!(matches!(escaped, CsrfCheck::Mismatch));
    let non_ascii = check(
        vec![header(b"x-a", b"\xe4")],
        "UploadFile(filename='a.txt', size=1, headers=Headers({'x-a': 'ä'}))",
    );
    assert!(matches!(non_ascii, CsrfCheck::NonAscii));
}

/// The layout generate.py builds in its temporary directory.
#[test]
fn storage_keys_resolve_as_python() -> std::io::Result<()> {
    let tmp = std::env::temp_dir().join(format!("browser-storage-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let (root, outside) = (tmp.join("root"), tmp.join("outside"));
    fs::create_dir_all(root.join("payslips/2026-11"))?;
    fs::write(root.join("payslips/2026-11/emp.pdf"), "%PDF-1.4 in")?;
    fs::create_dir_all(&outside)?;
    fs::write(outside.join("secret.pdf"), "%PDF-1.4 out")?;
    symlink(&outside, root.join("link-out"))?;
    symlink(root.join("payslips"), root.join("link-in"))?;
    symlink("payslips/2026-11/..", root.join("link-rel"))?;
    symlink("missing-target", root.join("dangling"))?;
    symlink("loop-b", root.join("loop-a"))?;
    symlink("loop-a", root.join("loop-b"))?;
    let storage = LocalPrivateStorage::new(&root.to_string_lossy())?;
    let cases = expected()["storage"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(cases.len(), 21);
    for c in cases {
        let got = match storage.get_bytes(text(&c[0])) {
            Ok(bytes) => format!("ok:{}", String::from_utf8_lossy(&bytes)),
            Err(StorageError::NotFound) => "not_found".into(),
            Err(StorageError::InvalidKey) => "invalid".into(),
            Err(StorageError::Io(_)) => "error".into(),
        };
        assert_eq!(got, text(&c[1]), "{c}");
    }
    storage
        .put_bytes("leave-documents/emp/x.pdf", b"%PDF-", "application/pdf")
        .map_err(|_| std::io::Error::other("put"))?;
    assert_eq!(fs::read(root.join("leave-documents/emp/x.pdf"))?, b"%PDF-");
    assert!(matches!(
        storage.put_bytes("link-out/x.pdf", b"x", "application/pdf"),
        Err(StorageError::InvalidKey)
    ));
    assert!(!outside.join("x.pdf").exists());
    fs::remove_dir_all(&tmp)
}

fn hex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .filter_map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok())
        .collect()
}

/// The media types that are not multipart, from pycompat's form cases.
#[tokio::test]
async fn form_dispatches_on_media_type_as_starlette() {
    let parse = async |content_type: Option<&str>, body: &'static str| {
        let mut request = Request::builder().method("POST").uri("/");
        if let Some(ct) = content_type {
            request = request.header("content-type", ct);
        }
        let request = request.body(Body::from(body)).unwrap_or_default();
        let form = form::parse(request).await.map_err(|e| e.0)?;
        Ok::<_, String>(
            form.0
                .into_iter()
                .map(|(k, v)| match v {
                    Item::Field(s) => (k, s),
                    Item::File(f) => (k, f.filename),
                })
                .collect::<Vec<_>>(),
        )
    };
    let pairs = |p: &[(&str, &str)]| {
        Ok(p.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect())
    };
    assert_eq!(
        parse(
            Some("application/x-www-form-urlencoded"),
            "csrf_token=abc&file=x"
        )
        .await,
        pairs(&[("csrf_token", "abc"), ("file", "x")])
    );
    assert_eq!(
        parse(Some("text/plain"), "csrf_token=abc").await,
        pairs(&[])
    );
    assert_eq!(parse(None, "csrf_token=abc").await, pairs(&[]));
    assert_eq!(
        parse(Some("Multipart/Form-Data"), "x").await,
        Err("Missing boundary in multipart.".to_owned())
    );
    let body = "--b\r\nContent-Disposition: form-data; name=\"csrf_token\"\r\n\r\nabc\r\n--b--\r\n";
    assert_eq!(
        parse(Some("multipart/form-data; boundary=b"), body).await,
        pairs(&[("csrf_token", "abc")])
    );
}

#[tokio::test]
async fn people_read_errors_as_a_page() -> Result<(), Box<dyn std::error::Error>> {
    use axum::{Router, middleware::from_fn, routing::get};
    let app = Router::new()
        .route("/refused", get(|| async { forbidden() }))
        .route(
            "/invalid",
            get(|| async { error(StatusCode::BAD_REQUEST, "x", "<b> is not a date") }),
        )
        .route("/fine", get(|| async { json(StatusCode::OK, &true) }))
        .route("/broken", get(|| async { internal_error() }))
        .route_layer(from_fn(error_page));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let http = reqwest::Client::builder().no_proxy().build()?;
    let chrome = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";
    for (path, accept, status, kind, contained) in [
        (
            "/refused",
            chrome,
            403,
            "text/html",
            "<h1>Access denied.</h1>",
        ),
        ("/refused", chrome, 403, "text/html", "ask HR"),
        ("/refused", "*/*", 403, "application/json", "\"forbidden\""),
        (
            "/invalid",
            chrome,
            400,
            "text/html",
            "&lt;b&gt; is not a date",
        ),
        ("/invalid", chrome, 400, "text/html", "Go back"),
        ("/fine", chrome, 200, "application/json", "true"),
        (
            "/broken",
            chrome,
            500,
            "text/plain",
            "Internal Server Error",
        ),
    ] {
        let reply = http
            .get(format!("{base}{path}"))
            .header("accept", accept)
            .send()
            .await?;
        assert_eq!(reply.status(), status, "{path} {accept}");
        let headers = reply.headers().clone();
        assert!(
            headers["content-type"].to_str()?.starts_with(kind),
            "{path}"
        );
        if status != 500 {
            assert_eq!(headers["cache-control"], "no-store", "{path}");
        }
        let body = reply.text().await?;
        assert!(body.contains(contained), "{path} {body}");
        assert_eq!(headers["content-length"], body.len().to_string().as_str());
    }
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "tests/browser.py provisions an isolated database and obtains Python expectations"]
async fn browser_against_python() -> Result<(), Box<dyn std::error::Error>> {
    use super::service::{self, Error};
    use crate::domain::service::record_auth_failure;
    let url = std::env::var("DATABASE_URL")?;
    let pool = crate::db::test_pool(&url).await?;
    let storage = LocalPrivateStorage::new(&std::env::var("STORAGE_LOCAL_DIR")?)?;
    let cases: Vec<(Json, Json)> = serde_json::from_str(&std::env::var("BROWSER_CASES")?)?;
    assert_eq!(cases.len(), 28);
    for (case, want) in cases {
        let (actor, key, ip) = (
            text(&case["actor"]),
            text(&case["key"]),
            case["ip"].as_str(),
        );
        let mut data = hex(text(&case["data"][0]));
        data.resize(
            data.len() + case["data"][1].as_u64().unwrap_or(0) as usize,
            b'x',
        );
        let error = |e: Error| match e {
            Error::Domain(e) => {
                serde_json::json!({"error": e.message(), "status": e.status_code()})
            }
            Error::Internal => serde_json::json!("internal"),
        };
        let got = match text(&case["kind"]) {
            "download" => {
                match service::download_payslip_pdf(&pool, &storage, actor, key, ip).await {
                    Ok((meta, pdf)) => serde_json::json!({
                        "period_id": meta.period_id,
                        "file_key": meta.file_key,
                        "pay_date": meta.pay_date.to_string(),
                        "sha256": aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &pdf)
                            .as_ref().iter().map(|b| format!("{b:02x}")).collect::<String>(),
                    }),
                    Err(e) => error(e),
                }
            }
            "context" => match service::get_document_upload_context(&pool, actor, key, ip).await {
                Ok(item) => serde_json::to_value(&item)?,
                Err(e) => error(e),
            },
            "upload" => {
                match service::upload_leave_document(&pool, &storage, actor, key, &data, ip).await {
                    Ok(item) => serde_json::to_value(&item)?,
                    Err(e) => error(e),
                }
            }
            _ => {
                record_auth_failure(
                    &pool,
                    "WEB_ROUTE",
                    "upload_leave_document_csrf",
                    Some(actor),
                    ip,
                )
                .await
                .map_err(|e| e.message().to_owned())?;
                Json::Null
            }
        };
        assert_eq!(got, want, "{case}");
    }
    csrf_uploads(pool, storage).await
}

async fn csrf_uploads(
    pool: sqlx::PgPool,
    storage: LocalPrivateStorage,
) -> Result<(), Box<dyn std::error::Error>> {
    use crate::units::browser::{BrowserState, router};
    use std::collections::HashMap;

    #[derive(serde::Deserialize)]
    struct Case {
        path: String,
        headers: HashMap<String, String>,
        body_hex: String,
        status: u16,
        response_headers: HashMap<String, String>,
        text: String,
    }

    let settings = crate::settings::Settings::from_env()?;
    let app = router::<()>(BrowserState {
        pool,
        storage,
        token_secret: settings.token_secret,
        session_cookie_name: settings.session_cookie_name,
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let app = crate::front_door::install(app, &[]);
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<crate::front_door::Connection>(),
        )
        .await
    });
    let client = reqwest::Client::new();
    let routes: Vec<Case> = serde_json::from_str(&std::env::var("BROWSER_ROUTES")?)?;
    for case in routes {
        let mut post = client.post(format!("http://{addr}{}", case.path));
        for (name, value) in case.headers {
            post = post.header(name, value);
        }
        let response = post.body(hex(&case.body_hex)).send().await?;
        assert_eq!(response.status(), case.status, "{}", case.body_hex);
        for (name, value) in case.response_headers {
            assert_eq!(response.headers()[name], value);
        }
        assert_eq!(response.text().await?, case.text);
    }
    server.abort();
    Ok(())
}
