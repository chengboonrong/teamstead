use crate::{
    employee::live_subject,
    oauth::{OAuthError, Service},
    pycompat::web::{Pairs, query_pairs},
    settings::Settings,
};
use axum::http::StatusCode;
use serde_json::Value;

type Test = Result<(), Box<dyn std::error::Error>>;

fn exchange(code: &str, client: &str, path: &str, verifier: char) -> Pairs {
    query_pairs(format!(
        "grant_type=authorization_code&client_id={client}&redirect_uri=https://client.example.test/{path}&code={code}&code_verifier={}",
        verifier.to_string().repeat(43)
    ).as_bytes())
}

fn refresh(grant: &Value) -> Pairs {
    query_pairs(
        format!(
            "grant_type=refresh_token&client_id=grant-client&refresh_token={}",
            grant["refresh_token"].as_str().unwrap()
        )
        .as_bytes(),
    )
}

fn denied(result: crate::oauth::Result<Value>) {
    assert!(matches!(
        result,
        Err(OAuthError::Protocol(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            _
        ))
    ));
}

async fn live(service: &Service, grant: &Value) -> bool {
    live_subject(
        &service.pool,
        &service.settings,
        grant["access_token"].as_str().unwrap(),
    )
    .await
    .unwrap()
    .as_deref()
        == Some("grant-user")
}

#[tokio::test]
#[ignore = "requires disposable Postgres"]
async fn code_reuse_is_scoped_to_one_verified_grant() -> Test {
    let (pool, _) = crate::db::seeded_test_pools().await?;
    sqlx::raw_sql(
        "INSERT INTO employees(id,work_email,full_name,department,status)
         VALUES ('grant-user','grant@example.test','Test','Test','ACTIVE');
         INSERT INTO oauth_clients(client_id,redirect_uris,registration_type)
         SELECT id,ARRAY['https://client.example.test/cb'],'STATIC'
         FROM unnest(ARRAY['grant-client','other-client']) id;
         INSERT INTO oauth_authorization_codes(code_hash,client_id,employee_id,redirect_uri,
             code_challenge,code_challenge_method,expires_at)
         SELECT encode(sha256(code::bytea),'hex'),'grant-client','grant-user',
             'https://client.example.test/cb',
             translate(encode(sha256(repeat('a',43)::bytea),'base64'),'+/=','-_'),
             'S256',now()+interval '5 minutes'
         FROM unnest(ARRAY['first','second','concurrent','rotation']) code",
    )
    .execute(&pool)
    .await?;
    let service = Service::new(Settings::from_vars([])?.into(), pool);
    let form = |code| exchange(code, "grant-client", "cb", 'a');
    let first = service.token(&form("first"), None).await.unwrap();
    let second = service.token(&form("second"), None).await.unwrap();
    for invalid in [
        exchange("first", "other-client", "cb", 'a'),
        exchange("first", "grant-client", "other", 'a'),
        exchange("first", "grant-client", "cb", 'b'),
    ] {
        denied(service.token(&invalid, None).await);
    }
    assert!(live(&service, &first).await);
    let next = service.token(&refresh(&first), None).await.unwrap();
    assert!(live(&service, &next).await);
    denied(service.token(&form("first"), None).await);
    assert!(!live(&service, &first).await);
    assert!(!live(&service, &next).await);
    denied(service.token(&refresh(&next), None).await);
    assert!(live(&service, &second).await);
    sqlx::query("UPDATE oauth_authorization_codes SET expires_at=now()-interval '1 minute' WHERE code_hash=encode(sha256('second'::bytea),'hex')")
        .execute(&service.pool).await?;
    denied(service.token(&form("second"), None).await);
    assert!(live(&service, &second).await);
    assert!(service.token(&refresh(&second), None).await.is_ok());

    let request = form("concurrent");
    let pair = tokio::join!(service.token(&request, None), service.token(&request, None));
    let (grant, refusal) = match pair {
        (Ok(grant), refusal) | (refusal, Ok(grant)) => (grant, refusal),
        _ => panic!("one exchange must succeed"),
    };
    denied(refusal);
    assert!(!live(&service, &grant).await);
    denied(service.token(&refresh(&grant), None).await);

    let request = form("rotation");
    let grant = service.token(&request, None).await.unwrap();
    let rotate = refresh(&grant);
    let (rotation, replay) =
        tokio::join!(service.token(&rotate, None), service.token(&request, None));
    denied(replay);
    assert!(!live(&service, &grant).await);
    match rotation {
        Ok(child) => {
            assert!(!live(&service, &child).await);
            denied(service.token(&refresh(&child), None).await);
        }
        err => denied(err),
    }
    Ok(())
}
