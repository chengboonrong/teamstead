//! Production limits mirror the single-host nginx rates. One process owns all
//! listeners, so callers cannot reset their account bucket by switching IPs.
use axum::{
    extract::Request,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use std::{
    collections::{BTreeSet, HashMap},
    net::IpAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Hash, Eq, PartialEq, Ord, PartialOrd)]
pub enum Traffic {
    Login,
    Token,
    Upload,
}

#[derive(Clone, Hash, Eq, PartialEq, Ord, PartialOrd)]
pub enum Identity {
    Source(IpAddr),
    Client(String),
    Account(String),
}

type Key = (Traffic, Identity);
const MAX_KEYS: usize = 16_384;

#[derive(Default)]
struct Buckets {
    next: HashMap<Key, Instant>,
    // Avoid scanning the entire table under the lock for each new source.
    expiry: BTreeSet<(Instant, Key)>,
}

impl Buckets {
    fn allow(&mut self, traffic: Traffic, identity: Identity, now: Instant) -> bool {
        // One request plus nginx's burst allowance. Each interval repays one.
        let (interval, burst) = match traffic {
            Traffic::Login => (Duration::from_millis(500), 10),
            Traffic::Token => (Duration::from_millis(100), 30),
            Traffic::Upload => (Duration::from_secs(6), 5),
        };
        while self.expiry.first().is_some_and(|(at, _)| *at <= now) {
            self.evict_earliest();
        }
        let key = (traffic, identity);
        let next = if let Some(&at) = self.next.get(&key) {
            if at > now + interval * burst {
                return false;
            }
            self.expiry.remove(&(at, key.clone()));
            at + interval
        } else {
            if self.next.len() == MAX_KEYS {
                self.evict_earliest();
            }
            now + interval
        };
        self.expiry.insert((next, key.clone()));
        self.next.insert(key, next);
        true
    }

    fn evict_earliest(&mut self) {
        if let Some((_, key)) = self.expiry.pop_first() {
            self.next.remove(&key);
        }
    }
}

#[derive(Default, Clone)]
pub struct Quotas(Arc<Mutex<Buckets>>);

impl Quotas {
    pub fn allow(&self, traffic: Traffic, identity: Identity) -> bool {
        self.0
            .lock()
            .is_ok_and(|mut buckets| buckets.allow(traffic, identity, Instant::now()))
    }

    pub fn source(&self, request: &Request, ip: IpAddr) -> bool {
        let path = request.uri().path().trim_end_matches('/');
        let traffic = match path {
            "/register" | "/authorize" | "/login" => Traffic::Login,
            "/token" => Traffic::Token,
            _ if request.method() == Method::POST
                && (matches!(
                    path,
                    "/admin/balances/import-csv" | "/admin/payslips/bulk-upload"
                ) || path
                    .strip_prefix("/leave/")
                    .and_then(|s| s.strip_suffix("/document"))
                    .is_some_and(|id| !id.is_empty() && !id.contains('/'))) =>
            {
                Traffic::Upload
            }
            _ => return true,
        };
        self.allow(traffic, Identity::Source(ip))
    }
}

pub fn upload_allowed(request: &Request, actor: &str) -> bool {
    request
        .extensions()
        .get::<Quotas>()
        .is_none_or(|q| q.allow(Traffic::Upload, Identity::Account(actor.to_owned())))
}

pub fn limited() -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        [("cache-control", "no-store")],
        "Too Many Requests",
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accounts_and_sources_are_independent_and_refill() {
        let mut buckets = Buckets::default();
        let now = Instant::now();
        for (traffic, capacity, ms) in [
            (Traffic::Login, 11, 500),
            (Traffic::Token, 31, 100),
            (Traffic::Upload, 6, 6000),
        ] {
            let account = || Identity::Account("alice".into());
            for _ in 0..capacity {
                assert!(buckets.allow(traffic, account(), now));
            }
            assert!(!buckets.allow(traffic, account(), now));
            assert!(buckets.allow(traffic, Identity::Client("alice".into()), now));
            assert!(buckets.allow(traffic, Identity::Account("bob".into()), now));
            assert!(buckets.allow(traffic, Identity::Source(IpAddr::from([127, 0, 0, 1])), now));
            assert!(buckets.allow(traffic, account(), now + Duration::from_millis(ms)));
        }
    }

    #[test]
    fn full_table_evicts_the_earliest_bucket_for_a_new_identity() {
        let mut buckets = Buckets::default();
        let now = Instant::now();
        let source = |n| Identity::Source(IpAddr::from([192, 0, (n >> 8) as u8, n as u8]));
        // The first key refills in 100 ms, all other keys in six seconds.
        assert!(buckets.allow(Traffic::Token, source(0), now));
        for i in 1..16_384 {
            assert!(buckets.allow(Traffic::Upload, source(i), now));
        }
        assert!(buckets.allow(Traffic::Login, Identity::Account("new".into()), now));
        assert_eq!(buckets.next.len(), 16_384);
        assert_eq!(buckets.expiry.len(), 16_384);
        assert!(!buckets.next.contains_key(&(Traffic::Token, source(0))));
    }

    #[tokio::test]
    #[ignore = "requires the fresh marked database from rust/test-db.sh"]
    async fn only_verified_grants_charge_public_clients() -> Result<(), Box<dyn std::error::Error>>
    {
        use crate::{
            oauth::{OAuthError, Service},
            pycompat::web::query_pairs,
            settings::Settings,
        };
        let (pool, _) = crate::db::seeded_test_pools().await?;
        sqlx::raw_sql(
            "INSERT INTO employees(id,work_email,full_name,department,status)
              VALUES ('quota-employee','quota@example.test','Test','Test','ACTIVE');
            INSERT INTO oauth_clients(client_id,redirect_uris,registration_type)
              VALUES ('public-test',ARRAY['https://client.example.test/cb'],'STATIC');
            INSERT INTO oauth_authorization_codes(code_hash,client_id,employee_id,redirect_uri,
                     code_challenge,code_challenge_method,expires_at)
              VALUES (encode(sha256('code'::bytea),'hex'),'public-test','quota-employee',
                     'https://client.example.test/cb',
                     translate(encode(sha256(repeat('a',43)::bytea),'base64'),'+/=','-_'),
                     'S256',now()+interval '5 minutes')",
        )
        .execute(&pool)
        .await?;
        let mut service = Service::new(
            Settings::from_vars([("GOOGLE_CLIENT_ID".into(), "test".into())])?.into(),
            pool,
        );
        let quotas = Quotas::default();
        service.quotas = Some(quotas.clone());
        let authorize = query_pairs(
            b"client_id=public-test&redirect_uri=https://client.example.test/cb&response_type=code&\
              code_challenge_method=S256&code_challenge=0123456789012345678901234567890123456789012",
        );
        assert!(service.authorize(&authorize, None).await.is_ok());
        let refresh = |token: &str| {
            query_pairs(
                format!("grant_type=refresh_token&client_id=public-test&refresh_token={token}")
                    .as_bytes(),
            )
        };
        let exchange = |verifier: char| {
            let verifier = verifier.to_string().repeat(43);
            let form = format!(
                "grant_type=authorization_code&client_id=public-test&\
                 redirect_uri=https://client.example.test/cb&code=code&code_verifier={verifier}"
            );
            query_pairs(form.as_bytes())
        };
        for invalid in [refresh("invalid"), exchange('b')] {
            assert!(matches!(
                service.token(&invalid, None).await,
                Err(OAuthError::Protocol(_, "invalid_grant", _))
            ));
        }
        // Inspect the charges directly so the test never races quota refill.
        let charges = || -> Result<(usize, usize), &'static str> {
            let buckets = quotas.0.lock().map_err(|_| "quota lock")?;
            let keys = buckets.next.keys();
            Ok((
                keys.clone()
                    .filter(|(_, id)| matches!(id, Identity::Client(_)))
                    .count(),
                keys.filter(|(_, id)| matches!(id, Identity::Account(_)))
                    .count(),
            ))
        };
        assert_eq!(charges()?, (0, 0), "anonymous starts and invalid grants");
        let issued = service
            .token(&exchange('a'), None)
            .await
            .map_err(|_| "exchange")?;
        assert_eq!(charges()?, (1, 1), "client and account on exchange");
        *quotas.0.lock().map_err(|_| "quota lock")? = Buckets::default();
        let token = issued["refresh_token"]
            .as_str()
            .ok_or("missing refresh token")?;
        assert!(service.token(&refresh(token), None).await.is_ok());
        assert_eq!(charges()?, (1, 1), "client and account on refresh");
        Ok(())
    }
}
