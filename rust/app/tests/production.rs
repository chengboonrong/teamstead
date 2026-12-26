use std::io;
use std::net::TcpListener;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const DB_KEY: &str = "37d89a00d99e34415bfd50053bd84ee6f42298c160187fadaa712957bef6650b";
const TOKEN: &str = "c68e6aefc985553a56126712068506e4947717fc2d71438634426dc54a191551";

fn production_server(database_url: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_teamstead"));
    command.env_clear().envs([
        ("APP_PROFILE", "production"),
        (
            "OAUTH_CLIENTS",
            r#"[{"client_id":"test","name":"Test","redirect_uris":["https://client.test/cb"]}]"#,
        ),
        ("DATABASE_URL", database_url),
        ("TOKEN_SECRET", TOKEN),
        ("TOKEN_ISSUER", "https://hr.example.test"),
        ("APP_BASE_URL", "https://hr.example.test"),
        ("SESSION_COOKIE_SECURE", "true"),
        ("DEV_LOGIN_ENABLED", "false"),
        ("TIME_ZONE", "Europe/London"),
        ("GOOGLE_WORKSPACE_DOMAIN", "example.test"),
        ("GOOGLE_CLIENT_ID", "client.apps.googleusercontent.com"),
        ("GOOGLE_CLIENT_SECRET", "synthetic-oauth-credential"),
        ("SMTP_HOST", "smtp.example.test"),
        ("SMTP_USE_TLS", "true"),
        ("SMTP_FROM_EMAIL", "leave@example.test"),
        ("SMTP_USERNAME", "leave"),
        ("SMTP_PASSWORD", "synthetic-mail-credential"),
        ("STORAGE_LOCAL_DIR", "/data/storage"),
        ("HOST", "127.0.0.1"),
    ]);
    command
}

#[test]
fn retired_profile_is_unknown() -> io::Result<()> {
    let output = production_server("invalid")
        .env("APP_PROFILE", "pilot")
        .arg("serve")
        .output()?;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim(),
        r#"Error: "invalid production setting: APP_PROFILE""#
    );
    Ok(())
}

#[test]
fn production_serve_requires_a_time_zone() -> io::Result<()> {
    let url = format!("postgresql://hr_app:{DB_KEY}@127.0.0.1:1/teamstead");
    let output = production_server(&url)
        .env_remove("TIME_ZONE")
        .arg("serve")
        .output()?;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim(),
        r#"Error: "invalid production setting: TIME_ZONE""#
    );
    Ok(())
}

#[test]
fn production_serve_refuses_unsafe_settings_before_connect() -> io::Result<()> {
    let db = TcpListener::bind("127.0.0.1:0")?;
    db.set_nonblocking(true)?;
    let server = TcpListener::bind("127.0.0.1:0")?;
    let url = format!(
        "postgresql://hr_app:{DB_KEY}@{}/teamstead",
        db.local_addr()?
    );
    let admin = url.replace("hr_app:", "hr_admin:");
    for (key, value) in [
        ("SESSION_COOKIE_SECURE", "false"),
        (
            "TOKEN_SECRET",
            "dev-only-secret-change-in-production-32bytes!",
        ),
        ("DEV_LOGIN_ENABLED", "true"),
        ("TOKEN_ISSUER", "http://hr.example.test"),
        ("GOOGLE_WORKSPACE_DOMAIN", ""),
        ("SMTP_HOST", ""),
        ("ADMIN_DATABASE_URL", admin.as_str()),
        ("DATABASE_URL", admin.as_str()),
        ("DATABASE_URL", &format!("{url}?user=hr_admin")),
        ("DATABASE_URL", &url.replace("/teamstead", "/hr_leave")),
        ("APP_PROFILE", "prodution"),
        ("OAUTH_CLIENTS", ""),
        ("OAUTH_CLIENTS", "[]"),
        (
            "OAUTH_CLIENTS",
            r#"[{"client_id":"test","name":"Test","redirect_uris":["https://client.test/*"]}]"#,
        ),
        ("TOKEN_SECRET", DB_KEY),
        ("TOKEN_ISSUER", "https://hr.example.test/"),
        ("APP_BASE_URL", "https://other.example.test"),
        ("TOKEN_AUDIENCE", "http://localhost/mcp/employee"),
        ("GOOGLE_TOKEN_ENDPOINT", "http://other.example.test"),
        ("GOOGLE_CLIENT_SECRET", ""),
        ("GOOGLE_DIRECTORY_SERVICE_ACCOUNT_JSON", "unexpected-secret"),
        ("SMTP_USE_TLS", "false"),
        ("SMTP_PASSWORD", ""),
        ("STORAGE_LOCAL_DIR", ".local-storage"),
    ] {
        let mut child = production_server(&url)
            .arg("serve")
            .env("PORT", server.local_addr()?.port().to_string())
            .env(key, value)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let until = Instant::now() + Duration::from_secs(5);
        while child.try_wait()?.is_none() {
            if db.accept().is_ok() || Instant::now() >= until {
                let _ = child.kill();
                child.wait()?;
                return Err(io::Error::other(format!(
                    "{key}: attempted database access or hung before validation"
                )));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(db.accept(), Err(e) if e.kind() == io::ErrorKind::WouldBlock));
        let result = child.wait_with_output()?;
        assert_eq!(result.status.code(), Some(1), "{key}");
        assert!(result.stdout.is_empty());
        assert_eq!(
            String::from_utf8_lossy(&result.stderr).trim(),
            format!("Error: \"invalid production setting: {key}\"")
        );
    }
    Ok(())
}

#[test]
fn production_shutdown_during_schema_check() -> io::Result<()> {
    for (signal, expected) in [("-INT", None), ("-TERM", Some(libc::SIGTERM))] {
        // Accept the connection but never answer the Postgres handshake.
        let db = TcpListener::bind("127.0.0.1:0")?;
        db.set_nonblocking(true)?;
        let url = format!(
            "postgresql://hr_app:{DB_KEY}@{}/teamstead",
            db.local_addr()?
        );
        let mut child = production_server(&url).arg("serve").spawn()?;
        let until = Instant::now() + Duration::from_secs(5);
        let mut connection = None;
        while child.try_wait()?.is_none() {
            if Instant::now() >= until {
                child.kill()?;
                child.wait()?;
                return Err(io::Error::other(format!("startup stalled with {signal}")));
            }
            if connection.is_none()
                && let Ok((stream, _)) = db.accept()
            {
                connection = Some(stream);
                assert!(
                    Command::new("/bin/kill")
                        .args([signal, &child.id().to_string()])
                        .status()?
                        .success()
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(connection.is_some());
        let status = child.wait()?;
        assert_eq!(status.signal(), expected, "{signal}");
        assert_eq!(status.success(), expected.is_none(), "{signal}");
    }
    Ok(())
}

#[test]
fn production_commands_require_their_own_credentials() -> io::Result<()> {
    for (command, key, value, error) in [
        ("seed", "DATABASE_URL", "", "seed is disabled in production"),
        (
            "migrate",
            "ADMIN_DATABASE_URL",
            format!("postgresql://hr_admin:{DB_KEY}@127.0.0.1:1/teamstead").as_str(),
            "production migration: database unreachable",
        ),
        (
            "migrate",
            "ADMIN_DATABASE_URL",
            "postgresql://hr_app:private@localhost:1/teamstead",
            "invalid production setting: ADMIN_DATABASE_URL",
        ),
        (
            "reconcile",
            "GOOGLE_DIRECTORY_SERVICE_ACCOUNT_JSON",
            "/missing/private-directory-key",
            "invalid production setting: GOOGLE_DIRECTORY_SERVICE_ACCOUNT_JSON",
        ),
        (
            "reconcile",
            "GOOGLE_DIRECTORY_SERVICE_ACCOUNT_JSON",
            r#"{"client_email":"svc@example.test","private_key":"not-a-key"}"#,
            "invalid production setting: GOOGLE_DIRECTORY_SERVICE_ACCOUNT_JSON",
        ),
        (
            "reconcile",
            "GOOGLE_DIRECTORY_DELEGATED_ADMIN",
            "",
            "invalid production setting: GOOGLE_DIRECTORY_DELEGATED_ADMIN",
        ),
        // The sync emails HR, so it needs the same mail settings as the app.
        (
            "reconcile",
            "APP_BASE_URL",
            "http://hr.example.test",
            "invalid production setting: APP_BASE_URL",
        ),
        (
            "reconcile",
            "SMTP_HOST",
            "",
            "invalid production setting: SMTP_HOST",
        ),
        (
            "reconcile",
            "SMTP_USE_TLS",
            "false",
            "invalid production setting: SMTP_USE_TLS",
        ),
        (
            "reconcile",
            "SMTP_PASSWORD",
            DB_KEY,
            "invalid production setting: SMTP_PASSWORD",
        ),
    ] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_teamstead"));
        cmd.env_clear()
            .arg(command)
            .env("APP_PROFILE", "production");
        if command == "reconcile" {
            cmd.arg("--once")
                .env(
                    "DATABASE_URL",
                    format!("postgresql://hr_app:{DB_KEY}@127.0.0.1:1/teamstead"),
                )
                .env("GOOGLE_WORKSPACE_DOMAIN", "example.test")
                .env("GOOGLE_DIRECTORY_DELEGATED_ADMIN", "admin@example.test")
                .envs([
                    ("APP_BASE_URL", "https://hr.example.test"),
                    ("SMTP_HOST", "smtp.example.test"),
                    ("SMTP_USE_TLS", "true"),
                    ("SMTP_FROM_EMAIL", "leave@example.test"),
                    ("SMTP_USERNAME", "leave"),
                    ("SMTP_PASSWORD", "synthetic-mail-credential"),
                ]);
        }
        let output = cmd.env(key, value).output()?;
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).trim(),
            format!("Error: \"{error}\"")
        );
    }
    Ok(())
}
