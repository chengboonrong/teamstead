//! Compare alembic upgrade head && python -m hr_leave_mcp.main with the seed CLI.
use std::process::Command;

#[test]
fn only_serve_runs_migrations_before_reading_settings() -> std::io::Result<()> {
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
