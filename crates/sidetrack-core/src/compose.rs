//! Wrapper over `docker compose`. We never parse compose YAML ourselves: compose
//! resolves overrides, profiles, `include`, `env_file` and interpolation for us.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::Value;

use crate::process::{capture, capture_opt, run};

#[derive(Debug, Clone)]
pub struct Compose {
    dir: PathBuf,
    files: Vec<PathBuf>,
}

/// How much compose should resolve when printing the config.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ConfigView {
    /// Final values: env files merged in, `${VAR}` substituted.
    Resolved,
    /// `env_file` entries kept as paths, inline `environment` only.
    EnvFiles,
    /// `${VAR}` references left as written.
    Raw,
}

impl Compose {
    pub fn new(dir: impl Into<PathBuf>, files: Vec<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            files,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// `docker compose [-f …]` running in the project directory.
    pub fn command(&self) -> Command {
        let mut c = Command::new("docker");
        c.current_dir(&self.dir).arg("compose");
        for f in &self.files {
            c.arg("-f").arg(f);
        }
        c
    }

    /// The same prefix as a list of strings (for building psql commands).
    pub fn command_argv(&self) -> Vec<String> {
        let mut v = vec!["docker".to_string(), "compose".to_string()];
        for f in &self.files {
            v.push("-f".into());
            v.push(f.to_string_lossy().into_owned());
        }
        v
    }

    pub fn config(&self, view: ConfigView) -> Result<ComposeModel> {
        let mut c = self.command();
        c.args(["config", "--format", "json"]);
        match view {
            ConfigView::Resolved => {}
            ConfigView::EnvFiles => {
                c.arg("--no-env-resolution");
            }
            ConfigView::Raw => {
                c.arg("--no-interpolate");
            }
        }
        let out = capture(&mut c)?;
        ComposeModel::from_json(&out)
    }

    pub fn running_services(&self) -> Result<Vec<String>> {
        let out = capture(
            self.command()
                .args(["ps", "--services", "--status", "running"]),
        )?;
        Ok(out
            .lines()
            .map(str::to_string)
            .filter(|l| !l.is_empty())
            .collect())
    }

    /// The host address a service's container port is published on, if any.
    pub fn port(&self, service: &str, port: u16) -> Result<Option<String>> {
        Ok(
            capture_opt(self.command().args(["port", service, &port.to_string()]))?
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && !s.ends_with(":0")),
        )
    }

    pub fn proxy_upstream(
        &self,
        service: &str,
        configured: Option<&str>,
    ) -> Result<Option<String>> {
        match configured {
            Some(address) => Ok(Some(address.to_string())),
            None => Ok(self.port(service, 5432)?.map(|address| {
                address
                    .replace("0.0.0.0", "127.0.0.1")
                    .replace("[::]", "127.0.0.1")
            })),
        }
    }

    pub fn stop(&self, services: &[String]) -> Result<()> {
        if services.is_empty() {
            return Ok(());
        }
        run(self.command().arg("stop").args(services))
    }

    /// Start services (`up -d`), creating them if needed.
    pub fn up(&self, services: &[String]) -> Result<()> {
        run(self.command().args(["up", "-d"]).args(services))
    }

    /// Recreate services so they pick up env file changes. `restart` would not.
    pub fn recreate(&self, services: &[String]) -> Result<()> {
        if services.is_empty() {
            return Ok(());
        }
        run(self
            .command()
            .args(["up", "-d", "--no-deps", "--force-recreate"])
            .args(services))
    }

    /// Run a command in a running service and capture stdout.
    pub fn exec(&self, service: &str, args: &[&str]) -> Result<String> {
        capture(self.command().args(["exec", "-T", service]).args(args))
    }
}

/// Is the Docker daemon reachable?
pub fn docker_available() -> bool {
    Command::new("docker")
        .args(["info", "--format", "{{.ServerVersion}}"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ComposeModel {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub services: BTreeMap<String, Service>,
    /// The whole `docker compose config` output, for fields not modelled here.
    #[serde(skip)]
    pub json: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Service {
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default, deserialize_with = "deserialize_environment")]
    pub environment: BTreeMap<String, Option<String>>,
    #[serde(default)]
    pub env_file: Vec<EnvFileRef>,
    #[serde(default)]
    pub depends_on: Value,
    #[serde(default)]
    pub build: Option<Build>,
    #[serde(default)]
    pub volumes: Vec<Volume>,
    #[serde(default)]
    pub working_dir: Option<String>,
    /// As compose prints them; only read through `listens_on` and `healthcheck_runs`.
    #[serde(default)]
    pub ports: Value,
    #[serde(default)]
    pub expose: Value,
    #[serde(default)]
    pub healthcheck: Value,
    #[serde(default)]
    pub container_name: Option<String>,
    #[serde(default)]
    pub hostname: Option<String>,
    /// Network name -> object (with `aliases`) or null; only read through `aliases`.
    #[serde(default)]
    pub networks: Value,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EnvFileRef {
    pub path: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Build {
    #[serde(default)]
    pub context: Option<String>,
    #[serde(default)]
    pub dockerfile: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Volume {
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
}

fn deserialize_environment<'de, D>(
    deserializer: D,
) -> Result<BTreeMap<String, Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Environment {
        Map(BTreeMap<String, Option<String>>),
        List(Vec<String>),
    }

    Ok(match Environment::deserialize(deserializer)? {
        Environment::Map(map) => map,
        Environment::List(items) => items
            .into_iter()
            .map(|item| match item.split_once('=') {
                Some((key, value)) => (key.to_string(), Some(value.to_string())),
                None => (item, None),
            })
            .collect(),
    })
}

impl ComposeModel {
    pub fn from_json(json: &str) -> Result<Self> {
        let mut model: Self =
            serde_json::from_str(json).context("parsing `docker compose config` output")?;
        model.json = json.to_string();
        Ok(model)
    }
}

impl Service {
    pub fn env(&self, key: &str) -> Option<&str> {
        self.environment.get(key).and_then(|v| v.as_deref())
    }

    /// Names of services this one depends on (list or map form).
    pub fn depends_on(&self) -> Vec<String> {
        match &self.depends_on {
            Value::Array(items) => items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect(),
            Value::Object(map) => map.keys().cloned().collect(),
            _ => vec![],
        }
    }

    /// Other names this service answers to besides its key: `container_name`,
    /// `hostname`, and every network alias.
    pub fn aliases(&self) -> Vec<String> {
        let nets = self.networks.as_object().into_iter().flatten();
        let net_aliases = nets
            .filter_map(|(_, n)| n.get("aliases")?.as_array())
            .flatten()
            .filter_map(Value::as_str);
        self.container_name
            .iter()
            .chain(&self.hostname)
            .map(String::as_str)
            .chain(net_aliases)
            .map(str::to_string)
            .collect()
    }

    /// Whether the container listens on `port` (`ports:` target or `expose:`).
    pub fn listens_on(&self, port: u16) -> bool {
        let is_port = |v: &Value| match v {
            Value::Number(n) => n.as_u64() == Some(port.into()),
            // "5432", "5432/tcp", or the short form "127.0.0.1:15432:5432".
            Value::String(s) => {
                let s = s.split('/').next().unwrap_or(s);
                s.rsplit(':').next().and_then(|p| p.parse::<u16>().ok()) == Some(port)
            }
            _ => false,
        };
        let published = self
            .ports
            .as_array()
            .into_iter()
            .flatten()
            .any(|p| match p {
                Value::Object(map) => map.get("target").is_some_and(is_port),
                other => is_port(other),
            });
        published || self.expose.as_array().into_iter().flatten().any(is_port)
    }

    /// Whether the healthcheck's test mentions `program` (e.g. `pg_isready`).
    pub fn healthcheck_runs(&self, program: &str) -> bool {
        self.healthcheck
            .get("test")
            .is_some_and(|t| t.to_string().contains(program))
    }

    /// The Dockerfile this service is built from, when it has a `build:`.
    pub fn dockerfile(&self) -> Option<PathBuf> {
        let build = self.build.as_ref()?;
        let context = PathBuf::from(build.context.as_deref()?);
        Some(context.join(build.dockerfile.as_deref().unwrap_or("Dockerfile")))
    }

    /// Host directories this service can see, with their path inside the container
    /// when known. Bind mounts come first (exact container path), then the build context.
    pub fn host_paths(&self) -> Vec<(PathBuf, Option<String>)> {
        let mut out = vec![];
        for v in &self.volumes {
            if v.kind.as_deref() == Some("bind") {
                if let Some(src) = &v.source {
                    out.push((PathBuf::from(src), v.target.clone()));
                }
            }
        }
        if let Some(ctx) = self.build.as_ref().and_then(|b| b.context.clone()) {
            out.push((PathBuf::from(ctx), None));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_proxy_upstream_does_not_require_compose() {
        let compose = Compose::new("/nonexistent-sidetrack-project", vec![]);
        assert_eq!(
            compose
                .proxy_upstream("db", Some("127.0.0.1:15432"))
                .unwrap()
                .as_deref(),
            Some("127.0.0.1:15432")
        );
    }

    #[test]
    fn aliases_cover_container_name_hostname_and_network_aliases() {
        let m = ComposeModel::from_json(
            r#"{"services":{"db":{"container_name":"shop-pg","hostname":"pg-host",
            "networks":{"a":{"aliases":["pg-a","pg-b"]},"b":null}}}}"#,
        )
        .unwrap();
        assert_eq!(
            m.services["db"].aliases(),
            ["shop-pg", "pg-host", "pg-a", "pg-b"]
        );
    }

    const JSON: &str = r#"{
      "name": "shop",
      "services": {
        "api": {
          "environment": {"DATABASE_URL": "postgresql://app:s@db:5432/app_dev", "EMPTY": null},
          "env_file": [{"path": "/repo/.env.local"}],
          "build": {"context": "/repo/api", "dockerfile": "Dockerfile"},
          "volumes": [{"type": "bind", "source": "/repo/api", "target": "/app"}, {"type": "volume", "source": "data", "target": "/data"}],
          "depends_on": {"db": {"condition": "service_started"}}
        },
        "db": {"image": "postgres:16-alpine", "environment": {"POSTGRES_USER": "app"}},
        "worker": {"depends_on": ["db"]}
      }
    }"#;

    #[test]
    fn parses_environment_list_without_losing_values() {
        let m = ComposeModel::from_json(
            r#"{"services":{"api":{"environment":[
            "URL=jdbc:postgresql://db/app?options=a=b", "TOKEN=abc==",
            "EMPTY=", "UNSET", "DUP=old", "DUP=new"
        ]}}}"#,
        )
        .unwrap();
        let api = &m.services["api"];
        assert_eq!(api.env("URL"), Some("jdbc:postgresql://db/app?options=a=b"));
        assert_eq!(api.env("TOKEN"), Some("abc=="));
        assert_eq!(api.env("EMPTY"), Some(""));
        assert_eq!(api.environment.get("UNSET"), Some(&None));
        assert_eq!(api.env("DUP"), Some("new"));
    }

    #[test]
    fn rejects_invalid_environment_values() {
        for json in [
            r#"{"services":{"api":{"environment":[1]}}}"#,
            r#"{"services":{"api":{"environment":{"PORT":5432}}}}"#,
        ] {
            assert!(ComposeModel::from_json(json).is_err());
        }
    }

    #[test]
    fn parses_config_json() {
        let m = ComposeModel::from_json(JSON).unwrap();
        assert_eq!(m.name, "shop");
        let api = &m.services["api"];
        assert_eq!(
            api.env("DATABASE_URL"),
            Some("postgresql://app:s@db:5432/app_dev")
        );
        assert_eq!(api.env("EMPTY"), None);
        assert_eq!(api.env_file[0].path, "/repo/.env.local");
        assert_eq!(api.depends_on(), ["db"]);
        assert_eq!(m.services["worker"].depends_on(), ["db"]);
        assert_eq!(
            api.host_paths().len(),
            2,
            "build context + bind mount, not the named volume"
        );
        assert_eq!(
            m.services["db"].image.as_deref(),
            Some("postgres:16-alpine")
        );
    }

    #[test]
    fn reads_ports_healthcheck_and_dockerfile() {
        let m = ComposeModel::from_json(
            r#"{"services":{
            "long":{"ports":[{"mode":"ingress","target":5432,"published":"15432","protocol":"tcp"}]},
            "short":{"ports":["127.0.0.1:15432:5432"]},
            "exposed":{"expose":["5432"]},
            "web":{"ports":[{"target":8000,"published":"5432"}],
                   "healthcheck":{"test":["CMD-SHELL","pg_isready -U app"]},
                   "build":{"context":"/repo/db","dockerfile":"pg.Dockerfile"}},
            "plain":{"build":{"context":"/repo/api"}}}}"#,
        )
        .unwrap();
        for name in ["long", "short", "exposed"] {
            assert!(m.services[name].listens_on(5432), "{name}");
        }
        assert!(
            !m.services["web"].listens_on(5432),
            "published isn't target"
        );
        assert!(m.services["web"].healthcheck_runs("pg_isready"));
        assert!(!m.services["plain"].healthcheck_runs("pg_isready"));
        assert_eq!(
            m.services["web"].dockerfile(),
            Some(PathBuf::from("/repo/db/pg.Dockerfile"))
        );
        assert_eq!(
            m.services["plain"].dockerfile(),
            Some(PathBuf::from("/repo/api/Dockerfile"))
        );
        assert_eq!(m.services["long"].dockerfile(), None);
    }
}
