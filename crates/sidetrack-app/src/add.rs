//! "Add project": what `sidetrack init` does, as two steps the user sees.
//! `preview` reads the repo and changes nothing; `add` reads it again, refuses
//! if the setup differs from the one shown, and registers the project.

use std::path::Path;

use anyhow::{bail, Result};
use serde::Serialize;
use sidetrack_core::config::Config;
use sidetrack_core::detect::{Choices, Detection, Unresolved};
use sidetrack_core::hook;
use sidetrack_core::init::{Setup, Survey};
use sidetrack_core::registry::{self, Registry};

use crate::views;

/// What adding the project at `root` would do.
#[derive(Debug, Serialize)]
pub struct AddPreview {
    /// The repo's top folder (the folder picked may be inside it).
    pub root: String,
    pub name: String,
    /// The checked-out branch, which gets linked to the database the app uses now.
    pub branch: Option<String>,
    /// Already in the registry: adding again only links what's new.
    pub registered: bool,
    /// What detection found; `None` when `sidetrack.toml` already exists.
    pub detected: Option<Detection>,
    /// `None` while a required setting is missing (see `unresolved`).
    pub config: Option<Config>,
    /// `sidetrack.toml` as it would be written (or as it is), once it's complete.
    pub toml: Option<String>,
    /// Required settings detection couldn't find; the user fills them in.
    pub unresolved: Vec<Unresolved>,
    /// What the user picked in place of what was detected. Sent back with Add.
    pub choices: Choices,
    /// The database service, as far as it's known.
    pub db_service: Option<String>,
    /// The compose files in use, relative to the repo. Empty: compose's defaults.
    pub compose_files: Vec<String>,
    pub database_running: bool,
    pub hook_installed: bool,
    pub proxy_upstream: Option<String>,
    pub warnings: Vec<String>,
}

fn setup_warnings(cfg: Option<&Config>, detected: Option<&Detection>) -> Vec<String> {
    let mut warnings = Vec::new();
    let Some(cfg) = cfg else {
        return warnings;
    };
    if let Some(warning) = cfg.routing.network_warning() {
        warnings.push(warning.into());
    }
    if let Some(warning) = cfg.compose.portability_warning() {
        warnings.push(warning.into());
    }
    if detected
        .and_then(|d| d.migrations.command.as_ref())
        .is_some_and(|command| command != &cfg.migrations.command)
    {
        warnings.push("The generated migration command now includes the selected Compose files, in merge order. Review the command below before adding.".into());
    }
    warnings
}

pub fn preview(
    dir: &str,
    compose_files: Vec<String>,
    proxy: bool,
    choices: &Choices,
) -> Result<AddPreview> {
    let survey = Setup::survey(Path::new(dir), None, proxy, compose_files, choices)?;
    let root = survey.git.root().to_string_lossy().into_owned();
    let key = survey
        .git
        .main_worktree()
        .ok()
        .flatten()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.clone());
    let registered = Registry::open(&registry::default_path()?)?
        .project_by_root(&key)?
        .is_some();
    let mut warnings = survey.notes.clone();
    warnings.extend(setup_warnings(
        survey.cfg.as_ref(),
        survey.detected.as_ref(),
    ));
    let proxy_upstream = match &survey.cfg {
        Some(cfg) if cfg.routing.is_proxy() => survey.proxy_upstream()?,
        _ => None,
    };
    Ok(AddPreview {
        name: survey
            .git
            .root()
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| root.clone()),
        root,
        branch: survey.git.current_branch()?,
        registered,
        toml: survey.cfg.as_ref().map(Config::to_toml).transpose()?,
        database_running: survey.database_running()?,
        hook_installed: hook::is_installed(&survey.git),
        proxy_upstream,
        warnings,
        db_service: survey.db_service().map(str::to_string),
        choices: choices.clone(),
        compose_files: survey.compose_files,
        unresolved: survey.unresolved,
        detected: survey.detected,
        config: survey.cfg,
    })
}

/// What the Add project sheet showed, sent back so the same thing is read again.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
pub struct Shown {
    /// `sidetrack.toml` as shown; `None` while a required setting was missing.
    pub toml: Option<String>,
    pub compose_files: Vec<String>,
    pub proxy: bool,
    pub choices: Choices,
}

/// `docker compose up -d <database>` for the project at `root`.
pub fn start_database(root: &str, shown: &Shown) -> Result<()> {
    reviewed_survey(root, shown)?.start_database()
}

/// Read the project again, the way it was shown. Refuses if it now reads differently.
fn reviewed_survey(root: &str, shown: &Shown) -> Result<Survey> {
    // A complete config says which files and mode it was read with.
    let (proxy, files) = match &shown.toml {
        Some(text) => {
            let config: Config = toml::from_str(text)?;
            config.validate()?;
            (config.routing.is_proxy(), config.compose.files)
        }
        None => (shown.proxy, shown.compose_files.clone()),
    };
    let survey = Setup::survey(Path::new(root), None, proxy, files, &shown.choices)?;
    let now = survey.cfg.as_ref().map(Config::to_toml).transpose()?;
    if now != shown.toml {
        bail!("the project's setup changed since it was shown; review it again");
    }
    Ok(survey)
}

fn reviewed_setup(root: &str, shown_toml: &str, choices: &Choices) -> Result<Setup> {
    reviewed_survey(
        root,
        &Shown {
            toml: Some(shown_toml.to_string()),
            choices: choices.clone(),
            ..Default::default()
        },
    )?
    .into_setup()
}

/// Register the project at `root`, if its setup still reads as `shown_toml`
/// with the same choices. Returns what was done, as sentences.
pub fn add(
    root: &str,
    shown_toml: &str,
    install_hook: bool,
    choices: &Choices,
) -> Result<Vec<String>> {
    let setup = reviewed_setup(root, shown_toml, choices)?;
    if setup.cfg.routing.is_proxy() && setup.proxy_upstream()?.is_none() {
        bail!("the database must publish port 5432 for the proxy; publish a local port in Compose or set routing.upstream in sidetrack.toml");
    }
    let (ws, mut said) = setup.register(Registry::open(&registry::default_path()?)?)?;
    if ws.cfg.routing.is_proxy() {
        if let Some(problem) = views::autostart(&ws) {
            said.push(format!("! {problem}"));
        }
        let port = ws
            .cfg
            .routing
            .listen_addr()
            .rsplit(':')
            .next()
            .unwrap_or("54320");
        said.push(format!("Once the proxy is running, point your app at host.docker.internal:{port} from containers or 127.0.0.1:{port} from this machine, keeping database {} and the existing credentials, JDBC prefix and URL options. Then recreate its containers using the selected Compose files.", ws.cfg.routing.database.as_deref().unwrap_or_default()));
    }
    if install_hook && !hook::is_installed(&ws.git) {
        // The hook runs `sidetrack` from PATH, else the CLI this app found.
        let exe = views::sidetrack_exe().unwrap_or_else(|| "sidetrack".into());
        said.push(format!("Hook {}.", hook::install(&ws.git, &exe)?));
        if views::sidetrack_exe().is_none() {
            said.push("! The hook needs the sidetrack CLI, which isn't installed here: `cargo install --path crates/sidetrack`.".into());
        }
    }
    Ok(said)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sidetrack_core::compose::docker_available;

    /// The shapes `ui/src/types.ts` sends (`Shown`, `Choices`): only TypeScript
    /// checks them on that side.
    #[test]
    fn what_the_sheet_sends_back_parses() {
        let shown: Shown = serde_json::from_str(
            r#"{"toml":null,"compose_files":["dev.yml"],"proxy":true,"choices":{
                "db_service":"db","db_user":null,"routing_file":".env",
                "routing_variable":"DATABASE_URL","restart":[],"app_database":null,
                "migrations_dirs":["a","b"],"migrations_command":""}}"#,
        )
        .unwrap();
        assert!(shown.toml.is_none() && shown.proxy);
        assert_eq!(shown.compose_files, ["dev.yml"]);
        let c = &shown.choices;
        assert_eq!(c.db_service.as_deref(), Some("db"));
        assert_eq!(c.restart, Some(vec![]));
        assert_eq!(c.migrations_command.as_deref(), Some(""));
        assert!(c.db_user.is_none() && c.app_database.is_none());
        // What comes back in the preview has the same field names.
        let echoed = serde_json::to_value(c).unwrap();
        for key in [
            "db_service",
            "db_user",
            "routing_file",
            "routing_variable",
            "restart",
            "app_database",
            "migrations_dirs",
            "migrations_command",
        ] {
            assert!(echoed.get(key).is_some(), "{key}");
        }
    }

    #[test]
    fn fresh_setup_is_reviewed_without_writes_and_reports_command_changes() {
        if !docker_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        assert!(std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&root)
            .status()
            .unwrap()
            .success());
        std::fs::write(
            root.join("dev.yml"),
            r#"name: sidetrack-fresh-review-test
services:
  db:
    image: postgres:16
    environment: ["POSTGRES_DB=shop"]
  api:
    build: .
    depends_on: [db]
    environment: ["DATABASE_URL=${DATABASE_URL}"]
"#,
        )
        .unwrap();
        std::fs::write(root.join(".env"), "DATABASE_URL=postgresql://db/shop\n").unwrap();
        std::fs::write(
            root.join("alembic.ini"),
            "[alembic]\nscript_location = alembic\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("alembic/versions")).unwrap();
        let setup = Setup::read(&root, None, false, vec!["dev.yml".into()]).unwrap();
        let shown = setup.cfg.to_toml().unwrap();
        let none = Choices::default();
        let mut reviewed = reviewed_setup(root.to_str().unwrap(), &shown, &none).unwrap();
        assert!(reviewed.detected.is_some());
        assert!(
            setup_warnings(Some(&reviewed.cfg), reviewed.detected.as_ref())
                .iter()
                .any(|w| w.contains("migration command"))
        );
        assert!(!root.join("sidetrack.toml").exists());
        reviewed.cfg.compose.files = vec![root.join("dev.yml").display().to_string()];
        assert!(
            setup_warnings(Some(&reviewed.cfg), reviewed.detected.as_ref())
                .iter()
                .any(|w| w.contains("absolute Compose paths"))
        );
        reviewed.cfg.routing.use_proxy("shop");
        reviewed.cfg.routing.listen = Some("0.0.0.0:55432".into());
        assert!(
            setup_warnings(Some(&reviewed.cfg), reviewed.detected.as_ref())
                .iter()
                .any(|w| w.contains("Other machines on the network"))
        );
        std::fs::write(
            root.join("alembic.ini"),
            "[alembic]\nscript_location = changed\n",
        )
        .unwrap();
        let error = match reviewed_setup(root.to_str().unwrap(), &shown, &none) {
            Ok(_) => panic!("changed detection must require a new review"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("changed since it was shown"));
        assert!(!root.join("sidetrack.toml").exists());
    }

    #[test]
    fn reviewed_setup_keeps_selected_files_and_refuses_changed_settings() {
        if !docker_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .unwrap()
            .success());
        std::fs::write(root.join("compose.yml"), "invalid: [").unwrap();
        std::fs::write(
            root.join("dev.yml"),
            "name: sidetrack-review-test\nservices:\n  db:\n    image: postgres:16\n",
        )
        .unwrap();
        let mut cfg: Config = toml::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/e2e/fixture/sidetrack.toml"
        )))
        .unwrap();
        cfg.compose.files = vec!["dev.yml".into()];
        cfg.routing.use_proxy("app_dev");
        cfg.save(root).unwrap();
        let shown = cfg.to_toml().unwrap();
        let none = Choices::default();
        let setup = reviewed_setup(root.to_str().unwrap(), &shown, &none).unwrap();
        assert_eq!(setup.cfg.compose.files, ["dev.yml"]);
        assert!(setup.cfg.routing.is_proxy());
        cfg.migrations.command = "./changed.sh".into();
        cfg.save(root).unwrap();
        let error = match reviewed_setup(root.to_str().unwrap(), &shown, &none) {
            Ok(_) => panic!("changed settings should require a new review"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("changed since it was shown"));
    }
}
