//! `sidetrack.toml`: per-repo settings, safe to commit (no secrets).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub const CONFIG_FILE: &str = "sidetrack.toml";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Config {
    pub database: DatabaseConfig,
    pub routing: RoutingConfig,
    pub migrations: MigrationsConfig,
    #[serde(default, skip_serializing_if = "ComposeConfig::is_default")]
    pub compose: ComposeConfig,
    #[serde(default, skip_serializing_if = "GitConfig::is_default")]
    pub git: GitConfig,
    #[serde(default, skip_serializing_if = "SnapshotsConfig::is_default")]
    pub snapshots: SnapshotsConfig,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SnapshotsConfig {
    /// `gc` keeps this many of the newest *unlabelled* snapshots per DB branch and
    /// drops older ones. Labelled snapshots are always kept. Unset = keep all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep: Option<usize>,
}

impl SnapshotsConfig {
    fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DatabaseConfig {
    /// Only "postgres" in v1.
    pub engine: String,
    /// Compose service that runs the database.
    pub service: String,
    /// Database user that sidetrack connects as. Needs CREATEDB.
    pub user: String,
    /// Override the command used to run psql. Default:
    /// `docker compose exec -T <service> psql -U <user>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub psql: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutingConfig {
    /// "env": rewrite the DB name in an env file and recreate the app.
    /// "proxy": the app connects through `sidetrack proxy`, which sends it to the active DB branch.
    pub mode: String,
    /// The env file the app reads, relative to the repo root. Env mode rewrites
    /// the DB name in it; proxy mode (optional) sets each git worktree's proxy port.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file: String,
    /// Variable that holds the database URL (env mode: or a bare name).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub variable: String,
    /// App services. Env mode recreates them after a switch; both modes stop them
    /// while the database they use is being copied.
    #[serde(default)]
    pub restart: Vec<String>,
    /// Proxy mode: the database name the app connects to (e.g. "app_dev").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    /// Proxy mode: address the proxy listens on. Default: 127.0.0.1:54320.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen: Option<String>,
    /// Proxy mode: the Postgres server as reached from this machine. Default: the
    /// port compose publishes for the database service.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    /// Proxy mode: start the proxy in the background when a command needs it
    /// (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autostart: Option<bool>,
}

pub const DEFAULT_PROXY_LISTEN: &str = "127.0.0.1:54320";

impl RoutingConfig {
    pub fn is_proxy(&self) -> bool {
        self.mode == "proxy"
    }

    pub fn autostart(&self) -> bool {
        self.autostart.unwrap_or(true)
    }

    pub fn listen_addr(&self) -> &str {
        self.listen.as_deref().unwrap_or(DEFAULT_PROXY_LISTEN)
    }

    pub fn network_warning(&self) -> Option<&'static str> {
        (self.is_proxy() && !self.listen_addr().parse::<std::net::SocketAddr>()
            .is_ok_and(|address| address.ip().is_loopback()))
            .then_some("The proxy listens beyond this machine's loopback interface. Other machines on the network may connect. Sidetrack adds no authentication; access is controlled by Postgres authentication and your firewall.")
    }

    /// Switch to proxy mode, with the app connecting to `app_db`. The env file
    /// settings stay: git worktrees use them to point the app at their own port.
    pub fn use_proxy(&mut self, app_db: &str) {
        self.mode = "proxy".into();
        self.database = Some(app_db.to_string());
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MigrationsConfig {
    /// Detected tool, informational ("alembic", "django", "generic", …).
    pub tool: String,
    /// Directories (relative to the repo root) that hold one file or folder per migration.
    /// Empty: sidetrack doesn't know the migrations, and a switch only repoints the app.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dirs: Vec<String>,
    /// Shell command that migrates the *active* database forward. Empty: sidetrack
    /// runs nothing and says which migrations are pending (the app may run its own).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub command: String,
    /// Optional shell command that seeds an empty database after migrating.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<String>,
    /// Table the tool records applied migrations in. Defaults per tool
    /// (`alembic_version`, `django_migrations`, …); required for "generic".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_table: Option<String>,
    /// Column in `version_table` naming each applied migration (generic only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_column: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ComposeConfig {
    /// Extra `-f` files, relative to the repo root. Empty = compose defaults.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Directory to run compose in, relative to the repo root. Default ".".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_dir: Option<String>,
}

impl ComposeConfig {
    pub fn portability_warning(&self) -> Option<&'static str> {
        self.files.iter().any(|file| Path::new(file).is_absolute())
            .then_some("This setup stores absolute Compose paths in sidetrack.toml. They preserve your selected files but may not work on another machine.")
    }

    fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GitConfig {
    /// Branch that feature branches merge into; used by `gc` to find merged branches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_branch: Option<String>,
}

impl GitConfig {
    fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

impl Config {
    pub fn path(repo_root: &Path) -> PathBuf {
        repo_root.join(CONFIG_FILE)
    }

    pub fn exists(repo_root: &Path) -> bool {
        Self::path(repo_root).is_file()
    }

    pub fn load(repo_root: &Path) -> Result<Self> {
        let path = Self::path(repo_root);
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {} (run `sidetrack init` first)", path.display()))?;
        let cfg: Config =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn to_toml(&self) -> Result<String> {
        let body = toml::to_string_pretty(self)?;
        Ok(format!(
            "# sidetrack configuration — safe to commit, holds no secrets.\n\
             # Docs: docs/spec-v1.md\n\n{body}"
        ))
    }

    pub fn save(&self, repo_root: &Path) -> Result<()> {
        std::fs::write(Self::path(repo_root), self.to_toml()?)?;
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            self.database.engine == "postgres",
            "database.engine = {:?} is not supported yet (only \"postgres\")",
            self.database.engine
        );
        match self.routing.mode.as_str() {
            "env" => anyhow::ensure!(
                !self.routing.file.is_empty() && !self.routing.variable.is_empty(),
                "routing.mode = \"env\" needs routing.file and routing.variable"
            ),
            "proxy" => anyhow::ensure!(
                self.routing.database.as_deref().is_some_and(|d| !d.is_empty()),
                "routing.mode = \"proxy\" needs routing.database: the database name your app connects to"
            ),
            other => anyhow::bail!("routing.mode = {other:?} isn't known (use \"env\" or \"proxy\")"),
        }
        Ok(())
    }

    pub fn compose_dir(&self, repo_root: &Path) -> PathBuf {
        match &self.compose.project_dir {
            Some(d) => repo_root.join(d),
            None => repo_root.to_path_buf(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_portability_warning_for_absolute_paths_only() {
        let mut compose = ComposeConfig::default();
        assert!(compose.portability_warning().is_none());
        compose.files = vec!["compose.yml".into(), "./infra/dev.yml".into()];
        assert!(compose.portability_warning().is_none());
        compose.files.push(
            std::env::current_dir()
                .unwrap()
                .join("dev.yml")
                .display()
                .to_string(),
        );
        assert!(compose.portability_warning().is_some());
    }

    #[test]
    fn proxy_warning_only_for_non_loopback_listeners() {
        let mut cfg = sample();
        cfg.routing.use_proxy("app_dev");
        for address in ["127.0.0.1:54320", "127.0.0.2:54321", "[::1]:54320"] {
            cfg.routing.listen = Some(address.into());
            assert!(cfg.routing.network_warning().is_none());
        }
        for address in ["0.0.0.0:54320", "[::]:54320", "192.168.1.5:54320"] {
            cfg.routing.listen = Some(address.into());
            assert!(cfg.routing.network_warning().is_some());
        }
        cfg.routing.mode = "env".into();
        assert!(cfg.routing.network_warning().is_none());
    }

    pub fn sample() -> Config {
        Config {
            database: DatabaseConfig {
                engine: "postgres".into(),
                service: "db".into(),
                user: "postgres".into(),
                psql: None,
            },
            routing: RoutingConfig {
                mode: "env".into(),
                file: ".env".into(),
                variable: "DATABASE_URL".into(),
                restart: vec!["api".into()],
                database: None,
                listen: None,
                upstream: None,
                autostart: None,
            },
            migrations: MigrationsConfig {
                tool: "alembic".into(),
                dirs: vec!["alembic/versions".into()],
                command: "docker compose exec -T api alembic upgrade head".into(),
                seed: None,
                version_table: None,
                version_column: None,
            },
            compose: ComposeConfig::default(),
            git: GitConfig::default(),
            snapshots: SnapshotsConfig::default(),
        }
    }

    #[test]
    fn round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = sample();
        cfg.save(dir.path()).unwrap();
        let text = std::fs::read_to_string(Config::path(dir.path())).unwrap();
        assert!(
            !text.contains("[compose]"),
            "empty sections are omitted:\n{text}"
        );
        assert_eq!(Config::load(dir.path()).unwrap(), cfg);
    }

    #[test]
    fn proxy_mode_needs_a_database_name() {
        let mut cfg = sample();
        cfg.routing.mode = "proxy".into();
        assert!(cfg.validate().is_err());
        cfg.routing.database = Some("app_dev".into());
        cfg.routing.file.clear();
        cfg.routing.variable.clear();
        cfg.validate().unwrap();
        assert_eq!(cfg.routing.listen_addr(), DEFAULT_PROXY_LISTEN);

        let mut cfg = sample();
        cfg.routing.use_proxy("app_dev");
        cfg.validate().unwrap();
        let text = cfg.to_toml().unwrap();
        assert!(text.contains("mode = \"proxy\""), "{text}");
        assert!(
            text.contains("variable"),
            "env settings stay for worktrees:\n{text}"
        );
    }

    #[test]
    fn rejects_unsupported_engine() {
        let mut cfg = sample();
        cfg.database.engine = "mysql".into();
        assert!(cfg.validate().is_err());
    }
}
