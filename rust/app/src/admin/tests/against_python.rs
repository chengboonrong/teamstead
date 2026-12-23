//! The Rust half of tests/admin_service.py: run its calls, write the results for it to compare.
use super::unhex;
use crate::admin::service::{self, EmployeeInput, ImportError};
use crate::domain::DomainError;
use crate::storage::LocalPrivateStorage;
use serde_json::{Value, json};
use sqlx::PgPool;

type Error = Box<dyn std::error::Error>;

fn text<'a>(args: &'a Value, key: &str) -> Result<&'a str, Error> {
    args[key]
        .as_str()
        .ok_or_else(|| format!("{key} missing").into())
}

fn domain(result: Result<Value, DomainError>) -> Value {
    result.unwrap_or_else(|e| json!({"error": e.message()}))
}

fn rows(result: Result<Vec<service::Record>, DomainError>) -> Value {
    domain(result.map(|rows| Value::Array(rows.into_iter().map(Value::Object).collect())))
}

fn import(result: Result<Value, ImportError>) -> Value {
    match result {
        Ok(v) => v,
        Err(ImportError::Domain(e)) => json!({"error": e.message()}),
        Err(ImportError::Bulk(b)) => {
            json!({"error": b.message, "unmatched_files": b.unmatched_files})
        }
        Err(ImportError::Unhandled) => json!("<exception>"),
    }
}

async fn call(
    pool: &PgPool,
    storage: &LocalPrivateStorage,
    method: &str,
    a: &Value,
) -> Result<Value, Error> {
    let actor = text(a, "actor_id")?;
    let opt = |key: &str| a[key].as_str();
    Ok(match method {
        "list_employees" => rows(service::list_employees(pool, actor, None).await),
        "upsert_employee" => {
            let input = EmployeeInput {
                employee_id: text(a, "employee_id")?,
                work_email: text(a, "work_email")?,
                full_name: text(a, "full_name")?,
                department: text(a, "department")?,
                status: text(a, "status")?,
                reporting_manager_id: opt("reporting_manager_id"),
                is_hr_admin: a["is_hr_admin"].as_bool().ok_or("is_hr_admin")?,
            };
            domain(
                service::upsert_employee(pool, actor, &input, None)
                    .await
                    .map(Value::Object),
            )
        }
        "list_leave_types" => rows(service::list_leave_types(pool, actor, None).await),
        "upsert_leave_type" => domain(
            service::upsert_leave_type(
                pool,
                actor,
                text(a, "code")?,
                text(a, "display_name")?,
                text(a, "chat_label")?,
                a["requires_document"]
                    .as_bool()
                    .ok_or("requires_document")?,
                false,
                None,
            )
            .await
            .map(Value::Object),
        ),
        "list_leave_balances" => {
            rows(service::list_leave_balances(pool, actor, opt("year"), None).await)
        }
        "upsert_leave_balance" => domain(
            service::upsert_leave_balance(
                pool,
                actor,
                text(a, "employee_id")?,
                text(a, "leave_type")?,
                text(a, "year")?,
                text(a, "entitled_days")?,
                opt("used_days"),
                None,
            )
            .await
            .map(Value::Object),
        ),
        "import_opening_balances_csv" => import(
            service::import_opening_balances_csv(pool, actor, text(a, "csv_text")?, None, None)
                .await,
        ),
        "list_holidays" => rows(service::list_holidays(pool, actor, opt("year"), None).await),
        "upsert_holiday" => domain(
            service::upsert_holiday(
                pool,
                actor,
                text(a, "holiday_date")?,
                text(a, "name")?,
                None,
            )
            .await
            .map(Value::Object),
        ),
        "delete_holiday" => domain(
            service::delete_holiday(pool, actor, text(a, "holiday_date")?, None)
                .await
                .map(|()| Value::Null),
        ),
        "list_all_leave_requests" => rows(
            service::list_all_leave_requests(pool, actor, opt("status"), opt("year"), None).await,
        ),
        "cancel_leave_request_as_hr" => domain(
            service::cancel_leave_request_as_hr(
                pool,
                actor,
                text(a, "request_id")?,
                opt("note"),
                None,
                None,
            )
            .await
            .map(|(value, _)| value),
        ),
        "correct_approved_leave_days" => domain(
            service::correct_approved_leave_days(
                pool,
                actor,
                text(a, "request_id")?,
                text(a, "new_working_days")?,
                opt("note"),
                None,
                None,
            )
            .await
            .map(|(value, _)| value),
        ),
        "list_all_payslips" => {
            rows(service::list_all_payslips(pool, actor, opt("period_id"), None).await)
        }
        "bulk_upload_payslips_zip" => {
            let mut store = |key: &str, data: &[u8]| {
                storage
                    .publish_bytes(key, data)
                    .map_err(|e| std::io::Error::other(format!("{e:?}")))
            };
            import(
                service::bulk_upload_payslips_zip(
                    pool,
                    actor,
                    service::PayslipUpload {
                        period_id: text(a, "period_id")?,
                        pay_date: text(a, "pay_date")?,
                        zip_bytes: &unhex(text(a, "zip_hex")?),
                        roster_id: "",
                        version: None,
                    },
                    &mut store,
                    None,
                )
                .await,
            )
        }
        "list_recent_audit_events" => {
            rows(service::list_recent_audit_events(pool, actor, text(a, "limit")?, None).await)
        }
        other => return Err(format!("unknown method {other}").into()),
    })
}

#[tokio::test]
#[ignore = "tests/admin_service.py provisions an isolated database and compares with Python"]
async fn admin_service_against_python() -> Result<(), Error> {
    let url = std::env::var("DATABASE_URL")?;
    let pool = crate::db::test_pool(&url).await?;
    let storage = LocalPrivateStorage::new(&std::env::var("STORAGE_LOCAL_DIR")?)?;
    let cases: Vec<(String, Value)> = serde_json::from_str(&std::env::var("ADMIN_SERVICE_CASES")?)?;
    let mut results = Vec::with_capacity(cases.len());
    for (method, args) in &cases {
        results.push(call(&pool, &storage, method, args).await?);
    }
    std::fs::write(
        std::env::var("ADMIN_SERVICE_OUT")?,
        serde_json::to_string(&results)?,
    )?;
    std::fs::write(
        std::env::var("ADMIN_ROUTE_OUT")?,
        serde_json::to_string(&routes(pool, &url).await?)?,
    )?;
    Ok(())
}

/// tests/admin_service.py ROUTE_CASES through the admin router on a local port.
async fn routes(pool: PgPool, url: &str) -> Result<Vec<Value>, Error> {
    let settings = crate::settings::Settings::from_vars([
        ("DATABASE_URL".into(), url.into()),
        (
            "TOKEN_SECRET".into(),
            std::env::var_os("TOKEN_SECRET").ok_or("TOKEN_SECRET")?,
        ),
        (
            "STORAGE_LOCAL_DIR".into(),
            std::env::var_os("STORAGE_LOCAL_DIR").ok_or("STORAGE_LOCAL_DIR")?,
        ),
        ("SESSION_COOKIE_NAME".into(), "hr_session".into()),
    ])?;
    let app = crate::admin_routes::router::<()>(pool, std::sync::Arc::new(settings))?;
    let app = crate::front_door::install(app, &[]);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<crate::front_door::Connection>(),
        )
        .await
    });
    let cases: Vec<Value> = serde_json::from_str(&std::env::var("ADMIN_ROUTE_CASES")?)?;
    let client = reqwest::Client::new();
    let mut out = Vec::with_capacity(cases.len());
    for case in &cases {
        let response = client
            .post(format!("{base}{}", text(case, "path")?))
            .header("content-type", text(case, "content_type")?)
            .header("accept", "application/json")
            .header("cookie", "hr_session=rec-session-hr")
            .header("x-forwarded-for", "192.0.2.9")
            .body(unhex(text(case, "body_hex")?))
            .send()
            .await?;
        let status = response.status().as_u16();
        let headers: Vec<Value> = [
            "content-type",
            "cache-control",
            "pragma",
            "x-content-type-options",
            "referrer-policy",
        ]
        .iter()
        .map(|h| json!([h, response.headers().get(*h).and_then(|v| v.to_str().ok())]))
        .collect();
        out.push(json!([status, headers, response.text().await?]));
    }
    server.abort();
    Ok(out)
}
