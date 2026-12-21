use super::*;
use crate::{
    domain::service::set_employee_status,
    oauth::{Service, Start, session},
    pycompat::web::query_pairs,
    settings::Settings,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

async fn code(service: &Service) -> TestResult<String> {
    let request = query_pairs(b"client_id=u4&redirect_uri=https://recipient.test/cb&response_type=code&code_challenge_method=S256&code_challenge=13QMMIJtH9CDpRlj-SUHoYAaIEVxRWBOdnaTwlvDJVY");
    let Start::Picker(state, _) = service
        .authorize(&request, None)
        .await
        .map_err(|e| format!("{e:?}"))?
    else {
        return Err("expected dev picker".into());
    };
    let form = query_pairs(format!("state={state}&employee_id=emp-bob").as_bytes());
    let cb = service
        .dev_complete(&form, true, None)
        .await
        .map_err(|e| format!("{e:?}"))?;
    Ok(reqwest::Url::parse(&cb.url)?
        .query_pairs()
        .find(|(k, _)| k == "code")
        .ok_or("missing code")?
        .1
        .into_owned())
}

#[tokio::test]
#[ignore = "requires the fresh marked database from rust/test-db.sh"]
async fn verified_email_change_invalidates_every_old_credential() -> TestResult {
    let (db, admin) = crate::db::seeded_test_pools().await?;
    sqlx::raw_sql(
        "INSERT INTO oauth_clients(client_id,redirect_uris,registration_type)
              VALUES ('u4',ARRAY['https://recipient.test/cb'],'STATIC');
              UPDATE employees SET is_hr_admin=true WHERE id='emp-bob'",
    )
    .execute(&admin)
    .await?;
    let settings = Settings::from_vars([("DEV_LOGIN_ENABLED".into(), "true".into())])?;
    let service = Service::new(settings.clone().into(), db.clone());
    let login = query_pairs(b"employee_id=emp-bob");
    let cookie = service
        .dev_complete(&login, false, None)
        .await
        .map_err(|e| format!("{e:?}"))?
        .cookie
        .ok_or("missing cookie")?;
    assert!(matches!(
        session::browser_session(&db, &cookie, None, true).await,
        Ok(Some(_))
    ));
    let exchange = |code: String| {
        query_pairs(format!("grant_type=authorization_code&client_id=u4&code={code}&redirect_uri=https://recipient.test/cb&code_verifier=rec-verifier-0123456789-abcdefghijklmnopqrstuvwxyz").as_bytes())
    };
    let unused = exchange(code(&service).await?);
    let tokens = service
        .token(&exchange(code(&service).await?), None)
        .await
        .map_err(|e| format!("{e:?}"))?;
    let refresh = query_pairs(
        format!(
            "grant_type=refresh_token&client_id=u4&refresh_token={}",
            tokens["refresh_token"].as_str().ok_or("missing refresh")?
        )
        .as_bytes(),
    );
    let access = tokens["access_token"].as_str().ok_or("missing access")?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/mcp/employee", listener.local_addr()?);
    let router: axum::Router = crate::employee::router(db.clone(), settings);
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let get = |access: &str| reqwest::Client::new().get(&url).bearer_auth(access).send();
    assert_eq!(get(access).await?.status(), 405);
    let input = EmployeeInput {
        employee_id: "emp-bob",
        work_email: "new@acme.test",
        full_name: "Bob",
        department: "Engineering",
        status: "ACTIVE",
        reporting_manager_id: None,
        is_hr_admin: false,
    };
    assert!(
        service::upsert_employee(&db, "emp-hr", &input, None)
            .await
            .is_err(),
        "blind email edit accepted"
    );
    use service::{EmployeeChange, change_employee};
    let notifier = Notifier::new(None, "http://hr.example.test");
    let edit = |change| change_employee(&db, &notifier, "emp-hr", "emp-bob", change, None);
    let rebind = || edit(EmployeeChange::Rebind("new@acme.test"));
    assert!(matches!(rebind().await, Err(DomainError::Validation(_))));
    let profile = edit(EmployeeChange::Profile {
        name: "Bob",
        department: "Engineering",
        manager: None,
    })
    .await
    .map_err(|e| format!("{e:?}"))?;
    assert_eq!(profile["reporting_manager_id"], "emp-mgr-a");
    assert_eq!(profile["is_hr_admin"], true);
    assert_eq!(profile["status"], "ACTIVE");
    sqlx::query("INSERT INTO employee_google_identities(employee_id,issuer,subject,approved_email,approved_generation)
        VALUES ('emp-bob','https://accounts.google.com','subject-bob','new@acme.test',1)").execute(&admin).await?;
    assert!(
        sqlx::query("UPDATE employee_google_identities SET subject='forged'")
            .execute(&db)
            .await
            .is_err()
    );
    // Sign both generations with the same issuance instant. A timestamp
    // cutoff would either admit the old token or reject its replacement.
    let instant = chrono::Utc::now();
    let mut signer = crate::oauth::access::AccessToken::new(&service.settings);
    let legacy = signer
        .issue("emp-bob", Some("u4"), "mcp:employee", instant)
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(get(&legacy).await?.status(), 405);
    let updated = rebind().await.map_err(|e| format!("{e:?}"))?;
    assert_eq!(updated["work_email"], "new@acme.test");
    assert_eq!(get(&legacy).await?.status(), 401);
    signer.generation = 1;
    // B7 (ADR-132): a token minted now carries the consent epoch the rebind bumped.
    signer.epoch = sqlx::query_scalar(
        "SELECT consent_epoch FROM employee_credential_versions WHERE employee_id='emp-bob'",
    )
    .fetch_one(&admin)
    .await?;
    let replacement = signer
        .issue("emp-bob", Some("u4"), "mcp:employee", instant)
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(get(&replacement).await?.status(), 405);
    let retained: bool = sqlx::query_scalar(
        "SELECT
        EXISTS (SELECT FROM browser_sessions WHERE employee_id='emp-bob') OR
        EXISTS (SELECT FROM oauth_authorization_codes WHERE employee_id='emp-bob') OR
        EXISTS (SELECT FROM oauth_refresh_tokens WHERE employee_id='emp-bob')",
    )
    .fetch_one(&admin)
    .await?;
    assert!(!retained);
    for key in ["status", "reporting_manager_id", "is_hr_admin"] {
        assert_eq!(updated[key], profile[key]);
    }
    assert!(matches!(
        session::browser_session(&db, &cookie, None, false).await,
        Ok(None)
    ));
    for old in [&unused, &refresh] {
        assert!(matches!(
            service.token(old, None).await,
            Err(crate::oauth::OAuthError::Protocol(_, "invalid_grant", _))
        ));
    }
    let new_cookie = service
        .dev_complete(&login, false, None)
        .await
        .map_err(|e| format!("{e:?}"))?
        .cookie
        .ok_or("missing cookie")?;
    assert!(matches!(
        session::browser_session(&db, &new_cookie, None, true).await,
        Ok(Some(_))
    ));
    assert_eq!(get(access).await?.status(), 401);
    let new = service
        .token(&exchange(code(&service).await?), None)
        .await
        .map_err(|e| format!("{e:?}"))?;
    let next = service
        .token(
            &query_pairs(
                format!(
                    "grant_type=refresh_token&client_id=u4&refresh_token={}",
                    new["refresh_token"].as_str().ok_or("missing refresh")?
                )
                .as_bytes(),
            ),
            None,
        )
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(
        get(next["access_token"].as_str().ok_or("missing access")?)
            .await?
            .status(),
        405
    );
    assert_eq!(get(access).await?.status(), 401);
    server.abort();
    edit(EmployeeChange::Revoke)
        .await
        .map_err(|e| format!("{e:?}"))?;
    let status =
        |value| set_employee_status(&db, Some("emp-hr"), "emp-bob", value, "HR_ADMIN", None);
    status("TERMINATED").await.map_err(|e| format!("{e:?}"))?;
    assert!(matches!(
        status("ACTIVE").await,
        Err(DomainError::Validation(_))
    ));
    assert!(matches!(
        service::upsert_employee(&db, "emp-hr", &input, None).await,
        Err(DomainError::Validation(_))
    ));
    assert_eq!(
        session::generation(&mut *db.acquire().await?, "emp-bob")
            .await
            .map_err(|e| format!("{e:?}"))?,
        1
    );
    sqlx::raw_sql(
        "DELETE FROM oauth_clients WHERE client_id='u4';
        DELETE FROM employee_google_identities WHERE employee_id='emp-bob';
        DELETE FROM employee_credential_versions WHERE employee_id='emp-bob';
        UPDATE employees SET status='ACTIVE',work_email='bob@acme.test',full_name='Bob Ismail' WHERE id='emp-bob'",
    )
    .execute(&admin)
    .await?;

    Ok(())
}

#[tokio::test]
#[ignore = "requires the fresh marked database from rust/test-db.sh"]
async fn concurrent_last_admin_removals() -> TestResult {
    let notifier = Notifier::new(None, "http://hr.example.test");
    let (db, admin) = crate::db::seeded_test_pools().await?;
    sqlx::query("UPDATE employees SET is_hr_admin=true WHERE id='emp-bob'")
        .execute(&admin)
        .await?;
    let (a, b) = tokio::join!(
        set_employee_status(&db, Some("emp-hr"), "emp-hr", "SUSPENDED", "HR_ADMIN", None),
        service::change_employee(
            &db,
            &notifier,
            "emp-bob",
            "emp-bob",
            service::EmployeeChange::Revoke,
            None
        )
    );
    let remaining: i64 =
        sqlx::query_scalar("SELECT count(*) FROM employees WHERE is_hr_admin AND status='ACTIVE'")
            .fetch_one(&db)
            .await?;
    assert_eq!(remaining, 1);
    assert!(matches!(
        (&a, &b),
        (Ok(()), Err(DomainError::Validation(_))) | (Err(DomainError::Validation(_)), Ok(_))
    ));
    sqlx::query("UPDATE employees SET is_hr_admin=(id='emp-hr'),status='ACTIVE' WHERE id IN ('emp-hr','emp-bob')").execute(&admin).await?;
    assert!(matches!(
        service::change_employee(
            &db,
            &notifier,
            "emp-hr",
            "emp-hr",
            service::EmployeeChange::Revoke,
            None
        )
        .await,
        Err(DomainError::Validation(_))
    ));
    assert!(matches!(
        set_employee_status(&db, None, "emp-hr", "SUSPENDED", "SYSTEM", None).await,
        Err(DomainError::Validation(_))
    ));
    Ok(())
}
