//! Run through tests/notifications.py, which supplies the local SMTP sink.
#[path = "../../src/notifications.rs"]
pub mod notifications;
#[path = "../../src/pycompat/mod.rs"]
pub mod pycompat;
#[path = "../../src/settings.rs"]
pub mod settings;

use notifications::Notifier;
use settings::Settings;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut settings = Settings::from_env()?;
    assert_eq!(settings.smtp_host, "127.0.0.1");
    let id = "5eed0000-0000-8000-8000-000000000102".parse()?;
    let recipients = vec!["manager@example.test".into(), "hr@example.test".into()];
    let notifier = Notifier::from_settings(&settings);
    for (name, doc) in [("Alice Chong", None), ("Zoë 林", Some("RECEIVED"))] {
        notifier
            .on_submission(
                id,
                name,
                "Annual Leave",
                "2026-01-19".parse()?,
                "2026-01-20".parse()?,
                "2.0".parse()?,
                doc,
                recipients.clone(),
            )
            .await;
    }
    for (status, note) in [("APPROVED", None), ("REJECTED", Some("Busy week\n.延期"))] {
        notifier
            .on_decision(
                id,
                "alice@example.test",
                status,
                "11.5".parse()?,
                "Priya Nair",
                note,
            )
            .await;
    }
    for name in ["Bob Ismail", "Alice\nBcc: third@example.test"] {
        notifier
            .on_cancellation(id, name, recipients.clone(), Some("Not needed"))
            .await;
    }
    notifier.on_cancellation(id, "Bob", vec![], None).await;
    settings.smtp_host.clear();
    Notifier::from_settings(&settings)
        .on_cancellation(id, "Bob", recipients, None)
        .await;
    Ok(())
}
