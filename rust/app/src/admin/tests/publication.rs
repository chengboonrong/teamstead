//! B4: a payslip batch is published whole or not at all.
use crate::admin::service::{self, ImportError};
use crate::admin::zip_import::{RosterEntry, check_known, reconcile, scan};
use crate::storage::LocalPrivateStorage;
use crate::units::browser::{BrowserState, router};
use aws_lc_rs::digest::{SHA256, digest};
use sqlx::PgPool;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const PERIOD: &str = "2026-11";
const OWNERS: [&str; 2] = ["emp-alice", "emp-carol"];

/// A stored (uncompressed) ZIP of `files`.
fn zip(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let (mut out, mut central) = (Vec::new(), Vec::new());
    for (name, data) in files {
        let offset = out.len() as u32;
        let crc = crc32fast::hash(data);
        let size = data.len() as u32;
        let fields = |head: &mut Vec<u8>| {
            for v in [0u16, 0, 0, 0x21] {
                head.extend(v.to_le_bytes()); // flags, stored, time, 1980-01-01
            }
            for v in [crc, size, size] {
                head.extend(v.to_le_bytes());
            }
            head.extend((name.len() as u16).to_le_bytes());
            head.extend(0u16.to_le_bytes());
        };
        out.extend(b"PK\x03\x04\x14\x00");
        fields(&mut out);
        out.extend(name.as_bytes());
        out.extend(data);
        central.extend(b"PK\x01\x02\x14\x00\x14\x00");
        fields(&mut central);
        central.extend([0; 10]); // comment, disk, internal and external attributes
        central.extend(offset.to_le_bytes());
        central.extend(name.as_bytes());
    }
    let (start, len, n) = (out.len() as u32, central.len() as u32, files.len() as u16);
    out.extend(central);
    out.extend(b"PK\x05\x06\0\0\0\0");
    out.extend(n.to_le_bytes());
    out.extend(n.to_le_bytes());
    out.extend(len.to_le_bytes());
    out.extend(start.to_le_bytes());
    out.extend([0, 0]);
    out
}

fn pdf(owner: &str, version: &str) -> Vec<u8> {
    format!("%PDF-1.4 {owner} {version}").into_bytes()
}

fn payroll_entry(employee_id: &str) -> RosterEntry<'_> {
    RosterEntry {
        employee_id,
        period: PERIOD,
        sha256: digest(&SHA256, &pdf(employee_id, "payroll"))
            .as_ref()
            .try_into()
            .unwrap(),
    }
}

#[test]
fn swapped_pdfs_report_both_mismatches() {
    let [alice, carol] = OWNERS.map(|owner| pdf(owner, "payroll"));
    let roster = OWNERS.map(payroll_entry);
    let archive = zip(&[
        ("emp-alice.pdf".into(), carol),
        ("emp-carol.pdf".into(), alice),
    ]);
    let employees = super::set(&OWNERS);
    let scanned = scan(&archive).unwrap();
    let errors =
        reconcile(&check_known(scanned, &employees).unwrap(), PERIOD, &roster).unwrap_err();
    assert_eq!(
        errors,
        [
            "emp-alice: PDF digest mismatch",
            "emp-carol: PDF digest mismatch"
        ]
    );
}

#[test]
fn payroll_roster_must_match_the_entire_batch_for_one_period() {
    let files = OWNERS.map(|id| (format!("{id}.pdf"), pdf(id, "payroll")));
    let archive = zip(&files);
    let employees = super::set(&OWNERS);
    let entries = check_known(scan(&archive).unwrap(), &employees).unwrap();
    let check = |roster: &[RosterEntry<'_>]| reconcile(&entries, PERIOD, roster);
    let mut roster = OWNERS.map(payroll_entry);
    roster.reverse();
    check(&roster).unwrap();
    assert_eq!(entries.len(), 2);
    for (entry, (name, data)) in entries.iter().zip(files) {
        assert_eq!(entry.file_name, name);
        assert_eq!(entry.data, data);
    }
    assert_eq!(check(&[]).unwrap_err(), ["Payroll roster required"]);
    roster[0].period = "2026-12";
    assert_eq!(
        check(&roster).unwrap_err(),
        ["emp-carol: payroll period mismatch"]
    );
    assert_eq!(
        check(&["emp-alice", "emp-alice", "emp-bob"].map(payroll_entry)).unwrap_err(),
        [
            "emp-alice: duplicate payroll roster entry",
            "emp-carol: missing from payroll roster",
            "emp-bob: missing PDF",
        ]
    );
    let unknown = super::set(&["emp-alice"]);
    let errors = check_known(scan(&archive).unwrap(), &unknown).unwrap_err();
    assert_eq!(
        errors.message,
        "Bulk payslip upload aborted; unmatched or invalid files: emp-carol.pdf"
    );
}

async fn roster(
    admin: &PgPool,
    period: &str,
    owners: &[&str],
    version: &str,
) -> TestResult<String> {
    let id = uuid::Uuid::new_v4();
    let mut tx = admin.begin().await?;
    for owner in owners {
        sqlx::query("INSERT INTO payroll_roster (roster_id, employee_id, period_id, sha256) VALUES ($1,$2,$3,$4)")
            .bind(id).bind(owner).bind(period).bind(digest(&SHA256, &pdf(owner, version)).as_ref())
            .execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(id.to_string())
}

#[tokio::test]
#[ignore = "needs a new, marked foundation_* database (rust/test-db.sh)"]
async fn swapped_pdfs_cannot_be_confirmed() -> TestResult {
    use crate::admin_routes::{Ctx, Data, Field, Reply, balances_import_csv, payslips_bulk_upload};
    use crate::pycompat::multipart::UploadFile;
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (db, admin) = crate::db::seeded_test_pools().await?;
    let id = roster(&admin, PERIOD, &OWNERS, "payroll").await?;
    let [alice, carol] = OWNERS.map(|owner| pdf(owner, "payroll"));
    let swapped = zip(&[
        ("emp-alice.pdf".into(), carol.clone()),
        ("emp-carol.pdf".into(), alice.clone()),
    ]);
    let clean = zip(&[
        ("emp-alice.pdf".into(), alice),
        ("emp-carol.pdf".into(), carol),
    ]);
    let calls = AtomicUsize::new(0);
    let request = async |actor: &str,
                         period: &str,
                         pay_date: &str,
                         archive: &[u8],
                         proof: &str,
                         version: Option<&str>|
           -> TestResult<(u16, Value)> {
        let actor = sqlx::query_as("SELECT * FROM employees WHERE id=$1")
            .bind(actor)
            .fetch_one(&db)
            .await?;
        let ctx = Ctx {
            pool: &db,
            token_secret: "test",
            cookie: "test",
            ip: None,
            actor: &actor,
            accept: "application/json",
        };
        let file = UploadFile {
            filename: "slips.zip".into(),
            headers: vec![],
            data: archive.to_vec(),
        };
        let mut fields = vec![
            ("file".into(), Field::File(file)),
            ("period_id".into(), Field::Text(period.into())),
            ("pay_date".into(), Field::Text(pay_date.into())),
            ("roster_id".into(), Field::Text(proof.into())),
        ];
        if let Some(v) = version {
            fields.push(("step".into(), Field::Text("confirm".into())));
            fields.push(("version".into(), Field::Text(v.into())));
        }
        let reply = payslips_bulk_upload(&ctx, &Data::Form(fields), &mut |_, _| {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(())
        })
        .await;
        let Reply::Json(status, body) = reply else {
            return Err("expected JSON".into());
        };
        Ok((status, serde_json::from_str(&body)?))
    };
    let submit = async |actor: &str, archive: &[u8], proof: &str, version: Option<&str>| {
        request(actor, PERIOD, "2026-11-28", archive, proof, version).await
    };
    let stale = |(status, body): (u16, Value)| {
        assert_eq!(status, 400, "{body}");
        assert_eq!(body["detail"], super::STALE_REVIEW);
    };
    let before = published(&admin).await?;
    let (status, review) = submit("emp-hr", &swapped, &id, None).await?;
    assert_eq!(status, 200);
    assert_eq!(
        review["errors"],
        json!([
            "emp-alice: PDF digest mismatch",
            "emp-carol: PDF digest mismatch"
        ]),
        "{review}"
    );
    assert!(review["version"].is_null());
    let hr = sqlx::query_as("SELECT * FROM employees WHERE id='emp-hr'")
        .fetch_one(&db)
        .await?;
    let blocked = crate::admin::pages::import_review(
        &hr,
        "token",
        &review,
        crate::admin::pages::ImportKind::Payslips,
    );
    assert_eq!(blocked.matches("PDF digest mismatch").count(), 2);
    assert!(!blocked.contains("value=\"confirm\""));
    stale(submit("emp-hr", &swapped, &id, Some(&id)).await?);
    assert_eq!(published(&admin).await?, before);
    assert!(submit("emp-hr", &clean, "", None).await?.1["version"].is_null());
    assert!(
        sqlx::query("DELETE FROM payroll_roster WHERE false")
            .execute(&db)
            .await
            .is_err()
    );

    sqlx::query(
        "INSERT INTO payslips (employee_id,period_id,pay_date,file_key,uploaded_by)
        VALUES ('emp-alice',$1,'2026-11-01','old.pdf','emp-hr') ON CONFLICT (employee_id,period_id)
        DO UPDATE SET file_key='old.pdf', pay_date=EXCLUDED.pay_date",
    )
    .bind(PERIOD)
    .execute(&admin)
    .await?;
    let review = submit("emp-hr", &clean, &id, None).await?.1;
    assert!(review["replacement_count"].as_u64().unwrap() >= 1);
    let page = crate::admin::pages::import_review(
        &hr,
        "token",
        &review,
        crate::admin::pages::ImportKind::Payslips,
    );
    assert!(page.contains("2026-11-01") && page.contains("2026-11-28"));
    assert!(page.contains(&id) && page.contains("value=\"confirm\""));
    assert!(!page.contains("old.pdf"));
    let version = review["version"].as_str().ok_or("missing version")?;
    let v = Some(version);
    let mut changed = clean.clone();
    changed.extend(b"extra");
    assert_eq!(
        scan(&changed).unwrap().entries,
        scan(&clean).unwrap().entries
    );
    stale(submit("emp-hr", &changed, &id, v).await?);
    stale(submit("emp-hr", &swapped, &id, v).await?);
    sqlx::query(
        "INSERT INTO employees (id, work_email, full_name, department, status, is_hr_admin)
        VALUES ('emp-u9','u9@acme.test','U9','HR','ACTIVE',true)",
    )
    .execute(&admin)
    .await?;
    let wrong_zip_actor = submit("emp-u9", &clean, &id, v).await?;
    let csv = "employee_id,leave_type,year,entitled_days\nemp-alice,ANNUAL,2034,10";
    let review = service::import_opening_balances_csv(&db, "emp-hr", csv, None, None)
        .await
        .map_err(|e| format!("{e:?}"))?;
    let csv_version = review["version"].as_str().ok_or("missing version")?;
    let wrong_actor =
        service::import_opening_balances_csv(&db, "emp-u9", csv, Some(csv_version), None).await;
    sqlx::query("DELETE FROM employees WHERE id='emp-u9'")
        .execute(&admin)
        .await?;
    assert!(
        matches!(wrong_actor, Err(ImportError::Domain(e)) if e.message() == super::STALE_REVIEW)
    );
    stale(wrong_zip_actor);
    stale(request("emp-hr", PERIOD, "2026-11-29", &clean, &id, v).await?);
    stale(request("emp-hr", "2026-12", "2026-11-28", &clean, &id, v).await?);
    // Failed submissions must have left this review available to expire.
    sqlx::query("UPDATE import_reviews SET expires_at=clock_timestamp() WHERE id=$1 RETURNING id")
        .bind(uuid::Uuid::parse_str(version)?)
        .fetch_one(&admin)
        .await?;
    stale(submit("emp-hr", &clean, &id, v).await?);

    let review = submit("emp-hr", &clean, &id, None).await?.1;
    let v = Some(review["version"].as_str().ok_or("missing version")?);
    sqlx::query(
        "UPDATE payslips SET pay_date=pay_date WHERE employee_id='emp-alice' AND period_id=$1",
    )
    .bind(PERIOD)
    .execute(&admin)
    .await?;
    let prior = published(&admin).await?;
    stale(submit("emp-hr", &clean, &id, v).await?);
    assert_eq!(published(&admin).await?, prior);
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    let review = submit("emp-hr", &clean, &id, None).await?.1;
    let v = Some(review["version"].as_str().ok_or("missing version")?);
    // Even replacement evidence for the same files invalidates the old ID.
    let replacement = roster(&admin, PERIOD, &OWNERS, "payroll").await?;
    stale(submit("emp-hr", &clean, &replacement, v).await?);
    let old = submit("emp-hr", &clean, &id, None).await?.1;
    assert_eq!(old["status"], "blocked");
    assert_eq!(
        old["errors"],
        json!([format!(
            "This is not the current payroll roster for {PERIOD}."
        )])
    );
    assert!(old["version"].is_null());
    stale(submit("emp-hr", &clean, &id, v).await?);
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    let id = replacement;
    let review = submit("emp-hr", &clean, &id, None).await?.1;
    let v = Some(review["version"].as_str().ok_or("missing version")?);
    assert_eq!(
        submit("emp-hr", &clean, &id, v).await?.1["uploaded_count"],
        2
    );
    stale(submit("emp-hr", &clean, &id, v).await?);
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    let members: Vec<String> = sqlx::query_scalar(
        "SELECT employee_id FROM audit_batch_members WHERE record_key='2026-11' AND event_id=(
            SELECT event_id FROM audit_log WHERE action_name='admin_bulk_upload_payslips'
              AND outcome='OK' ORDER BY timestamp_utc DESC LIMIT 1)
         ORDER BY employee_id",
    )
    .fetch_all(&admin)
    .await?;
    assert_eq!(members, OWNERS);
    assert!(
        sqlx::query("SELECT * FROM audit_batch_members")
            .execute(&db)
            .await
            .is_err()
    );
    let actor = sqlx::query_as("SELECT * FROM employees WHERE id='emp-hr'")
        .fetch_one(&db)
        .await?;
    let ctx = Ctx {
        pool: &db,
        token_secret: "test",
        cookie: "test",
        ip: None,
        actor: &actor,
        accept: "application/json",
    };
    let csv = "employee_id,leave_type,year,entitled_days\nemp-alice,ANNUAL,2027,10\n\nemp-nobody,SICK,2027,10";
    let data = Data::Form(vec![("csv_text".into(), Field::Text(csv.into()))]);
    assert!(
        matches!(balances_import_csv(&ctx, &data).await, Reply::Json(400, body) if body.contains("Row 4: unknown employee_id"))
    );
    Ok(())
}

async fn confirmed_upload(
    db: &PgPool,
    upload: service::PayslipUpload<'_>,
    store: &mut (dyn FnMut(&str, &[u8]) -> std::io::Result<()> + Send),
) -> Result<serde_json::Value, ImportError> {
    let review = service::bulk_upload_payslips_zip(db, "emp-hr", upload, store, None).await?;
    let version = review["version"].as_str().expect("verified review");
    service::bulk_upload_payslips_zip(
        db,
        "emp-hr",
        service::PayslipUpload {
            version: Some(version),
            ..upload
        },
        store,
        None,
    )
    .await
}

/// Uploads one PDF per owner as emp-hr; `fail_at` makes that store call (1-based) fail.
async fn upload(
    db: &PgPool,
    admin: &PgPool,
    storage: &LocalPrivateStorage,
    version: &str,
    pay_date: &str,
    fail_at: Option<usize>,
) -> Result<serde_json::Value, ImportError> {
    let files: Vec<_> = OWNERS
        .iter()
        .map(|o| (format!("{o}.pdf"), pdf(o, version)))
        .collect();
    let mut calls = 0;
    let mut store = |key: &str, bytes: &[u8]| {
        calls += 1;
        if Some(calls) == fail_at {
            return Err(std::io::Error::other("injected"));
        }
        storage
            .publish_bytes(key, bytes)
            .map_err(|e| std::io::Error::other(format!("{e:?}")))
    };
    let proof = roster(admin, PERIOD, &OWNERS, version).await.unwrap();
    confirmed_upload(
        db,
        service::PayslipUpload {
            period_id: PERIOD,
            pay_date,
            zip_bytes: &zip(&files),
            roster_id: &proof,
            version: None,
        },
        &mut store,
    )
    .await
}

/// Each owner's payslip row (key and pay date) and the successful upload audits.
async fn published(admin: &PgPool) -> TestResult<(Vec<(String, String, String)>, i64)> {
    let rows = sqlx::query_as(
        "SELECT employee_id, file_key, pay_date::text FROM payslips
         WHERE period_id=$1 AND employee_id = ANY($2) ORDER BY employee_id",
    )
    .bind(PERIOD)
    .bind(OWNERS.map(String::from).to_vec())
    .fetch_all(admin)
    .await?;
    let audits = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE action_name='admin_bulk_upload_payslips' AND outcome='OK'",
    )
    .fetch_one(admin)
    .await?;
    Ok((rows, audits))
}

/// What each owner's browser session gets from GET /payslips/2026-11.
async fn fetched(base: &str) -> TestResult<Vec<Vec<u8>>> {
    let client = reqwest::Client::builder().no_proxy().build()?;
    let mut out = Vec::new();
    for owner in OWNERS {
        let response = client
            .get(format!("{base}/payslips/{PERIOD}"))
            .header("cookie", format!("hr_session=b4-session-{owner}"))
            .send()
            .await?;
        assert_eq!(response.status(), 200, "{owner}");
        out.push(response.bytes().await?.to_vec());
    }
    Ok(out)
}

fn versions(version: &str) -> Vec<Vec<u8>> {
    OWNERS.iter().map(|o| pdf(o, version)).collect()
}

#[tokio::test]
#[ignore = "needs a new, marked foundation_* database (rust/test-db.sh)"]
async fn second_pdf_failure_preserves_published_batch() -> TestResult {
    let (db, admin) = crate::db::seeded_test_pools().await?;
    for owner in OWNERS {
        let hash: String = digest(&SHA256, format!("b4-session-{owner}").as_bytes())
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        sqlx::query(
            "INSERT INTO browser_sessions (session_hash, employee_id, expires_at, created_at, last_seen_at)
             VALUES ($1, $2, '2100-01-01T00:00:00Z', now(), now())",
        )
        .bind(hash)
        .bind(owner)
        .execute(&admin)
        .await?;
    }
    let root = std::env::temp_dir().join(format!("b4-{}", uuid::Uuid::new_v4()));
    let storage = LocalPrivateStorage::new(root.to_str().ok_or("temp dir")?)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let app: axum::Router = router(BrowserState {
        pool: db.clone(),
        storage: storage.clone(),
        token_secret: "b4-test".into(),
        session_cookie_name: "hr_session".into(),
    });
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
    });

    upload(&db, &admin, &storage, "v1", "2026-11-27", None)
        .await
        .map_err(|e| format!("{e:?}"))?;
    let before = published(&admin).await?;
    assert_eq!(fetched(&base).await?, versions("v1"));

    // The second file fails to store; then, in another run, the commit fails.
    let failed = upload(&db, &admin, &storage, "v2", "2026-11-30", Some(2)).await;
    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(published(&admin).await?, before, "after the I/O failure");
    assert_eq!(
        fetched(&base).await?,
        versions("v1"),
        "after the I/O failure"
    );

    sqlx::raw_sql(
        "CREATE FUNCTION b4_fail() RETURNS trigger LANGUAGE plpgsql AS
           $$ BEGIN RAISE EXCEPTION 'injected commit failure'; END $$;
         CREATE CONSTRAINT TRIGGER b4_fail AFTER INSERT OR UPDATE ON payslips
           DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION b4_fail();",
    )
    .execute(&admin)
    .await?;
    let failed = upload(&db, &admin, &storage, "v2", "2026-11-30", None).await;
    sqlx::raw_sql("DROP TRIGGER b4_fail ON payslips; DROP FUNCTION b4_fail();")
        .execute(&admin)
        .await?;
    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(published(&admin).await?, before, "after the commit failure");
    assert_eq!(
        fetched(&base).await?,
        versions("v1"),
        "after the commit failure"
    );

    // The retry publishes both new versions; the old ones stay stored.
    upload(&db, &admin, &storage, "v2", "2026-11-30", None)
        .await
        .map_err(|e| format!("{e:?}"))?;
    let (rows, audits) = published(&admin).await?;
    assert_eq!(audits, before.1 + 1);
    for (row, old) in rows.iter().zip(&before.0) {
        assert_eq!(row.2, "2026-11-30");
        assert_ne!(row.1, old.1, "a new version gets a new key");
        assert_eq!(
            storage.get_bytes(&old.1).map_err(|e| format!("{e:?}"))?,
            pdf(&old.0, "v1")
        );
    }
    assert_eq!(fetched(&base).await?, versions("v2"));

    server.abort();
    std::fs::remove_dir_all(root)?;
    Ok(())
}

/// A concurrent upload of the same bytes with another pay date keeps every key,
/// so only the row version shows the change. The later upload must not win.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a new, marked foundation_* database (rust/test-db.sh)"]
async fn concurrent_same_bytes_new_pay_date_is_rejected() -> TestResult {
    // Owner and period of their own: the other DB tests run beside this one.
    const OWNER: &str = "emp-mgr-b";
    const MONTH: &str = "2027-03";
    let (db, admin) = crate::db::seeded_test_pools().await?;
    let root = std::env::temp_dir().join(format!("b4-race-{}", uuid::Uuid::new_v4()));
    let storage = LocalPrivateStorage::new(root.to_str().ok_or("temp dir")?)?;
    let files = zip(&[(format!("{OWNER}.pdf"), pdf(OWNER, "v1"))]);
    let publish = |key: &str, bytes: &[u8]| {
        storage
            .publish_bytes(key, bytes)
            .map_err(|e| std::io::Error::other(format!("{e:?}")))
    };
    let proof = roster(&admin, MONTH, &[OWNER], "v1").await?;
    let upload =
        async |pay_date: &str,
               store: &mut (dyn FnMut(&str, &[u8]) -> std::io::Result<()> + Send)| {
            confirmed_upload(
                &db,
                service::PayslipUpload {
                    period_id: MONTH,
                    pay_date,
                    zip_bytes: &files,
                    roster_id: &proof,
                    version: None,
                },
                store,
            )
            .await
        };
    let pay_date = async || -> TestResult<(String, String)> {
        Ok(sqlx::query_as(
            "SELECT file_key, pay_date::text FROM payslips WHERE employee_id=$1 AND period_id=$2",
        )
        .bind(OWNER)
        .bind(MONTH)
        .fetch_one(&admin)
        .await?)
    };
    upload("2027-03-27", &mut { publish })
        .await
        .map_err(|e| format!("{e:?}"))?;
    let (key, _) = pay_date().await?;

    // While this upload stores its file, another one publishes the same bytes for the 30th.
    let mut raced = false;
    let mut store = |key: &str, bytes: &[u8]| {
        if !raced {
            raced = true;
            let handle = tokio::runtime::Handle::current();
            tokio::task::block_in_place(|| handle.block_on(upload("2027-03-30", &mut { publish })))
                .map_err(|e| std::io::Error::other(format!("{e:?}")))?;
        }
        publish(key, bytes)
    };
    let late = upload("2027-03-31", &mut store).await;
    assert!(raced);
    assert!(
        matches!(&late, Err(ImportError::Domain(e)) if e.message() == "Payslips for 2027-03 changed during this upload. Upload the ZIP again."),
        "{late:?}"
    );
    assert_eq!(pay_date().await?, (key.clone(), "2027-03-30".into()));

    // Even a new roster row, absent when the files were staged, invalidates the review.
    let mut change_roster = |key: &str, bytes: &[u8]| {
        let handle = tokio::runtime::Handle::current();
        let insert = sqlx::query(
            "INSERT INTO payroll_roster (roster_id, employee_id, period_id, sha256)
             SELECT roster_id, 'emp-alice', period_id, sha256 FROM payroll_roster
             WHERE roster_id=$1 AND employee_id=$2",
        )
        .bind(uuid::Uuid::parse_str(&proof).unwrap())
        .bind(OWNER)
        .execute(&admin);
        tokio::task::block_in_place(|| handle.block_on(insert)).map_err(std::io::Error::other)?;
        publish(key, bytes)
    };
    let stale = upload("2027-03-31", &mut change_roster).await;
    assert!(
        matches!(&stale, Err(ImportError::Domain(e)) if e.message() == super::STALE_REVIEW),
        "{stale:?}"
    );
    assert_eq!(pay_date().await?, (key, "2027-03-30".into()));
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs a new, marked foundation_* database (rust/test-db.sh)"]
async fn superseding_roster_blocks_publication_without_locking_employee() -> TestResult {
    const MONTH: &str = "2035-01";
    const OWNER: &str = "emp-alice";
    let (db, admin) = crate::db::seeded_test_pools().await?;
    let id = roster(&admin, MONTH, &[OWNER], "first").await?;
    let upload = service::PayslipUpload {
        period_id: MONTH,
        pay_date: "2035-01-28",
        zip_bytes: &zip(&[(format!("{OWNER}.pdf"), pdf(OWNER, "first"))]),
        roster_id: &id,
        version: None,
    };
    let review =
        service::bulk_upload_payslips_zip(&db, "emp-hr", upload, &mut |_, _| unreachable!(), None)
            .await
            .map_err(|e| format!("{e:?}"))?;
    let version = review["version"].as_str().ok_or("missing version")?;
    // The uncommitted correction is invisible to the initial check. The final read must wait.
    let mut load = admin.begin().await?;
    sqlx::query(
        "INSERT INTO payroll_roster (roster_id, employee_id, period_id, sha256)
                 VALUES (gen_random_uuid(), $1, $2, $3)",
    )
    .bind(OWNER)
    .bind(MONTH)
    .bind(digest(&SHA256, &pdf(OWNER, "corrected")).as_ref())
    .execute(&mut *load)
    .await?;
    let release = async {
        super::wait_for_lock_conflict(&mut load).await?;
        sqlx::query("SELECT 1 FROM employees WHERE id=$1 FOR NO KEY UPDATE NOWAIT")
            .bind(OWNER)
            .fetch_one(&admin)
            .await?;
        load.commit().await
    };
    let confirm = async {
        service::bulk_upload_payslips_zip(
            &db,
            "emp-hr",
            service::PayslipUpload {
                version: Some(version),
                ..upload
            },
            &mut |_, _| Ok(()),
            None,
        )
        .await
    };
    let (result, released) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(confirm, release)
    })
    .await?;
    released?;
    assert!(matches!(result, Err(ImportError::Domain(e)) if e.message() == super::STALE_REVIEW));
    let counts: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM payroll_roster WHERE period_id=$1),
                (SELECT count(*) FROM payslips WHERE period_id=$1)",
    )
    .bind(MONTH)
    .fetch_one(&admin)
    .await?;
    assert_eq!(counts, (2, 0));
    Ok(())
}
