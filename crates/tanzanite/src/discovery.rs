//! Read connection details injected by a Tanzanite Host.
//!
//! Use the name passed to `reference` or the consumer's local alias
//! from `reference_as`. These helpers read the same environment variables
//! that are available to non-Rust workloads. Portable names take precedence
//! over .NET names for the same endpoint or connection.

use std::collections::BTreeMap;
use std::env::VarError;
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{anyhow, Result};
use url::Url;

use crate::{reference::env_segment, ConnectionKind};

pub(crate) fn service_key(service: &str, endpoint: &str) -> String {
    format!("services__{service}__{endpoint}__0")
}

pub(crate) fn connection_key(service: &str) -> String {
    format!("ConnectionStrings__{service}")
}

pub(crate) fn portable_service_key(service: &str, endpoint: &str) -> String {
    format!("{}_{}_URL", env_segment(service), env_segment(endpoint))
}

pub(crate) fn portable_connection_key(service: &str, kind: ConnectionKind) -> String {
    format!("{}_{}", env_segment(service), kind.portable_suffix())
}

/// Read the URL of a named endpoint, for example `service_url("api", "http")`.
pub fn service_url(service: &str, endpoint: &str) -> Result<String> {
    let value = read(&[
        portable_service_key(service, endpoint),
        service_key(service, endpoint),
    ])?;
    anyhow::ensure!(
        is_endpoint_url(&value),
        "invalid discovery address for '{service}.{endpoint}'"
    );
    Ok(value)
}

// A portable connection string and a named endpoint can share a key like
// CACHE_REDIS_URL. Keep credentials out of endpoint lookups and snapshots.
fn is_endpoint_url(value: &str) -> bool {
    Url::parse(value).is_ok_and(|url| {
        url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

/// Read the connection string exported by a referenced service.
/// RabbitMQ exports an AMQP URI. Kafka exports its bootstrap address as `host:port`.
pub fn connection_string(service: &str) -> Result<String> {
    read(&[
        portable_connection_key(service, ConnectionKind::Generic),
        portable_connection_key(service, ConnectionKind::Redis),
        portable_connection_key(service, ConnectionKind::Valkey),
        portable_connection_key(service, ConnectionKind::Elasticsearch),
        portable_connection_key(service, ConnectionKind::Database),
        portable_connection_key(service, ConnectionKind::MongoDb),
        portable_connection_key(service, ConnectionKind::RabbitMq),
        portable_connection_key(service, ConnectionKind::Kafka),
        connection_key(service),
    ])
}

fn read(keys: &[String]) -> Result<String> {
    for key in keys {
        match std::env::var(key) {
            Ok(value) => return Ok(value),
            Err(VarError::NotPresent) => continue,
            // Never propagate NotUnicode's original value. It may contain credentials.
            Err(VarError::NotUnicode(_)) => {
                return Err(anyhow!("invalid discovery variable '{key}'"))
            }
        }
    }
    Err(anyhow!(
        "missing discovery variable, expected one of {}",
        keys.join(", ")
    ))
}

/// Encode a URI component without changing RFC 3986 unreserved bytes.
pub fn encode_component(value: &str) -> String {
    const COMPONENT: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'~');
    percent_encoding::utf8_percent_encode(value, COMPONENT).to_string()
}

type Route = (String, String);
type Rotation = (Route, String);

/// A snapshot of portable and indexed discovery variables. Clones share round-robin
/// cursors. Recreate it to pick up an externally changed configuration.
#[derive(Clone, Default)]
pub struct Resolver {
    portable: Arc<BTreeMap<String, String>>,
    routes: Arc<BTreeMap<Route, Vec<String>>>,
    next: Arc<Mutex<BTreeMap<Rotation, usize>>>,
}

impl Resolver {
    pub fn from_env() -> Self {
        Self::from_pairs(std::env::vars_os().filter_map(|(k, v)| {
            let key = k.into_string().ok()?;
            (key.starts_with("services__") || key.ends_with("_URL"))
                .then(|| (key, v.into_string().unwrap_or_default()))
        }))
    }

    /// Load discovery configuration without modifying process-wide variables.
    pub fn from_pairs(
        pairs: impl IntoIterator<Item = (impl Into<String>, impl Into<String>)>,
    ) -> Self {
        let mut portable = BTreeMap::new();
        let mut routes = BTreeMap::<_, BTreeMap<u32, String>>::new();
        for (key, value) in pairs {
            let key = key.into();
            if key.ends_with("_URL") {
                // Both segments may contain underscores. Keep the entire key
                // and construct the matching spelling when the route is known.
                let value = value.into();
                if is_endpoint_url(&value) {
                    portable.insert(key, value);
                }
                continue;
            }
            let Some(route) = key.strip_prefix("services__") else {
                continue;
            };
            let mut parts = route.split("__");
            if let (Some(name), Some(ep), Some(index), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            {
                if let Ok(index) = index.parse() {
                    routes
                        .entry((name.to_ascii_lowercase(), ep.to_ascii_lowercase()))
                        .or_default()
                        .insert(index, value.into());
                }
            }
        }
        let routes = routes
            .into_iter()
            .map(|(route, indexed)| (route, indexed.into_values().collect()))
            .collect();
        Self {
            portable: Arc::new(portable),
            routes: Arc::new(routes),
            ..Default::default()
        }
    }

    fn addresses(&self, route: &Route) -> Option<&[String]> {
        self.portable
            .get(&portable_service_key(&route.0, &route.1))
            .map(std::slice::from_ref)
            .or_else(|| self.routes.get(route).map(Vec::as_slice))
    }

    /// Read the portable endpoint URL or .NET addresses in numeric index order.
    pub fn urls(&self, service: &str, endpoint: &str) -> Result<Vec<String>> {
        self.addresses(&(service.to_ascii_lowercase(), endpoint.to_ascii_lowercase()))
            .map(<[_]>::to_vec)
            .ok_or_else(|| anyhow!("no discovery addresses for '{service}.{endpoint}'"))
    }

    /// Resolve a logical HTTP URI such as `https+http://catalog/products?limit=1`.
    /// Use `https://_admin.catalog/health` to select the named `admin` endpoint.
    /// Alternatives are tried in scheme order, rotating within each endpoint and scheme.
    pub fn resolve_all(&self, logical: &str) -> Result<Vec<String>> {
        let url = Url::parse(logical).map_err(|_| anyhow!("invalid logical service URI"))?;
        // Validate the original authority as a pair of logical labels. URL
        // parsing normalizes numeric hosts and discards explicit default ports.
        let authority = logical
            .split_once("://")
            .and_then(|(_, rest)| rest.split(['/', '?', '#']).next())
            .ok_or_else(|| anyhow!("missing logical service name"))?
            .to_ascii_lowercase();
        let (named, service) = match authority.strip_prefix('_') {
            Some(host) => {
                let (endpoint, service) = host
                    .split_once('.')
                    .ok_or_else(|| anyhow!("expected _endpoint.service"))?;
                anyhow::ensure!(
                    crate::builder::valid_name(endpoint),
                    "invalid logical endpoint name"
                );
                (Some(endpoint), service)
            }
            None => (None, authority.as_str()),
        };
        anyhow::ensure!(
            crate::builder::valid_name(service) || crate::parameter::valid_segment(service),
            "expected a logical service name without credentials or port"
        );
        let mut results = Vec::new();
        for scheme in url.scheme().split('+') {
            // Only HTTP addresses are eligible for HTTP fallback.
            if !matches!(scheme, "http" | "https") {
                continue;
            }
            let key = (service.to_owned(), named.unwrap_or(scheme).to_owned());
            let Some(addresses) = self.addresses(&key) else {
                continue;
            };
            let mut group = Vec::new();
            for raw in addresses {
                let Ok(mut base) = Url::parse(raw) else {
                    continue;
                };
                if base.scheme() != scheme
                    || base.host_str().is_none()
                    || !base.username().is_empty()
                    || base.password().is_some()
                {
                    continue;
                }
                let path = format!(
                    "{}/{}",
                    base.path().trim_end_matches('/'),
                    url.path().trim_start_matches('/')
                );
                base.set_path(&path);
                base.set_query(url.query());
                base.set_fragment(url.fragment());
                group.push(String::from(base));
            }
            if !group.is_empty() {
                let mut cursors = self.next.lock().unwrap();
                let next = cursors.entry((key, scheme.to_owned())).or_default();
                let len = group.len();
                group.rotate_left(*next % len);
                *next = (*next + 1) % len;
                results.extend(group);
            }
        }
        anyhow::ensure!(
            !results.is_empty(),
            "no matching endpoint for service '{service}'"
        );
        Ok(results)
    }

    pub fn resolve(&self, logical: &str) -> Result<String> {
        Ok(self.resolve_all(logical)?.remove(0))
    }
}

fn resolver() -> &'static Resolver {
    static RESOLVER: OnceLock<Resolver> = OnceLock::new();
    RESOLVER.get_or_init(Resolver::from_env)
}

pub fn service_urls(service: &str, endpoint: &str) -> Result<Vec<String>> {
    resolver().urls(service, endpoint)
}

pub fn resolve(logical: &str) -> Result<String> {
    resolver().resolve(logical)
}

pub fn resolve_all(logical: &str) -> Result<Vec<String>> {
    resolver().resolve_all(logical)
}

/// An HTTP client for logical GET requests. Only explicit alternatives are
/// considered. An HTTP error response is returned to the caller without replay.
#[cfg(feature = "http")]
#[derive(Clone)]
pub struct HttpClient {
    client: reqwest::Client,
    resolver: Resolver,
}

#[cfg(feature = "http")]
impl HttpClient {
    pub fn new() -> Result<Self> {
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(3))
            .timeout(std::time::Duration::from_secs(30));
        if let Some(path) = std::env::var_os("TANZANITE_CA_CERT") {
            let cert = reqwest::Certificate::from_pem(&std::fs::read(path)?)?;
            builder = builder.add_root_certificate(cert);
        }
        Ok(Self::from_parts(Resolver::from_env(), builder.build()?))
    }

    pub fn from_parts(resolver: Resolver, client: reqwest::Client) -> Self {
        Self { resolver, client }
    }

    pub async fn get(&self, logical: &str) -> Result<reqwest::Response> {
        let mut last = None;
        for url in self.resolver.resolve_all(logical)? {
            match self.client.get(url).send().await {
                Ok(response) => return Ok(response),
                Err(error) if unreachable(&error) => last = Some(error.without_url()),
                Err(error) => return Err(error.without_url().into()),
            }
        }
        Err(last.expect("nonempty resolver result").into())
    }
}

// A TLS handshake failure is also a reqwest connection error. Only transport
// failures known to precede a request may cause a fallback to another scheme.
#[cfg(feature = "http")]
fn unreachable(error: &reqwest::Error) -> bool {
    use std::error::Error;
    use std::io::ErrorKind;

    if !error.is_connect() {
        return false;
    }
    let mut source = error.source();
    while let Some(cause) = source {
        if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            return matches!(
                io.kind(),
                ErrorKind::ConnectionRefused
                    | ErrorKind::NetworkUnreachable
                    | ErrorKind::HostUnreachable
                    | ErrorKind::AddrNotAvailable
                    | ErrorKind::TimedOut
            );
        }
        source = cause.source();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_routes_match_full_keys_and_shadow_only_the_same_endpoint() -> Result<()> {
        let resolver = Resolver::from_pairs([
            ("CATALOG_API_URL", "https://shortcut"),
            ("CATALOG_API_HTTP_URL", "http://public:8080"),
            ("CATALOG_API_ADMIN_UI_URL", "https://private:8443/root"),
            ("services__catalog-api__http__0", "http://legacy"),
            ("services__catalog-api__https__0", "https://secure"),
            ("_2ND_API_HTTP_URL", "http://second"),
        ]);
        assert_eq!(
            resolver.urls("catalog-api", "http")?,
            ["http://public:8080"]
        );
        assert_eq!(
            resolver.resolve_all("https+http://catalog-api/items")?,
            ["https://secure/items", "http://public:8080/items"]
        );
        assert_eq!(
            resolver.resolve("https://_Admin-UI.Catalog-API/status?all=1")?,
            "https://private:8443/root/status?all=1"
        );
        assert_eq!(resolver.resolve("http://2nd-api")?, "http://second/");
        assert!(resolver.urls("catalog-api", "missing").is_err());
        Ok(())
    }

    #[test]
    fn connection_urls_are_not_http_candidates() {
        let resolver = Resolver::from_pairs([
            ("STORE_DATABASE_URL", "postgresql://db/private"),
            ("STORE_URL", "https://not-an-endpoint"),
            ("STORE_REDIS_URL", "redis://default:secret@cache:6379"),
            ("STORE_VALKEY_URL", "redis://default:secret@sessions:6379/0"),
            (
                "STORE_ELASTICSEARCH_URL",
                "http://elastic:secret@search:9200",
            ),
            ("STORE_RABBITMQ_URL", "amqp://user:secret@queue:5672/%2F"),
            ("STORE_KAFKA_BOOTSTRAP_SERVERS", "events:9092"),
            ("STORE_ADMIN_URL", "https://user:secret@admin"),
            ("STORE_PRIVATE_URL", "https://admin/?token=secret"),
        ]);
        for endpoint in [
            "redis",
            "valkey",
            "elasticsearch",
            "rabbitmq",
            "kafka",
            "admin",
            "private",
        ] {
            assert!(resolver.urls("store", endpoint).is_err());
        }
        for logical in [
            "https+http://store",
            "https+postgresql://_database.store",
            "http+redis://store",
            "https://_admin.store",
        ] {
            let error = resolver.resolve_all(logical).unwrap_err().to_string();
            assert!(!error.contains("secret") && !error.contains("private"));
        }
    }

    #[test]
    fn discovery_helpers_read_process_environment() -> Result<()> {
        // Isolate process-wide variables and the lazy default resolver from other tests.
        const CHILD: &str = "TANZANITE_DISCOVERY_HELPER_TEST";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "discovery::tests::discovery_helpers_read_process_environment",
                ])
                .env_clear()
                .env(CHILD, "1")
                .env("CATALOG_API_HTTP_URL", "http://portable")
                .env("services__catalog-api__http__0", "http://legacy")
                .env("services__old__http__0", "http://old")
                .env("CACHE_REDIS_URL", "redis://default:secret@cache")
                .env("SESSIONS_VALKEY_URL", "redis://default:secret@cache:6379/0")
                .env(
                    "SEARCH_ELASTICSEARCH_URL",
                    "http://elastic:secret@search:9200",
                )
                .env("ORDERS_DB_DATABASE_URL", "postgresql://orders")
                .env(
                    "DOCS_MONGODB_URL",
                    "mongodb://user:secret@mongo:27017/docs?authSource=admin",
                )
                .env("JOBS_RABBITMQ_URL", "amqp://user:secret@queue:5672/%2F")
                .env("ORDER_EVENTS_KAFKA_BOOTSTRAP_SERVERS", "events:9092")
                .env("ConnectionStrings__order-events", "legacy")
                .env("EXTERNAL_URL", "custom")
                .env("ConnectionStrings__external", "legacy")
                .env("ConnectionStrings__other", "other")
                .status()?;
            assert!(status.success());
            return Ok(());
        }
        assert_eq!(service_url("catalog-api", "http")?, "http://portable");
        assert_eq!(service_urls("catalog-api", "http")?, ["http://portable"]);
        assert_eq!(
            resolve("http://catalog-api/items")?,
            "http://portable/items"
        );
        assert_eq!(service_url("old", "http")?, "http://old");
        assert!(service_url("cache", "redis").is_err());
        assert_eq!(connection_string("cache")?, "redis://default:secret@cache");
        assert_eq!(
            connection_string("sessions")?,
            "redis://default:secret@cache:6379/0"
        );
        assert_eq!(
            connection_string("search")?,
            "http://elastic:secret@search:9200"
        );
        assert!(service_url("sessions", "valkey").is_err());
        assert!(service_url("search", "elasticsearch").is_err());
        assert_eq!(connection_string("orders-db")?, "postgresql://orders");
        assert_eq!(
            connection_string("docs")?,
            "mongodb://user:secret@mongo:27017/docs?authSource=admin"
        );
        assert!(service_url("docs", "mongodb").is_err());
        assert_eq!(
            connection_string("jobs")?,
            "amqp://user:secret@queue:5672/%2F"
        );
        assert!(service_url("jobs", "rabbitmq").is_err());
        assert_eq!(connection_string("order-events")?, "events:9092");
        assert_eq!(connection_string("external")?, "custom");
        assert_eq!(connection_string("other")?, "other");
        assert!(connection_string("missing").is_err());
        Ok(())
    }

    #[test]
    fn named_routes_keep_schemes_separate_and_never_cross_endpoints() -> Result<()> {
        let resolver = Resolver::from_pairs([
            ("services__catalog__admin__0", "https://a:8443/admin"),
            ("services__catalog__admin__1", "http://plain:8080"),
            ("services__catalog__admin__2", "https://b:8443/admin"),
            ("services__catalog__https__0", "https://public"),
            ("services__api--v2__http__0", "http://service"),
        ]);
        let uri = "https+http://_Admin.Catalog/health?v=1";
        assert_eq!(
            resolver.resolve_all(uri)?,
            [
                "https://a:8443/admin/health?v=1",
                "https://b:8443/admin/health?v=1",
                "http://plain:8080/health?v=1"
            ]
        );
        assert_eq!(resolver.resolve(uri)?, "https://b:8443/admin/health?v=1");
        assert_eq!(resolver.resolve("https://catalog")?, "https://public/");
        assert_eq!(resolver.resolve("http://api--v2/")?, "http://service/");
        for invalid in [
            "https://_missing.catalog",
            "https://_admin",
            "https://_.catalog",
            "https://catalog:443",
            "https://_admin.catalog.extra",
            "https://_admin.catalog:443",
        ] {
            assert!(resolver.resolve(invalid).is_err());
        }
        Ok(())
    }

    #[test]
    fn indexed_discovery_preserves_paths_and_rotates_within_each_scheme() -> Result<()> {
        let r = Resolver::from_pairs([
            ("services__api__http__10", "http://b:3000"),
            ("services__api__http__1", "http://a:3000/root"),
            ("services__api__https__2", "https://secure:4000"),
            ("services__api__https__3", "http://downgrade"),
        ]);
        assert_eq!(
            r.urls("api", "http")?,
            ["http://a:3000/root", "http://b:3000"]
        );
        assert_eq!(
            r.resolve_all("https+http://api/a%20file?k=v")?,
            [
                "https://secure:4000/a%20file?k=v",
                "http://a:3000/root/a%20file?k=v",
                "http://b:3000/a%20file?k=v"
            ]
        );
        assert_eq!(r.clone().resolve("http://api/")?, "http://b:3000/");
        assert!(r.resolve("https://unknown").is_err());
        assert!(r.resolve("https://user:secret@api/").is_err());
        assert_eq!(encode_component("p@/ :%-_~"), "p%40%2F%20%3A%25-_~");
        Ok(())
    }
}
