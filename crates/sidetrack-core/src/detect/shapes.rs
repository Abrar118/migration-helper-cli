//! Project shapes detection must handle, one test each: the compose config as
//! `docker compose config` prints it, the repo files detection reads, and what
//! it should find. A shape that can't be fully set up must still report
//! everything it did find, and say which setting is missing.

use std::path::Path;

use super::*;

struct Shape {
    dir: tempfile::TempDir,
}

impl Shape {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    /// The root, escaped for use inside JSON (Windows paths have backslashes).
    fn r(&self) -> String {
        self.root().display().to_string().replace('\\', "\\\\")
    }

    fn file(&self, path: &str, content: &str) -> &Self {
        let p = self.root().join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
        self
    }

    /// One model for all three views: nothing is interpolated in these shapes
    /// unless `raw` is given.
    fn views(&self, resolved: &str, env_files: Option<&str>) -> ComposeViews {
        let model = |json: &str| ComposeModel::from_json(json).unwrap();
        let resolved = model(resolved);
        let env_files = env_files.map(model).unwrap_or_else(|| resolved.clone());
        ComposeViews {
            raw: env_files.clone(),
            env_files,
            resolved,
        }
    }

    fn detect(&self, views: &ComposeViews) -> Detection {
        detect(self.root(), self.root(), views).unwrap()
    }

    fn detect_with(&self, views: &ComposeViews, facts: &Facts) -> Detection {
        detect_with(self.root(), self.root(), views, facts).unwrap()
    }
}

fn choices(pairs: &[(&str, &str)]) -> Facts<'static> {
    let mut choices = Choices::default();
    for (key, value) in pairs {
        choices.set(key, value).unwrap();
    }
    Facts {
        choices,
        tracked: None,
    }
}

fn routing(d: &Detection) -> (&str, &str) {
    let r = d.routing.as_ref().expect("a routing variable");
    (r.file.as_str(), r.variable.as_str())
}

fn keys(d: &Detection, proxy: bool) -> Vec<String> {
    d.unresolved(proxy).into_iter().map(|u| u.key).collect()
}

const DB_ONLY: &str = r#"{"name":"shop","services":{
    "db":{"image":"postgres:16","environment":{"POSTGRES_USER":"app","POSTGRES_DB":"app_dev"}}}}"#;

/// The app runs on this machine; only the database is in Compose.
#[test]
fn app_on_the_host_reads_dotenv() {
    let s = Shape::new();
    s.file(
        ".env",
        "DATABASE_URL=postgres://app:hunter2@localhost:5432/app_dev\n",
    )
    .file("migrations/001.sql", "");
    let d = s.detect(&s.views(DB_ONLY, None));
    assert_eq!(d.db_service, "db");
    assert!(d.app_services.is_empty());
    assert_eq!(routing(&d), (".env", "DATABASE_URL"));
    assert!(d.routing.as_ref().unwrap().services.is_empty());
    assert!(
        d.notes.iter().any(|n| n.contains("restart your app")),
        "{:?}",
        d.notes
    );
    // Nothing from the URL but the database name leaves detection.
    let json = serde_json::to_string(&d).unwrap();
    assert!(!json.contains("hunter2"), "{json}");
    assert!(keys(&d, false).is_empty());
}

/// Compose and an env file are enough: migrations are optional.
#[test]
fn a_project_without_migrations_can_be_set_up() {
    let s = Shape::new();
    s.file(
        ".env",
        "DATABASE_URL=postgres://app@localhost:5432/app_dev\n",
    );
    let d = s.detect(&s.views(DB_ONLY, None));
    assert!(keys(&d, false).is_empty());
    assert!(
        d.notes.iter().any(|n| n.contains("no migrations found")),
        "{:?}",
        d.notes
    );
    assert!(d.render(false).contains("Migrations:       none"));
    let cfg = d.to_config(Some("main".into()), false, vec![]).unwrap();
    assert!(cfg.migrations.dirs.is_empty());
    assert!(cfg.migrations.command.is_empty());
    assert_eq!(cfg.migrations.tool, "none");
    cfg.validate().unwrap();
    // The file it writes says nothing about what it doesn't have, and reads back the same.
    let toml = cfg.to_toml().unwrap();
    assert!(
        !toml.contains("dirs") && !toml.contains("command"),
        "{toml}"
    );
    let body = toml.split_once("\n\n").unwrap().1;
    assert_eq!(toml::from_str::<Config>(body).unwrap(), cfg);
}

#[test]
fn app_on_the_host_in_proxy_mode_keeps_the_env_file() {
    let s = Shape::new();
    s.file(
        ".env",
        "DATABASE_URL=postgres://app@localhost:5432/app_dev\n",
    )
    .file("migrations/001.sql", "");
    let facts = choices(&[("migrations.command", "./migrate.sh")]);
    let d = s.detect_with(&s.views(DB_ONLY, None), &facts);
    let cfg = d.to_config(None, true, vec![]).unwrap();
    assert!(cfg.routing.is_proxy());
    assert_eq!(cfg.routing.database.as_deref(), Some("app_dev"));
    assert_eq!(cfg.routing.file, ".env");
    assert!(cfg.routing.restart.is_empty());
}

#[test]
fn pgvector_image_is_a_postgres_server() {
    let s = Shape::new();
    let d = s.detect(&s.views(
        r#"{"services":{"vectors":{"image":"pgvector/pgvector:pg16"}}}"#,
        None,
    ));
    assert_eq!(d.db_service, "vectors");
    assert!(d.db_problem.is_none());
}

#[test]
fn custom_image_built_from_postgres() {
    let s = Shape::new();
    s.file(
        "db/Dockerfile",
        "FROM alpine AS tools\nFROM --platform=linux/amd64 postgres:16\nCOPY init.sql /docker-entrypoint-initdb.d/\n",
    );
    let r = s.r();
    let d = s.detect(&s.views(
        &format!(
            r#"{{"services":{{
            "store":{{"build":{{"context":"{r}/db"}},"environment":{{"POSTGRES_DB":"shop"}}}},
            "api":{{"build":{{"context":"{r}/api"}},"depends_on":["store"]}}}}}}"#
        ),
        None,
    ));
    assert_eq!(d.db_service, "store");
    assert!(
        d.candidates.db_services[0]
            .evidence
            .contains("FROM postgres:16"),
        "{:?}",
        d.candidates.db_services
    );
    assert_eq!(d.app_services, ["api"]);
}

#[test]
fn unnamed_image_with_a_pg_isready_healthcheck() {
    let s = Shape::new();
    let d = s.detect(&s.views(
        r#"{"services":{
        "web":{"image":"corp/web","ports":[{"target":8000,"published":"8000"}]},
        "data":{"image":"corp/base-db:3","healthcheck":{"test":["CMD","pg_isready","-U","app"]},
                "ports":[{"target":5432,"published":"5432"}]}}}"#,
        None,
    ));
    assert_eq!(d.db_service, "data");
    assert_eq!(d.candidates.db_services.len(), 1);
}

#[test]
fn no_database_service_still_reports_the_rest() {
    let s = Shape::new();
    s.file(".env", "DATABASE_URL=postgres://u@localhost/shop\n")
        .file("alembic.ini", "[alembic]\nscript_location = alembic\n")
        .file("alembic/versions/a1.py", "");
    let d = s.detect(&s.views(r#"{"services":{"web":{"image":"corp/web"}}}"#, None));
    assert_eq!(d.db_service, "");
    assert_eq!(keys(&d, false), ["database.service"]);
    assert_eq!(d.candidates.services, ["web"]);
    // The env file and the migrations were still found.
    assert_eq!(routing(&d), (".env", "DATABASE_URL"));
    assert_eq!(d.active_db, "shop");
    assert_eq!(d.migrations.tool, "alembic");
    assert!(d.to_config(None, false, vec![]).is_err());
    assert!(d.render(false).contains("no Postgres service found"));
}

#[test]
fn the_user_picks_the_database_service() {
    let s = Shape::new();
    let views = s.views(
        r#"{"services":{"web":{"image":"corp/web"},"data":{"image":"corp/base-db"}}}"#,
        None,
    );
    let d = s.detect_with(&views, &choices(&[("database.service", "data")]));
    assert_eq!(d.db_service, "data");
    assert!(d.db_problem.is_none());
    let d = s.detect_with(&views, &choices(&[("database.service", "nope")]));
    assert!(d.db_problem.as_deref().unwrap().contains("isn't a service"));
    assert!(keys(&d, false).contains(&"database.service".to_string()));
}

/// The server creates `postgres`; an init script made the database the app uses.
#[test]
fn app_database_differs_from_postgres_db() {
    let s = Shape::new();
    let r = s.r();
    s.file(
        ".env.local",
        "DATABASE_URL=postgresql://app:s@db:5432/shop_dev\n",
    );
    let resolved = r#"{"services":{
        "db":{"image":"postgres:16","environment":{"POSTGRES_DB":"postgres"}},
        "api":{"depends_on":["db"],"environment":{"DATABASE_URL":"postgresql://app:s@db:5432/shop_dev"}}}}"#;
    let env_files = format!(
        r#"{{"services":{{"db":{{"image":"postgres:16"}},
        "api":{{"env_file":[{{"path":"{r}/.env.local"}}]}}}}}}"#
    );
    let d = s.detect(&s.views(resolved, Some(&env_files)));
    assert_eq!(d.active_db, "shop_dev");
    assert_eq!(routing(&d), (".env.local", "DATABASE_URL"));
    assert!(
        d.notes
            .iter()
            .any(|n| n.contains("creates postgres") && n.contains("shop_dev")),
        "{:?}",
        d.notes
    );
    let names: Vec<&str> = d
        .candidates
        .app_databases
        .iter()
        .map(|c| c.value.as_str())
        .collect();
    assert_eq!(names, ["postgres", "shop_dev"]);
}

#[test]
fn several_app_databases_are_left_to_the_user() {
    let s = Shape::new();
    s.file(
        ".env",
        "DATABASE_URL=postgres://u@localhost/shop\nANALYTICS_DATABASE_URL=postgres://u@localhost/stats\n",
    );
    let views = s.views(
        r#"{"services":{"db":{"image":"postgres:16","environment":{"POSTGRES_DB":"postgres"}}}}"#,
        None,
    );
    let d = s.detect(&views);
    assert!(d.routing.is_none());
    assert_eq!(d.candidates.routing.len(), 2);
    assert!(
        d.notes.iter().any(|n| n.contains("shop, stats")),
        "{:?}",
        d.notes
    );
    // Picking the variable settles both the routing and the database.
    let d = s.detect_with(&views, &choices(&[("routing.variable", "DATABASE_URL")]));
    assert_eq!(routing(&d), (".env", "DATABASE_URL"));
    assert_eq!(d.active_db, "shop");
}

#[test]
fn key_filters_match_whole_words() {
    for (key, value, expected) in [
        ("REPORTING_DATABASE_URL", "postgres://u@db/app", Some("app")),
        ("SUPPORT_DB_URL", "postgresql://db/app", Some("app")),
        ("PASSPORT_DB", "app", Some("app")),
        ("DBNAME", "shop", Some("shop")),
        ("DB_DATABASE", "shop", Some("shop")),
        (
            "SPRING_DATASOURCE_URL",
            "jdbc:postgresql://db:5432/shop?ssl=false",
            Some("shop"),
        ),
        (
            "DATABASE_URL",
            "postgresql+asyncpg://u:p@db/shop",
            Some("shop"),
        ),
        // Not a database name.
        ("DB_HOST", "app", None),
        ("DB_PORT", "5432", None),
        ("POSTGRES_USER", "app", None),
        ("DB_CONNECTION", "pgsql", None),
        ("DB_SSLMODE", "disable", None),
        ("REDIS_URL", "redis://cache:6379/0", None),
        ("REDIS_DB", "0", None),
        ("API_URL", "https://example.com/v1", None),
        ("DSN", "host=db dbname=shop", None),
    ] {
        assert_eq!(
            holder(key, value, "app").map(|(_, db)| db).as_deref(),
            expected,
            "{key}={value}"
        );
    }
    // The server's own database is accepted under the older, looser key rule.
    assert!(holder("DATABASE_SCHEMA", "app", "app").is_some());
    assert!(holder("DATABASE_SCHEMA", "other", "app").is_none());
}

/// A JDBC URL has no `user@`, and the service has no `depends_on`.
#[test]
fn jdbc_host_marks_an_app_service() {
    let s = Shape::new();
    let r = s.r();
    s.file(
        "app.env",
        "SPRING_DATASOURCE_URL=jdbc:postgresql://db:5432/shop\n",
    );
    let resolved = r#"{"services":{
        "db":{"image":"postgres:16","environment":{"POSTGRES_DB":"shop"}},
        "app":{"environment":{"SPRING_DATASOURCE_URL":"jdbc:postgresql://db:5432/shop"}},
        "docs":{"environment":{"SITE_URL":"http://localhost:8080/db"}}}}"#;
    let env_files = format!(
        r#"{{"services":{{"db":{{"image":"postgres:16"}},"docs":{{}},
        "app":{{"env_file":[{{"path":"{r}/app.env"}}]}}}}}}"#
    );
    let d = s.detect(&s.views(resolved, Some(&env_files)));
    assert_eq!(d.app_services, ["app"]);
    assert_eq!(routing(&d), ("app.env", "SPRING_DATASOURCE_URL"));
    assert_eq!(d.routing.as_ref().unwrap().services, ["app"]);
}

#[test]
fn a_tracked_env_file_is_never_chosen() {
    let s = Shape::new();
    s.file(
        "config/dev.env",
        "DATABASE_URL=postgres://u@localhost/app_dev\n",
    );
    let r = s.r();
    let env_files = format!(
        r#"{{"services":{{"db":{{"image":"postgres:16"}},
        "api":{{"env_file":[{{"path":"{r}/config/dev.env"}}]}}}}}}"#
    );
    let resolved = r#"{"services":{
        "db":{"image":"postgres:16","environment":{"POSTGRES_DB":"app_dev"}},
        "api":{"depends_on":["db"],"environment":{"DATABASE_URL":"postgres://u@localhost/app_dev"}}}}"#;
    let views = s.views(resolved, Some(&env_files));
    let tracked = |file: &str| file == "config/dev.env";
    let facts = Facts {
        choices: Choices::default(),
        tracked: Some(&tracked),
    };
    let d = s.detect_with(&views, &facts);
    assert!(d.routing.is_none());
    assert!(d.candidates.routing[0].tracked);
    let problem = d.routing_problem.as_deref().unwrap();
    assert!(problem.contains("tracked by git"), "{problem}");
    assert!(problem.contains("proxy routing"), "{problem}");
    // Picking it by hand is refused for the same reason.
    let facts = Facts {
        choices: choices(&[
            ("routing.file", "config/dev.env"),
            ("routing.variable", "DATABASE_URL"),
        ])
        .choices,
        tracked: Some(&tracked),
    };
    let d = s.detect_with(&views, &facts);
    assert!(d.routing.is_none());
    assert!(d.routing_problem.unwrap().contains("tracked by git"));
    // An untracked file with the same variable wins when there is one.
    s.file(".env", "DATABASE_URL=postgres://u@localhost/app_dev\n");
    let facts = Facts {
        choices: Choices::default(),
        tracked: Some(&tracked),
    };
    assert_eq!(
        routing(&s.detect_with(&views, &facts)),
        (".env", "DATABASE_URL")
    );
}

#[test]
fn fresh_clone_with_only_an_example_env_file() {
    let s = Shape::new();
    s.file(
        ".env.example",
        "DATABASE_URL=postgres://app:app@localhost:5432/app_dev\n",
    );
    let d = s.detect(&s.views(DB_ONLY, None));
    assert!(d.routing.is_none());
    let problem = d.routing_problem.as_deref().unwrap();
    assert!(
        problem.contains("copy .env.example to .env") && problem.contains("DATABASE_URL"),
        "{problem}"
    );
    // Once it's copied, it routes.
    s.file(
        ".env",
        "DATABASE_URL=postgres://app:app@localhost:5432/app_dev\n",
    );
    assert_eq!(
        routing(&s.detect(&s.views(DB_ONLY, None))),
        (".env", "DATABASE_URL")
    );
}

#[test]
fn the_user_picks_the_routing_variable() {
    let s = Shape::new();
    s.file(
        "settings/local.vars",
        "export APP_STORE='postgres://u:p@localhost:5432/app_dev?sslmode=disable'\nNAME=x\n",
    );
    let views = s.views(DB_ONLY, None);
    assert!(
        s.detect(&views).routing.is_none(),
        "not a file detection reads"
    );
    let d = s.detect_with(
        &views,
        &choices(&[
            ("routing.file", "settings/local.vars"),
            ("routing.variable", "APP_STORE"),
            ("routing.restart", "worker, api"),
        ]),
    );
    assert_eq!(routing(&d), ("settings/local.vars", "APP_STORE"));
    assert_eq!(d.routing.as_ref().unwrap().services, ["worker", "api"]);
    assert_eq!(d.active_db, "app_dev");

    for (file, variable, expected) in [
        ("settings/local.vars", "MISSING", "MISSING is not defined"),
        ("settings/nope.vars", "APP_STORE", "can't be read"),
        ("../outside.env", "APP_STORE", "outside the repository"),
    ] {
        let d = s.detect_with(
            &views,
            &choices(&[("routing.file", file), ("routing.variable", variable)]),
        );
        assert!(d.routing.is_none());
        let problem = d.routing_problem.clone().unwrap();
        assert!(problem.contains(expected), "{problem}");
        assert!(keys(&d, false).contains(&"routing.variable".to_string()));
    }
}

#[test]
fn the_user_sets_the_migrations() {
    let s = Shape::new();
    s.file(".env", "DATABASE_URL=postgres://u@localhost/app_dev\n")
        .file("database/migrations/2024_01_01_create_users.php", "");
    let views = s.views(DB_ONLY, None);
    // A bare folder is found, but not the tool that runs it: that's allowed,
    // and sidetrack then runs nothing.
    let d = s.detect(&views);
    assert_eq!(d.migrations.dirs, ["database/migrations"]);
    assert!(d.migrations.command.is_none());
    assert!(keys(&d, false).is_empty());
    assert!(
        d.notes.iter().any(|n| n.contains("set migrations.command")),
        "{:?}",
        d.notes
    );
    let d = s.detect_with(
        &views,
        &choices(&[("migrations.command", "php artisan migrate --force")]),
    );
    assert!(keys(&d, false).is_empty());
    let cfg = d.to_config(Some("main".into()), false, vec![]).unwrap();
    assert_eq!(cfg.migrations.command, "php artisan migrate --force");
    assert_eq!(cfg.migrations.dirs, ["database/migrations"]);
    assert_eq!(
        (cfg.routing.file.as_str(), cfg.routing.variable.as_str()),
        (".env", "DATABASE_URL")
    );
    // A folder that isn't there is used as asked, with a note.
    let d = s.detect_with(&views, &choices(&[("migrations.dirs", "sql/up")]));
    assert_eq!(d.migrations.dirs, ["sql/up"]);
    assert!(d.notes.iter().any(|n| n.contains("sql/up isn't a folder")));
}

#[test]
fn every_migration_tool_in_a_monorepo_is_listed() {
    let s = Shape::new();
    s.file("api/alembic.ini", "[alembic]\nscript_location = alembic\n")
        .file("api/alembic/versions/a1.py", "")
        .file("web/prisma/schema.prisma", "")
        .file("web/prisma/migrations/1_init/migration.sql", "");
    let d = s.detect(&s.views(DB_ONLY, None));
    let tools: Vec<&str> = d
        .candidates
        .migrations
        .iter()
        .map(|m| m.tool.as_str())
        .collect();
    assert_eq!(tools, ["alembic", "prisma"]);
    assert_eq!(d.migrations.tool, "alembic");
    assert!(
        d.notes.iter().any(|n| n.contains("2 sets of migrations")),
        "{:?}",
        d.notes
    );
}

#[test]
fn choices_are_set_by_their_config_keys() {
    let mut c = Choices::default();
    assert!(c.is_empty());
    c.set("routing.restart", "").unwrap();
    assert_eq!(c.restart, Some(vec![]));
    c.set("migrations.dirs", "a/b, c").unwrap();
    assert_eq!(
        c.migrations_dirs,
        Some(vec!["a/b".to_string(), "c".to_string()])
    );
    let error = c.set("database.engine", "mysql").unwrap_err().to_string();
    assert!(error.contains("database.service"), "{error}");
    // Round-trips through JSON, which is how the desktop app sends them back.
    let json = serde_json::to_string(&c).unwrap();
    assert_eq!(serde_json::from_str::<Choices>(&json).unwrap(), c);
    assert_eq!(
        serde_json::from_str::<Choices>("{}").unwrap(),
        Choices::default()
    );
}

/// `db` and `api` share one env file (a common setup). Only the app is
/// recreated on a switch: recreating the database would restart Postgres.
#[test]
fn a_shared_env_file_never_restarts_the_database() {
    let s = Shape::new();
    let r = s.r();
    s.file(
        ".env",
        "POSTGRES_USER=app\nPOSTGRES_DB=app_dev\nDATABASE_URL=postgres://app:pw@db:5432/app_dev\n",
    );
    let resolved = r#"{"services":{
        "db":{"image":"postgres:16","environment":{"POSTGRES_USER":"app","POSTGRES_DB":"app_dev",
              "DATABASE_URL":"postgres://app:pw@db:5432/app_dev"}},
        "cache":{"image":"redis:7","environment":{"POSTGRES_DB":"app_dev",
              "DATABASE_URL":"postgres://app:pw@db:5432/app_dev"}},
        "api":{"depends_on":["db"],"environment":{"POSTGRES_USER":"app","POSTGRES_DB":"app_dev",
              "DATABASE_URL":"postgres://app:pw@db:5432/app_dev"}}}}"#;
    let env_files = format!(
        r#"{{"services":{{
        "db":{{"image":"postgres:16","env_file":[{{"path":"{r}/.env"}}]}},
        "cache":{{"image":"redis:7","env_file":[{{"path":"{r}/.env"}}]}},
        "api":{{"env_file":[{{"path":"{r}/.env"}}]}}}}}}"#
    );
    let d = s.detect(&s.views(resolved, Some(&env_files)));
    assert_eq!(d.db_service, "db");
    assert_eq!(routing(&d), (".env", "DATABASE_URL"));
    for c in &d.candidates.routing {
        assert!(!c.services.contains(&"db".to_string()), "{c:?}");
    }
    // `cache` mentions the database host, so it counts as an app service, as before.
    assert_eq!(d.routing.as_ref().unwrap().services, ["api", "cache"]);
}

/// A URL at some other host isn't the database sidetrack branches.
#[test]
fn a_url_at_another_host_is_listed_but_not_chosen() {
    let s = Shape::new();
    s.file(
        ".env",
        "DATABASE_URL=postgres://app:pw@staging.example.com:5432/app_dev\n",
    );
    let views = s.views(DB_ONLY, None);
    let d = s.detect(&views);
    assert!(d.routing.is_none());
    assert!(d.candidates.routing[0].evidence.contains("another host"));
    let problem = d.routing_problem.as_deref().unwrap();
    assert!(problem.contains("points at another host"), "{problem}");
    assert!(!serde_json::to_string(&d)
        .unwrap()
        .contains("staging.example.com"));
    // The user may still pick it.
    let d = s.detect_with(
        &views,
        &choices(&[
            ("routing.file", ".env"),
            ("routing.variable", "DATABASE_URL"),
        ]),
    );
    assert_eq!(routing(&d), (".env", "DATABASE_URL"));
    // A host that is another compose service (a pooler) or this machine is fine.
    s.file(
        ".env",
        "DATABASE_URL=postgres://app:pw@host.docker.internal:6432/app_dev\n",
    );
    assert_eq!(routing(&s.detect(&views)), (".env", "DATABASE_URL"));
}

/// The app reaches the database by its `container_name`, which is ours, not another host.
#[test]
fn container_name_host_is_not_elsewhere() {
    let s = Shape::new();
    s.file(
        ".env",
        "DATABASE_URL=postgres://app:pw@shop-pg:5432/app_dev\n",
    );
    let resolved = r#"{"name":"shop","services":{
        "db":{"image":"postgres:16","container_name":"shop-pg","environment":{"POSTGRES_USER":"app","POSTGRES_DB":"app_dev"}},
        "web":{"image":"web","depends_on":{"db":{"condition":"service_started"}},
            "env_file":[{"path":".env"}],
            "environment":{"DATABASE_URL":"postgres://app:pw@shop-pg:5432/app_dev"}}}}"#;
    let env_files = r#"{"name":"shop","services":{
        "db":{"image":"postgres:16","container_name":"shop-pg","environment":{"POSTGRES_USER":"app","POSTGRES_DB":"app_dev"}},
        "web":{"image":"web","depends_on":{"db":{"condition":"service_started"}},
            "env_file":[{"path":".env"}]}}}"#;
    let d = s.detect(&s.views(resolved, Some(env_files)));
    assert_eq!(routing(&d), (".env", "DATABASE_URL"));
    assert!(keys(&d, false).is_empty(), "{:?}", keys(&d, false));
}
