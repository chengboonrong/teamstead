//! Compare alembic upgrade head && python -m hr_leave_mcp.main with the seed CLI.
use std::process::Command;

#[test]
fn only_serve_reports_migration_errors_before_ordinary_settings_errors() -> std::io::Result<()> {
    for (args, setting, value, settings_error) in [
        (&[][..], "SMTP_PORT", "", false),
        (&["serve"], "PORT", "70000", false),
        (&["seed"], "SMTP_PORT", "", true),
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_teamstead"))
            .args(args)
            .env_clear()
            .env("HR_ALLOW_TEST_TRUNCATE", "1")
            .env("DATABASE_URL", "postgresql://127.0.0.1:1/test")
            .env("ADMIN_DATABASE_URL", "postgresql://127.0.0.1:1/test")
            .env(setting, value)
            .output()?;
        assert_eq!(result.status.code(), Some(1), "{args:?}");
        assert!(result.stdout.is_empty(), "{args:?}");
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(!error.is_empty(), "{args:?}");
        assert_eq!(
            error.contains("smtp_port"),
            settings_error,
            "{args:?} {error}"
        );
    }
    Ok(())
}

#[test]
fn development_key_is_local_only_before_database_setup() -> std::io::Result<()> {
    for args in [&[][..], &["serve"]] {
        for (host, local) in [
            ("127.0.0.2", true),
            ("::1", true),
            ("localhost", true),
            ("", false),
            ("0.0.0.0", false),
            ("::", false),
            ("192.0.2.10", false),
        ] {
            let mut command = Command::new(env!("CARGO_BIN_EXE_teamstead"));
            command
                .args(args)
                .env_clear()
                .env("HOST", host)
                .env("ADMIN_DATABASE_URL", "invalid");
            let output = command.output()?;
            assert!(!output.status.success());
            let error = String::from_utf8_lossy(&output.stderr);
            assert_eq!(
                error.contains("TOKEN_SECRET") && error.contains("loopback"),
                !local,
                "{args:?} {host:?}: {error}"
            );
            if local {
                assert!(
                    error.contains("unsupported migration database URL scheme"),
                    "{host}: {error}"
                );
            } else {
                let output = command
                    .env("TOKEN_SECRET", "a-separate-local-test-key-0123456789")
                    .output()?;
                assert!(!output.status.success());
                assert!(
                    String::from_utf8_lossy(&output.stderr)
                        .contains("unsupported migration database URL scheme")
                );
            }
        }
    }
    Ok(())
}
