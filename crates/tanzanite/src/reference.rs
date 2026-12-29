use std::collections::{BTreeMap, BTreeSet};

use anyhow::{ensure, Context, Result};

use crate::{
    builder::env_key,
    discovery::{connection_key, portable_connection_key, portable_service_key, service_key},
    parameter::valid_segment,
    AppModel, Database, EndpointRef, EndpointTarget, EnvValue, ParameterKind, Resource,
    ResourceLifecycle, ResourceRef, ResourceSpec,
};

#[cfg(test)]
mod tests;

/// The consumer's convention for environment variables created by `reference()`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum EnvStyle {
    /// Uppercase names such as `API_URL`, `DATABASE_URL` and `KAFKA_BOOTSTRAP_SERVERS`.
    /// Used by Rust, JavaScript, Python, containers and other executables.
    #[default]
    Portable,
    /// .NET configuration keys such as `services__api__http__0` and `ConnectionStrings__db`.
    DotNet,
}

impl EnvStyle {
    pub(super) fn for_workload(kind: &crate::ResourceKindSpec) -> Self {
        let crate::ResourceKindSpec::Process { program, .. } = kind else {
            return Self::Portable;
        };
        let exe = program
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        if exe.eq_ignore_ascii_case("dotnet") || exe.eq_ignore_ascii_case("dotnet.exe") {
            Self::DotNet
        } else {
            Self::Portable
        }
    }
}

/// How to name a provider's connection string in a portable environment.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub enum ConnectionKind {
    #[default]
    Generic,
    Database,
    Redis,
    /// A Valkey connection using the Redis URI scheme.
    Valkey,
    /// An authenticated Elasticsearch HTTP URL.
    Elasticsearch,
    /// A MongoDB URI with the selected database and authentication source.
    MongoDb,
    /// An authenticated AMQP URI.
    RabbitMq,
    /// A bootstrap address in `host:port` format.
    Kafka,
}

impl ConnectionKind {
    pub(crate) fn portable_suffix(self) -> &'static str {
        match self {
            Self::Generic => "URL",
            Self::Database => "DATABASE_URL",
            Self::Redis => "REDIS_URL",
            Self::Valkey => "VALKEY_URL",
            Self::Elasticsearch => "ELASTICSEARCH_URL",
            Self::MongoDb => "MONGODB_URL",
            Self::RabbitMq => "RABBITMQ_URL",
            Self::Kafka => "KAFKA_BOOTSTRAP_SERVERS",
        }
    }
}

pub(crate) fn env_segment(name: &str) -> String {
    let mut segment = name.replace('-', "_").to_ascii_uppercase();
    if segment.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        segment.insert(0, '_');
    }
    segment
}

/// An explicit environment binding. Resource handles are resolved at build time,
/// so the provider may finish declaring its endpoints after the consumer.
pub enum EnvInput {
    Value(EnvValue),
    Reference(ServiceReference),
}

impl<V: Into<EnvValue>> From<V> for EnvInput {
    fn from(value: V) -> Self {
        Self::Value(value.into())
    }
}

impl<K> From<Resource<'_, K>> for EnvInput {
    fn from(value: Resource<'_, K>) -> Self {
        Self::Reference(value.into())
    }
}

impl<K> From<&Resource<'_, K>> for EnvInput {
    fn from(value: &Resource<'_, K>) -> Self {
        (*value).into()
    }
}

impl<T> From<Database<'_, T>> for EnvInput {
    fn from(value: Database<'_, T>) -> Self {
        Self::Reference(value.into())
    }
}

impl<T> From<&Database<'_, T>> for EnvInput {
    fn from(value: &Database<'_, T>) -> Self {
        (*value).into()
    }
}

/// A consumer's request for a service, a named endpoint or an external connection string.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServiceReference {
    pub resource: String,
    pub endpoint: Option<String>,
    pub alias: Option<String>,
    /// A named logical database on the provider.
    pub database: Option<String>,
    /// An exact key requested by `env(key, handle)`, bypassing automatic naming.
    pub env_key: Option<String>,
}

impl From<String> for ServiceReference {
    fn from(resource: String) -> Self {
        Self {
            resource,
            endpoint: None,
            alias: None,
            database: None,
            env_key: None,
        }
    }
}

impl From<&str> for ServiceReference {
    fn from(resource: &str) -> Self {
        resource.to_owned().into()
    }
}

impl From<ResourceRef> for ServiceReference {
    fn from(resource: ResourceRef) -> Self {
        resource.name.into()
    }
}

impl From<&ResourceRef> for ServiceReference {
    fn from(resource: &ResourceRef) -> Self {
        resource.clone().into()
    }
}

impl From<EndpointRef> for ServiceReference {
    fn from(endpoint: EndpointRef) -> Self {
        Self {
            resource: endpoint.resource,
            endpoint: Some(endpoint.endpoint),
            alias: None,
            database: None,
            env_key: None,
        }
    }
}

impl From<&EndpointRef> for ServiceReference {
    fn from(endpoint: &EndpointRef) -> Self {
        endpoint.clone().into()
    }
}

impl ResourceSpec {
    pub(super) fn explicit_env_keys(&self) -> BTreeSet<String> {
        self.env
            .keys()
            .map(String::as_str)
            .chain(self.references.iter().filter_map(|r| r.env_key.as_deref()))
            .map(env_key)
            .collect()
    }

    /// The symbolic connection string for a logical database on this server.
    pub fn database_connection(&self, name: &str) -> Option<EnvValue> {
        let crate::ResourceKindSpec::Container { options, .. } = &self.kind else {
            return None;
        };
        if !options.databases.iter().any(|db| db == name) {
            return None;
        }
        let base = self.connection_string.as_ref()?;
        // MongoDB otherwise authenticates against the selected database,
        // while the image creates the initial user in admin.
        Some(match self.connection_kind {
            ConnectionKind::MongoDb => crate::expr!(base, name, "?authSource=admin").into(),
            _ => crate::expr!(base, name).into(),
        })
    }

    pub(super) fn validate_connection_string(&self) -> Result<()> {
        if let Some(value) = &self.connection_string {
            for endpoint in value.endpoints() {
                ensure!(
                    endpoint.resource == self.name,
                    "connection string for '{}' must refer to its own endpoint",
                    self.name
                );
                ensure!(
                    self.endpoints.iter().any(|e| e.name == endpoint.endpoint),
                    "connection string references unknown endpoint '{}.{}'",
                    self.name,
                    endpoint.endpoint
                );
            }
        }
        Ok(())
    }
}

enum Export<'a> {
    Connection(ConnectionKind, EnvValue),
    Endpoints(&'a [crate::EndpointSpec]),
}

impl Export<'_> {
    fn exact_value(self, provider: &str, key: &str, consumer: &str) -> Result<EnvValue> {
        match self {
            Self::Connection(_, value) => Ok(value),
            Self::Endpoints(eps) => {
                let ep = preferred(eps.iter().map(|ep| ep.name.as_str())).with_context(|| {
                    format!("ambiguous endpoint for '{provider}' in env('{key}') on '{consumer}', use get_endpoint()")
                })?;
                Ok(endpoint_url(provider, ep))
            }
        }
    }
}

fn preferred<'a>(endpoints: impl Iterator<Item = &'a str> + Clone) -> Option<&'a str> {
    let mut names = endpoints.clone();
    let first = names.next()?;
    if names.next().is_none() {
        return Some(first);
    }
    ["https", "http"]
        .into_iter()
        .find(|name| endpoints.clone().any(|ep| ep == *name))
}

fn endpoint_url(provider: &str, endpoint: &str) -> EnvValue {
    EnvValue::Url(EndpointRef {
        resource: provider.to_owned(),
        endpoint: endpoint.to_owned(),
    })
}

impl AppModel {
    fn export<'a>(&'a self, name: &str, reference: &ServiceReference) -> Result<Export<'a>> {
        let provider = reference.resource.as_str();
        if let Some(parameter) = self.parameters.iter().find(|p| p.name == provider) {
            ensure!(
                parameter.kind == ParameterKind::ConnectionString && reference.database.is_none(),
                "reference on '{name}' requires a service or external connection string, use env() for parameter '{provider}'"
            );
            ensure!(
                reference.endpoint.is_none(),
                "external connection string '{provider}' has no endpoints"
            );
            return Ok(Export::Connection(
                ConnectionKind::Generic,
                EnvValue::Parameter(provider.to_owned()),
            ));
        }
        let target = self
            .resources
            .iter()
            .find(|r| r.name == provider)
            .with_context(|| format!("'{name}' references unknown resource '{provider}'"))?;
        ensure!(
            target.lifecycle == ResourceLifecycle::Service,
            "reference on '{name}' requires a service, got startup task '{provider}'"
        );
        if let Some(db) = &reference.database {
            ensure!(
                reference.endpoint.is_none(),
                "a database cannot also select an endpoint"
            );
            let value = target
                .database_connection(db)
                .with_context(|| format!("unknown database '{db}' on '{provider}'"))?;
            return Ok(Export::Connection(target.connection_kind, value));
        }
        if let Some(endpoint) = &reference.endpoint {
            let selected = target
                .endpoints
                .iter()
                .find(|e| &e.name == endpoint)
                .with_context(|| {
                    format!("'{name}' references unknown endpoint '{provider}.{endpoint}'")
                })?;
            return Ok(Export::Endpoints(std::slice::from_ref(selected)));
        }
        if let Some(value) = &target.connection_string {
            return Ok(Export::Connection(target.connection_kind, value.clone()));
        }
        ensure!(
            !target.endpoints.is_empty(),
            "'{name}' references service '{provider}' with no endpoints or connection string"
        );
        Ok(Export::Endpoints(&target.endpoints))
    }

    /// Expand the consumer's service references into environment variables.
    /// Endpoint values remain symbolic until the Host knows the consumer's network.
    /// Literal and expression bindings already in `consumer.env` take precedence.
    pub fn reference_env(&self, consumer: &ResourceSpec) -> Result<BTreeMap<String, EnvValue>> {
        if consumer.references.is_empty() {
            return Ok(BTreeMap::new());
        }
        let name = &consumer.name;
        let style = consumer.env_style;
        let mut generated = BTreeMap::new();
        let mut bindings = BTreeMap::new();
        let explicit = consumer.explicit_env_keys();
        let mut insert = |key: String, value: EnvValue| -> Result<()> {
            if !explicit.contains(&env_key(&key)) {
                ensure!(
                    generated.get(&key).is_none_or(|old| old == &value),
                    "conflicting references for environment variable '{key}' on '{name}', use reference_as() or env()"
                );
                generated.insert(key, value);
            }
            Ok(())
        };
        let mut aliases = BTreeMap::new();
        let mut endpoints = BTreeMap::<_, BTreeSet<_>>::new();
        let mut connection_aliases = BTreeSet::new();
        let mut connections = BTreeMap::<_, BTreeMap<_, _>>::new();
        for reference in &consumer.references {
            let provider = reference.resource.as_str();
            let export = self.export(name, reference)?;
            if let Some(key) = &reference.env_key {
                bindings.insert(key.clone(), export.exact_value(provider, key, name)?);
                continue;
            }
            let alias = reference
                .alias
                .as_deref()
                .or(reference.database.as_deref())
                .unwrap_or(provider);
            if reference.alias.is_some() {
                ensure!(
                    valid_segment(alias),
                    "invalid reference alias on '{name}' for '{provider}'"
                );
            }
            let identity = (provider, reference.database.as_deref());
            let normalized = match style {
                EnvStyle::Portable => env_segment(alias),
                EnvStyle::DotNet => env_key(alias),
            };
            // One alias may select multiple endpoints of the same service.
            let (source, alias) = *aliases.entry(normalized).or_insert((identity, alias));
            ensure!(
                source == identity,
                "reference alias '{alias}' on '{name}' conflicts between '{}' and '{provider}'",
                source.0
            );
            match (style, export) {
                (EnvStyle::DotNet, Export::Connection(_, value)) => {
                    insert(connection_key(alias), value)?
                }
                (EnvStyle::DotNet, Export::Endpoints(eps)) => {
                    for ep in eps {
                        insert(
                            service_key(alias, &ep.name),
                            endpoint_url(provider, &ep.name),
                        )?;
                    }
                }
                (EnvStyle::Portable, Export::Connection(kind, value)) => {
                    connection_aliases.insert(alias);
                    insert(portable_connection_key(alias, kind), value.clone())?;
                    if kind != ConnectionKind::Generic {
                        connections.entry(kind).or_default().insert(identity, value);
                    }
                }
                (EnvStyle::Portable, Export::Endpoints(eps)) => {
                    for ep in eps {
                        insert(
                            portable_service_key(alias, &ep.name),
                            endpoint_url(provider, &ep.name),
                        )?;
                        endpoints
                            .entry((alias, provider))
                            .or_default()
                            .insert(ep.name.as_str());
                    }
                }
            }
        }
        // Aggregate before assigning short keys. Declaration order and multiple
        // aliases of the same provider must not affect the default connection.
        for ((alias, provider), names) in endpoints {
            // A named endpoint may be selected alongside a connection string.
            // In that case the connection owns the service-level key.
            if connection_aliases.contains(alias) {
                continue;
            }
            if let Some(ep) = preferred(names.iter().copied()) {
                insert(
                    portable_connection_key(alias, ConnectionKind::Generic),
                    endpoint_url(provider, ep),
                )?;
            }
        }
        for (kind, mut sources) in connections {
            if sources.len() == 1 {
                insert(
                    kind.portable_suffix().to_owned(),
                    sources.pop_first().unwrap().1,
                )?;
            }
        }
        generated.extend(bindings);
        for endpoint in &consumer.endpoints {
            if let EndpointTarget::Dynamic { port_env } = &endpoint.target {
                let port_key = env_key(port_env);
                ensure!(
                    !generated.keys().any(|key| env_key(key) == port_key),
                    "listening-port environment variable '{port_env}' is already assigned by a reference on '{name}'"
                );
            }
        }
        Ok(generated)
    }
}
