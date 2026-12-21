//! Exercise the real binary twice, with stopped writers during capture and cutover.
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

#[tokio::test]
#[ignore = "requires the disposable recording project and GnuPG"]
async fn stopped_pair_restore_rejects_corruption_and_old_credentials() {
    let mut fixture = Command::new("python3")
        .args([
            "-I",
            "tests/support/recovery.py",
            env!("CARGO_BIN_EXE_teamstead"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(fixture.stdout.take().unwrap()).lines();
    let mut control = fixture.stdin.take().unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut old = Value::Null;
    let mut batch_digest = Value::Null;
    for stage in ["source", "restored"] {
        let line = lines
            .next()
            .expect("fixture failed before serving")
            .unwrap();
        let ready: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(ready["stage"], stage);
        let base = ready["base"].as_str().unwrap();
        let pdf = |cookie: &str| {
            client
                .get(format!("{base}/payslips/2026-11"))
                .header("Cookie", format!("hr_session={cookie}"))
                .send()
        };
        let mcp = |jwt: &str| {
            client
                .get(format!("{base}/mcp/employee"))
                .bearer_auth(jwt)
                .send()
        };
        let token = |code: &str| {
            client
                .post(format!("{base}/token"))
                .form(&[
                    ("grant_type", "authorization_code"),
                    ("code", code),
                    ("client_id", "drill"),
                    (
                        "code_verifier",
                        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    ),
                    ("redirect_uri", "https://example.test/callback"),
                ])
                .send()
        };
        let exchange = token(stage).await.unwrap();
        assert_eq!(exchange.status(), 200);
        let grant: Value = serde_json::from_slice(&exchange.bytes().await.unwrap()).unwrap();
        // GET is rejected only after authenticating the bearer.
        assert_eq!(
            mcp(grant["access_token"].as_str().unwrap())
                .await
                .unwrap()
                .status(),
            405
        );
        if stage == "source" {
            // Compare the source COPY digest with the verified archive after restore.
            assert_eq!(ready["batch_digest"].as_str().unwrap().len(), 64);
            batch_digest = ready["batch_digest"].clone();
            old = grant;
        } else {
            assert_eq!(ready["batch_digest"], batch_digest);
            assert_eq!(
                mcp(old["access_token"].as_str().unwrap())
                    .await
                    .unwrap()
                    .status(),
                401
            );
            assert_eq!(pdf("source").await.unwrap().status(), 403);
            // Authenticate the non-owner at their restored credential generation.
            assert_eq!(pdf("other.2").await.unwrap().status(), 403);
            let escape = client
                .get(format!("{base}/payslips/2026-12"))
                .header("Cookie", "hr_session=restored")
                .send()
                .await
                .unwrap();
            assert_eq!(escape.status(), 500);
            assert!(!escape.text().await.unwrap().contains("%PDF-private"));
            let refresh = client
                .post(format!("{base}/token"))
                .form(&[
                    ("grant_type", "refresh_token"),
                    ("client_id", "drill"),
                    ("refresh_token", old["refresh_token"].as_str().unwrap()),
                ])
                .send()
                .await
                .unwrap();
            for response in [token("unused").await.unwrap(), refresh] {
                assert_eq!(response.status(), 400);
                let error: Value =
                    serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
                assert_eq!(error["error"], "invalid_grant");
            }
        }
        let response = pdf(stage).await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.bytes().await.unwrap().as_ref(), b"%PDF-current");
        writeln!(control, "stop").unwrap();
    }
    assert!(fixture.wait().unwrap().success());
}
