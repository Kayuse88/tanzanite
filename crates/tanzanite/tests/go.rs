//! Build and run Go services and tasks with either local runtime.
use std::{fs, time::Duration};

use anyhow::{ensure, Context, Result};
use tanzanite::{testing::TestApp, GoApp, HealthStatus, Host};
use tokio::time::{sleep, timeout};

#[tokio::test]
#[ignore = "requires Go 1.22+ and a local runtime"]
async fn go_files_and_workspace_commands_run_as_tasks() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let module = root.join("jobs");
    fs::create_dir(&module)?;
    fs::write(root.join("go.work"), "go 1.22\nuse ./jobs\n")?;
    fs::write(
        module.join("go.mod"),
        "module example.com/jobs\n\ngo 1.22\n",
    )?;
    let source = r#"package main

import "os"

func main() {
	if err := os.WriteFile(os.Args[1], []byte("done"), 0600); err != nil {
		panic(err)
	}
}
"#;
    fs::write(root.join("first job.go"), source)?;
    fs::write(module.join("main.go"), source)?;
    let host = Host::new();
    let first = host
        .add_go_app("first", root.join("first job.go"))?
        .arg("first.txt")
        .run_to_completion();
    host.add_go_app("second", GoApp::new(root.join("go.work")).package("./jobs"))?
        .cwd(&module)
        .arg("second.txt")
        .wait_completion(first)
        .run_to_completion();
    TestApp::start(host).await?.shutdown().await?;
    ensure!(fs::read_to_string(root.join("first.txt"))? == "done");
    ensure!(fs::read_to_string(module.join("second.txt"))? == "done");
    Ok(())
}

#[tokio::test]
#[ignore = "requires Go 1.22+"]
async fn a_library_is_rejected_before_starting_the_runtime() -> Result<()> {
    let dir = tempfile::tempdir()?;
    fs::write(
        dir.path().join("go.mod"),
        "module example.com/lib\n\ngo 1.22\n",
    )?;
    fs::write(dir.path().join("lib.go"), "package lib\n")?;
    let host = Host::new();
    host.add_go_app("library", dir.path())?;
    let error = host
        .build()?
        .start()
        .await
        .err()
        .context("started a library")?;
    let message = format!("{error:#}");
    ensure!(
        message.contains("library") && message.contains("main package"),
        "{message}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires Go 1.22+ and a local runtime"]
async fn go_packages_discover_each_other_across_a_restart() -> Result<()> {
    let dir = tempfile::Builder::new().prefix("go module ").tempdir()?;
    let root = dir.path();
    fs::create_dir_all(root.join("cmd/server"))?;
    fs::write(
        root.join("go.mod"),
        "module example.com/fixture\n\ngo 1.22\n",
    )?;
    fs::write(
        root.join("main.go"),
        r#"package main

import (
	"fmt"
	"log"
	"net/http"
	"os"
)

func main() {
	http.HandleFunc("/", func(w http.ResponseWriter, r *http.Request) {
		fmt.Fprintf(w, "%s:%d", os.Args[1], os.Getpid())
	})
	log.Fatal(http.ListenAndServe("127.0.0.1:"+os.Getenv("PORT"), nil))
}
"#,
    )?;
    fs::write(
        root.join("cmd/server/main.go"),
        r#"package main

import (
	"log"
	"net/http"
	"net/http/httputil"
	"net/url"
	"os"
)

func main() {
	if _, err := os.Stat("go.mod"); err != nil {
		log.Fatal(err)
	}
	target, err := url.Parse(os.Getenv("CATALOG_API_URL"))
	if err != nil || target.Scheme != "http" || target.String() != os.Getenv("CATALOG_API_HTTP_URL") {
		log.Fatal("missing catalog service reference")
	}
	proxy := httputil.NewSingleHostReverseProxy(target)
	log.Fatal(http.ListenAndServe("127.0.0.1:"+os.Getenv("PORT"), proxy))
}
"#,
    )?;

    let host = Host::new();
    let catalog = host
        .add_go_app("catalog-api", root)?
        .arg("hello go")
        .http_endpoint("PORT")
        .http_health_check("/");
    host.add_go_app("web", GoApp::new(root).package("./cmd/server"))?
        .reference(catalog)
        .wait(catalog)
        .http_endpoint("PORT")
        .http_health_check("/");

    let app = TestApp::start(host).await?;
    let verify = async {
        ensure!(app.status("web")?.health == Some(HealthStatus::Healthy));
        let endpoint = app.endpoint("catalog-api", "http")?;
        let first = verify_response(&app).await?;
        app.restart_resource("catalog-api").await?;
        ensure!(app.endpoint("catalog-api", "http")? == endpoint);
        ensure!(verify_response(&app).await? != first);
        Ok(())
    }
    .await;
    app.shutdown().await?;
    verify
}

async fn verify_response(app: &TestApp) -> Result<u32> {
    let pid = app.status("catalog-api")?.pid.context("missing Go PID")?;
    // DCP can publish a new backend just after its direct health check.
    let expected = format!("hello go:{pid}");
    timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(response) = app.get("web", "/").await {
                if response.text().await.is_ok_and(|body| body == expected) {
                    return pid;
                }
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .with_context(|| format!("expected response from Go service {pid}"))
}
