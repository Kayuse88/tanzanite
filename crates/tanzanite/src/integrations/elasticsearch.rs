use std::{net::SocketAddr, time::Duration};

use crate::{
    expr, ConnectionKind, Container, DataStore, HealthReport, Parameter, Resource, ResourceBuilder,
};

/// Marker for a single Elasticsearch node.
pub enum Elasticsearch {}

impl DataStore for Elasticsearch {
    const DATA_DIRECTORY: &'static str = "/usr/share/elasticsearch/data";
}

// A single node cannot allocate replica shards. Wait for all primaries instead.
const HEALTH: &str =
    "/_cluster/health?wait_for_status=yellow&timeout=3s&filter_path=status,timed_out";

impl ResourceBuilder {
    /// Start a single Elasticsearch node for local development. The `elastic`
    /// account uses the generated or configured `<name>-password` secret.
    /// References provide a basic-auth HTTP URL. Use only on trusted networks.
    ///
    /// ```
    /// use tanzanite::ResourceBuilder;
    ///
    /// let host = ResourceBuilder::new();
    /// let search = host.add_elasticsearch("search").data_volume();
    /// host.add_process("api", "api").reference(search).wait(search);
    /// host.validate().unwrap();
    /// ```
    pub fn add_elasticsearch(
        &self,
        name: impl Into<String>,
    ) -> Resource<'_, Container<Elasticsearch>> {
        let name = name.into();
        let password = self.add_secret(format!("{name}-password")).generate();
        self.add_elasticsearch_password(name, password)
    }

    /// Supply a separately declared secret for the built-in `elastic` account.
    pub fn add_elasticsearch_password(
        &self,
        name: impl Into<String>,
        password: Parameter<'_>,
    ) -> Resource<'_, Container<Elasticsearch>> {
        let node = self
            .add_container(name, "docker.elastic.co/elasticsearch/elasticsearch:9.6.0")
            .specialize::<Elasticsearch>()
            .connection_kind(ConnectionKind::Elasticsearch)
            .http_endpoint(9200)
            .env("discovery.type", "single-node")
            .env("xpack.security.enabled", "true")
            .env("xpack.security.autoconfiguration.enabled", "false")
            .env("xpack.security.http.ssl.enabled", "false")
            .env("ES_JAVA_OPTS", "-Xms512m -Xmx512m")
            .env("ELASTIC_PASSWORD", password)
            .data_password(password)
            .data_health_check("elasticsearch", |ctx, password| async move {
                if matches!(probe(ctx.endpoints["http"], &password).await, Ok(true)) {
                    HealthReport::healthy()
                } else {
                    HealthReport::unhealthy("waiting for Elasticsearch cluster health")
                }
            })
            .health_interval(Duration::from_secs(10))
            .health_timeout(Duration::from_secs(8))
            // Pass the Authorization header through stdin, keeping credentials
            // out of the probe's command-line arguments and diagnostics.
            .publish_health_check(format!(
                r#"printf 'Authorization: Basic %s\n' "$(printf 'elastic:%s' "$ELASTIC_PASSWORD" | base64 -w0)" | curl --noproxy '*' -fs -H @- 'http://127.0.0.1:9200{HEALTH}' >/dev/null"#
            ));
        node.connection_string(expr!(
            "http://elastic:",
            password.url_encoded(),
            "@",
            node.get_endpoint("http").address()
        ))
    }
}

async fn probe(address: SocketAddr, password: &str) -> reqwest::Result<bool> {
    let health: serde_json::Value = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?
        .get(format!("http://{address}{HEALTH}"))
        .basic_auth("elastic", Some(password))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(health["timed_out"] == false
        && matches!(health["status"].as_str(), Some("yellow" | "green")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EndpointTarget, EnvValue, ResourceKindSpec};

    #[test]
    fn generated_secret_and_volume_belong_to_the_single_node() -> anyhow::Result<()> {
        let host = ResourceBuilder::new();
        host.add_elasticsearch("search").data_volume();
        host.validate()?;
        let model = host.model();
        let node = &model.resources[0];
        assert_eq!(node.endpoints.len(), 1);
        assert_eq!(node.endpoints[0].target, EndpointTarget::Fixed(9200));
        assert_eq!(node.endpoints[0].scheme(), "http");
        assert_eq!(node.env["discovery.type"], "single-node".into());
        assert_eq!(node.env["xpack.security.enabled"], "true".into());
        assert_eq!(model.parameters[0].name, "search-password");
        assert!(model.parameters[0].generate);
        let ResourceKindSpec::Container { options, .. } = &node.kind else {
            panic!("expected an Elasticsearch container")
        };
        assert_eq!(options.data_password.as_deref(), Some("search-password"));
        assert_eq!(options.mounts[0].target, "/usr/share/elasticsearch/data");
        Ok(())
    }

    #[test]
    fn only_connection_references_include_credentials() -> anyhow::Result<()> {
        let host = ResourceBuilder::new();
        let password = host.add_secret("credential");
        let node = host.add_elasticsearch_password("search", password);
        host.add_process("api", "api")
            .reference(node)
            .env("SEARCH", node)
            .env("HTTP", node.get_endpoint("http").url())
            .wait(node);
        host.validate()?;
        let model = host.model();
        assert_eq!(model.parameters.len(), 1);
        assert_eq!(
            model.resources[0].env["ELASTIC_PASSWORD"],
            EnvValue::Parameter("credential".into())
        );
        let env = model.reference_env(&model.resources[1])?;
        let expected: EnvValue = expr!(
            "http://elastic:",
            EnvValue::UrlParameter("credential".into()),
            "@",
            node.get_endpoint("http").address()
        )
        .into();
        assert_eq!(env["ELASTICSEARCH_URL"], expected);
        assert_eq!(env["SEARCH_ELASTICSEARCH_URL"], expected);
        assert_eq!(env["SEARCH"], expected);
        assert_eq!(
            model.resources[1].env["HTTP"],
            node.get_endpoint("http").url()
        );
        Ok(())
    }
}
