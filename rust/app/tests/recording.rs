//! Run alone with a free recording port. The test owns its entire Compose project.
#![cfg(feature = "recording-isolation")]

use std::{
    env, fs,
    path::Path,
    process::{Command, Output},
};

struct Project {
    name: String,
    port: String,
}

impl Project {
    fn compose(&self) -> Command {
        let mut cmd = Command::new("docker");
        cmd.args([
            "compose",
            "-f",
            "../../docker-compose.yml",
            "-p",
            &self.name,
        ])
        .env("POSTGRES_PORT", &self.port);
        cmd
    }

    fn sql(&self, query: &str) -> String {
        let out = self
            .compose()
            .args([
                "exec",
                "-T",
                "postgres",
                "psql",
                "-XqAt",
                "-v",
                "ON_ERROR_STOP=1",
            ])
            .args(["-U", "hr_admin", "-d", "hr_leave", "-c", query])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = self.compose().args(["down", "-v"]).status();
        let _ = fs::remove_dir_all(env::temp_dir().join(&self.name));
    }
}

fn assert_refused(out: &Output, reason: &str) {
    assert!(!out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(reason),
        "{out:?}"
    );
}

#[test]
fn unmarked_database_refuses_recording_reset() {
    let port = env::var("RECORDING_POSTGRES_PORT").unwrap();
    assert!(matches!(port.parse::<u16>().unwrap(), 55439..=55449));
    let project = Project {
        name: format!("b9-{}", uuid::Uuid::new_v4()),
        port,
    };
    let port = &project.port;
    let dir = env::temp_dir().join(&project.name);
    fs::create_dir(&dir).unwrap();
    assert!(
        project
            .compose()
            .args(["up", "-d", "--wait", "postgres"])
            .status()
            .unwrap()
            .success()
    );

    let sql = |query| project.sql(query);
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../recording/db.sh");
    let migrate = |opt_in: bool| {
        // Exercise serve's migration connection, then stop before binding a socket.
        Command::new(env!("CARGO_BIN_EXE_teamstead"))
            .arg("serve")
            .env_clear()
            .env(
                "DATABASE_URL",
                format!("postgresql://hr_app:hr_app_dev_password@localhost:{port}/hr_leave"),
            )
            .env(
                "ADMIN_DATABASE_URL",
                format!("postgresql://hr_admin:hr_admin_dev_password@localhost:{port}/hr_leave"),
            )
            .env("RECORDING_POSTGRES_PORT", port)
            .env("HR_ALLOW_TEST_TRUNCATE", if opt_in { "1" } else { "0" })
            .env("PORT", "70000")
            .current_dir(&dir)
            .output()
            .unwrap()
    };
    let run = |action: &str, opt_in: bool| {
        let mut cmd = Command::new("sh");
        cmd.current_dir(&dir).env_remove("HR_ALLOW_TEST_TRUNCATE");
        if opt_in {
            cmd.env("HR_ALLOW_TEST_TRUNCATE", "1");
        }
        if action.starts_with("job-") {
            if action == "job-empty" {
                fs::write(dir.join(".empty-database"), "").unwrap();
            }
            cmd.arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../jobs/reset.sh"));
        } else {
            cmd.arg(&script).arg(action);
        }
        cmd.output().unwrap()
    };
    // Supply all TRUNCATE targets without migrating an unmarked database.
    sql("CREATE SCHEMA sentinel; SET search_path TO sentinel;
        ALTER DATABASE hr_leave SET search_path TO sentinel;
        CREATE TABLE employees(id text); INSERT INTO employees VALUES ('sentinel');
        CREATE TABLE audit_log(); CREATE TABLE browser_sessions(); CREATE TABLE holidays();
        CREATE TABLE leave_balances(); CREATE TABLE leave_documents(); CREATE TABLE leave_previews();
        CREATE TABLE leave_requests(); CREATE TABLE leave_types(); CREATE TABLE oauth_authorization_codes();
        CREATE TABLE oauth_clients(); CREATE TABLE oauth_login_states(); CREATE TABLE oauth_refresh_tokens();
        CREATE TABLE payslips()");
    let refused = |opt_in, reason| {
        assert_refused(&migrate(opt_in), reason);
        assert_eq!(sql("SELECT to_regclass('alembic_version') IS NULL"), "t\n");
        for action in ["reset", "empty", "job-reset", "job-empty"] {
            let out = run(action, opt_in);
            assert!(!dir.join("service-account.json").exists());
            assert_eq!(
                sql("SELECT id FROM employees"),
                "sentinel\n",
                "{action} erased sentinel"
            );
            assert_refused(&out, reason);
        }
        fs::remove_file(dir.join(".empty-database")).unwrap();
    };
    refused(true, "unmarked database");
    // A hostile search_path can redirect the lookup to a different, marked database.
    sql("CREATE DATABASE guard_decoy");
    sql(
        "COMMENT ON DATABASE guard_decoy IS 'hr-leave-disposable-test';
        CREATE FUNCTION sentinel.current_database() RETURNS name LANGUAGE sql
            AS $$ SELECT 'guard_decoy'::name $$;
        ALTER DATABASE hr_leave SET search_path TO sentinel, pg_catalog",
    );
    assert_eq!(sql("SELECT current_database()"), "guard_decoy\n");
    assert_refused(&run("check", true), "unmarked database");

    sql("DROP FUNCTION sentinel.current_database();
        CREATE FUNCTION sentinel.decoy(name, name) RETURNS boolean LANGUAGE sql
            AS $$ SELECT pg_catalog.nameeq($1, 'guard_decoy'::name) $$;
        CREATE OPERATOR sentinel.= (FUNCTION = sentinel.decoy, LEFTARG = name, RIGHTARG = name)");
    assert_eq!(sql("SELECT 'guard_decoy'::name = 'other'::name"), "t\n");
    assert_refused(&run("check", true), "unmarked database");

    // A wrong non-null comment must also fail, even with a shadowed text equality operator.
    sql("DROP OPERATOR sentinel.= (name, name);
        COMMENT ON DATABASE hr_leave IS 'wrong-marker';
        CREATE FUNCTION sentinel.always_equal(text, text) RETURNS boolean LANGUAGE sql
            AS $$ SELECT true $$;
        CREATE OPERATOR sentinel.= (FUNCTION = sentinel.always_equal, LEFTARG = text, RIGHTARG = text)");
    assert_eq!(sql("SELECT 'a'::text = 'b'::text"), "t\n");
    assert_refused(&run("check", true), "unmarked database");
    sql("COMMENT ON DATABASE hr_leave IS 'hr-leave-disposable-test'");
    refused(false, "HR_ALLOW_TEST_TRUNCATE");
    // Only now install the schema for the positive control.
    sql("ALTER DATABASE hr_leave RESET search_path");
    let migration = migrate(true);
    assert_eq!(migration.status.code(), Some(3), "{migration:?}");
    for action in ["reset", "empty"] {
        let out = run(action, true);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            sql("SELECT EXISTS (SELECT FROM employees WHERE id='emp-alice')"),
            if action == "reset" { "t\n" } else { "f\n" }
        );
    }
}
