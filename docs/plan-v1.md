# Implementation plan: sidetrack v1 (CLI, Postgres)

Spec: [`spec-v1.md`](./spec-v1.md). This doc covers **how** v1 gets built, in order.

## Workspace layout

```text
Cargo.toml                    # workspace
crates/sidetrack-core/        # library: all logic, no terminal I/O
  src/naming.rs               # git branch → DB name (P0.1)
  src/config.rs               # sidetrack.toml model + load/save
  src/registry.rs             # SQLite registry (P0.2)
  src/git.rs                  # wrapper over the git CLI
  src/compose.rs              # wrapper over `docker compose` + config JSON model
  src/detect.rs               # `init` detection (P0.3)
  src/envfile.rs              # read/rewrite one variable in a .env file (P0.7)
  src/migrations.rs           # migration file sets from git + base selection (P0.6)
  src/engine/postgres.rs      # Postgres operations through psql (P0.4, P0.5)
  src/plan.rs                 # Plan + Step types (serde) and rendering helpers
  src/planner.rs              # builds plans for switch/create/snapshot/reset/delete/gc
  src/apply.rs                # runs a plan, undoes completed steps on failure
  src/workspace.rs            # loads config + registry + engine for one repo
crates/sidetrack/             # binary `sidetrack`: clap, prompts, printing
  src/main.rs
  src/hook.rs                 # post-checkout hook install/uninstall/run (P0.10)
  src/ui.rs                   # prompts, approval, output
tests/e2e/                    # docker-compose fixture + script for the §1 scenario
```

## Milestones

| # | Milestone | Done when |
|---|---|---|
| 1 | Workspace, naming, config, envfile | Unit tests for every naming example in the spec, `.env` rewrite keeps comments/quotes |
| 2 | Git + compose wrappers, Postgres engine | Engine test against a real Postgres container: list, clone, freeze, rename, drop |
| 3 | Registry | Schema created with `user_version` migrations, CRUD tests on a temp file |
| 4 | Migration file sets + base selection | Tests on temp git repos covering the "dev moved on after fork" case |
| 5 | Plan, planner, applier | Planner tests (pure inputs) + applier undo test |
| 6 | Detection + `init` | Fixture compose projects (Alembic in container, Django-style, env var in compose file) |
| 7 | CLI commands + git hook | `--dry-run`, `--json`, `--yes`, prompt `[Y/n/a]`, hook always exits 0 |
| 8 | End-to-end | Script reproduces the spec §1 scenario in Docker and passes |

## Decisions made while planning

These refine the spec; each is noted in code where it applies.

1. **Stop the app before copying the active DB.** Postgres refuses `CREATE DATABASE … TEMPLATE x` while anything is connected to `x`. Killing connections alone races with app reconnects, so when the source is the active DB, the plan stops the app services first (`docker compose stop`) and starts them again with the new `.env` (`up -d --no-deps --force-recreate`). The clone still terminates leftover connections and retries up to 3 times.
2. **The active DB is read from the `.env` file**, not from the registry. The file is what the app actually uses, so it's the truth. The registry just maps names to branches.
3. **Base selection ranks by migration file set.** A candidate (live DB branch or snapshot) is compatible when its file set is a subset of the target's. Among compatible candidates, the one with the most files wins (fewest migrations to run forward). Ties go to the most recently used. For live DB branches, the set is `recorded ∪ files at the tip of its git branch`. Over-counting is safe because it only makes a candidate less likely to be picked.
4. **A failed migration is not rolled back.** If the switch itself fails (clone, `.env` rewrite, restart), completed steps are undone. If the user's migration fails afterwards, the new DB branch stays selected so it can be debugged, and the error says so. That's a failure in the user's code, not in the switch.
5. **Reset never drops before the replacement exists.** Order: clone source → `<db>__tmp`, then drop the old DB, then rename tmp → `<db>`. A failure before the drop leaves everything intact.
6. **Migration directories are a list** (`dirs = [...]`) so Django-style projects with one `migrations/` folder per app work in v1.
7. **SQL runs via psql with a configurable command prefix.** By default it's `docker compose exec -T <service> psql -U <user>`. Tests swap in a direct `psql` against a test container. There is no Postgres driver dependency.
8. **"Always approve" is stored in the registry** (per project, on this machine), never in the committed `sidetrack.toml`.

### Found during implementation

9. **Two migration sets per candidate, not one.** "May contain" (recorded ∪ files at its branch tip) decides compatibility, where over-counting is safe. "Known applied" (recorded only) decides what to run, where under-counting is safe because the tool skips applied migrations. Using one set for both skipped needed migrations when a branch's local DB was behind its git branch (caught by the e2e test).
10. **The hook does not skip when old HEAD == new HEAD.** The spec said to skip it, but `git checkout -b feature` keeps the same commit and still needs its own database. The hook stays quiet anyway when the plan has nothing to do.
11. **`gc` only treats a branch as merged if it moved since its DB branch was created.** Git reports a brand-new branch with no commits as "merged", which would have dropped fresh databases.
12. **Detection reads three compose views:** resolved (final values), `--no-env-resolution` (which `env_file` a value comes from), and `--no-interpolate` (`${VAR}` references, to find the variable in the project `.env`).
13. **Postgres 18 "clone" isn't always copy-on-write.** `file_copy_method = clone` falls back to a normal copy on filesystems without reflinks (seen on overlayfs), so it's reported as "Clone", not as instant.

## v1.1 (fast follows)

| Feature | Where |
|---|---|
| `sidetrack bench [--from X]`: copy, time, drop the copy; estimates for 1–10 GB | `Planner::bench`, `bench_summary` in the CLI |
| Disk guard: refuse plans that won't fit, warn under 1 GB / 10% free | `Planner::guard_disk`, `Workspace::disk_space` (`df` in the DB container) |
| Schema summary on switch plans | `schema.rs`, `Workspace::annotate_schema` |
| `sidetrack rename <old> <new>` | `Planner::rename`, `Step::RelinkBranch` |
| `[snapshots] keep = N` retention in `gc` | `Planner::push_retention` |

Measurements so far (Linux sandbox, overlayfs, Postgres 16, 1.9 GB pgbench database):
- `STRATEGY FILE_COPY`: 13 s right after loading the data (the checkpoint dominates), then 3.9 s.
- `WAL_LOG`: 11.9 s.

Copies of databases under 50 MB are dominated by fixed costs, so `bench` gives no estimates for them. The Mac / Docker Desktop number is still open; it's what `sidetrack bench` is for.

Decisions:

14. **Bench drops its copy with `DropTemporaryDatabase`**, a non-destructive step, so it doesn't trigger the "this deletes data" prompt.
15. **The schema summary is best effort.** It's attached after planning (the planner stays pure), only for switches to an existing DB branch, and silently skipped if a query fails.
16. **Renaming an adopted database keeps its name**; only the git link moves. Other DB branches get the new branch's name.

## Version-table readers

sidetrack used to infer a database's migrations from its own records plus git. That was cautious enough to be safe, but it went wrong in one common case. When `main` gained a migration in git that the local `app_dev` never ran, branches from an older `main` couldn't reuse `app_dev` and were built from empty.

Readers ask the database instead (`readers.rs`, `Workspace::read_migrations`):
- **One psql session reads every connectable DB branch.** It's a script on stdin: `\connect`, then `\gset` / `\if` so the table is only queried where it exists.
- **Rows are mapped to migration file keys** using a catalog of files from the working tree and every local branch.
- **Alembic stores only head revisions**, so the catalog also holds each file's `revision` / `down_revision`, read in one `git cat-file --batch` call. Applied = the heads and all their ancestors.
- **Rows that match no known file are "unknown".** They make that database incompatible with every branch, and show in warnings and `status`.
- **Django rows for apps without a migrations folder in the repo** (`auth`, `admin`, …) are ignored.
- **A reader failure never blocks planning.** sidetrack falls back to its records and `status` says why.

`tests/e2e/alembic.sh` checks this with real `alembic revision` files.

## Local proxy (v2)

`routing.mode = "proxy"` routes the app through `sidetrack proxy` instead of rewriting an env file (`proxy.rs`).
- **The target** (the active DB branch) is one line in `.git/sidetrack-proxy-target`. `switch` writes it with the `SetProxyTarget` step. If the file is missing, the target is `routing.database` itself. In proxy mode, `Workspace::active_db` reads this file, not the env file.
- **The proxy** uses std threads and blocking sockets, with no async runtime.
  - It answers an SSL request with "yes" and ends TLS itself (see "Proxy TLS" below), answers GSS encryption requests with "no", and reads the startup message.
  - If `database` equals `routing.database`, it swaps in the target.
  - It then relays bytes both ways. Authentication passes through untouched.
  - Cancel requests are forwarded as they are.
- **Moving open connections:** a watcher polls the target file every 250 ms. When the target changes, it closes the app's connections to the old database, so connection pools reconnect to the new one. Connections to any other database name are never touched.
- **Upstream** is `routing.upstream`, or else the port compose publishes for the database service (`docker compose port db 5432`).

Decisions:

17. **The target lives in a file under `.git`, not in the registry.** The proxy re-reads it for each connection with no SQLite locking, it's per checkout, and it is never committed.
18. **Copying the active database still stops the app.** `CREATE DATABASE … TEMPLATE` needs no connections to the source, and an app's connection pool would reconnect through the proxy straight away. Only services stopped for a copy are started again. A plain switch needs no restart.
19. **No TLS between app and proxy.** It's local traffic. Clients with `sslmode=require` fail, and the docs say to use `prefer` or `disable`. (Superseded by decision 31.)
20. **Plans warn when the proxy isn't running** (`World.proxy_running`). They don't refuse, because the target can be set before the proxy starts.

21. **`proxy --daemon` re-runs the binary in the background.** It's a child process in its own process group, so Ctrl-C in the terminal doesn't stop it, with stdout/stderr going to `.git/sidetrack-proxy.log`. The pid goes in `.git/sidetrack-proxy.pid` once the port accepts connections. `--stop` sends `kill` to that pid. There's no fork or libc, which keeps it simple, at the cost of being Unix-only for now.
22. **`init --proxy` never edits the app's env file.** It writes proxy-mode config, with `routing.database` set to the detected DB name, and prints the one-time URL change for the user to make.
    - A DB name written directly in compose `environment:` is refused in env mode, which can't rewrite it, but accepted in proxy mode (`Detection.inline`). `routing.file` / `variable` then stay empty, so worktrees can't get their own port, and init says so.

23. **A running proxy holds connections instead of the app being stopped** (`HoldConnections` / `ReleaseConnections`; supersedes the restart part of decision 18).
    - The hold is a file next to the target (`.git/sidetrack-proxy-hold`: db name and expiry). A new connection that would reach that database waits until the hold is removed, then re-reads the target, so it lands on the new branch.
    - Existing sessions are still terminated before the copy.
    - The hold expires after 10 minutes, in case sidetrack dies before releasing it.
    - Undo removes the hold.
    - Without a running proxy, plans stop the app as before.
24. **Proxy autostart:** before planning, the CLI and the hook start the proxy in the background if it isn't running (`routing.autostart`, default true). It never does this on `--dry-run`. It happens before `world()`, so the plan can already use holds.
25. **Detection ranks Postgres services.** A service with `POSTGRES_*` settings scores 2, and one that other services depend on scores 1. Before, the first one by name won, which picked an app container that only used the postgres image for psql.

`tests/e2e/proxy.sh` covers it all against real Docker. The app container reaches the host proxy via `host.docker.internal` (`extra_hosts: host-gateway` on Linux).

## Git worktrees

Each git worktree is a checkout with its own active DB branch. All worktrees share one database server and one registry project.
- **Shared server:** `Workspace.main_root` is the main worktree's root. The registry key and `db_compose` use it, so the database service, `psql`, `df` and the published port all come from the main worktree's compose project. App services still come from this checkout's compose (`compose`).
- **Per worktree:** the active DB and the proxy's pid, log and target files sit under `git_path`, which is per worktree. Each linked worktree's proxy listens on the next free port after `routing.listen`. The port is chosen once and saved in `sidetrack-proxy-listen` in that worktree's git dir.
- **Shared hold:** the hold file is in the common git dir, so a copy holds every worktree's proxy, not just this one's.
- **`World.elsewhere`** maps databases to the other worktrees using them. It's read from their target files (proxy mode) or env files.
  - `delete` and `rename` refuse those databases, and `gc` keeps them.
  - Copying one holds connections (proxy mode) or notes that its connections will be closed (env mode).
  - Switching to one warns that both apps will share it.

Decisions:

26. **Worktrees share the main worktree's database server.** Otherwise each worktree's compose project, named after its directory, would start its own Postgres, and DB branches couldn't be copied between them. In a linked worktree, start only the app services.
27. **Worktree ports are allocated once and saved**, rather than derived from the worktree's position in `git worktree list`. Positions shift when a worktree is removed, and the app's URL would then point at the wrong proxy.
28. **Env mode works in worktrees too, but proxy mode is the intended setup.** A containerized app in a worktree reaches the database by host (`host.docker.internal:<port>`). With env mode, `db` would resolve to the worktree's own compose network.

29. **Worktrees point their app at their own port (`SetEnvPort`).**
    - In proxy mode, `routing.file` / `routing.variable` are optional, and `init --proxy` keeps them.
    - In a linked worktree, `switch` sets the port of that URL to the worktree's proxy port. If the worktree has no env file, it copies the main worktree's first.
    - Running app services are recreated to pick up the change.
    - The step comes first in the plan, so migrations run through `docker compose exec` already see the right port.
    - Undo restores the file, or removes the copy.
    - A tracked env file is never touched.
30. **Removed worktrees need no cleanup.** Their state files (port, target, pid, log) live in their own git dir, which `git worktree remove` deletes. `active_elsewhere` skips worktrees that can't be opened. Their DB branches follow the git branch, as everywhere else.

`tests/e2e/proxy.sh` adds a worktree: own DB branch, own port (54330), main untouched, delete refused.

## Proxy TLS

The proxy answers an SSL request with "S", does the TLS handshake with a local self-signed certificate (`proxy::tls_config`), then reads and rewrites the startup message over the decrypted stream as before. The connection to Postgres stays plain.

Decisions:

31. **The proxy always accepts SSL requests, with no config switch.** Clients that worked before still work: `sslmode=disable` never asks, and `prefer` / `require` don't check the certificate (unless `~/.postgresql/root.crt` exists, which makes libpq verify). A switch could only turn off something that costs nothing until a client asks for it. If the certificate can't be loaded or created, the proxy says so on startup and answers "no" as before.
32. **One certificate per machine, next to the registry** (`proxy-tls.pem`, certificate then key in one file).
    - It's created the first time and kept, so a client that trusts it (`sslmode=verify-full`, `sslrootcert=<that file>`) keeps working across restarts, projects and worktrees. It isn't under `.git`, which is per checkout and goes away with a worktree.
    - Names: `localhost`, `127.0.0.1`, `::1`, `host.docker.internal`. Valid until 4096 (the rcgen default), so it never needs renewing.
    - One file, written to a temporary name and renamed, so two proxies starting at once never read a half-written or mismatched pair. Mode 0600 on Unix, since it holds the key.
33. **rustls with the `ring` provider, not the default aws-lc-rs.** `ring` only needs a C compiler, which rusqlite's bundled SQLite already requires. aws-lc-rs can need cmake or nasm, depending on the platform. The provider is passed explicitly (`builder_with_provider`), because rustls panics on the implicit default when another crate in the build enables aws-lc-rs too.
34. **No TLS to Postgres.** Local Docker Postgres has none. TLS on both legs would also break SCRAM channel binding: the server offers `SCRAM-SHA-256-PLUS` on a TLS connection, libpq (`channel_binding=prefer`) binds to the certificate it sees, which is the proxy's, and the server rejects it. Supporting a TLS-only server means rewriting the authentication exchange, so it's left for later.
35. **The TLS relay keeps one thread per direction.** They share the rustls connection behind a mutex, held only while decrypting or encrypting, never while waiting on a socket. Only the Postgres → app thread writes to the app's socket, so TLS records go out in order.

`tests/e2e/proxy.sh` connects with `sslmode=require`, and with `verify-full` against the saved certificate. Every other psql call in it uses the default `prefer`, so it goes over TLS too.

## Approvals from the git hook

When the hook has no terminal (a GUI git client) and the plan isn't auto-approved, it tells the desktop app, if it's open, instead of only printing a hint (`notify.rs`). The app reads that project again, brings up its switch proof and asks for the user's attention. Applying works exactly as it does after a refresh.

Decisions:

36. **Only the project's root crosses the socket, never the plan, and the hook doesn't wait for a decision.** The app plans for itself, and `apply_op` already re-plans and refuses a plan that differs from the one shown, so a plan sent by the hook would only be checked and thrown away. Waiting for the user's answer would hold up the checkout in the GUI client, which P0.10 rules out. The hook still prints its line, now saying the plan is waiting in the app.
37. **Localhost TCP with the port in `app.port` next to the registry, no token.** One transport on every platform, instead of Unix sockets plus Windows named pipes. The app answers `ok` only for a root that's a registered project, and showing a proof changes nothing, so a token would protect nothing. Every wait is capped at 300 ms, so a stale port file (the app has exited) costs the hook well under a second.
38. **Only checkouts in a project's main worktree reach the app.** The app plans for each project's main worktree, so a linked worktree's checkout keeps the plain hint.

`notify::tests` covers both answers and a stale port file. The owner checks the whole loop with a GUI git client.

## Adding projects from the app

"Add project" in the desktop app does what `sidetrack init` does (env or proxy routing, with an optional selected Compose file). The logic moved to the core so both share it: `init::Setup::read` (detection, or the existing `sidetrack.toml`) and `Setup::register` (write the config, register, adopt, re-link). Installing the git hook moved to `sidetrack_core::hook`.

Decisions:

39. **Add re-reads the repo and refuses if the config differs from the one shown.** It's the same rule as `apply_op`: the user only ever adds what they saw. The preview sends the TOML it would write, and `add_project` compares it.
40. **`register` checks that the database is running before it writes `sidetrack.toml`.** Before, `init` wrote the file and then stopped at "start the database first", leaving a config behind for a project that wasn't registered. The app offers "Start the database" (`docker compose up -d <service>`, `Setup::start_database`) instead of sending the user to a terminal.
41. **The hook the app installs falls back on the CLI the app found** (`views::sidetrack_exe`: next to the app, on PATH, `~/.cargo/bin`), not on the app itself. When none is found, the hook is still written and the app says the CLI needs installing.
42. **Proxy listeners use loopback on macOS and Windows.** For app containers on native Linux, detection selects `0.0.0.0:54320`; a Docker bridge address may be configured instead. `init` and Add project show a plain network-access warning for configured non-loopback proxy listeners: Sidetrack adds no authentication, and Postgres authentication and the host firewall control access. The container-to-host-loopback probe passed on macOS OrbStack; Docker Desktop on macOS/Windows remains unverified. Existing explicit listeners are preserved. The choice follows the OS running the Sidetrack binary, because the proxy binds there; it does not detect the Docker daemon OS or discover bridge interfaces. These defaults assume local Docker. Docker Desktop on Linux therefore also gets the Linux default; custom local networking needs an explicit listener/upstream, preferably a reachable bridge address rather than the wildcard. Remote Docker daemons are outside the supported local-development setup. The listener decision is a pure function with all four Linux/non-Linux × containers/no-containers combinations tested on every host.
43. **Selected Compose files qualify generated migration commands.** Only detection-generated commands starting with `docker compose ` gain the selected `-f` flags, in merge order. Other commands remain unchanged. Add project explains the qualification and shows the final command before writing it. Relative CLI `-f` paths use the command directory (after `-C`), while stored paths are relative to the Git root when possible; absolute paths are preserved with the same core portability warning in the CLI and app. They remain valid, including under `--yes`, because explicitly selected external files are supported; silently resolving symlinks or rejecting these paths would change existing setup behavior.

## Setup without editing tracked files

44. **sidetrack writes only untracked or git-ignored files.** A config or URL sidetrack changed in a tracked file could be committed by mistake and break other environments. When a project needs a tracked edit, sidetrack names it and the user makes and commits it. First case (PR #34): a database URL written directly in compose `environment:` gets a suggested value that reads the name from `${DB_NAME:-<current db>}`, plus `DB_NAME=<current db>` in the untracked `.env`. The default keeps the current database wherever the variable isn't set. Only the value is suggested, because compose files use both `KEY=value` and `KEY: value` and sidetrack can't tell which. The name skips any that `.env` sets to another database, that compose's raw output references anywhere, or that is exported (an export overrides `.env`).
45. **Detection stays rule-based; no AI model for now.** Setup runs once per project and produces a handful of fields that must be checked anyway, so a bundled model (over 1 GB, and weak on long-context reasoning at small sizes) isn't worth it. Improve the rules, use runtime facts and let the user point to a file first; revisit a model only if a fixture benchmark shows gaps rules can't close. The next core work is `docs/superpowers/specs/2026-11-05-core-detection-hardening-design.md`, before any new database engine.

## Detection that reports instead of failing

Built on `feat/detection-candidates`, from phases 0 and 1 of `docs/superpowers/specs/2026-11-05-core-detection-hardening-design.md`. Runtime facts (phase 2) are not built.

46. **Detection returns candidates and what's missing; the user's choices are inputs to it.** `detect` no longer stops at the first gap. Each field has its chosen value, the other candidates with where they came from, and required settings still missing are listed by their `sidetrack.toml` key (`Detection::unresolved`). What the user picks (`Choices`: `init --set key=value`, the CLI's prompts, the app's Change fields) goes back into detection rather than being patched onto its result, so a picked database service changes which services count as the app, and a picked variable settles which database the app uses. Decision 39 holds through the choices: Add sends them back, the repo is read again with them, and the TOML must match the one shown. Choices are checked like detected values: the service must exist, the env file must be inside the repo, readable and untracked, and its variable must pass the same rewrite a switch does. Env files are read directly as well as through compose, so an app outside Compose can be routed; nothing but the file, the variable and the database name leaves detection, because those values hold passwords. A tracked env file is listed but never chosen.
47. **Migrations are optional (provisional; the owner's open question 4).** `migrations.dirs` and `migrations.command` may be empty. With no folders, sidetrack compares nothing and a switch only repoints the app; a new branch is copied from the most recently used database. With folders but no command, a plan says how many migrations may be pending, runs nothing and records nothing as applied, so "known applied" never over-counts (decision 9). This is the first option under question 4 (rely on the app, or the user, to migrate); a plan step that restarts the app and waits for it to be healthy is not built. It lives in its own commit so it can be dropped without the rest.

## Test strategy

- **Unit tests:** naming, envfile, config round-trip, compose JSON parsing, detection on fixture directories, file-set logic, planner (pure inputs).
- **Git tests:** temp repos created by the tests themselves.
- **Postgres tests:** run when `SIDETRACK_TEST_PG` is set (a psql command prefix), and are skipped otherwise, so `cargo test` works without Docker.
- **End-to-end:** `tests/e2e/run.sh` creates a compose project (Postgres plus a tiny SQL-file migration runner), a git repo with branches A and B, then runs the spec §1 scenario through the real binary and asserts on the tables that exist.
