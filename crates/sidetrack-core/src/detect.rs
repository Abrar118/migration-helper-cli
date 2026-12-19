//! `sidetrack init` detection (spec P0.3). Pure: works from compose config views and
//! repo files, so it's testable without Docker. Results are always shown to the user
//! and written to an editable `sidetrack.toml`; nothing is guessed at runtime.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::compose::{ComposeModel, Service};
use crate::config::{
    ComposeConfig, Config, DatabaseConfig, GitConfig, MigrationsConfig, RoutingConfig,
};
use crate::envfile;

/// The three ways compose can print its config (see `compose::ConfigView`).
pub struct ComposeViews {
    pub resolved: ComposeModel,
    pub env_files: ComposeModel,
    pub raw: ComposeModel,
}

/// What the user picked in place of what detection chose. Unset fields use
/// what was found. Keys in messages and `set` are the `sidetrack.toml` ones.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Choices {
    pub db_service: Option<String>,
    pub db_user: Option<String>,
    pub routing_file: Option<String>,
    pub routing_variable: Option<String>,
    /// App services to recreate after a switch. `Some(vec![])`: none.
    pub restart: Option<Vec<String>>,
    /// The database the app connects to now (`routing.database` in proxy mode).
    pub app_database: Option<String>,
    pub migrations_dirs: Option<Vec<String>>,
    /// `Some("")`: no command.
    pub migrations_command: Option<String>,
}

impl Choices {
    pub const KEYS: [&'static str; 8] = [
        "database.service",
        "database.user",
        "routing.file",
        "routing.variable",
        "routing.restart",
        "routing.database",
        "migrations.dirs",
        "migrations.command",
    ];

    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// Set one field by its `sidetrack.toml` key. Lists are comma-separated.
    pub fn set(&mut self, key: &str, value: &str) -> Result<()> {
        let value = value.trim();
        let list = || -> Vec<String> {
            value
                .split(',')
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .collect()
        };
        let text = || Some(value.to_string());
        match key.trim() {
            "database.service" => self.db_service = text(),
            "database.user" => self.db_user = text(),
            "routing.file" => self.routing_file = text(),
            "routing.variable" => self.routing_variable = text(),
            "routing.restart" => self.restart = Some(list()),
            "routing.database" => self.app_database = text(),
            "migrations.dirs" => self.migrations_dirs = Some(list()),
            "migrations.command" => self.migrations_command = text(),
            other => bail!(
                "{other} can't be set here; the keys are {}",
                Self::KEYS.join(", ")
            ),
        }
        Ok(())
    }
}

/// What detection can't read from the compose config and the repo files.
#[derive(Default)]
pub struct Facts<'a> {
    pub choices: Choices,
    /// Whether a repo-relative path is tracked by git. `None`: nothing is.
    pub tracked: Option<&'a dyn Fn(&str) -> bool>,
}

/// One value detection found for a field, and where it came from.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Candidate {
    pub value: String,
    pub evidence: String,
}

/// A variable in an env file that holds a database name.
#[derive(Debug, Clone, Serialize)]
pub struct RoutingCandidate {
    /// Relative to the repo root.
    pub file: String,
    pub variable: String,
    /// The database name it holds now. Never the whole value: URLs hold passwords.
    pub database: String,
    /// Compose services that read it. Empty: none does (an app on this machine may).
    pub services: Vec<String>,
    pub evidence: String,
    /// Tracked by git, so sidetrack won't rewrite it.
    pub tracked: bool,
    #[serde(skip)]
    score: u8,
    /// Found by following an app service's variable, not only by reading the file.
    #[serde(skip)]
    from_service: bool,
    /// Its URL points at a host that isn't this project's database: never
    /// chosen for the user, who may still pick it.
    #[serde(skip)]
    elsewhere: bool,
}

/// Everything found for each field, the chosen value included.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Candidates {
    /// Services that look like a Postgres server, best first.
    pub db_services: Vec<Candidate>,
    /// Database names the app might use now.
    pub app_databases: Vec<Candidate>,
    pub routing: Vec<RoutingCandidate>,
    pub migrations: Vec<Migrations>,
    /// Every compose service, for picking the database or the ones to recreate.
    pub services: Vec<String>,
}

/// A required setting detection couldn't find.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Unresolved {
    /// The `sidetrack.toml` key to set.
    pub key: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Detection {
    pub compose_project: String,
    /// Empty when no database service was found (see `db_problem`).
    pub db_service: String,
    pub db_problem: Option<String>,
    pub db_image: String,
    pub user: Option<String>,
    /// Set when the user comes from a `POSTGRES_USER_FILE` secret, which must be read in the container.
    pub user_file: Option<String>,
    pub active_db: String,
    pub app_services: Vec<String>,
    pub routing: Option<Routing>,
    pub routing_problem: Option<String>,
    /// App services whose DB name is written directly in compose `environment:`.
    /// Env mode can't rewrite it; proxy mode doesn't need to.
    pub inline: Vec<Inline>,
    pub migrations: Migrations,
    pub notes: Vec<String>,
    pub candidates: Candidates,
    /// The choices this result was made with.
    pub choices: Choices,
}

#[derive(Debug, Clone, Serialize)]
pub struct Routing {
    /// Relative to the repo root.
    pub file: String,
    pub variable: String,
    pub services: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Inline {
    pub service: String,
    pub variable: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Migrations {
    pub tool: String,
    pub dirs: Vec<String>,
    pub command: Option<String>,
    /// Compose service the command runs in, if any.
    pub service: Option<String>,
}

const POSTGRES_IMAGES: [&str; 8] = [
    "postgres",
    "postgis",
    "timescale",
    "supabase/postgres",
    "pgvector",
    "paradedb",
    "citus",
    "pgrouting",
];

fn image_name(image: &str) -> String {
    let no_digest = image.split('@').next().unwrap_or(image);
    // Drop a tag, but not a registry port ("host:5000/postgres").
    match no_digest.rfind(':') {
        Some(i) if !no_digest[i..].contains('/') => no_digest[..i].to_lowercase(),
        _ => no_digest.to_lowercase(),
    }
}

fn is_postgres_image(image: &str) -> bool {
    let name = image_name(image);
    POSTGRES_IMAGES.iter().any(|p| name.contains(p))
}

/// Find the project's setup. Never fails for a missing piece: what couldn't be
/// found is in `unresolved`, and every chosen value is listed with the others
/// in `candidates`.
pub fn detect(root: &Path, compose_dir: &Path, views: &ComposeViews) -> Result<Detection> {
    detect_with(root, compose_dir, views, &Facts::default())
}

pub fn detect_with(
    root: &Path,
    compose_dir: &Path,
    views: &ComposeViews,
    facts: &Facts,
) -> Result<Detection> {
    let resolved = &views.resolved;
    let choices = &facts.choices;
    let mut notes = vec![];
    let mut candidates = Candidates {
        services: resolved.services.keys().cloned().collect(),
        ..Default::default()
    };

    // ---- database service
    candidates.db_services = database_candidates(resolved);
    let mut db_problem = None;
    let db_service = match &choices.db_service {
        Some(name) if resolved.services.contains_key(name) => name.clone(),
        Some(name) => {
            db_problem = Some(format!(
                "{name} isn't a service in the compose config (it has {})",
                candidates.services.join(", ")
            ));
            String::new()
        }
        None => match candidates.db_services.as_slice() {
            [] => {
                db_problem = Some(format!(
                    "no Postgres service found in the compose config (looked for images named \
                     {POSTGRES_IMAGES:?}, a Dockerfile built from one, a pg_isready healthcheck \
                     and port 5432)"
                ));
                String::new()
            }
            [one] => one.value.clone(),
            [first, ..] => {
                notes.push(format!(
                    "found {} Postgres services; using {} (set database.service to change it)",
                    candidates.db_services.len(),
                    first.value
                ));
                first.value.clone()
            }
        },
    };
    let db = resolved.services.get(&db_service);
    let detected_user = db.and_then(|s| s.env("POSTGRES_USER")).map(str::to_string);
    let user = choices.db_user.clone().or(detected_user);
    let user_file = db
        .and_then(|s| s.env("POSTGRES_USER_FILE"))
        .map(str::to_string);
    let effective_user = user.clone().unwrap_or_else(|| "postgres".to_string());
    let declared_db = db.and_then(|s| s.env("POSTGRES_DB")).map(str::to_string);
    // What the server creates on first start: POSTGRES_DB, else the user's name.
    let server_db = declared_db
        .clone()
        .unwrap_or_else(|| effective_user.clone());

    // ---- app services: anything that depends on or talks to the DB service
    let db_names: Vec<String> = std::iter::once(db_service.clone())
        .chain(db.map(Service::aliases).unwrap_or_default())
        .collect();
    let app_services: Vec<String> = resolved
        .services
        .iter()
        .filter(|(name, _)| **name != db_service && !db_service.is_empty())
        .filter(|(_, s)| {
            s.depends_on().contains(&db_service)
                || db_names.iter().any(|name| mentions_host(s, name))
        })
        .map(|(n, _)| n.clone())
        .collect();

    // ---- where the database name lives, and which database the app uses
    let found = find_holders(
        root,
        compose_dir,
        views,
        &db_service,
        &app_services,
        &server_db,
        facts,
    );
    let chosen = chosen_routing(root, choices, &found, facts);
    let active_db = match (&choices.app_database, &chosen) {
        (Some(name), _) => name.clone(),
        (None, Some(Ok(c))) => c.database.clone(),
        _ => pick_app_database(&found, &server_db, declared_db.is_some(), &mut notes),
    };
    candidates.app_databases = app_database_candidates(&found, &declared_db, &effective_user);
    let (routing, routing_problem, inline) = match chosen {
        Some(Ok(c)) => (
            Some(Routing {
                services: choices
                    .restart
                    .clone()
                    .unwrap_or_else(|| c.services.clone()),
                file: c.file,
                variable: c.variable,
            }),
            None,
            found.inline_for(&active_db),
        ),
        Some(Err(problem)) => (None, Some(problem), found.inline_for(&active_db)),
        None => pick_routing(
            root,
            compose_dir,
            views,
            &found,
            &active_db,
            choices,
            &mut notes,
        ),
    };
    candidates.routing = found.candidates.clone();

    // ---- migrations
    let all = all_migrations(root, resolved, &db_service, &app_services);
    candidates.migrations = all.iter().map(|(m, _)| m.clone()).collect();
    if all.len() > 1 {
        let names: Vec<String> = all
            .iter()
            .map(|(m, _)| format!("{} in {}", m.tool, m.dirs.join(", ")))
            .collect();
        notes.push(format!(
            "found {} sets of migrations ({}); using the first (set migrations.dirs and \
             migrations.command to change it)",
            all.len(),
            names.join("; ")
        ));
    }
    let mut migrations = match all.into_iter().next() {
        Some((m, note)) => {
            notes.extend(note);
            m
        }
        None => {
            notes.push(
                "no migrations found, so a switch only points the app at the branch's database; \
                 set migrations.dirs and migrations.command to have sidetrack run them"
                    .into(),
            );
            Migrations {
                tool: "generic".into(),
                dirs: vec![],
                command: None,
                service: None,
            }
        }
    };
    if let Some(dirs) = &choices.migrations_dirs {
        for dir in dirs {
            if !root.join(dir).is_dir() {
                notes.push(format!("{dir} isn't a folder in this checkout"));
            }
        }
        if *dirs != migrations.dirs {
            migrations.dirs = dirs.clone();
        }
    }
    if let Some(command) = &choices.migrations_command {
        if migrations.command.as_deref() != Some(command.as_str()) {
            migrations.command = (!command.is_empty()).then(|| command.clone());
            migrations.service = None;
        }
    }

    Ok(Detection {
        compose_project: resolved.name.clone(),
        db_image: db.and_then(|s| s.image.clone()).unwrap_or_default(),
        db_service,
        db_problem,
        user,
        user_file,
        active_db,
        app_services,
        routing,
        routing_problem,
        inline,
        migrations,
        notes,
        candidates,
        choices: choices.clone(),
    })
}

/// Services that look like a Postgres server, best first, each with why.
fn database_candidates(resolved: &ComposeModel) -> Vec<Candidate> {
    let mut found: Vec<(u8, &String, Vec<String>)> = vec![];
    for (name, s) in &resolved.services {
        let mut why = vec![];
        let mut score = 0;
        if let Some(image) = s.image.as_deref().filter(|i| is_postgres_image(i)) {
            why.push(format!("image {image}"));
            score += 8;
        } else if let Some(from) = dockerfile_base(s).filter(|i| is_postgres_image(i)) {
            why.push(format!("its Dockerfile is built FROM {from}"));
            score += 8;
        }
        if s.healthcheck_runs("pg_isready") {
            why.push("its healthcheck runs pg_isready".into());
            score += 4;
        }
        if s.listens_on(5432) {
            why.push("it listens on port 5432".into());
            score += 1;
        }
        if why.is_empty() {
            continue;
        }
        // Several services can use a Postgres image (e.g. one only for its psql). The
        // server is the one configured like a server and that others depend on.
        if s.environment.keys().any(|k| k.starts_with("POSTGRES_")) {
            why.push("it has POSTGRES_* settings".into());
            score += 2;
        }
        if resolved
            .services
            .values()
            .any(|o| o.depends_on().iter().any(|d| d == name))
        {
            why.push("other services depend on it".into());
            score += 1;
        }
        found.push((score, name, why));
    }
    found.sort_by_key(|(score, _, _)| std::cmp::Reverse(*score));
    found
        .into_iter()
        .map(|(_, name, why)| Candidate {
            value: name.clone(),
            evidence: why.join("; "),
        })
        .collect()
}

/// The image a service's Dockerfile builds its final stage from.
fn dockerfile_base(s: &Service) -> Option<String> {
    let text = std::fs::read_to_string(s.dockerfile()?).ok()?;
    text.lines()
        .filter_map(|l| {
            let mut words = l.split_whitespace();
            words
                .next()
                .is_some_and(|w| w.eq_ignore_ascii_case("FROM"))
                .then(|| words.find(|w| !w.starts_with("--")))
                .flatten()
        })
        .next_back()
        .map(str::to_string)
}

/// The host of a URL value (`scheme://user:pw@host:port/…`, or JDBC's `//host:port/…`).
fn url_host(value: &str) -> Option<&str> {
    let rest = &value[value.find("://")? + 3..];
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let host = authority.rsplit('@').next()?;
    let host = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next()?,
        None => host.split(':').next()?,
    };
    (!host.is_empty()).then_some(host)
}

fn mentions_host(s: &Service, host: &str) -> bool {
    s.environment.values().flatten().any(|v| {
        v == host
            || url_host(v) == Some(host)
            || v.contains(&format!("@{host}:"))
            || v.contains(&format!("@{host}/"))
            || v.ends_with(&format!("@{host}"))
    })
}

/// Key parts that mean "not the database name", matched as whole words:
/// `REPORTING_DATABASE_URL` holds "PORT" but isn't a port.
const NOT_A_NAME: [&str; 8] = [
    "USER", "USERNAME", "PASSWORD", "PASS", "PWD", "HOST", "HOSTNAME", "PORT",
];

/// Key parts that name another kind of store (`REDIS_DB=0` isn't ours).
const OTHER_STORES: [&str; 10] = [
    "REDIS",
    "MONGO",
    "MONGODB",
    "MYSQL",
    "MARIADB",
    "MSSQL",
    "ELASTIC",
    "CLICKHOUSE",
    "CACHE",
    "CELERY",
];

fn is_postgres_url(value: &str) -> bool {
    let scheme = value.split("://").next().unwrap_or_default().to_lowercase();
    ["postgres", "pgsql", "postgis", "ecto"]
        .iter()
        .any(|s| scheme.contains(s))
}

fn names_a_database(key: &str) -> bool {
    let last = key.rsplit('_').next().unwrap_or(key);
    key == "PGDATABASE"
        || ["DB", "DATABASE", "DBNAME"].contains(&last)
        || key.ends_with("DB_NAME")
        || key.ends_with("DATABASE_NAME")
}

/// The older, looser key test, kept for values that equal the server's database.
fn may_name_a_database(key: &str) -> bool {
    key.contains("DATABASE") || key.ends_with("_DB") || key.contains("DB_NAME")
}

fn is_identifier(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ['_', '-', '.'].contains(&c))
}

/// Whether `key = value` could hold a database name, and which: URLs score 3,
/// plain names 2. `server_db` (POSTGRES_DB) is accepted under looser rules.
fn holder(key: &str, value: &str, server_db: &str) -> Option<(u8, String)> {
    let db = envfile::db_name_in_value(value)?;
    let k = key.to_uppercase();
    if k.split('_').any(|part| NOT_A_NAME.contains(&part)) || !is_identifier(&db) {
        return None;
    }
    let same = db == server_db;
    let other_store = k.split('_').any(|part| OTHER_STORES.contains(&part))
        || db.chars().all(|c| c.is_ascii_digit());
    if other_store && !same {
        return None;
    }
    if value.contains("://") {
        (same || is_postgres_url(value)).then_some((3, db))
    } else {
        (names_a_database(&k) || (same && may_name_a_database(&k))).then_some((2, db))
    }
}

/// A database name written directly in a service's compose `environment:`.
#[derive(Debug, Clone)]
struct InlineHolder {
    service: String,
    variable: String,
    database: String,
}

/// Every place a database name was found.
#[derive(Debug, Default)]
struct Holders {
    /// Env-file variables, each once.
    candidates: Vec<RoutingCandidate>,
    inline: Vec<InlineHolder>,
    /// Variables that hold a name but can't be rewritten: (service, database, why).
    problems: Vec<(String, String, String)>,
}

impl Holders {
    fn inline_for(&self, db: &str) -> Vec<Inline> {
        self.inline
            .iter()
            .filter(|i| i.database == db)
            .map(|i| Inline {
                service: i.service.clone(),
                variable: i.variable.clone(),
            })
            .collect()
    }

    fn add(&mut self, mut c: RoutingCandidate) {
        match self
            .candidates
            .iter_mut()
            .find(|o| o.file == c.file && o.variable == c.variable)
        {
            Some(known) => {
                for s in c.services.drain(..) {
                    if !known.services.contains(&s) {
                        known.services.push(s);
                    }
                }
                known.from_service |= c.from_service;
            }
            None => self.candidates.push(c),
        }
    }
}

/// Env files worth reading even when no compose service names them: an app
/// that runs on this machine reads them itself.
const ENV_FILE_NAMES: [&str; 6] = [
    ".env",
    ".env.local",
    ".env.development",
    ".env.development.local",
    ".env.dev",
    ".env.docker",
];

/// Hosts that mean "the database on this machine", besides compose service names.
const LOCAL_HOSTS: [&str; 5] = [
    "localhost",
    "127.0.0.1",
    "::1",
    "0.0.0.0",
    "host.docker.internal",
];

fn find_holders(
    root: &Path,
    compose_dir: &Path,
    views: &ComposeViews,
    db_service: &str,
    app_services: &[String],
    server_db: &str,
    facts: &Facts,
) -> Holders {
    let mut out = Holders::default();
    let tracked = |file: &str| facts.tracked.is_some_and(|f| f(file));
    // A URL naming some other host (a shared staging server, say) isn't the
    // database sidetrack branches. Any compose service may front ours (pgbouncer).
    let elsewhere = |value: &str| {
        url_host(value).is_some_and(|host| {
            !LOCAL_HOSTS.contains(&host)
                && !views.resolved.services.contains_key(host)
                && !views
                    .resolved
                    .services
                    .values()
                    .any(|s| s.aliases().iter().any(|a| a == host))
        })
    };

    // What each app service reads, followed back to the file it comes from.
    for svc in app_services {
        let Some(resolved) = views.resolved.services.get(svc) else {
            continue;
        };
        // The best variable for each database name this service mentions.
        let mut best: BTreeMap<String, (u8, &String)> = BTreeMap::new();
        for (k, v) in &resolved.environment {
            let Some((score, db)) = v.as_deref().and_then(|v| holder(k, v, server_db)) else {
                continue;
            };
            if best.get(&db).is_none_or(|(s, _)| score >= *s) {
                best.insert(db, (score, k));
            }
        }
        for (db, (score, var)) in best {
            match locate_variable(root, compose_dir, views, svc, var, &db) {
                Ok(Some((file, variable))) => out.add(RoutingCandidate {
                    tracked: tracked(&file),
                    file,
                    variable,
                    database: db,
                    services: vec![svc.clone()],
                    evidence: String::new(),
                    score,
                    from_service: true,
                    elsewhere: resolved.env(var).is_some_and(elsewhere),
                }),
                Ok(None) => out.inline.push(InlineHolder {
                    service: svc.clone(),
                    variable: var.clone(),
                    database: db,
                }),
                Err(e) => out.problems.push((svc.clone(), db, format!("{e}"))),
            }
        }
    }

    // The env files themselves.
    let mut files: Vec<PathBuf> = vec![];
    for dir in [compose_dir, root] {
        files.extend(ENV_FILE_NAMES.iter().map(|n| dir.join(n)));
    }
    files.extend(
        views
            .env_files
            .services
            .values()
            .flat_map(|s| s.env_file.iter().map(|f| PathBuf::from(&f.path))),
    );
    let mut seen = BTreeSet::new();
    for path in files {
        if !seen.insert(path.clone()) {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let file = relative(root, &path);
        let mut keys = BTreeSet::new();
        for entry in envfile::parse(&content).into_iter().rev() {
            // The last definition of a key is the one in effect.
            if !keys.insert(entry.key.clone()) {
                continue;
            }
            let Some((score, db)) = holder(&entry.key, &entry.value, server_db) else {
                continue;
            };
            // Only app services: the database itself, or a cache, may share the
            // env file, and must not be recreated on every switch.
            let services = views
                .env_files
                .services
                .iter()
                .filter(|(name, s)| {
                    *name != db_service
                        && app_services.contains(name)
                        && s.env_file.iter().any(|f| Path::new(&f.path) == path)
                        && !s.environment.contains_key(&entry.key)
                })
                .map(|(n, _)| n.clone())
                .collect();
            out.add(RoutingCandidate {
                tracked: tracked(&file),
                file: file.clone(),
                variable: entry.key,
                database: db,
                services,
                evidence: String::new(),
                score,
                from_service: false,
                elsewhere: elsewhere(&entry.value),
            });
        }
    }

    for c in &mut out.candidates {
        c.evidence = match (c.services.is_empty(), c.tracked) {
            (_, true) => "tracked by git, so sidetrack won't rewrite it".into(),
            (true, false) => "no Compose service reads it; an app on this machine may".into(),
            (false, false) => format!("read by {}", c.services.join(", ")),
        };
        if c.elsewhere {
            c.evidence
                .push_str("; its URL points at another host, not this project's database");
        }
    }
    out
}

/// The routing variable the user picked, checked against the files.
/// `None` when they picked nothing.
fn chosen_routing(
    root: &Path,
    choices: &Choices,
    found: &Holders,
    facts: &Facts,
) -> Option<Result<RoutingCandidate, String>> {
    let (file, variable) = match (&choices.routing_file, &choices.routing_variable) {
        (None, None) => return None,
        (Some(f), Some(v)) => (f.clone(), v.clone()),
        // One half picked: take the other from what was found.
        (file, variable) => {
            let matches: Vec<&RoutingCandidate> = found
                .candidates
                .iter()
                .filter(|c| file.as_ref().is_none_or(|f| *f == c.file))
                .filter(|c| variable.as_ref().is_none_or(|v| *v == c.variable))
                .collect();
            match matches.as_slice() {
                [one] => (one.file.clone(), one.variable.clone()),
                [] => {
                    return Some(Err(match (file, variable) {
                        (Some(f), _) => format!(
                            "no variable in {f} holds a database name; set routing.variable too"
                        ),
                        (_, Some(v)) => {
                            format!("{v} isn't in an env file sidetrack read; set routing.file too")
                        }
                        _ => unreachable!("handled above"),
                    }))
                }
                several => {
                    let all: Vec<String> = several
                        .iter()
                        .map(|c| format!("{} in {}", c.variable, c.file))
                        .collect();
                    return Some(Err(format!(
                        "that matches {}; set both routing.file and routing.variable",
                        all.join(", ")
                    )));
                }
            }
        }
    };
    Some(check_routing(root, &file, &variable, found, facts))
}

fn check_routing(
    root: &Path,
    file: &str,
    variable: &str,
    found: &Holders,
    facts: &Facts,
) -> Result<RoutingCandidate, String> {
    let inside = !Path::new(file).is_absolute()
        && !Path::new(file)
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir));
    if !inside {
        return Err(format!(
            "{file} is outside the repository; routing.file is relative to the repo root"
        ));
    }
    let Ok(content) = std::fs::read_to_string(root.join(file)) else {
        return Err(format!("{file} can't be read"));
    };
    if facts.tracked.is_some_and(|f| f(file)) {
        return Err(format!(
            "{file} is tracked by git, so sidetrack won't rewrite it (the DB name would end up \
             in commits); move {variable} into an untracked env file"
        ));
    }
    // The same checks a switch makes, without writing anything.
    let (_, database) = envfile::set_db_name(&content, variable, "sidetrack_check")
        .map_err(|e| format!("{file}: {e}"))?;
    let known = found
        .candidates
        .iter()
        .find(|c| c.file == file && c.variable == variable);
    Ok(RoutingCandidate {
        file: file.to_string(),
        variable: variable.to_string(),
        database,
        services: known.map(|c| c.services.clone()).unwrap_or_default(),
        evidence: String::new(),
        tracked: false,
        score: 3,
        from_service: known.is_some_and(|c| c.from_service),
        elsewhere: false,
    })
}

/// Which database the app uses now. The server's own (POSTGRES_DB) when
/// something points at it; otherwise the one name the app's settings agree on.
fn pick_app_database(
    found: &Holders,
    server_db: &str,
    declared: bool,
    notes: &mut Vec<String>,
) -> String {
    let named = |db: &str| {
        found.candidates.iter().any(|c| c.database == db)
            || found.inline.iter().any(|i| i.database == db)
    };
    if named(server_db) {
        return server_db.to_string();
    }
    // Only strong evidence may overrule the server: a URL, or what a service reads.
    let others: BTreeSet<&str> = found
        .candidates
        .iter()
        .filter(|c| (c.score >= 3 || c.from_service) && !c.elsewhere)
        .filter(|c| !c.variable.to_uppercase().contains("TEST"))
        .map(|c| c.database.as_str())
        .chain(found.inline.iter().map(|i| i.database.as_str()))
        .collect();
    match others.into_iter().collect::<Vec<_>>().as_slice() {
        [one] => {
            notes.push(if declared {
                format!(
                    "the database service creates {server_db}, but the app's settings point at \
                     {one}; using {one} (set routing.variable or routing.database to change it)"
                )
            } else {
                format!("the app's settings point at {one}, so that's taken as its database")
            });
            one.to_string()
        }
        [] => server_db.to_string(),
        several => {
            notes.push(format!(
                "the app's settings name several databases ({}); pick the one it uses",
                several.join(", ")
            ));
            server_db.to_string()
        }
    }
}

fn app_database_candidates(
    found: &Holders,
    declared: &Option<String>,
    user: &str,
) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = vec![];
    let mut add = |value: &str, evidence: String| {
        if !out.iter().any(|c| c.value == value) {
            out.push(Candidate {
                value: value.to_string(),
                evidence,
            });
        }
    };
    if let Some(db) = declared {
        add(db, "POSTGRES_DB on the database service".into());
    }
    for c in &found.candidates {
        add(&c.database, format!("{} in {}", c.variable, c.file));
    }
    for i in &found.inline {
        add(
            &i.database,
            format!("{} on {} in the compose file", i.variable, i.service),
        );
    }
    if declared.is_none() {
        add(user, "the server's default: the user's name".into());
    }
    out
}

/// Choose the variable to rewrite among those holding `active_db`.
fn pick_routing(
    root: &Path,
    compose_dir: &Path,
    views: &ComposeViews,
    found: &Holders,
    active_db: &str,
    choices: &Choices,
    notes: &mut Vec<String>,
) -> (Option<Routing>, Option<String>, Vec<Inline>) {
    let inline = found.inline_for(active_db);
    let mut problems: Vec<String> = found
        .inline
        .iter()
        .filter(|i| i.database == active_db)
        .map(|i| inline_problem(root, compose_dir, views, &i.service, &i.variable, active_db))
        .collect();
    problems.extend(
        found
            .problems
            .iter()
            .filter(|(_, db, _)| db == active_db)
            .map(|(svc, _, e)| format!("{svc}: {e}")),
    );
    let usable: Vec<&RoutingCandidate> = found
        .candidates
        .iter()
        .filter(|c| c.database == active_db && !c.tracked && !c.elsewhere)
        // An app service reads the name from its compose file: an env file no
        // service reads isn't what it uses, so rewriting it would leave the app
        // on the old database. Still listed, for the user to pick on purpose.
        .filter(|c| inline.is_empty() || c.from_service || !c.services.is_empty())
        .collect();
    // What app services read comes first, the one most of them share winning;
    // then what the env files hold on their own.
    let best = usable
        .iter()
        .filter(|c| c.from_service)
        .max_by_key(|c| c.services.len())
        .or_else(|| {
            usable
                .iter()
                .max_by_key(|c| (c.score, c.services.len(), c.file == ".env"))
        });
    let Some(best) = best else {
        let tracked: Vec<String> = found
            .candidates
            .iter()
            .filter(|c| c.database == active_db && c.tracked)
            .map(|c| {
                format!(
                    "{} is in {}, which is tracked by git, so sidetrack won't rewrite it; move \
                     {} into an untracked env file (for example .env) and check again, or use \
                     proxy routing",
                    c.variable, c.file, c.variable
                )
            })
            .collect();
        problems.extend(tracked);
        problems.extend(
            found
                .candidates
                .iter()
                .filter(|c| c.database == active_db && !c.tracked && c.elsewhere)
                .map(|c| {
                    format!(
                        "{} in {} points at another host, not this project's database service, \
                         so it isn't chosen for you; set routing.file and routing.variable if \
                         it is the one to rewrite",
                        c.variable, c.file
                    )
                }),
        );
        let msg = if !problems.is_empty() {
            problems.join("; ")
        } else if let Some(hint) = example_hint(root, compose_dir, active_db) {
            hint
        } else {
            format!("no app service has a variable holding the database name {active_db}")
        };
        return (None, Some(msg), inline);
    };
    for c in usable.iter().filter(|c| c.from_service) {
        if (&c.file, &c.variable) != (&best.file, &best.variable) {
            notes.push(format!(
                "{} read the DB name from {} in {}; v1 only rewrites {} in {}, so they would stay on the old database",
                c.services.join(", "),
                c.variable,
                c.file,
                best.variable,
                best.file
            ));
        }
    }
    if best.services.is_empty() && choices.restart.is_none() {
        notes.push(format!(
            "no Compose service reads {} from {}; restart your app yourself after a switch, or \
             set routing.restart",
            best.variable, best.file
        ));
    }
    notes.extend(problems);
    (
        Some(Routing {
            file: best.file.clone(),
            variable: best.variable.clone(),
            services: choices
                .restart
                .clone()
                .unwrap_or_else(|| best.services.clone()),
        }),
        None,
        inline,
    )
}

/// A fresh clone often has `.env.example` but no `.env` yet.
fn example_hint(root: &Path, compose_dir: &Path, active_db: &str) -> Option<String> {
    for dir in [compose_dir, root] {
        if dir.join(".env").exists() {
            continue;
        }
        for name in [".env.example", ".env.sample", ".env.template", ".env.dist"] {
            let Ok(content) = std::fs::read_to_string(dir.join(name)) else {
                continue;
            };
            let variable = envfile::parse(&content)
                .into_iter()
                .find(|e| holder(&e.key, &e.value, active_db).is_some())
                .map(|e| e.key);
            if let Some(variable) = variable {
                let example = relative(root, &dir.join(name));
                let env = relative(root, &dir.join(".env"));
                return Some(format!(
                    "there's no {env} yet: copy {example} to {env} (it defines {variable}), keep \
                     {env} out of git, then check again"
                ));
            }
        }
    }
    None
}

/// What to do when `var` is written directly in compose `environment:`: the
/// one-line edit that takes the DB name from the project .env, with the
/// current name as default so nothing changes where the variable isn't set.
/// sidetrack never makes this edit itself, since the compose file is tracked.
fn inline_problem(
    root: &Path,
    compose_dir: &Path,
    views: &ComposeViews,
    svc: &str,
    var: &str,
    active_db: &str,
) -> String {
    let start = format!("{svc}: {var} is written directly in the compose file");
    let fallback = format!(
        "{start}; move it to an untracked .env file so sidetrack can change it, or use `sidetrack init --proxy`"
    );
    let Some(raw) = views.raw.services.get(svc).and_then(|s| s.env(var)) else {
        return fallback;
    };
    let dotenv = compose_dir.join(".env");
    let dotenv_text = std::fs::read_to_string(&dotenv).unwrap_or_default();
    // Setting a name that .env or any compose value (`command:`, `healthcheck:`, …)
    // already uses would move those connections too, so pick one nothing uses.
    // An exported name would override .env, so later switches wouldn't take effect.
    let in_use = |name: &str| {
        envfile::get(&dotenv_text, name).is_some_and(|v| v != active_db)
            || references(&views.raw.json, name)
            || std::env::var_os(name).is_some()
    };
    let name = ["DB_NAME".to_string(), "SIDETRACK_DB_NAME".to_string()]
        .into_iter()
        .chain((2..).map(|n| format!("SIDETRACK_DB_NAME_{n}")))
        .find(|n| !in_use(n))
        .expect("candidate names never run out");
    let Ok(value) = envfile::replace_db_name(raw, &format!("${{{name}:-{active_db}}}")) else {
        return fallback;
    };
    let env = relative(root, &dotenv);
    // Only the value: compose files write `KEY=value` or `KEY: value`, and sidetrack can't tell which.
    format!(
        "{start}, so sidetrack can't change it. Change its value to `{value}` in the compose file, \
         keeping the line's existing format, and set `{name}={active_db}` in {env} (keep {env} out \
         of git); the default keeps {active_db} wherever {name} isn't set. Then check again, or \
         use proxy routing instead (`sidetrack init --proxy`)"
    )
}

/// Whether a raw compose value refers to `name` as `$name` or `${name…}`.
fn references(value: &str, name: &str) -> bool {
    ["${", "$"].iter().any(|prefix| {
        let needle = format!("{prefix}{name}");
        value.match_indices(&needle).any(|(i, m)| {
            !value[i + m.len()..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        })
    })
}

/// Find which env file (and variable) a service's `var` really comes from.
/// `None` when it's written directly in the compose file.
fn locate_variable(
    root: &Path,
    compose_dir: &Path,
    views: &ComposeViews,
    svc: &str,
    var: &str,
    active_db: &str,
) -> Result<Option<(String, String)>> {
    let env_view = views
        .env_files
        .services
        .get(svc)
        .context("service missing from compose config")?;

    // Defined inline in `environment:`? Then it may reference a variable from the project .env.
    if env_view.environment.contains_key(var) {
        let raw = views
            .raw
            .services
            .get(svc)
            .and_then(|s| s.env(var))
            .unwrap_or_default()
            .to_string();
        let Some(reference) = variable_reference(&raw) else {
            return Ok(None);
        };
        let dotenv = compose_dir.join(".env");
        let content = std::fs::read_to_string(&dotenv).with_context(|| {
            format!(
                "{var} uses ${{{reference}}}, but {} can't be read",
                dotenv.display()
            )
        })?;
        let value = envfile::get(&content, &reference)
            .with_context(|| format!("{var} uses ${{{reference}}}, which isn't defined in .env"))?;
        if envfile::db_name_in_value(&value).as_deref() != Some(active_db) {
            bail!(
                "{var} builds the DB name from ${{{reference}}} in a way sidetrack can't rewrite"
            );
        }
        return Ok(Some((relative(root, &dotenv), reference)));
    }

    // Otherwise it comes from an env_file; later files win.
    for f in env_view.env_file.iter().rev() {
        let path = PathBuf::from(&f.path);
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Some(value) = envfile::get(&content, var) {
            if envfile::db_name_in_value(&value).as_deref() == Some(active_db) {
                return Ok(Some((relative(root, &path), var.to_string())));
            }
            bail!(
                "{var} in {} gets its DB name indirectly; point it at the DB name directly",
                f.path
            );
        }
    }
    bail!("couldn't find where {var} is defined")
}

/// The variable a raw compose value takes its DB name from: `${X}`, `$X`,
/// or a URL whose database part is `${X}`.
fn variable_reference(raw: &str) -> Option<String> {
    let part = envfile::db_name_in_value(raw).unwrap_or_else(|| raw.to_string());
    let whole = raw.trim();
    for candidate in [whole, part.as_str()] {
        if let Some(name) = candidate
            .strip_prefix("${")
            .and_then(|r| r.strip_suffix('}'))
        {
            let name = name.split([':', '-', '?']).next().unwrap_or(name);
            return Some(name.to_string());
        }
        if let Some(name) = candidate.strip_prefix('$') {
            if name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }
    None
}

/// `path` relative to `root`, with `/` separators on every OS: it ends up in
/// sidetrack.toml and in `git ls-tree` paths, which need `/`.
fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/")
}

// ---------------------------------------------------------------- migrations

const SKIP_DIRS: [&str; 10] = [
    ".git",
    "node_modules",
    "target",
    ".venv",
    "venv",
    "__pycache__",
    "dist",
    "build",
    ".tox",
    "vendor",
];

/// Repo files up to a few levels deep, skipping dependency and build folders.
fn walk(root: &Path, max_depth: usize) -> Vec<PathBuf> {
    let mut out = vec![];
    let mut stack = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() && depth < max_depth && !SKIP_DIRS.contains(&name.as_str()) {
                stack.push((p.clone(), depth + 1));
            }
            out.push(p);
        }
    }
    out.sort();
    out
}

struct Found {
    tool: &'static str,
    dirs: Vec<String>,
    /// File or folder that marks where the tool runs from.
    anchor: PathBuf,
    /// Command run inside the anchor's directory.
    command: String,
}

/// Every set of migrations in the repo, in the order detection prefers them.
fn find_migration_tools(root: &Path) -> Vec<Found> {
    let files = walk(root, 4);
    let rel = |p: &Path| relative(root, p);
    let named = |n: &'static str| {
        files
            .iter()
            .filter(move |p| p.file_name().is_some_and(|f| f == n))
    };
    let mut found = vec![];

    for ini in named("alembic.ini") {
        let dir = ini.parent().unwrap_or(root);
        let text = std::fs::read_to_string(ini).unwrap_or_default();
        let script = text
            .lines()
            .find_map(|l| {
                l.trim()
                    .strip_prefix("script_location")
                    .map(|r| r.trim_start_matches([' ', '=']))
            })
            .map(|s| s.trim().replace("%(here)s/", "").replace("%(here)s", "."))
            .unwrap_or_else(|| "alembic".into());
        found.push(Found {
            tool: "alembic",
            dirs: vec![rel(&dir
                .join(script.trim_start_matches("./"))
                .join("versions"))],
            anchor: ini.clone(),
            command: "alembic upgrade head".into(),
        });
    }
    if let Some(manage) = named("manage.py").next() {
        let mut dirs: Vec<String> = files
            .iter()
            .filter(|p| p.is_dir() && p.file_name().is_some_and(|n| n == "migrations"))
            .filter(|p| {
                std::fs::read_dir(p)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .any(|e| {
                        let n = e.file_name().to_string_lossy().into_owned();
                        n.starts_with("0001_") && n.ends_with(".py")
                    })
            })
            .map(|p| rel(p))
            .collect();
        dirs.sort();
        if !dirs.is_empty() {
            found.push(Found {
                tool: "django",
                dirs,
                anchor: manage.clone(),
                command: "python manage.py migrate".into(),
            });
        }
    }
    for schema in named("schema.prisma") {
        let dir = schema.parent().unwrap_or(root);
        found.push(Found {
            tool: "prisma",
            dirs: vec![rel(&dir.join("migrations"))],
            anchor: dir.parent().unwrap_or(root).join("package.json"),
            command: "npx prisma migrate deploy".into(),
        });
    }
    if root.join("db/migrate").is_dir() {
        found.push(Found {
            tool: "rails",
            dirs: vec!["db/migrate".into()],
            anchor: root.join("Gemfile"),
            command: "bin/rails db:migrate".into(),
        });
    }
    for dir in files.iter().filter(|p| {
        p.is_dir()
            && p.ends_with("db/migration")
            && std::fs::read_dir(p)
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with('V'))
    }) {
        found.push(Found {
            tool: "flyway",
            dirs: vec![rel(dir)],
            anchor: dir.clone(),
            command: "flyway migrate".into(),
        });
    }
    for knex in files.iter().filter(|p| {
        p.file_name()
            .is_some_and(|f| f.to_string_lossy().starts_with("knexfile."))
    }) {
        let dir = knex.parent().unwrap_or(root);
        found.push(Found {
            tool: "knex",
            dirs: vec![rel(&dir.join("migrations"))],
            anchor: knex.clone(),
            command: "npx knex migrate:latest".into(),
        });
    }
    // A bare `migrations` folder only counts when no known tool was found:
    // most tools above keep one too.
    if found.is_empty() {
        found.extend(
            files
                .iter()
                .find(|p| p.is_dir() && p.file_name().is_some_and(|n| n == "migrations"))
                .map(|d| Found {
                    tool: "generic",
                    dirs: vec![rel(d)],
                    anchor: d.clone(),
                    command: String::new(),
                }),
        );
    }
    found
}

/// Every set of migrations with the command that runs it, each with a note
/// when there's something to tell the user about it.
fn all_migrations(
    root: &Path,
    resolved: &ComposeModel,
    db_service: &str,
    app_services: &[String],
) -> Vec<(Migrations, Option<String>)> {
    find_migration_tools(root)
        .into_iter()
        .map(|found| locate_migrations(root, found, resolved, db_service, app_services))
        .collect()
}

/// The first set of migrations found, or an empty "generic" one.
#[cfg(test)]
fn detect_migrations(
    root: &Path,
    resolved: &ComposeModel,
    db_service: &str,
    app_services: &[String],
    notes: &mut Vec<String>,
) -> Result<Migrations> {
    match all_migrations(root, resolved, db_service, app_services)
        .into_iter()
        .next()
    {
        Some((m, note)) => {
            notes.extend(note);
            Ok(m)
        }
        None => Ok(Migrations {
            tool: "generic".into(),
            dirs: vec![],
            command: None,
            service: None,
        }),
    }
}

/// Work out where `found`'s command runs: its own container, a service that
/// mounts the files, or this machine.
fn locate_migrations(
    root: &Path,
    found: Found,
    resolved: &ComposeModel,
    db_service: &str,
    app_services: &[String],
) -> (Migrations, Option<String>) {
    if found.command.is_empty() {
        let note = format!(
            "{} looks like a migrations folder but the tool is unknown; set migrations.command \
             to have sidetrack run them (until then it only says which are pending)",
            found.dirs[0]
        );
        return (
            Migrations {
                tool: found.tool.into(),
                dirs: found.dirs,
                command: None,
                service: None,
            },
            Some(note),
        );
    }

    // Flyway often runs as its own one-off container.
    if found.tool == "flyway" {
        if let Some((name, _)) = resolved.services.iter().find(|(_, s)| {
            s.image
                .as_deref()
                .is_some_and(|i| image_name(i).contains("flyway"))
        }) {
            return (
                Migrations {
                    tool: "flyway".into(),
                    dirs: found.dirs,
                    command: Some(format!("docker compose run --rm {name} migrate")),
                    service: Some(name.clone()),
                },
                None,
            );
        }
    }

    // Which service can see the migration files? Prefer app services.
    let anchor_dir = if found.anchor.is_dir() {
        found.anchor.clone()
    } else {
        found.anchor.parent().unwrap_or(root).to_path_buf()
    };
    let mut order: Vec<&String> = app_services.iter().collect();
    order.extend(
        resolved
            .services
            .keys()
            .filter(|n| *n != db_service && !app_services.contains(n)),
    );
    for name in order {
        let svc = &resolved.services[name];
        for (host, container) in svc.host_paths() {
            if !anchor_dir.starts_with(&host) {
                continue;
            }
            let inner = match container {
                Some(target) => {
                    // A path inside the (Linux) container: always `/`, even on Windows.
                    let sub = relative(&host, &anchor_dir);
                    let target = target.trim_end_matches('/');
                    Some(if sub.is_empty() {
                        target.to_string()
                    } else {
                        format!("{target}/{sub}")
                    })
                }
                None => None,
            };
            let cmd = match (found.tool, &inner) {
                ("alembic", Some(dir)) => format!("alembic -c {dir}/alembic.ini upgrade head"),
                (_, Some(dir)) if svc.working_dir.as_deref() != Some(dir.as_str()) => {
                    format!("sh -c 'cd {dir} && {}'", found.command)
                }
                _ => found.command.clone(),
            };
            return (
                Migrations {
                    tool: found.tool.into(),
                    dirs: found.dirs,
                    command: Some(format!("docker compose exec -T {name} {cmd}")),
                    service: Some(name.clone()),
                },
                None,
            );
        }
    }
    let note = format!(
        "no compose service mounts {}; the migration command will run on your machine",
        relative(root, &anchor_dir)
    );
    (
        Migrations {
            tool: found.tool.into(),
            dirs: found.dirs,
            command: Some(found.command),
            service: None,
        },
        Some(note),
    )
}

fn container_listen(linux_host: bool, has_containers: bool) -> Option<&'static str> {
    (linux_host && has_containers).then_some("0.0.0.0:54320")
}

impl Detection {
    /// The required settings that are still missing, each with the
    /// `sidetrack.toml` key that fills it. Empty: `to_config` will succeed.
    pub fn unresolved(&self, proxy: bool) -> Vec<Unresolved> {
        let mut out = vec![];
        let mut add = |key: &str, message: String| {
            out.push(Unresolved {
                key: key.into(),
                message,
            })
        };
        if let Some(problem) = &self.db_problem {
            add("database.service", problem.clone());
        }
        // Proxy mode only needs the name the app connects with; a URL written in
        // the compose file, or the user's word, is enough.
        let proxy_knows = proxy && (!self.inline.is_empty() || self.choices.app_database.is_some());
        if self.routing.is_none() && !proxy_knows {
            let problem = self
                .routing_problem
                .clone()
                .unwrap_or_else(|| "no routing variable found".into());
            if proxy {
                add(
                    "routing.database",
                    format!(
                        "{problem}; set routing.database to the database name your app connects to"
                    ),
                );
            } else {
                add("routing.variable", problem);
            }
        }
        // Migrations are optional: without them a switch only repoints the app.
        out
    }

    /// Turn findings into a config. `user` must be known (resolve `user_file` first).
    /// With `proxy`, a DB name written directly in compose is fine: the app keeps
    /// its URL and the proxy routes it.
    pub fn to_config(
        &self,
        main_branch: Option<String>,
        proxy: bool,
        compose_files: Vec<String>,
    ) -> Result<Config> {
        if let Some(first) = self.unresolved(proxy).first() {
            bail!("{}", first.message);
        }
        let (file, variable, mut restart) = match &self.routing {
            Some(r) => (r.file.clone(), r.variable.clone(), r.services.clone()),
            None => (
                String::new(),
                String::new(),
                self.choices.restart.clone().unwrap_or_default(),
            ),
        };
        if proxy && self.choices.restart.is_none() {
            for i in &self.inline {
                if !restart.contains(&i.service) {
                    restart.push(i.service.clone());
                }
            }
        }
        let command = self.migrations.command.clone().unwrap_or_default();
        let command = match command.strip_prefix("docker compose ") {
            Some(tail) if !compose_files.is_empty() => {
                let mut prefix = "docker compose".to_string();
                for file in &compose_files {
                    prefix.push_str(&format!(" -f '{}'", file.replace('\'', "'\\''")));
                }
                format!("{prefix} {tail}")
            }
            _ => command,
        };
        let user = self.user.clone().unwrap_or_else(|| "postgres".into());
        let mut cfg = Config {
            database: DatabaseConfig {
                engine: "postgres".into(),
                service: self.db_service.clone(),
                user,
                psql: None,
            },
            routing: RoutingConfig {
                mode: "env".into(),
                file,
                variable,
                restart,
                database: None,
                listen: None,
                upstream: None,
                autostart: None,
            },
            migrations: MigrationsConfig {
                // Nothing found and nothing set: say so, rather than "generic".
                tool: if self.migrations.dirs.is_empty() && command.is_empty() {
                    "none".into()
                } else {
                    self.migrations.tool.clone()
                },
                dirs: self.migrations.dirs.clone(),
                command,
                seed: None,
                version_table: None,
                version_column: None,
            },
            compose: ComposeConfig {
                files: compose_files,
                project_dir: None,
            },
            git: GitConfig { main_branch },
            snapshots: Default::default(),
        };
        if proxy {
            cfg.routing.use_proxy(&self.active_db);
            cfg.routing.listen =
                container_listen(cfg!(target_os = "linux"), !cfg.routing.restart.is_empty())
                    .map(str::to_owned);
        }
        Ok(cfg)
    }

    pub fn render(&self, proxy: bool) -> String {
        let mut s = String::new();
        s.push_str(&format!("Compose project:  {}\n", self.compose_project));
        match &self.db_problem {
            Some(problem) => s.push_str(&format!("Database:         ✗ {problem}\n")),
            None => s.push_str(&format!(
                "Database:         {} ({})\n",
                self.db_service,
                if self.db_image.is_empty() {
                    "built from a Dockerfile"
                } else {
                    &self.db_image
                }
            )),
        }
        s.push_str(&format!(
            "  user:           {}\n",
            self.user.as_deref().unwrap_or(if self.user_file.is_some() {
                "(from secret file)"
            } else {
                "postgres (default)"
            })
        ));
        s.push_str(&format!("  current DB:     {}\n", self.active_db));
        s.push_str(&format!(
            "App services:     {}\n",
            if self.app_services.is_empty() {
                "none".into()
            } else {
                self.app_services.join(", ")
            }
        ));
        match (&self.routing, &self.routing_problem) {
            (Some(r), _) => s.push_str(&format!(
                "DB name lives in: {} in {}  (recreate on switch: {})\n",
                r.variable,
                r.file,
                r.services.join(", ")
            )),
            (None, _) if proxy && !self.inline.is_empty() => {
                let vars: Vec<String> = self
                    .inline
                    .iter()
                    .map(|i| format!("{} ({})", i.variable, i.service))
                    .collect();
                s.push_str(&format!(
                    "DB name lives in: {} in the compose file  (fine in proxy mode)\n",
                    vars.join(", ")
                ));
            }
            (None, Some(p)) => s.push_str(&format!("DB name lives in: ✗ {p}\n")),
            (None, None) => {}
        }
        if self.migrations.dirs.is_empty() && self.migrations.command.is_none() {
            s.push_str("Migrations:       none (a switch only repoints the app)\n");
        } else {
            s.push_str(&format!(
                "Migrations:       {} in {}\n",
                self.migrations.tool,
                if self.migrations.dirs.is_empty() {
                    "?".into()
                } else {
                    self.migrations.dirs.join(", ")
                }
            ));
            s.push_str(&format!(
                "  command:        {}\n",
                self.migrations
                    .command
                    .as_deref()
                    .unwrap_or("none (sidetrack runs nothing)")
            ));
        }
        for n in &self.notes {
            s.push_str(&format!("  ! {n}\n"));
        }
        s
    }
}

#[cfg(test)]
mod shapes;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_listener_choice_covers_all_host_and_container_combinations() {
        for (linux, containers, expected) in [
            (false, false, None),
            (false, true, None),
            (true, false, None),
            (true, true, Some("0.0.0.0:54320")),
        ] {
            assert_eq!(container_listen(linux, containers), expected);
        }
    }

    fn model(json: &str) -> ComposeModel {
        ComposeModel::from_json(json).unwrap()
    }

    fn write(root: &Path, path: &str, content: &str) {
        let p = root.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }

    /// The spec's acceptance case: Postgres `db`, Alembic only inside `api`,
    /// DATABASE_URL in an env_file.
    #[test]
    fn alembic_in_container_with_env_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // Escaped for JSON: Windows paths have backslashes.
        let r = root.display().to_string().replace('\\', "\\\\");
        write(
            root,
            "api/alembic.ini",
            "[alembic]\nscript_location = %(here)s/migrations\n",
        );
        write(root, "api/migrations/versions/a1_init.py", "");
        write(
            root,
            ".env.local",
            "DATABASE_URL=postgresql://app:s@db:5432/app_dev\n",
        );

        let resolved = model(&format!(
            r#"{{"name":"shop","services":{{
            "db":{{"image":"postgres:16-alpine","environment":{{"POSTGRES_USER":"app","POSTGRES_DB":"app_dev"}}}},
            "api":{{"build":{{"context":"{r}/api"}},"volumes":[{{"type":"bind","source":"{r}/api","target":"/app"}}],
                   "depends_on":{{"db":{{}}}},"working_dir":"/app",
                   "environment":{{"DATABASE_URL":"postgresql://app:s@db:5432/app_dev","POSTGRES_USER":"app"}}}}}}}}"#
        ));
        let env_files = model(&format!(
            r#"{{"name":"shop","services":{{
            "db":{{"image":"postgres:16-alpine"}},
            "api":{{"env_file":[{{"path":"{r}/.env.local"}}],"environment":{{"POSTGRES_USER":"app"}}}}}}}}"#
        ));
        let views = ComposeViews {
            resolved,
            env_files: env_files.clone(),
            raw: env_files,
        };

        let d = detect(root, root, &views).unwrap();
        assert_eq!(d.db_service, "db");
        assert_eq!(d.active_db, "app_dev");
        assert_eq!(d.app_services, ["api"]);
        let routing = d.routing.as_ref().unwrap();
        assert_eq!(
            (routing.file.as_str(), routing.variable.as_str()),
            (".env.local", "DATABASE_URL")
        );
        assert_eq!(d.migrations.tool, "alembic");
        assert_eq!(d.migrations.dirs, ["api/migrations/versions"]);
        assert_eq!(
            d.migrations.command.as_deref(),
            Some("docker compose exec -T api alembic -c /app/alembic.ini upgrade head")
        );
        let cfg = d.to_config(Some("main".into()), false, vec![]).unwrap();
        assert_eq!(cfg.database.user, "app");
        assert_eq!(cfg.routing.restart, ["api"]);
        // Proxy mode keeps the env file, so worktrees can get their own port.
        let cfg = d.to_config(Some("main".into()), true, vec![]).unwrap();
        assert_eq!(cfg.routing.database.as_deref(), Some("app_dev"));
        assert_eq!(
            (cfg.routing.file.as_str(), cfg.routing.variable.as_str()),
            (".env.local", "DATABASE_URL")
        );
    }

    #[test]
    fn interpolated_from_project_dotenv() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, ".env", "DB_NAME=shop\n");
        write(root, "migrations/001.sql", "");
        let resolved = model(
            r#"{"name":"x","services":{
            "db":{"image":"postgis/postgis:16","environment":{"POSTGRES_DB":"shop"}},
            "web":{"environment":{"DATABASE_URL":"postgres://u@db:5432/shop"}}}}"#,
        );
        let raw = model(
            r#"{"name":"x","services":{
            "db":{"image":"postgis/postgis:16"},
            "web":{"environment":{"DATABASE_URL":"postgres://u@db:5432/${DB_NAME:-shop}"}}}}"#,
        );
        let views = ComposeViews {
            resolved,
            env_files: raw.clone(),
            raw,
        };
        let d = detect(root, root, &views).unwrap();
        let routing = d.routing.unwrap();
        assert_eq!(
            (routing.file.as_str(), routing.variable.as_str()),
            (".env", "DB_NAME")
        );
        assert_eq!(d.migrations.tool, "generic");
        assert!(d.migrations.command.is_none());
    }

    #[test]
    fn literal_in_compose_file_is_a_problem() {
        let dir = tempfile::tempdir().unwrap();
        let resolved = model(
            r#"{"name":"x","services":{
            "db":{"image":"postgres"},
            "web":{"depends_on":["db"],"environment":{"DATABASE_URL":"postgres://postgres@db/postgres"}}}}"#,
        );
        let views = ComposeViews {
            resolved: resolved.clone(),
            env_files: resolved.clone(),
            raw: resolved,
        };
        write(dir.path(), "migrations/001.sql", "");
        let mut d = detect(dir.path(), dir.path(), &views).unwrap();
        d.migrations.command = Some("./migrate.sh".into());
        assert!(d.routing.is_none());
        assert!(d
            .routing_problem
            .as_deref()
            .unwrap()
            .contains("written directly in the compose file"));
        assert!(d.to_config(None, false, vec![]).is_err());

        // Proxy mode doesn't need to change it.
        assert!(d
            .render(true)
            .contains("DATABASE_URL (web) in the compose file"));
        let cfg = d.to_config(None, true, vec![]).unwrap();
        cfg.validate().unwrap();
        assert!(cfg.routing.is_proxy());
        assert_eq!(cfg.routing.database.as_deref(), Some("postgres"));
        assert_eq!(cfg.routing.restart, ["web"]);
        assert!(cfg.routing.file.is_empty());
    }

    /// Razorbill's shape: a JDBC URL written in a list-form `environment:`.
    fn inline_jdbc_views(url: &str, extra: &str) -> ComposeViews {
        let resolved = model(
            r#"{"services":{
            "db":{"image":"postgres:17-alpine","environment":{"POSTGRES_DB":"razorbill"}},
            "app":{"depends_on":["db"],"environment":{"SPRING_DATASOURCE_URL":"jdbc:postgresql://db:5432/razorbill"}}
        }}"#,
        );
        let raw = model(&format!(
            r#"{{"services":{{
            "db":{{"image":"postgres:17-alpine","environment":["POSTGRES_DB=razorbill"]}},
            "app":{{"depends_on":["db"],"environment":["SPRING_DATASOURCE_URL={url}"]}}{extra}
        }}}}"#
        ));
        ComposeViews {
            resolved,
            env_files: raw.clone(),
            raw,
        }
    }

    #[test]
    fn inline_url_suggests_the_one_line_edit_and_it_then_routes() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "migrations/001.sql", "");
        let views = inline_jdbc_views("jdbc:postgresql://db:5432/razorbill", "");
        let problem = detect(dir.path(), dir.path(), &views)
            .unwrap()
            .routing_problem
            .unwrap();
        // Only the value, so it fits both `KEY=value` and `KEY: value` compose files.
        assert!(
            problem.contains("`jdbc:postgresql://db:5432/${DB_NAME:-razorbill}`"),
            "{problem}"
        );
        assert!(!problem.contains("SPRING_DATASOURCE_URL="), "{problem}");
        assert!(problem.contains("`DB_NAME=razorbill` in .env"), "{problem}");

        // After the user applies it, env mode routes through DB_NAME in .env.
        write(dir.path(), ".env", "DB_NAME=razorbill\n");
        let views = inline_jdbc_views("jdbc:postgresql://db:5432/${DB_NAME:-razorbill}", "");
        let mut d = detect(dir.path(), dir.path(), &views).unwrap();
        d.migrations.command = Some("./migrate.sh".into());
        let routing = d.routing.as_ref().unwrap();
        assert_eq!(
            (routing.file.as_str(), routing.variable.as_str()),
            (".env", "DB_NAME")
        );
        assert_eq!(routing.services, ["app"]);
        d.to_config(None, false, vec![])
            .unwrap()
            .validate()
            .unwrap();
    }

    /// Razorbill again, with the same URL also in a .env no service reads: the
    /// app reads the inline value, so rewriting .env would leave it behind.
    #[test]
    fn inline_url_wins_over_an_env_file_no_service_reads() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "migrations/001.sql", "");
        write(
            dir.path(),
            ".env",
            "SPRING_DATASOURCE_URL=jdbc:postgresql://db:5432/razorbill\n",
        );
        let views = inline_jdbc_views("jdbc:postgresql://db:5432/razorbill", "");
        let d = detect(dir.path(), dir.path(), &views).unwrap();
        assert!(d.routing.is_none(), "{:?}", d.routing);
        let problem = d.routing_problem.unwrap();
        assert!(problem.contains("${DB_NAME:-razorbill}"), "{problem}");
        // Still listed, so the user can pick it on purpose.
        assert!(d
            .candidates
            .routing
            .iter()
            .any(|c| c.file == ".env" && c.variable == "SPRING_DATASOURCE_URL"));
    }

    #[test]
    fn inline_url_suggestion_avoids_a_db_name_already_in_use() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "migrations/001.sql", "");
        write(
            dir.path(),
            ".env",
            "DB_NAME=analytics\nSIDETRACK_DB_NAME=reports\n",
        );
        let views = inline_jdbc_views("jdbc:postgresql://db:5432/razorbill", "");
        let problem = detect(dir.path(), dir.path(), &views)
            .unwrap()
            .routing_problem
            .unwrap();
        assert!(
            problem.contains("${SIDETRACK_DB_NAME_2:-razorbill}`"),
            "{problem}"
        );
        assert!(
            problem.contains("`SIDETRACK_DB_NAME_2=razorbill`"),
            "{problem}"
        );
    }

    #[test]
    fn inline_url_suggestion_avoids_a_name_another_service_reads() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "migrations/001.sql", "");
        // No .env entries, but setting either name would still move another connection:
        // DB_NAME in an environment value, SIDETRACK_DB_NAME in a command.
        let views = inline_jdbc_views(
            "jdbc:postgresql://db:5432/razorbill",
            r#","worker":{"environment":["REPORTS_DB=${DB_NAME:-analytics}"]},
            "backup":{"command":["pg_dump","${SIDETRACK_DB_NAME:-analytics}"]}"#,
        );
        let problem = detect(dir.path(), dir.path(), &views)
            .unwrap()
            .routing_problem
            .unwrap();
        assert!(
            problem.contains("`SIDETRACK_DB_NAME_2=razorbill`"),
            "{problem}"
        );
    }

    #[test]
    fn inline_url_suggestion_avoids_an_exported_name() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "migrations/001.sql", "");
        write(
            dir.path(),
            ".env",
            "DB_NAME=a\nSIDETRACK_DB_NAME=b\nSIDETRACK_DB_NAME_2=c\n",
        );
        // An export overrides .env, even with the same value. No other test uses _3.
        std::env::set_var("SIDETRACK_DB_NAME_3", "razorbill");
        let views = inline_jdbc_views("jdbc:postgresql://db:5432/razorbill", "");
        let problem = detect(dir.path(), dir.path(), &views)
            .unwrap()
            .routing_problem
            .unwrap();
        std::env::remove_var("SIDETRACK_DB_NAME_3");
        assert!(
            problem.contains("`SIDETRACK_DB_NAME_4=razorbill`"),
            "{problem}"
        );
    }

    #[test]
    fn references_match_whole_variable_names() {
        assert!(references("${DB_NAME}", "DB_NAME"));
        assert!(references("postgres://db/${DB_NAME:-x}", "DB_NAME"));
        assert!(references("$DB_NAME", "DB_NAME"));
        assert!(!references("${DB_NAME_2}", "DB_NAME"));
        assert!(!references("${SIDETRACK_DB_NAME}", "DB_NAME"));
        assert!(!references("$DB_NAMES", "DB_NAME"));
    }

    #[test]
    fn jdbc_list_environment_supports_proxy_with_selected_compose_files() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "migrations/001.sql", "");
        let resolved = model(
            r#"{"services":{
            "db":{"image":"postgres:16","environment":{"POSTGRES_DB":"shop"}},
            "web":{"depends_on":["db"],"environment":{"SPRING_DATASOURCE_URL":"jdbc:postgresql://db:5432/shop?options=a=b"}}
        }}"#,
        );
        let raw = model(
            r#"{"services":{
            "db":{"image":"postgres:16","environment":["POSTGRES_DB=shop"]},
            "web":{"depends_on":["db"],"environment":["SPRING_DATASOURCE_URL=jdbc:postgresql://db:5432/shop?options=a=b"]}
        }}"#,
        );
        let views = ComposeViews {
            resolved,
            env_files: raw.clone(),
            raw,
        };
        let mut d = detect(dir.path(), dir.path(), &views).unwrap();
        d.migrations.command = Some("docker compose exec -T web ./migrate.sh".into());
        let files = vec!["compose dev.yml".into(), "team's override.yml".into()];
        assert!(d.to_config(None, false, files.clone()).is_err());
        let cfg = d.to_config(None, true, files.clone()).unwrap();
        cfg.validate().unwrap();
        assert_eq!(cfg.compose.files, files);
        assert_eq!(cfg.routing.database.as_deref(), Some("shop"));
        assert_eq!(
            cfg.routing.listen.as_deref(),
            if cfg!(target_os = "linux") {
                Some("0.0.0.0:54320")
            } else {
                None
            }
        );
        assert_eq!(cfg.routing.restart, ["web"]);
        assert_eq!(cfg.migrations.command, "docker compose -f 'compose dev.yml' -f 'team'\\''s override.yml' exec -T web ./migrate.sh");
    }

    #[test]
    fn selecting_compose_files_preserves_non_compose_migration_commands() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "migrations/001.sql", "");
        let m = model(
            r#"{"services":{"db":{"image":"postgres"},"api":{"depends_on":["db"],"environment":{"DATABASE_URL":"postgresql://db/postgres"}}}}"#,
        );
        let mut d = detect(
            dir.path(),
            dir.path(),
            &ComposeViews {
                resolved: m.clone(),
                env_files: m.clone(),
                raw: m,
            },
        )
        .unwrap();
        for command in [
            "./migrate.sh",
            "docker run --rm migrator",
            "docker-compose exec api migrate",
            "sh -c 'docker compose exec api migrate'",
        ] {
            d.migrations.command = Some(command.into());
            let cfg = d.to_config(None, true, vec!["dev.yml".into()]).unwrap();
            assert_eq!(cfg.migrations.command, command);
            assert_eq!(cfg.compose.files, ["dev.yml"]);
        }
    }

    #[test]
    fn django_multi_app_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "manage.py", "");
        write(root, "shop/migrations/0001_initial.py", "");
        write(root, "users/migrations/0001_initial.py", "");
        write(root, "users/migrations/__init__.py", "");
        let resolved = model(r#"{"name":"x","services":{"db":{"image":"postgres:15"}}}"#);
        let mut notes = vec![];
        let m = detect_migrations(root, &resolved, "db", &[], &mut notes).unwrap();
        assert_eq!(m.tool, "django");
        assert_eq!(m.dirs, ["shop/migrations", "users/migrations"]);
        assert_eq!(m.command.as_deref(), Some("python manage.py migrate"));
        assert!(!notes.is_empty(), "notes that it runs on the host");
    }

    #[test]
    fn picks_the_configured_postgres_among_several() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "migrations/001.sql", "");
        // "api" also uses the postgres image (for psql), and sorts first by name.
        let resolved = model(
            r#"{"name":"x","services":{
            "api":{"image":"postgres:16-alpine","depends_on":["db"],
                   "environment":{"DATABASE_URL":"postgres://app@db:5432/app_dev"}},
            "db":{"image":"postgres:16-alpine","environment":{"POSTGRES_USER":"app","POSTGRES_DB":"app_dev"}}}}"#,
        );
        let views = ComposeViews {
            resolved: resolved.clone(),
            env_files: resolved.clone(),
            raw: resolved,
        };
        let d = detect(dir.path(), dir.path(), &views).unwrap();
        assert_eq!(d.db_service, "db");
        assert!(
            d.notes.iter().any(|n| n.contains("using db")),
            "{:?}",
            d.notes
        );
    }

    #[test]
    fn image_matching() {
        assert!(is_postgres_image("postgres:16-alpine"));
        assert!(is_postgres_image("registry.local:5000/postgres"));
        assert!(is_postgres_image("timescale/timescaledb-ha:pg16"));
        assert!(!is_postgres_image("mysql:8"));
        assert_eq!(
            variable_reference("${DB_NAME:-x}").as_deref(),
            Some("DB_NAME")
        );
        assert_eq!(
            variable_reference("postgres://u@db/$DB").as_deref(),
            Some("DB")
        );
        assert_eq!(variable_reference("postgres://u@db/app"), None);
    }
}
