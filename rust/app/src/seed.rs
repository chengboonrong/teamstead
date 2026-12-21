//! The synthetic development dataset from seed.py. Files are rewritten even
//! when ON CONFLICT keeps the existing payslip row.
use crate::settings::Settings;
use sqlx::{Connection, PgConnection};
use std::{fs, io, path::Path};

pub async fn run(settings: &Settings) -> Result<(), Box<dyn std::error::Error>> {
    let root = Path::new(&settings.storage_local_dir);
    let root = if root.as_os_str().is_empty() {
        Path::new(".")
    } else {
        root
    };
    fs::create_dir_all(root)?;
    let root = root.canonicalize()?;
    let mut conn = PgConnection::connect(&settings.database_url).await?;
    seed_synthetic_data(&mut conn, Some(&root)).await?;
    conn.close().await?;
    println!("Synthetic seed data loaded.");
    Ok(())
}

pub async fn seed_synthetic_data(
    conn: &mut PgConnection,
    storage: Option<&Path>,
) -> Result<(), sqlx::Error> {
    let mut tx = conn.begin().await?;
    let employees = [
        (
            "emp-ceo",
            "ceo@acme.test",
            "Amina Rahman",
            "Executive",
            None,
            false,
        ),
        (
            "emp-hr",
            "hr.admin@acme.test",
            "Daniel Lim",
            "People Ops",
            Some("emp-ceo"),
            true,
        ),
        (
            "emp-mgr-a",
            "mgr.a@acme.test",
            "Priya Nair",
            "Engineering",
            Some("emp-ceo"),
            false,
        ),
        (
            "emp-mgr-b",
            "mgr.b@acme.test",
            "Kenji Tan",
            "Design",
            Some("emp-ceo"),
            false,
        ),
        (
            "emp-alice",
            "alice@acme.test",
            "Alice Chong",
            "Engineering",
            Some("emp-mgr-a"),
            false,
        ),
        (
            "emp-bob",
            "bob@acme.test",
            "Bob Ismail",
            "Engineering",
            Some("emp-mgr-a"),
            false,
        ),
        (
            "emp-carol",
            "carol@acme.test",
            "Carol Wong",
            "Design",
            Some("emp-mgr-b"),
            false,
        ),
    ];
    for (id, email, name, department, manager, admin) in employees {
        sqlx::query(
            "INSERT INTO employees
            (id, work_email, full_name, department, status, reporting_manager_id, is_hr_admin)
            VALUES ($1, $2, $3, $4, 'ACTIVE', $5, $6) ON CONFLICT (id) DO NOTHING",
        )
        .bind(id)
        .bind(email)
        .bind(name)
        .bind(department)
        .bind(manager)
        .bind(admin)
        .execute(&mut *tx)
        .await?;
    }
    let types = [
        ("ANNUAL", "Annual Leave", false, 18),
        ("SICK", "Sick Leave", true, 14),
        ("HOSPITALISATION", "Hospitalisation Leave", true, 60),
        ("COMPASSIONATE", "Compassionate Leave", true, 3),
        ("UNPAID", "Unpaid Leave", false, 30),
    ];
    for (code, name, document, _) in types {
        sqlx::query(
            "INSERT INTO leave_types (code, display_name, chat_label, requires_document)
            VALUES ($1, $2, 'Leave', $3) ON CONFLICT (code) DO NOTHING",
        )
        .bind(code)
        .bind(name)
        .bind(document)
        .execute(&mut *tx)
        .await?;
    }
    for (date, name) in [
        ("2026-01-01", "New Year's Day"),
        ("2026-05-01", "Labour Day"),
        ("2026-08-31", "National Day"),
        ("2026-09-16", "Malaysia Day"),
        ("2026-12-25", "Christmas Day"),
    ] {
        sqlx::query(
            "INSERT INTO holidays (date, name) VALUES ($1::date, $2)
            ON CONFLICT (date) DO NOTHING",
        )
        .bind(date)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    }
    for (id, ..) in employees {
        for (code, _, _, days) in types {
            sqlx::query(
                "INSERT INTO leave_balances
                (employee_id, leave_type, year, entitled_days, used_days, held_days)
                VALUES ($1, $2, 2026, $3, 0.0, 0.0)
                ON CONFLICT (employee_id, leave_type, year) DO NOTHING",
            )
            .bind(id)
            .bind(code)
            .bind(days)
            .execute(&mut *tx)
            .await?;
        }
    }
    for (id, period, date) in [
        ("emp-alice", "2026-10", "2026-10-28"),
        ("emp-alice", "2026-11", "2026-11-27"),
        ("emp-bob", "2026-11", "2026-11-27"),
        ("emp-mgr-a", "2026-11", "2026-11-27"),
    ] {
        let key = format!("payslips/{period}/{id}.pdf");
        sqlx::query(
            "INSERT INTO payslips (employee_id, period_id, pay_date, file_key, uploaded_by)
             VALUES ($1, $2, $3::date, $4, 'emp-hr')
             ON CONFLICT (employee_id, period_id) DO NOTHING",
        )
        .bind(id)
        .bind(period)
        .bind(date)
        .bind(&key)
        .execute(&mut *tx)
        .await?;
        if let Some(root) = storage {
            write_pdf(root, &key, &synthetic_pdf(id, period))?;
        }
    }
    tx.commit().await
}

// The keys are fixed above. Check existing symlinks before creating any
// directories or writing through a link outside private storage.
fn write_pdf(root: &Path, key: &str, pdf: &str) -> io::Result<()> {
    let mut path = root.to_owned();
    for part in key.split('/') {
        path.push(part);
        if path.is_symlink() {
            path = path.canonicalize()?;
            if !path.starts_with(root) || path == root {
                return Err(io::Error::other("Object key escapes private storage root."));
            }
        }
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, pdf)
}

fn synthetic_pdf(id: &str, period: &str) -> String {
    let stream = format!(
        "BT /F1 12 Tf 50 720 Td (Synthetic Payslip Placeholder - {id} - {period} [No Pay Figures]) Tj ET"
    );
    let contents = format!(
        "4 0 obj << /Length {} >> stream\n{stream}\nendstream endobj\n",
        stream.len()
    );
    let objects = [
        "1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n",
        "2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n",
        "3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >> endobj\n",
        &contents,
        "5 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj\n",
    ];
    let mut pdf = String::from("%PDF-1.4\n");
    let size = objects.len() + 1;
    let mut xref = format!("xref\n0 {size}\n0000000000 65535 f \n");
    for obj in objects {
        xref.push_str(&format!("{:010} 00000 n \n", pdf.len()));
        pdf.push_str(obj);
    }
    let pos = pdf.len();
    format!("{pdf}{xref}trailer << /Size {size} /Root 1 0 R >>\nstartxref\n{pos}\n%%EOF\n")
}

#[test]
fn recorded_payslip_bytes() {
    assert_eq!(
        synthetic_pdf("emp-alice", "2026-10").as_bytes(),
        include_bytes!(
            "../../jobs/rust/app-cases/seed-empty-database.out/storage/payslips/2026-10/emp-alice.pdf"
        )
    );
}
