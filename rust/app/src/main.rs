mod admin;
#[path = "units/admin.rs"]
mod admin_routes;
mod audit;
#[cfg(test)]
mod audit_tests;
mod body_limit;
mod browser;
pub mod db;
mod directory_reconcile;
mod domain;
#[path = "units/mcp.rs"]
mod employee;
#[path = "units/foundation.rs"]
mod foundation;
mod front_door;
mod mcp;
mod migrate;
mod notifications;
mod oauth;
#[path = "units/oauth.rs"]
mod oauth_routes;
mod page;
mod production;
pub mod pycompat;
mod quota;
mod reconcile_job;
mod seed;
pub mod settings;
mod signals;
pub mod storage;
mod units;

use production::Role;
use settings::Settings;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::process::ExitCode;

use tokio::net::{TcpListener, TcpSocket, lookup_host};
use tokio::task::JoinSet;

fn main() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [] => serve(),
        [command] if command == "serve" => serve(),
        [command] if command == "migrate" => run_migrate(),
        [command, ..] if command == "seed" => run_seed(),
        [command, rest @ ..] if command == "reconcile" => run_reconcile(rest),
        _ => {
            eprintln!("usage: teamstead [serve | migrate | reconcile [args] | seed [args]]");
            Ok(ExitCode::from(2))
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn run_reconcile(
    args: &[std::ffi::OsString],
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let settings = match production::settings(Role::Reconcile)? {
        Some(settings) => settings,
        None => Settings::from_env()?,
    };
    page::Brand::new(&settings.company_name, settings.company_color).install()?;
    reconcile_job::main(&settings, args).await
}

#[tokio::main(flavor = "current_thread")]
async fn run_migrate() -> Result<ExitCode, Box<dyn std::error::Error>> {
    if let Some(settings) = production::settings(Role::Migrate)? {
        migrate::run(Some(&settings.admin_database_url)).await?;
    } else {
        migrate::run(None).await?;
    }
    Ok(ExitCode::SUCCESS)
}

#[tokio::main(flavor = "current_thread")]
async fn run_seed() -> Result<ExitCode, Box<dyn std::error::Error>> {
    production::settings(Role::Seed)?;
    seed::run(&Settings::from_env()?).await?;
    Ok(ExitCode::SUCCESS)
}

// Pydantic rejects malformed settings with status 1. A valid integer outside
// the socket range reaches uvicorn, which exits with 3 for bind failures.
const BIND_FAILURE: u8 = 3;

fn bind_address(settings: &Settings) -> Result<(&str, u16), ExitCode> {
    let port = settings
        .port
        .parse()
        .map_err(|_| ExitCode::from(BIND_FAILURE))?;
    Ok((&settings.host, port))
}

async fn resolve((host, port): (&str, u16)) -> io::Result<Vec<SocketAddr>> {
    let mut addresses = if host.is_empty() {
        vec![
            SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)),
            SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)),
        ]
    } else {
        lookup_host((host, port)).await?.collect()
    };
    addresses.sort_unstable();
    addresses.dedup();
    if addresses.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            "HOST resolved to no addresses",
        ));
    }
    Ok(addresses)
}

fn bind_all(addresses: Vec<SocketAddr>) -> io::Result<Vec<TcpListener>> {
    let mut listeners = Vec::with_capacity(addresses.len());
    for address in addresses {
        let socket = if address.is_ipv6() {
            let socket = TcpSocket::new_v6()?;
            socket2::SockRef::from(&socket).set_only_v6(true)?;
            socket
        } else {
            TcpSocket::new_v4()?
        };
        socket.set_reuseaddr(true)?;
        socket.bind(address)?;
        listeners.push(socket.listen(2048)?);
    }
    Ok(listeners)
}

fn serve() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let runtime = tokio::runtime::Runtime::new()?;
    let result = runtime.block_on(run_server());
    // A blocking SMTP task can outlive the drain deadline. The process is
    // exiting, so do not wait a second time for that task on runtime drop.
    if notifications::sending_mail() {
        runtime.shutdown_background();
    }
    result
}

struct Server {
    routes: axum::Router,
    listeners: Vec<TcpListener>,
}

// A bind failure has its own exit code, distinct from startup errors.
async fn prepare_server(
    settings: Settings,
    production: bool,
    local: Option<Vec<SocketAddr>>,
) -> Result<Option<Server>, Box<dyn std::error::Error>> {
    let settings = std::sync::Arc::new(settings);
    let pool = db::server_pool(&settings.database_url)?;
    if production {
        migrate::check_schema(&pool).await?;
    }
    let mut oauth = oauth::Service::new(settings.clone(), pool.clone());
    let quotas = production.then(quota::Quotas::default);
    oauth.quotas = quotas.clone();
    let routes = employee::router(pool.clone(), Settings::clone(&settings))
        .route("/health/", axum::routing::any(front_door::slash_redirect))
        .merge(foundation::router(foundation::IndexState {
            pool: pool.clone(),
            session_cookie_name: settings.session_cookie_name.clone(),
            mcp_url: settings.mcp_resource_url(),
        }))
        .merge(units::browser::router(units::browser::BrowserState {
            pool: pool.clone(),
            storage: storage::LocalPrivateStorage::new(&settings.storage_local_dir)?,
            token_secret: settings.token_secret.clone(),
            session_cookie_name: settings.session_cookie_name.clone(),
        }))
        .merge(admin_routes::router(pool.clone(), settings.clone())?)
        .merge(oauth_routes::router(oauth))
        .route_layer(axum::middleware::from_fn_with_state(pool, audit::observe));
    let address = match bind_address(&settings) {
        Ok(address) => address,
        Err(_) => {
            eprintln!("PORT out of range");
            return Ok(None);
        }
    };
    let addresses = match local {
        Some(addresses) => Ok(addresses),
        None => resolve(address).await,
    };
    let listeners = match addresses.and_then(bind_all) {
        Ok(listeners) => listeners,
        Err(error) => {
            eprintln!("cannot bind server: {error}");
            return Ok(None);
        }
    };
    let routes = front_door::install(routes, &settings.trusted_ingress_ips);
    let routes = match quotas {
        Some(limits) => routes.layer(axum::Extension(limits)),
        None => routes,
    };
    Ok(Some(Server { routes, listeners }))
}

async fn run_server() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let (server, signals) = if let Some(settings) = production::settings(Role::Serve)? {
        page::install_brand(&settings)?;
        // As PID 1 we must catch TERM even while waiting for Postgres.
        let mut signals = signals::Signals::for_server()?;
        let server = tokio::select! {
            biased;
            sig = signals.recv() => {
                signals.finish_shutdown(sig)?;
                return Ok(ExitCode::SUCCESS);
            }
            result = prepare_server(settings, true, None) => result?,
        };
        (server, Some(signals))
    } else {
        // Check the development key before any database work. Keep migration
        // errors ahead of ordinary settings and port errors (ADR-117).
        let settings = Settings::from_env();
        let local = if let Ok(s) = &settings
            && (s.token_secret.trim().is_empty()
                || s.token_secret.trim() == settings::DEFAULT_TOKEN_SECRET)
            && let Ok(address) = bind_address(s)
        {
            let addresses = resolve(address).await?;
            if addresses.iter().any(|a| !a.ip().is_loopback()) {
                return Err("Set TOKEN_SECRET or use a loopback HOST for development".into());
            }
            // Bind these exact addresses, even if DNS changes during migration.
            Some(addresses)
        } else {
            None
        };
        migrate::run(None).await?;
        let settings = settings?;
        page::install_brand(&settings)?;
        (prepare_server(settings, false, local).await?, None)
    };
    let Some(Server { routes, listeners }) = server else {
        return Ok(ExitCode::from(BIND_FAILURE));
    };
    let mut signals = match signals {
        Some(signals) => signals,
        None => signals::Signals::for_server()?,
    };
    // Let the conformance runner distinguish our listener from a competing process.
    #[cfg(debug_assertions)]
    if std::env::var("TEAMSTEAD_REPORT_PORT").as_deref() == Ok("1")
        && let [listener] = listeners.as_slice()
    {
        println!("{}", listener.local_addr()?.port());
    }
    let app = routes;
    let (shutdown, receiver) = tokio::sync::watch::channel(());
    let mut servers = JoinSet::new();
    for listener in listeners {
        let mut stop = receiver.clone();
        let app = app.clone();
        servers.spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<front_door::Connection>(),
            )
            .with_graceful_shutdown(async move {
                let _ = stop.changed().await;
            })
            .await
        });
    }

    let stop_signal = tokio::select! {
        sig = signals.recv() => Some(sig),
        _ = servers.join_next() => {
            eprintln!("server stopped unexpectedly");
            None
        }
    };
    // Stop accepting on all addresses, then let in-flight responses finish.
    drop(shutdown);
    let stop_signal = signals
        .drain(stop_signal, async {
            while let Some(result) = servers.join_next().await {
                result??;
            }
            Ok(())
        })
        .await?;
    if let Some(sig) = stop_signal {
        signals.finish_shutdown(sig)?;
        return Ok(ExitCode::SUCCESS);
    }
    Ok(ExitCode::FAILURE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_port(value: &str) -> Result<u16, ExitCode> {
        let settings =
            Settings::from_vars([("PORT".into(), value.into())]).map_err(|_| ExitCode::FAILURE)?;
        bind_address(&settings).map(|(_, port)| port)
    }

    #[test]
    fn default_address() -> Result<(), String> {
        assert_eq!(
            bind_address(&Settings::from_vars([])?),
            Ok(("127.0.0.1", 8000))
        );
        Ok(())
    }

    #[test]
    fn case_insensitive_bind_settings() -> Result<(), String> {
        let env = [
            ("hOsT".into(), "localhost".into()),
            ("PoRT".into(), " +08_090.00 ".into()),
        ];
        assert_eq!(
            bind_address(&Settings::from_vars(env)?),
            Ok(("localhost", 8090))
        );
        Ok(())
    }

    // Uvicorn binds both families for the empty host. A single dual-stack
    // socket would also accept IPv4 when HOST is explicitly "::".
    #[tokio::test]
    async fn wildcard_listeners_are_separate() -> io::Result<()> {
        let listeners = bind_all(resolve(("", 0)).await?)?;
        let ips = listeners
            .iter()
            .map(|l| l.local_addr().map(|a| a.ip()))
            .collect::<io::Result<Vec<_>>>()?;
        assert_eq!(
            ips,
            [
                std::net::IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                std::net::IpAddr::V6(Ipv6Addr::UNSPECIFIED)
            ]
        );
        let ipv6 = bind_all(resolve(("::", 0)).await?)?;
        let port = ipv6[0].local_addr()?.port();
        let _ipv4 = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await?;
        Ok(())
    }

    #[tokio::test]
    async fn unavailable_address_fails_the_whole_bind() -> io::Result<()> {
        let reserved = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        assert!(bind_all(resolve(("localhost", reserved.local_addr()?.port())).await?).is_err());
        Ok(())
    }

    #[test]
    fn port_coercion() {
        for value in ["4_2", "+42", "\u{a0}42\u{3000}", "42.000"] {
            assert_eq!(parse_port(value), Ok(42), "{value:?}");
        }
        assert_eq!(parse_port("-0"), Ok(0));
        for value in ["", "42.", "42.5", "42.0_0", "1e3", "_42", "4__2", "４２"] {
            assert_eq!(parse_port(value), Err(ExitCode::FAILURE), "{value:?}");
        }
    }

    #[test]
    fn out_of_range_ports_fail_at_bind() {
        for value in ["-1", "65536"] {
            assert_eq!(parse_port(value), Err(ExitCode::from(3)));
        }
    }
}
