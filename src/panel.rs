use crate::app::{App, Settings};
use crate::auth::{self, Client, Entry};
use crate::crypto::{self, b64, unb64};
use crate::db::Who;
use crate::error::{Error, Result};
use crate::http::{Body2, Caller, St, redirect, set_cookie};
use crate::jobs;
use crate::migrate::Migration;
use crate::records::Scope;
use crate::services::{BlobStore, Disk};
use crate::sql::Dialect;
use crate::value::{Row, iso, now_ms};
use anyhow::{Context, anyhow, bail, ensure};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path as File, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use yaml_rust2::YamlLoader;

type Out = Result<Json<Value>>;
const FIRST_PORT: i64 = 18_100;
const TOKEN_MS: i64 = 60_000;

const FILE: &str = "compose.yaml";
/// The panel's own file over `compose.yaml`, which it never changes once made.
const LIMITS: &str = "limits.yaml";
/// Where in its data folder a panel keeps a folder for each instance.
const FOLDER: &str = "instances";
const POSTGRES: &str = "pgvector/pgvector:0.8.3-pg18";
/// A database of its own on the Postgres server of the team.
const SHARED: &str = "Shared Postgres";
/// Pulling an image for the first time takes minutes.
const PATIENCE: Duration = Duration::from_secs(15 * 60);

/// Where an instance runs: Docker Compose on this machine or an Uncloud cluster, named by its context.
#[derive(Debug, Clone, PartialEq)]
pub enum Host {
    Docker,
    Uncloud(String),
}

impl std::str::FromStr for Host {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Host, String> {
        match s {
            "docker" => Ok(Host::Docker),
            s if plain(s) => Ok(Host::Uncloud(s.into())),
            _ => Err("is docker or the name of an Uncloud context".into()),
        }
    }
}

impl std::fmt::Display for Host {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Host::Docker => "docker",
            Host::Uncloud(context) => context,
        })
    }
}

/// A name that no program takes for a flag.
fn plain(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

impl Host {
    fn command(&self, base: &str) -> (&'static str, Vec<String>) {
        let (program, args) = match self {
            Host::Docker => ("docker", vec!["compose", "--ansi", "never", "-p", base, "-f", FILE]),
            Host::Uncloud(context) => ("uc", vec!["-c", context.as_str()]),
        };
        (program, args.into_iter().map(str::to_string).collect())
    }

    async fn run(&self, dir: &File, base: &str, args: &[&str]) -> anyhow::Result<String> {
        let (program, before) = self.command(base);
        let child = tokio::process::Command::new(program)
            .args(before)
            .args(args)
            .current_dir(dir)
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output();
        let out = tokio::time::timeout(PATIENCE, child).await.with_context(|| format!("{program} takes too long"))?;
        let out = out.with_context(|| format!("cannot run {program}"))?;
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        ensure!(out.status.success(), "{program}: {}", tail(&text));
        Ok(text)
    }

    async fn up(&self, dir: &File, base: &str, again: bool) -> anyhow::Result<()> {
        self.run(dir, base, &self.up_args(dir.join(LIMITS).exists(), again)).await.map(drop)
    }

    /// Only what makes containers loads the limits: stop, logs and remove work whatever they hold.
    fn up_args(&self, limits: bool, again: bool) -> Vec<&'static str> {
        let file: &[&str] = if limits { &["-f", LIMITS] } else { &[] };
        match self {
            Host::Docker if again => [file, &["up", "-d", "--force-recreate"]].concat(),
            Host::Docker => [file, &["up", "-d"]].concat(),
            // Without `--recreate` a stopped service counts as deployed.
            Host::Uncloud(_) => [&["deploy", "-y", "--no-build", "--recreate", "-f", FILE], file].concat(),
        }
    }

    /// Whether the files of the instance make sense together. `uc` can only say it by deploying them.
    async fn check(&self, dir: &File, base: &str) -> anyhow::Result<()> {
        if *self == Host::Docker {
            self.run(dir, base, &["-f", LIMITS, "config", "-q"]).await?;
        }
        Ok(())
    }

    async fn stop(&self, dir: &File, base: &str, services: &[String]) -> anyhow::Result<()> {
        if *self == Host::Docker {
            return self.run(dir, base, &["stop"]).await.map(drop);
        }
        self.each(dir, base, "stop", services).await
    }

    /// Volumes stay on both kinds of hosts.
    async fn remove(&self, dir: &File, base: &str, services: &[String]) -> anyhow::Result<()> {
        if *self == Host::Docker {
            return self.run(dir, base, &["down"]).await.map(drop);
        }
        self.each(dir, base, "rm", services).await
    }

    /// `uc` takes one service at a time. A person may have taken one out, or a deploy that failed half way left only
    /// some of them.
    async fn each(&self, dir: &File, base: &str, what: &str, services: &[String]) -> anyhow::Result<()> {
        for s in services {
            match self.run(dir, base, &[what, s]).await {
                Err(e) if gone(&e.to_string()) => {}
                r => drop(r?),
            }
        }
        Ok(())
    }

    async fn logs(&self, dir: &File, base: &str) -> String {
        let args: &[&str] = match self {
            Host::Docker => &["logs", "--no-color", "--no-log-prefix", "--tail", "12", base],
            Host::Uncloud(_) => &["logs", "-n", "12", base],
        };
        self.run(dir, base, args).await.map_or_else(|e| e.to_string(), |t| tail(&t))
    }
}

/// A service that is not there, not a cluster that `uc` does not know: that error says "not found" too.
fn gone(error: &str) -> bool {
    error.contains("not found") && !error.contains("connect to cluster")
}

/// `uc` colours its output even without a terminal, and `NO_COLOR` does not stop it.
fn bare(text: &str) -> String {
    let mut parts = text.split('\u{1b}');
    let first = parts.next().unwrap_or_default().to_string();
    parts.fold(first, |t, p| t + p.trim_start_matches(|c: char| !c.is_ascii_alphabetic()).get(1..).unwrap_or(""))
}

fn tail(text: &str) -> String {
    let text = bare(text);
    let lines: Vec<&str> = text.lines().map(str::trim_end).filter(|l| !l.is_empty()).collect();
    lines[lines.len().saturating_sub(12)..].join("\n")
}

/// How the panel was started.
#[derive(Debug, Clone)]
pub struct Setup {
    /// Address of an instance, with `{name}` or `{port}`.
    pub address: String,
    pub hosts: Vec<Host>,
    pub image: String,
}

/// Both say how far a start has got: `containers`, then `answer`.
enum Work {
    Busy(&'static str, Option<&'static str>),
    Failed(String, Option<&'static str>),
}

pub struct Panel {
    setup: Setup,
    folder: PathBuf,
    work: Mutex<HashMap<String, Work>>,
    http: reqwest::Client,
}

impl Panel {
    pub fn new(setup: Setup, data: &File) -> anyhow::Result<Panel> {
        ensure!(
            setup.address.contains("{name}") || setup.address.contains("{port}"),
            "the address of instances needs {{name}} or {{port}}"
        );
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(4))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let folder = std::path::absolute(data)?.join(FOLDER);
        Ok(Panel { setup, folder, work: Mutex::default(), http })
    }
}

/// What an instance and its panel both know.
#[derive(Serialize, Deserialize)]
struct Link {
    id: String,
    key: String,
}

#[derive(Serialize, Deserialize, Clone)]
struct Order {
    /// The instance it is for.
    to: String,
    what: String,
    until: i64,
    once: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    role: String,
}

fn sign(key: &str, o: &Order) -> String {
    let body = serde_json::to_vec(o).expect("plain data");
    format!("{}.{}", b64(&body), b64(&crypto::hmac(key.as_bytes(), &body)))
}

fn check(l: &Link, token: &str, now: i64) -> Option<Order> {
    let (body, mac) = token.split_once('.')?;
    let (body, mac) = (unb64(body)?, unb64(mac)?);
    if !crypto::same(&mac, &crypto::hmac(l.key.as_bytes(), &body)) {
        return None;
    }
    let o: Order = serde_json::from_slice(&body).ok()?;
    (o.to == l.id && o.until > now && o.until <= now + 2 * TOKEN_MS).then_some(o)
}

/* the side of an instance */

fn link(app: &App, sealed: &str) -> Result<Link> {
    serde_json::from_str(&unseal(app, sealed)?).map_err(Error::internal)
}

/// The code by which a panel takes this instance in. Made once and kept.
pub async fn code(app: &App) -> Result<String> {
    let l: Link = match app.state("panel").await? {
        Some(s) => link(app, &s)?,
        None => {
            let l = Link { id: uuid::Uuid::now_v7().to_string(), key: crypto::token("vp") };
            // Whoever knows the key is an owner here, and a developer can read this table by SQL.
            app.put_state("panel", &seal(app, &serde_json::to_string(&l).expect("plain data"))).await?;
            l
        }
    };
    Ok(format!("{}.{}", l.id, l.key))
}

/// Takes the code and the first settings that the panel wrote into the compose file. Only a new project does:
/// the file stays, and an instance that left its panel must not come back to it at the next start.
pub async fn adopt(app: &App, code: &str, settings: Option<&str>) -> anyhow::Result<bool> {
    if app.state("panel").await?.is_some() || crate::admin::setup_token(app).await?.is_none() {
        return Ok(false);
    }
    let (id, key) = code.split_once('.').context("VELESDB_PANEL_CODE is not a code of a panel")?;
    if let Some(s) = settings {
        app.set_settings(serde_json::from_str::<Settings>(s).context("VELESDB_SETTINGS")?).await?;
    }
    let l = Link { id: id.into(), key: key.into() };
    app.put_state("panel", &seal(app, &serde_json::to_string(&l)?)).await?;
    Ok(true)
}

/// A table and a few rows to look around in. Never a reason not to start: a table `tasks` may be there already.
pub async fn example(app: &App) {
    if let Err(e) = fill_example(app).await {
        tracing::warn!("no example: {e:#}");
    }
}

/// Each person gets only their own rows, the ones made here have no author.
async fn fill_example(app: &App) -> anyhow::Result<()> {
    let m = Migration::from_toml(include_str!("../examples/tasks.toml"))?;
    crate::admin::apply(app, "panel", "example", &m, "").await.map_err(|e| anyhow::anyhow!("{e}"))?;
    let schema = app.schema();
    let scope = Scope { staff: true, ..app.scope(&schema, None) };
    let mut tx = app.db.write(Who::Admin).await?;
    for (table, row) in crate::codegen::seed(&schema, 3) {
        // Rows of the project's own tables are not the example's.
        if table == "tasks" {
            scope.create_in(&mut tx, &table, &row).await.map_err(|e| anyhow::anyhow!("{e}"))?;
        }
    }
    tx.commit().await?;
    Ok(())
}

/// Forgets the panel and everybody who came through it, unless nobody else could enter then.
pub async fn leave(app: &App) -> Result<()> {
    let mut tx = app.db.write(Who::Admin).await?;
    let from = "select user_id from _identities where provider = 'panel'";
    let own = tx
        .query(&format!("select 1 from _admins where role = 'owner' and user_id not in ({from}) limit 1"), &[])
        .await?;
    if own.is_empty() {
        return Err(Error::conflict("last_owner", "add an owner first: velesdb owner <email>"));
    }
    crate::http::hold_owners(&mut tx).await?;
    for r in tx.query(&format!("{from} order by user_id"), &[]).await? {
        auth::stands(&mut tx, &r[0].text(), &[]).await?;
    }
    tx.query(&format!("delete from _sessions where user_id in ({from})"), &[]).await?;
    tx.query(&format!("delete from _admins where user_id in ({from})"), &[]).await?;
    tx.query("delete from _identities where provider = 'panel'", &[]).await?;
    tx.query("delete from _state where key = 'panel'", &[]).await?;
    tx.commit().await?;
    app.rights.send_replace(());
    Ok(())
}

async fn take(app: &App, token: &str) -> Result<Order> {
    let no = || {
        Error::new(
            StatusCode::UNAUTHORIZED,
            "panel",
            "this link does not work any more, open the project from the panel again",
        )
    };
    let l = link(app, &app.state("panel").await?.ok_or_else(no)?)?;
    let o = check(&l, token, now_ms()).ok_or_else(no)?;
    let first = app
        .db
        .admin(
            "insert into _idempotency (key, request, status, body, at) values ($1, '', 200, '', $2) on conflict do nothing returning key",
            &[crypto::sha(format!("panel {}", o.once)).into(), now_ms().into()],
        )
        .await?;
    if first.is_empty() { Err(no()) } else { Ok(o) }
}

#[derive(Deserialize)]
struct Token {
    token: String,
}

/// Lets a person of the panel in with the role the panel gives.
async fn enter(State(app): St, c: Client, Query(t): Query<Token>) -> Result<Response> {
    let o = take(&app, &t.token).await?;
    if o.what != "enter" || !["owner", "developer", "viewer"].contains(&o.role.as_str()) {
        return Err(Error::bad("this is not a link to sign in"));
    }
    let email = auth::good_email(&o.email)?;
    let id = match auth::user_by_email(&app, &email).await? {
        Some(id) => {
            // Whoever made this account before could know its password. In the team only an owner touches it.
            let staff = app.db.admin_read("select 1 from _admins where user_id = $1", &[id.clone().into()]).await?;
            if staff.is_empty() {
                auth::drop_ways_in(&app, &id).await?;
            }
            id
        }
        None => {
            let f = Row::from_iter([
                ("email".to_string(), email.clone().into()),
                ("name".into(), o.name.into()),
                ("verified".into(), true.into()),
            ]);
            auth::add_user(&app, f, None, true).await?
        }
    };
    let staff = app
        .db
        .admin_read(
            "select (select count(*) from _admins), (select count(*) from _admins where user_id = $1),
                    (select count(*) from _identities where provider = 'panel' and user_id = $1)",
            &[id.clone().into()],
        )
        .await?;
    let (all, here, ours) = (staff[0][0].int(), staff[0][1].int(), staff[0][2].int());
    // A role given in the instance itself is not for the panel to change.
    if here == 0 || ours > 0 {
        let mut tx = app.db.write(Who::Admin).await?;
        tx.query(
            "insert into _admins (user_id, role, created_at) values ($1, $2, $3) on conflict (user_id) do update set role = excluded.role",
            &[id.clone().into(), o.role.clone().into(), now_ms().into()],
        )
        .await?;
        tx.query(
            "insert into _identities (provider, subject, user_id, email, created_at) values ('panel', $1, $2, $1, $3) on conflict do nothing",
            &[email.clone().into(), id.clone().into(), now_ms().into()],
        )
        .await?;
        tx.commit().await?;
    }
    app.audit(&id, "panel.enter", &email, json!({ "role": o.role, "ip": c.ip })).await?;
    // Only the very first person may go on without proof, to add a passkey. Later a stolen panel must not get past `sudo`.
    let method = if all == 0 { "panel, first" } else { "panel" };
    match auth::enter(&app, &id, &c, method, false, &[auth::Way::Email(&email)]).await? {
        Entry::In { token, .. } => {
            redirect("/studio", Some(set_cookie(&app, &token, app.settings().session_days * 86_400)))
        }
        Entry::More { mfa, .. } => redirect(&format!("/studio#mfa={mfa}"), None),
    }
}

/// Bytes behind these paths. Links are followed, a file met twice counts once, and what cannot be read is left out:
/// `lost+found` of a mounted volume must not blank the number.
fn weigh(mut paths: Vec<PathBuf>) -> u64 {
    let (mut seen, mut total) = (HashSet::new(), 0);
    while let Some(path) = paths.pop() {
        let Ok(m) = std::fs::metadata(&path) else { continue };
        if !seen.insert((m.dev(), m.ino())) {
            continue;
        }
        if !m.is_dir() {
            total += m.len();
        } else if let Ok(inside) = std::fs::read_dir(&path) {
            paths.extend(inside.flatten().map(|e| e.path()));
        }
    }
    total
}

/// Bytes of the data folder and of the database, wherever it is.
async fn taken(app: &App) -> Result<i64> {
    let mut paths = vec![app.config.data.clone()];
    let database: i64 = match app.db.dialect() {
        Dialect::Sqlite => {
            // SQLite keeps its log beside the real file, not beside a link to it.
            if let Ok(file) = std::fs::canonicalize(&app.config.database) {
                let mut log = file.clone().into_os_string();
                log.push("-wal");
                paths.extend([file, log.into()]);
            }
            0
        }
        Dialect::Postgres => app.db.admin_read("select pg_database_size(current_database())", &[]).await?[0][0].int(),
    };
    let stored = tokio::task::spawn_blocking(move || weigh(paths)).await.map_err(Error::internal)?;
    Ok(database + stored as i64)
}

/// A count over a big store goes on behind the answer: the panel gives up on a state after 4 seconds.
async fn size(app: &Arc<App>) -> Option<i64> {
    let own = app.clone();
    let count = tokio::spawn(async move {
        let Ok(_one) = own.sizing.try_lock() else { return };
        if let Ok(n) = taken(&own).await {
            *own.size.lock().expect("not poisoned") = Some(n);
        }
    });
    let _ = tokio::time::timeout(Duration::from_secs(1), count).await;
    *app.size.lock().expect("not poisoned")
}

async fn obey(State(app): St, Body2(t): Body2<Token>) -> Out {
    let o = take(&app, &t.token).await?;
    match o.what.as_str() {
        "state" => {
            let day = now_ms() - 86_400_000;
            let r = app
                .db
                .admin_read(
                    "select (select count(*) from _logs where at > $1 and method <> 'LOG'), (select count(*) from _logs where at > $1 and status >= 500),
                            (select count(*) from _jobs where status = 'failed' and created_at > $1), (select count(*) from _accounts)",
                    &[day.into()],
                )
                .await?;
            let backup = app.state("backup").await?.and_then(|s| serde_json::from_str::<Value>(&s).ok());
            Ok(Json(json!({
                "name": app.settings().name, "version": env!("CARGO_PKG_VERSION"), "requests": r[0][0].int(), "errors": r[0][1].int(),
                "failed_jobs": r[0][2].int(), "people": r[0][3].int(), "backup": backup,
                "size": size(&app).await,
            })))
        }
        "drop" => {
            let mut tx = app.db.write(Who::Admin).await?;
            let r = tx
                .query(
                    "select user_id from _identities where provider = 'panel' and subject = $1",
                    &[o.email.clone().into()],
                )
                .await?;
            if let Some(id) = r.first().map(|r| r[0].clone()) {
                crate::http::hold_owners(&mut tx).await?;
                auth::stands(&mut tx, &id.text(), &[]).await?;
                tx.query("delete from _sessions where user_id = $1", std::slice::from_ref(&id)).await?;
                tx.query("delete from _admins where user_id = $1", std::slice::from_ref(&id)).await?;
                tx.query(
                    "delete from _identities where provider = 'panel' and user_id = $1",
                    std::slice::from_ref(&id),
                )
                .await?;
                crate::app::audit_in(&mut tx, "panel", "panel.drop", &o.email, json!({})).await?;
            }
            tx.commit().await?;
            app.rights.send_replace(());
            Ok(Json(json!({ "ok": true })))
        }
        _ => Err(Error::bad("the panel asks for something unknown")),
    }
}

/* the side of the panel */

pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/auth/panel", get(enter).post(obey))
        .route("/panel/instances", get(list).post(add))
        .route("/panel/postgres", post(set_server))
        .route("/panel/instances/{id}", delete(remove))
        .route("/panel/instances/{id}/open", post(open))
        .route("/panel/instances/{id}/limits", post(set_limits))
        .route("/panel/instances/{id}/{act}", post(act))
}

#[derive(Clone)]
struct Instance {
    id: String,
    name: String,
    url: String,
    /// `None` for a server that somebody else runs.
    host: Option<Host>,
    port: Option<i64>,
    database: String,
    key: String,
    wanted: bool,
    created_at: i64,
}

impl Instance {
    fn ask(&self, what: &str, email: &str) -> String {
        self.order(what, email, "", "")
    }
    fn order(&self, what: &str, email: &str, name: &str, role: &str) -> String {
        let o = Order {
            to: self.id.clone(),
            what: what.into(),
            until: now_ms() + TOKEN_MS,
            once: crypto::token("o"),
            email: email.into(),
            name: name.into(),
            role: role.into(),
        };
        sign(&self.key, &o)
    }
    /// Names of services belong to a whole Uncloud cluster, and a volume outlives its instance: a new instance
    /// under an old name must not find the old data.
    fn base(&self) -> String {
        format!("velesdb-{}-{}", self.name, &self.id[self.id.len() - 6..])
    }
    fn services(&self) -> Vec<String> {
        let mut all = vec![self.base()];
        if self.database == "Postgres" {
            all.push(format!("{}-db", self.base()));
        }
        all
    }
    fn volumes(&self) -> Vec<String> {
        ["data", "db"][..self.services().len()].iter().map(|v| format!("{}-{v}", self.base())).collect()
    }
    /// The database and its owner on a shared server. velesdb adds up to 13 characters to it for its own roles and cuts
    /// what is longer than 50, so the part that differs always fits.
    fn shared(&self) -> Option<String> {
        let name: String = self.name.replace('-', "_").chars().take(28).collect();
        (self.database == SHARED).then(|| format!("velesdb_{name}_{}", &self.id[self.id.len() - 12..]))
    }
    /// The panel talks to its own instances directly, past the proxy.
    fn near(&self) -> String {
        self.port.map_or_else(|| self.url.clone(), |p| format!("http://127.0.0.1:{p}"))
    }
}

fn panel(app: &App) -> Result<&Panel> {
    app.panel.as_ref().ok_or_else(Error::not_found)
}

fn seal(app: &App, text: &str) -> String {
    b64(&crypto::seal(&crypto::derive(&app.secret, "panel"), text.as_bytes()))
}
fn unseal(app: &App, text: &str) -> Result<String> {
    let b = unb64(text).and_then(|b| crypto::open(&crypto::derive(&app.secret, "panel"), &b));
    b.and_then(|b| String::from_utf8(b).ok()).ok_or_else(|| Error::internal("the key of an instance cannot be opened"))
}

async fn all(app: &App) -> Result<Vec<Instance>> {
    let sql = "select id, name, url, host, port, database, key, wanted, created_at from _instances order by name";
    app.db
        .admin_read(sql, &[])
        .await?
        .into_iter()
        .map(|r| {
            Ok(Instance {
                id: r[0].text(),
                name: r[1].text(),
                url: r[2].text(),
                host: r[3].opt().map(|h| h.parse::<Host>().map_err(Error::internal)).transpose()?,
                port: r[4].opt().map(|_| r[4].int()),
                database: r[5].text(),
                key: unseal(app, &r[6].text())?,
                wanted: r[7].int() != 0,
                created_at: r[8].int(),
            })
        })
        .collect()
}

async fn find(app: &App, id: &str) -> Result<Instance> {
    all(app).await?.into_iter().find(|i| i.id == id).ok_or_else(Error::not_found)
}

async fn send(app: &App, i: &Instance, token: String) -> anyhow::Result<Value> {
    let r = panel(app)?.http.post(format!("{}/auth/panel", i.near())).json(&json!({ "token": token })).send().await;
    let r = r.with_context(|| format!("{} does not answer", i.name))?;
    ensure!(r.status().is_success(), "{} answers {}", i.name, r.status());
    Ok(r.json().await?)
}

async fn list(State(app): St, c: Caller) -> Out {
    crate::admin::admin(&c, "viewer")?;
    let p = panel(&app)?;
    // The log of a server is not for everybody who may look at the list.
    let trusted = crate::admin::admin(&c, "developer").is_ok();
    let rows = all(&app).await?.into_iter().map(|i| {
        let app = app.clone();
        async move {
            let (busy, failed, step) = match p.work.lock().expect("not poisoned").get(&i.id) {
                Some(Work::Busy(what, step)) => (Some(*what), None, *step),
                Some(Work::Failed(why, step)) => (None, Some(why.clone()), *step),
                None => (None, None, None),
            };
            let limits =
                i.host.as_ref().map(|_| read_limits(&p.folder.join(&i.name)).ok().flatten().unwrap_or_default());
            let seen = if i.wanted && busy.is_none() { Some(send(&app, &i, i.ask("state", "")).await) } else { None };
            let (state, silent) = match seen {
                Some(Ok(v)) => (v, None),
                Some(Err(e)) => (Value::Null, Some(e.to_string())),
                None => (Value::Null, None),
            };
            // A step that failed is old news once the instance answers, the error stays until the next action.
            if !state.is_null()
                && let Some(Work::Failed(_, step)) = p.work.lock().expect("not poisoned").get_mut(&i.id)
            {
                *step = None;
            }
            json!({
                "id": i.id, "name": i.name, "url": i.url, "port": i.port, "host": i.host.as_ref().map(Host::to_string),
                "wanted": i.wanted, "database": i.database, "created_at": iso(i.created_at), "state": state,
                "busy": busy, "step": step, "error": if trusted { failed.or(silent) } else { silent },
                "limits": limits,
            })
        }
    });
    let data = futures_util::future::join_all(rows).await;
    let hosts: Vec<String> = p.setup.hosts.iter().map(Host::to_string).collect();
    let server = if crate::admin::admin(&c, "owner").is_ok() { server(&app).await? } else { None };
    let vectors = if server.is_some() { app.state("postgres_vectors").await? } else { None };
    Ok(Json(json!({
        "data": data, "postgres": server.as_ref().map(at), "vectors": vectors.unwrap_or_default(), "hosts": hosts, "image": p.setup.image, "address": p.setup.address, "version": env!("CARGO_PKG_VERSION"),
    })))
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct New {
    name: String,
    /// For a server that already runs: its address and the code from `velesdb panel code`.
    url: String,
    code: String,
    /// `docker` or an Uncloud context.
    host: String,
    /// The only machine of the cluster to run on.
    machine: String,
    address: String,
    /// `sqlite`, `postgres` for a new server next to the instance, `shared` for a new database on the server of the team,
    /// or `existing` with `database_url`.
    database: String,
    database_url: String,
    image: String,
    memory_mb: Option<u64>,
    cpus: Option<f64>,
    disk_mb: Option<u64>,
    settings: Row,
    /// Starts with the table of `examples/tasks.toml`.
    example: bool,
}

/// What an instance may use. Containers are held to the memory and the CPU, the disk limit is only shown.
#[derive(Debug, Default, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Limits {
    memory_mb: Option<u64>,
    cpus: Option<f64>,
    disk_mb: Option<u64>,
}

/// How the lines of `limits.yaml` begin: only the panel writes that file.
const MEMORY: &str = "    mem_limit: ";
const CPUS: &str = "    cpus: ";
const DISK: &str = "x-velesdb-disk-mb: ";

impl Limits {
    /// `lift` lets `0` through, which takes a limit away, also one that `compose.yaml` sets.
    fn check(&self, lift: bool) -> Result<()> {
        if self.memory_mb.is_some_and(|m| !(lift && m == 0 || (64..=1_048_576).contains(&m))) {
            return Err(Error::field("memory_mb", "is from 64 to 1048576"));
        }
        if self.cpus.is_some_and(|c| !(lift && c == 0.0 || (0.1..=256.0).contains(&c))) {
            return Err(Error::field("cpus", "is from 0.1 to 256"));
        }
        if self.disk_mb.is_some_and(|m| !(lift && m == 0 || (64..=1_073_741_824).contains(&m))) {
            return Err(Error::field("disk_mb", "is from 64 to 1073741824"));
        }
        Ok(())
    }

    /// What is not named stays.
    fn over(self, old: Limits) -> Limits {
        Limits {
            memory_mb: self.memory_mb.or(old.memory_mb),
            cpus: self.cpus.or(old.cpus),
            disk_mb: self.disk_mb.or(old.disk_mb),
        }
    }

    /// The compose file that goes over `compose.yaml`, for services and whether each has `deploy.resources.limits`.
    /// Only there the limits are written a second time: Compose wants the two forms to agree, and once that block
    /// exists it refuses every short limit that the block does not repeat.
    fn file(&self, services: &[(String, bool)]) -> String {
        let (mut each, mut deploy) = (String::new(), String::new());
        if let Some(m) = self.memory_mb {
            each += &format!("{MEMORY}{m}m\n");
            deploy += &format!("          memory: {m}m\n");
        }
        if let Some(c) = self.cpus {
            each += &format!("{CPUS}{c}\n");
            deploy += &format!("          cpus: \"{c}\"\n");
        }
        if !deploy.is_empty() {
            deploy = format!("    deploy:\n      resources:\n        limits:\n{deploy}");
        }
        let mut t = String::from("# The panel writes this file over compose.yaml.\n");
        if !each.is_empty() {
            t += "services:\n";
            for (s, long) in services {
                t += &format!("  {s}:\n{each}{}", if *long { &deploy } else { "" });
            }
        }
        if let Some(d) = self.disk_mb {
            t += &format!("{DISK}{d}\n");
        }
        t
    }

    fn read(text: &str) -> Limits {
        let after = |key: &str| text.lines().find_map(|l| l.strip_prefix(key));
        Limits {
            memory_mb: after(MEMORY).and_then(|v| v.strip_suffix('m')?.parse().ok()),
            cpus: after(CPUS).and_then(|v| v.parse().ok()),
            disk_mb: after(DISK).and_then(|v| v.parse().ok()),
        }
    }
}

/// The services of the instance that `compose.yaml` still has: a person may have taken the database out.
fn present(dir: &File, i: &Instance) -> anyhow::Result<Vec<(String, bool)>> {
    let path = dir.join(FILE);
    let text = std::fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
    let file = YamlLoader::load_from_str(text.trim_start_matches('\u{feff}'))
        .with_context(|| format!("cannot read {}", path.display()))?;
    let services = file.first().map(|f| &f["services"]);
    let all: Vec<(String, bool)> = i
        .services()
        .into_iter()
        .filter_map(|s| {
            let found = services.map(|l| &l[s.as_str()]).filter(|f| !f.is_badvalue())?;
            let long = !found["deploy"]["resources"]["limits"].is_badvalue();
            Some((s, long))
        })
        .collect();
    ensure!(all.first().is_some_and(|s| s.0 == i.base()), "compose.yaml has no service {}", i.base());
    Ok(all)
}

/// Writes the limits over the services there are now.
fn write_limits(dir: &File, i: &Instance, limits: Limits) -> anyhow::Result<()> {
    let path = dir.join(LIMITS);
    let text = limits.file(&present(dir, i)?);
    replace(&path, &text).with_context(|| format!("cannot write {}", path.display()))
}

fn read_limits(dir: &File) -> std::io::Result<Option<Limits>> {
    match std::fs::read_to_string(dir.join(LIMITS)) {
        Ok(t) => Ok(Some(Limits::read(&t))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Never half a file: a restart may come at any moment. The new one has mode 0600.
fn replace(path: &File, text: &str) -> std::io::Result<()> {
    let mut new = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(path))?;
    new.write_all(text.as_bytes())?;
    new.as_file().sync_all()?;
    new.persist(path)?;
    Ok(())
}

async fn add(State(app): St, c: Caller, Body2(n): Body2<New>) -> Out {
    let who = crate::admin::careful(&c, "owner")?.user.clone();
    // On its own: a browser that goes away must not stop it between the database and the row about it.
    let done = tokio::spawn(async move { register(&app, &who, n).await }).await;
    done.map_err(|_| Error::internal("the new instance was not made"))?
}

fn good_name(name: &str) -> bool {
    name.len() <= 40
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && !name.ends_with('-')
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The compose files of the instances the panel made and the limits over them, by name. The first hold passwords and
/// keys: only a sealed copy takes them.
pub async fn composes(app: &App, tx: &mut crate::db::Tx) -> anyhow::Result<[BTreeMap<String, String>; 2]> {
    let mut files = [BTreeMap::new(), BTreeMap::new()];
    let Some(p) = &app.panel else { return Ok(files) };
    for r in tx.query("select name from _instances where host is not null", &[]).await? {
        for (file, into) in [FILE, LIMITS].into_iter().zip(&mut files) {
            let path = p.folder.join(r[0].text()).join(file);
            match std::fs::read_to_string(&path) {
                Ok(text) => {
                    into.insert(r[0].text(), text);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if file == FILE {
                        tracing::warn!("the copy has no {}, it is gone", path.display());
                    }
                }
                Err(e) => return Err(anyhow::Error::from(e).context(format!("cannot read {}", path.display()))),
            }
        }
    }
    Ok(files)
}

/// Comes before the database is filled: a restore that cannot write stops while it can still be run again.
pub fn compose_folders(data: &File, [composes, limits]: [&BTreeMap<String, String>; 2]) -> anyhow::Result<()> {
    for (file, files) in [(FILE, composes), (LIMITS, limits)] {
        for name in files.keys() {
            ensure!(good_name(name), "the backup names an instance {name:?}");
            let dir = data.join(FOLDER).join(name);
            crate::app::private_dir(&dir).with_context(|| format!("cannot make {}", dir.display()))?;
            if !dir.join(file).try_exists()? {
                tempfile::tempfile_in(&dir).with_context(|| format!("cannot write into {}", dir.display()))?;
            }
        }
    }
    Ok(())
}

/// A file that is there stays: it is newer than the copy.
pub async fn put_composes(data: &File, [composes, limits]: [&BTreeMap<String, String>; 2]) -> anyhow::Result<()> {
    let folder = Disk(data.join(FOLDER));
    for (file, files) in [(FILE, composes), (LIMITS, limits)] {
        for (name, text) in files {
            let path = folder.0.join(name).join(file);
            if path.try_exists()? {
                eprintln!("{} is there, the copy does not replace it", path.display());
            } else {
                folder.put(&format!("{name}/{file}"), text.clone().into_bytes()).await?;
            }
        }
    }
    Ok(())
}

async fn register(app: &Arc<App>, who: &str, n: New) -> Out {
    let p = panel(app)?;
    let _one = app.migrating.lock().await;
    if !good_name(&n.name) {
        return Err(Error::field("name", "is lowercase letters, digits and -"));
    }
    let known = all(app).await?;
    if known.iter().any(|i| i.name == n.name) {
        return Err(Error::field("name", "is already taken"));
    }
    let (i, made) = if n.url.is_empty() {
        let (i, made) = make(app, p, &known, n).await?;
        (i, Some(made))
    } else {
        (join(app, &n).await?, None)
    };
    let row = app
        .db
        .admin(
            "insert into _instances (id, name, url, host, port, database, key, wanted, created_at) values ($1, $2, $3, $4, $5, $6, $7, 1, $8)",
            &[
                i.id.clone().into(),
                i.name.clone().into(),
                i.url.clone().into(),
                i.host.as_ref().map(Host::to_string).into(),
                i.port.into(),
                i.database.clone().into(),
                seal(app, &i.key).into(),
                i.created_at.into(),
            ],
        )
        .await;
    if let Err(e) = row {
        // An error may also come after the row was written.
        if let Some(m) = made
            && all(app).await.is_ok_and(|l| l.iter().all(|x| x.id != i.id))
        {
            m.undo().await;
        }
        return Err(e.into());
    }
    let host = i.host.as_ref().map(Host::to_string);
    app.audit(who, "instance.add", &i.name, json!({ "url": i.url, "host": host, "database": i.database })).await?;
    if i.host.is_some() {
        begin(app, &i, "start", Limits::default())?;
    }
    Ok(Json(json!({ "id": i.id, "url": i.url })))
}

async fn join(app: &App, n: &New) -> Result<Instance> {
    let url = n.url.trim().trim_end_matches('/').to_string();
    if !crate::http::safe_address(&url) {
        return Err(Error::field("url", "must start with https://"));
    }
    let (id, key) =
        n.code.trim().split_once('.').ok_or_else(|| Error::field("code", "is what `velesdb panel code` prints"))?;
    let i = Instance {
        id: id.into(),
        key: key.into(),
        name: n.name.clone(),
        url,
        host: None,
        port: None,
        database: String::new(),
        wanted: true,
        created_at: now_ms(),
    };
    send(app, &i, i.ask("state", "")).await.map_err(|e| Error::field("url", format!("{e:#}")))?;
    Ok(i)
}

/// A test server asks no resolver: only names under `.invalid` are unknown to it.
/// A resolver too slow to answer says nothing about the record.
async fn resolves(app: &App, name: &str) -> bool {
    if app.config.test_services {
        return !name.ends_with(".invalid");
    }
    let found = tokio::time::timeout(Duration::from_secs(5), tokio::net::lookup_host((name, 443)));
    !matches!(found.await, Ok(Err(_)))
}

/// Writes the compose file of a new instance, and makes its database on a shared server.
async fn make(app: &App, p: &Panel, known: &[Instance], mut n: New) -> Result<(Instance, Made)> {
    let host = p.setup.hosts.iter().find(|h| h.to_string() == n.host);
    let host = host.ok_or_else(|| Error::field("host", "is not one of this panel"))?;
    let port = (*host == Host::Docker).then(|| free_port(known)).transpose()?;

    let typed = n.address.trim().trim_end_matches('/');
    let url = match port {
        _ if !typed.is_empty() => typed.to_string(),
        None if p.setup.address.contains("{port}") => {
            return Err(Error::field("address", "is needed, like https://shop.example.com"));
        }
        _ => p.setup.address.replace("{name}", &n.name).replace("{port}", &port.unwrap_or_default().to_string()),
    };
    let at = reqwest::Url::parse(&url).ok().filter(|u| crate::http::safe_address(&url) && u.path() == "/");
    let at = at.filter(|u| u.query().is_none() && u.fragment().is_none());
    let at = at.ok_or_else(|| Error::field("address", "is like https://shop.example.com"))?;
    if port.is_none() && (at.scheme() != "https" || at.port().is_some() || at.domain().is_none()) {
        return Err(Error::field("address", "is https:// and a domain, without a port"));
    }
    if known.iter().any(|i| i.url == url) {
        return Err(Error::field("address", "is already taken"));
    }
    // Nothing is made yet: a name without a record would fail only after the image is pulled.
    if let Some(name) = at.domain().filter(|d| d.rsplit('.').next() != Some("localhost"))
        && !resolves(app, name).await
    {
        return Err(Error::field("address", "does not resolve, check its DNS record"));
    }

    let image = if n.image.trim().is_empty() { p.setup.image.as_str() } else { n.image.trim() };
    // Uncloud fills templates in `{{ }}` here.
    if !image.chars().all(|c| c.is_ascii_alphanumeric() || "./:@_-".contains(c)) {
        return Err(Error::field("image", "is like ghcr.io/name/image:tag"));
    }
    if !n.machine.is_empty() && (port.is_some() || !plain(&n.machine)) {
        return Err(Error::field("machine", "is the name of a machine of the cluster"));
    }
    let limits = Limits { memory_mb: n.memory_mb, cpus: n.cpus, disk_mb: n.disk_mb };
    limits.check(false)?;
    crate::admin::changed(&Settings::default(), &n.settings)?;
    let mut settings = n.settings.clone();
    settings.entry("name").or_insert_with(|| n.name.clone().into());

    let database = match n.database.as_str() {
        "sqlite" => "SQLite",
        "postgres" => "Postgres",
        "shared" => SHARED,
        "existing" => {
            check_database(&n.database_url)?;
            "Existing Postgres"
        }
        _ => return Err(Error::field("database", "is sqlite, postgres, shared or existing")),
    };
    let i = Instance {
        id: uuid::Uuid::now_v7().to_string(),
        name: n.name.clone(),
        url,
        host: Some(host.clone()),
        port,
        database: database.into(),
        key: crypto::token("vp"),
        wanted: true,
        created_at: now_ms(),
    };
    let dir = p.folder.join(&i.name);
    if dir.exists() {
        return Err(Error::field("name", "has a folder already"));
    }
    let database = match i.shared() {
        Some(name) => {
            let s =
                server(app).await?.ok_or_else(|| Error::field("database", "needs a Postgres server, add it first"))?;
            if port.is_none() && local(&s) {
                return Err(Error::field("database", "is on localhost of the panel, the cluster cannot reach it"));
            }
            let fail = |e| Error::field("database", format!("{e:#}"));
            n.database_url = give_database(&s, &name).await.map_err(fail)?;
            Some((s, name))
        }
        None => None,
    };
    let image = if n.image.trim().is_empty() { p.setup.image.as_str() } else { n.image.trim() };
    let text = compose(&i, at.host_str().unwrap_or(""), image, &Value::Object(settings).to_string(), &n);
    let mut made = Made { folder: None, database };
    if let Err(e) = save(&dir, &text) {
        made.undo().await;
        return Err(anyhow::Error::from(e).context(format!("cannot write {}", dir.display())).into());
    }
    made.folder = Some(dir.clone());
    if limits != Limits::default()
        && let Err(e) =
            replace(&dir.join(LIMITS), &limits.file(&i.services().into_iter().map(|s| (s, false)).collect::<Vec<_>>()))
    {
        made.undo().await;
        return Err(anyhow::Error::from(e).context(format!("cannot write {}", dir.display())).into());
    }
    Ok((i, made))
}

/* the Postgres server of the team */

#[derive(Deserialize)]
struct Server {
    /// With the login of an administrator. Empty forgets the server.
    url: String,
}

fn parse_server(url: &str) -> Result<tokio_postgres::Config> {
    let known = url.starts_with("postgres://") || url.starts_with("postgresql://");
    let cfg: Option<tokio_postgres::Config> = url.parse().ok().filter(|_| known);
    let one = |c: &tokio_postgres::Config| {
        matches!(c.get_hosts(), [tokio_postgres::config::Host::Tcp(_)]) && c.get_hostaddrs().is_empty()
    };
    let mut cfg =
        cfg.filter(one).ok_or_else(|| Error::field("url", "is like postgres://admin:password@host:5432/postgres"))?;
    if cfg.get_dbname().is_none() {
        cfg.dbname("postgres");
    }
    cfg.connect_timeout(Duration::from_secs(10));
    Ok(cfg)
}

async fn server(app: &App) -> Result<Option<tokio_postgres::Config>> {
    match app.state("postgres").await?.filter(|s| !s.is_empty()) {
        Some(s) => parse_server(&unseal(app, &s)?).map(Some),
        None => Ok(None),
    }
}

/// The host as an address writes it, and the port.
fn place(c: &tokio_postgres::Config) -> (String, u16) {
    let host = match c.get_hosts() {
        [tokio_postgres::config::Host::Tcp(h)] if h.contains(':') => format!("[{h}]"),
        [tokio_postgres::config::Host::Tcp(h)] => h.clone(),
        _ => String::new(),
    };
    (host, c.get_ports().first().copied().unwrap_or(5432))
}

/// All that anybody is told about the server.
fn at(c: &tokio_postgres::Config) -> String {
    let (host, port) = place(c);
    format!("{host}:{port}")
}

fn local(c: &tokio_postgres::Config) -> bool {
    c.get_hosts().iter().any(near)
}

async fn connect(c: &tokio_postgres::Config) -> anyhow::Result<deadpool_postgres::Object> {
    let pool = crate::db::pool_of(c.clone())?;
    let why = |e| match e {
        // Without its reason the error of a pool says nothing.
        deadpool_postgres::PoolError::Backend(e) => anyhow::Error::from(e),
        e => e.into(),
    };
    pool.get().await.map_err(|e| why(e).context(format!("Postgres at {} does not let the panel in", at(c))))
}

async fn set_server(State(app): St, c: Caller, Body2(n): Body2<Server>) -> Out {
    let who = crate::admin::careful(&c, "owner")?;
    panel(&app)?;
    let url = n.url.trim();
    let (sealed, place, vectors) = if url.is_empty() {
        (String::new(), None, "")
    } else {
        let s = parse_server(url)?;
        let vectors = able(&s).await.map_err(|e| Error::field("url", format!("{e:#}")))?;
        (seal(&app, url), Some(at(&s)), vectors)
    };
    app.put_state("postgres", &sealed).await?;
    app.put_state("postgres_vectors", vectors).await?;
    app.audit(&who.user, "panel.postgres", place.as_deref().unwrap_or(""), json!({})).await?;
    Ok(Json(json!({ "postgres": place, "vectors": vectors })))
}

/// Fails when the server or the login does not do, and says what the instances will miss.
async fn able(s: &tokio_postgres::Config) -> anyhow::Result<&'static str> {
    let sql = "select current_setting('server_version_num')::int, rolsuper or rolcreatedb and rolcreaterole, rolsuper from pg_roles where rolname = current_user";
    let c = connect(s).await?;
    let r = c.query_one(sql, &[]).await.map_err(crate::db::DbError::from)?;
    // Before 16 whoever may create roles may also change the password of any other instance.
    ensure!(r.get::<_, i32>(0) >= 160_000, "Postgres 16 or newer is needed to keep instances apart");
    ensure!(r.get::<_, bool>(1), "this login must be a superuser, or have createdb and createrole");
    let sql = "select superuser and not trusted from pg_available_extension_versions v join pg_available_extensions e
               on e.name = v.name and e.default_version = v.version where e.name = 'vector'";
    let hard = c.query_opt(sql, &[]).await.map_err(crate::db::DbError::from)?.map(|r| r.get::<_, bool>(0));
    Ok(match hard {
        None => "This server has no pgvector, so its instances cannot have vector fields.",
        Some(true) if !r.get::<_, bool>(2) => {
            "This login is not a superuser and may be unable to turn pgvector on. Vector fields of an instance then need a superuser once."
        }
        Some(_) => "",
    })
}

/// Makes a database with an owner of its own and gives the address for the instance.
async fn give_database(s: &tokio_postgres::Config, name: &str) -> anyhow::Result<String> {
    let c = connect(s).await?;
    let password = crypto::hex(&crypto::random::<24>());
    let role = crate::sql::ident(name);
    let run = async |sql: &str| c.batch_execute(sql).await.map_err(crate::db::DbError::from);
    // Only a member may give a database to another role, and a superuser counts as one.
    let own = "select rolsuper from pg_roles where rolname = current_user";
    let member = if c.query_one(own, &[]).await.map_err(crate::db::DbError::from)?.get(0) {
        String::new()
    } else {
        format!("grant {role} to current_user with inherit true, set true;")
    };
    let [app, reader, direct] = helpers(name);
    // The instance makes roles itself: for people, for SQL of the studio and for database logins. The three with known
    // names appear together with their owner: another instance that makes one first would get in through it.
    run(&format!(
        "begin; create role {role} login createrole nosuperuser nocreatedb noreplication nobypassrls password '{password}';
         {member} set local role {role}; create role {app}; create role {reader}; create role {direct}; commit"
    ))
    .await?;
    // Nobody may connect until public has lost its right to: a session that is already inside would stay.
    let made =
        format!("create database {role} owner {role} template template0 encoding 'UTF8' allow_connections false");
    if let Err(e) = run(&made).await {
        take_back(&c, name, false).await;
        return Err(e.into());
    }
    if let Err(e) = fill(&c, s, name).await {
        take_back(&c, name, true).await;
        return Err(e);
    }
    let (host, port) = place(s);
    let host = if local(s) { "host.docker.internal".into() } else { host };
    let mode = if crate::db::ssl_mode(s) == tokio_postgres::config::SslMode::Disable { "disable" } else { "require" };
    Ok(format!("postgres://{name}:{password}@{host}:{port}/{name}?sslmode={mode}"))
}

/// The roles that an instance expects next to its own.
fn helpers(name: &str) -> [String; 3] {
    let app = format!("{name}_app");
    [&app, &crate::db::reader_of(&app), &crate::db::direct_of(&app)].map(|r| crate::sql::ident(r))
}

async fn fill(c: &tokio_postgres::Client, s: &tokio_postgres::Config, name: &str) -> anyhow::Result<()> {
    let db = crate::sql::ident(name);
    let run =
        async |c: &tokio_postgres::Client, sql: &str| c.batch_execute(sql).await.map_err(crate::db::DbError::from);
    run(c, &format!("revoke all on database {db} from public")).await?;
    run(c, &format!("alter database {db} allow_connections true")).await?;

    let mut inside = s.clone();
    inside.dbname(name);
    let c = connect(&inside).await?;
    // Only a superuser may take these away, so the instance cannot do it itself.
    run(&c, "revoke execute on function lo_create(oid), lo_creat(int), lo_from_bytea(oid, bytea) from public").await?;
    let sql = "select 1 from pg_available_extensions where name = 'vector'";
    if c.query_opt(sql, &[]).await.map_err(crate::db::DbError::from)?.is_some()
        && let Err(e) = run(&c, crate::migrate::PGVECTOR).await
    {
        // A project without vectors works all the same, and a migration that needs them says what to do.
        tracing::warn!("{name} has no pgvector: {e}");
    }
    Ok(())
}

/// Only for what was made a moment ago and what no instance has seen.
async fn take_back(c: &tokio_postgres::Client, name: &str, database: bool) {
    let role = crate::sql::ident(name);
    let run = async |sql: String| {
        if let Err(e) = c.batch_execute(&sql).await {
            tracing::warn!("{name} stays on the Postgres server: {}", crate::db::DbError::from(e));
        }
    };
    if database {
        // By force: the session that filled it may still be closing.
        run(format!("drop database {role} with (force)")).await;
    }
    // A neighbour may have granted something to a role, and a role with rights cannot be dropped. One must not keep the rest.
    for r in helpers(name).iter().chain([&role]) {
        if c.batch_execute(&format!("drop role {r}")).await.is_err() {
            run(format!("drop owned by {r}; drop role {r}")).await;
        }
    }
}

/// What `make` left outside the table of instances.
struct Made {
    folder: Option<PathBuf>,
    database: Option<(tokio_postgres::Config, String)>,
}

impl Made {
    async fn undo(self) {
        if let Some(f) = self.folder
            && let Err(e) = std::fs::remove_dir_all(&f)
        {
            tracing::warn!("{} stays: {e}", f.display());
        }
        if let Some((s, name)) = self.database {
            match connect(&s).await {
                Ok(c) => take_back(&c, &name, true).await,
                Err(e) => tracing::warn!("{name} stays on the Postgres server: {e:#}"),
            }
        }
    }
}

/// The machine of the panel itself.
fn near(h: &tokio_postgres::config::Host) -> bool {
    match h {
        tokio_postgres::config::Host::Tcp(h) => {
            h == "localhost" || h.parse::<std::net::IpAddr>().is_ok_and(|a| a.is_loopback())
        }
        tokio_postgres::config::Host::Unix(_) => true,
    }
}

/// Passwords and the key of the instance are in the file.
fn save(dir: &File, text: &str) -> std::io::Result<()> {
    let make = |all, dir: &File| std::fs::DirBuilder::new().recursive(all).mode(0o700).create(dir);
    make(true, dir.parent().unwrap_or(dir))?;
    make(false, dir)?;
    let file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(dir.join(FILE));
    let done = file.and_then(|mut f| f.write_all(text.as_bytes()));
    if done.is_err() {
        std::fs::remove_dir_all(dir)?;
    }
    done
}

fn free_port(known: &[Instance]) -> Result<i64> {
    let from = known.iter().filter_map(|i| i.port).max().map_or(FIRST_PORT, |p| p + 1);
    (from..=60_000)
        .find(|p| std::net::TcpListener::bind(("127.0.0.1", *p as u16)).is_ok())
        .ok_or_else(|| Error::internal("no free port"))
}

fn check_database(url: &str) -> Result<()> {
    let known = url.starts_with("postgres://") || url.starts_with("postgresql://");
    let c: tokio_postgres::Config = url
        .parse()
        .ok()
        .filter(|_| known)
        .ok_or_else(|| Error::field("database_url", "is like postgres://user:password@host/name"))?;
    if c.get_hosts().is_empty() || c.get_hosts().iter().any(near) {
        return Err(Error::field(
            "database_url",
            "must not be localhost, that is the container itself. This machine is host.docker.internal",
        ));
    }
    Ok(())
}

/// JSON strings are YAML strings. Compose reads a single `$` as a variable.
fn quoted(s: &str) -> String {
    json!(s).to_string().replace('$', "$$")
}

fn compose(i: &Instance, domain: &str, image: &str, settings: &str, n: &New) -> String {
    let (base, docker) = (i.base(), i.port.is_some());
    let password = crypto::hex(&crypto::random::<24>());
    let mut env = vec![
        ("VELESDB_URL", i.url.clone()),
        ("VELESDB_TRUST_PROXY", "true".into()),
        ("VELESDB_PANEL_CODE", format!("{}.{}", i.id, i.key)),
        ("VELESDB_SETTINGS", settings.into()),
    ];
    if n.example {
        env.push(("VELESDB_EXAMPLE", "true".into()));
    }
    match i.database.as_str() {
        // The network between the two is private: one project on Docker, WireGuard on Uncloud.
        "Postgres" => env.push((
            "VELESDB_DATABASE",
            format!("postgres://velesdb:{password}@{base}-db:5432/velesdb?sslmode=disable"),
        )),
        "Existing Postgres" | SHARED => env.push(("VELESDB_DATABASE", n.database_url.trim().into())),
        _ => {}
    }

    let mut same = String::from("    init: true\n");
    if docker {
        same += "    restart: unless-stopped\n    security_opt: [\"no-new-privileges:true\"]\n    logging: { driver: local }\n";
        // Threads count too, and Tokio alone may start 512. Uncloud has no such limit.
        same += "    pids_limit: 1024\n";
    }
    if !n.machine.is_empty() {
        same += &format!("    x-machines: [{}]\n", quoted(&n.machine));
    }

    let mut t = format!("services:\n  {base}:\n    image: {}\n    environment:\n", quoted(image));
    for (k, v) in env {
        t += &format!("      {k}: {}\n", quoted(&v));
    }
    t += "    volumes: [\"data:/data\"]\n    cap_drop: [ALL]\n";
    t += &match i.port {
        Some(p) => {
            format!("    ports: [\"127.0.0.1:{p}:8090\"]\n    extra_hosts: [\"host.docker.internal:host-gateway\"]\n")
        }
        None => format!("    x-ports: [{}]\n", quoted(&format!("{domain}:8090/https"))),
    };
    let own = i.database == "Postgres";
    if own {
        t += &format!("    depends_on:\n      {base}-db: {{ condition: service_healthy }}\n");
    }
    t += &same;
    if own {
        t += &format!(
            "  {base}-db:\n    image: {POSTGRES}\n    environment:\n      POSTGRES_USER: velesdb\n      POSTGRES_DB: velesdb\n      POSTGRES_PASSWORD: {password}\n    volumes: [\"db:/var/lib/postgresql\"]\n    healthcheck:\n      test: [CMD, pg_isready, -h, 127.0.0.1, -U, velesdb]\n      interval: 3s\n      retries: 20\n{same}"
        );
    }
    t += "volumes:\n";
    for (key, name) in ["data", "db"].into_iter().zip(i.volumes()) {
        t += &format!("  {key}: {{ name: {name} }}\n");
    }
    t
}

/// Works behind the answer: a proxy would not wait for an image to be pulled.
fn begin(app: &Arc<App>, i: &Instance, act: &'static str, new: Limits) -> Result<()> {
    {
        let mut work = panel(app)?.work.lock().expect("not poisoned");
        if matches!(work.get(&i.id), Some(Work::Busy(..))) {
            return Err(Error::conflict("busy", format!("{} is still working, wait until it is done", i.name)));
        }
        work.insert(i.id.clone(), Work::Busy(act, None));
    }
    let (app, i) = (app.clone(), i.clone());
    tokio::spawn(async move {
        let done = carry_out(&app, &i, act, new).await;
        let Some(p) = &app.panel else { return };
        let mut work = p.work.lock().expect("not poisoned");
        match done {
            Ok(()) => drop(work.remove(&i.id)),
            Err(e) => {
                tracing::error!("instance {}, {act}: {e:#}", i.name);
                let step = match work.get(&i.id) {
                    Some(Work::Busy(_, step)) => *step,
                    _ => None,
                };
                work.insert(i.id, Work::Failed(format!("{e:#}"), step));
            }
        }
    });
    Ok(())
}

async fn carry_out(app: &App, i: &Instance, act: &str, new: Limits) -> anyhow::Result<()> {
    let (Some(p), Some(host)) = (&app.panel, &i.host) else { bail!("this instance runs on its own") };
    let (dir, base, services) = (p.folder.join(&i.name), i.base(), i.services());
    if act == "limits" {
        return relimit(app, i, host, &dir, new).await;
    }
    // The row says it before the work: a panel that dies in the middle must not call it running.
    let wanted = i64::from(act == "start" || act == "restart");
    app.db.admin("update _instances set wanted = $1 where id = $2", &[wanted.into(), i.id.clone().into()]).await?;
    match act {
        "stop" => host.stop(&dir, &base, &services).await,
        "remove" => {
            host.remove(&dir, &base, &services).await?;
            std::fs::rename(&dir, p.folder.join(kept(i))).with_context(|| format!("cannot move {}", dir.display()))?;
            app.db.admin("delete from _instances where id = $1", &[i.id.clone().into()]).await?;
            Ok(())
        }
        _ => start_up(app, i, host, &dir, act == "restart").await,
    }
}

fn at_step(app: &App, i: &Instance, step: &'static str) {
    let Some(p) = &app.panel else { return };
    if let Some(Work::Busy(_, at)) = p.work.lock().expect("not poisoned").get_mut(&i.id) {
        *at = Some(step);
    }
}

/// Starts the instance and waits until it answers.
async fn start_up(app: &App, i: &Instance, host: &Host, dir: &File, again: bool) -> anyhow::Result<()> {
    // `compose.yaml` may have lost or got back a service since the limits were written.
    if let Some(limits) = read_limits(dir)? {
        write_limits(dir, i, limits)?;
    }
    at_step(app, i, "containers");
    host.up(dir, &i.base(), again).await?;
    at_step(app, i, "answer");
    answer(app, i, host, dir).await
}

/// A container that is up does not answer yet, so whoever brings one up waits here before the work is done.
async fn answer(app: &App, i: &Instance, host: &Host, dir: &File) -> anyhow::Result<()> {
    let mut last = None;
    for _ in 0..60 {
        match send(app, i, i.ask("state", "")).await {
            Ok(_) => return Ok(()),
            Err(e) => last = Some(e),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let log = host.logs(dir, &i.base()).await;
    bail!("{}\n{log}", last.map(|e| format!("{e:#}")).unwrap_or_default())
}

/// Writes the panel's limits over `compose.yaml`, and takes them back when the instance does not take them: what the
/// panel shows is what is in force.
async fn relimit(app: &App, i: &Instance, host: &Host, dir: &File, new: Limits) -> anyhow::Result<()> {
    let old = read_limits(dir)?;
    let now = new.over(old.unwrap_or_default());
    // Containers take new limits when they are made again, and naming one again repairs a change that was cut short.
    let again = i.wanted && (new.memory_mb.is_some() || new.cpus.is_some());
    write_limits(dir, i, now)?;
    let mut done = host.check(dir, &i.base()).await;
    // A file that Compose refuses has touched no container.
    let started = again && done.is_ok();
    if started {
        done = start_up(app, i, host, dir, true).await;
    }
    if done.is_err() {
        match old {
            Some(old) => write_limits(dir, i, old)?,
            None => std::fs::remove_file(dir.join(LIMITS))?,
        }
        // Not `start_up`: the step shown is the one where the new limits failed.
        if started {
            let back = async {
                host.up(dir, &i.base(), true).await?;
                answer(app, i, host, dir).await
            };
            if let Err(e) = back.await {
                done = done.map_err(|why| anyhow!("{why:#}\nThe old limits do not bring it back either: {e:#}"));
            }
        }
    }
    done
}

fn kept(i: &Instance) -> String {
    format!("removed-{}", i.base())
}

async fn open(State(app): St, c: Caller, Path(id): Path<String>) -> Out {
    let who = crate::admin::admin(&c, "viewer")?;
    panel(&app)?;
    let i = find(&app, &id).await?;
    let (me, _) = c.signed_in()?;
    let text = |k: &str| me.user.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let token = i.order("enter", &text("email"), &text("name"), who.admin.as_deref().unwrap_or("viewer"));
    app.audit(&who.user, "instance.open", &i.name, json!({})).await?;
    Ok(Json(json!({ "url": format!("{}/auth/panel?token={token}", i.url) })))
}

async fn act(State(app): St, c: Caller, Path((id, act)): Path<(String, String)>) -> Result<StatusCode> {
    let who = crate::admin::careful(&c, "developer")?;
    panel(&app)?;
    let i = find(&app, &id).await?;
    if i.host.is_none() {
        return Err(Error::bad("this instance runs on its own"));
    }
    let act = ["start", "stop", "restart"].into_iter().find(|a| *a == act).ok_or_else(Error::not_found)?;
    begin(&app, &i, act, Limits::default())?;
    app.audit(&who.user, &format!("instance.{act}"), &i.name, json!({})).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn set_limits(
    State(app): St,
    c: Caller,
    Path(id): Path<String>,
    Body2(new): Body2<Limits>,
) -> Result<StatusCode> {
    let who = crate::admin::careful(&c, "owner")?;
    panel(&app)?;
    new.check(true)?;
    let i = find(&app, &id).await?;
    if i.host.is_none() {
        return Err(Error::bad("this instance runs on its own"));
    }
    if new == Limits::default() {
        return Ok(StatusCode::NO_CONTENT);
    }
    begin(&app, &i, "limits", new)?;
    app.audit(&who.user, "instance.limits", &i.name, json!(new)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Data is never deleted here: the volumes and a database on a shared server stay, the folder moves aside, and a person clears them by hand.
async fn remove(State(app): St, c: Caller, Path(id): Path<String>) -> Out {
    let who = crate::admin::careful(&c, "owner")?;
    panel(&app)?;
    let i = find(&app, &id).await?;
    let mut left = json!({ "folder": null, "volumes": [], "database": null });
    if i.host.is_some() {
        begin(&app, &i, "remove", Limits::default())?;
        left = json!({ "folder": panel(&app)?.folder.join(kept(&i)), "volumes": i.volumes(), "database": i.shared() });
    } else {
        app.db.admin("delete from _instances where id = $1", &[id.into()]).await?;
    }
    app.audit(&who.user, "instance.remove", &i.name, left.clone()).await?;
    Ok(Json(left))
}

/// What instances know a person by, when this server is a panel.
pub async fn address(app: &App, user: &str) -> Result<Option<String>> {
    if app.panel.is_none() {
        return Ok(None);
    }
    let r = app.db.admin_read("select \"email\" from \"users\" where \"id\" = $1", &[user.into()]).await?;
    Ok(r.first().and_then(|r| r[0].opt()))
}

/// Takes a person out of every instance. Call it while the person still exists here.
pub async fn dismiss(app: &App, user: &str) -> Result<()> {
    match address(app, user).await? {
        Some(e) => dismiss_address(app, &e).await,
        None => Ok(()),
    }
}

pub async fn dismiss_address(app: &App, email: &str) -> Result<()> {
    for i in all(app).await? {
        jobs::add(app, "dismiss", &json!({ "instance": i.id, "email": email }), 0, None).await?;
    }
    Ok(())
}

pub async fn dismiss_job(app: &App, p: &Value) -> anyhow::Result<()> {
    let i = all(app).await?.into_iter().find(|i| p["instance"] == i.id.as_str());
    let Some(i) = i else { return Ok(()) };
    send(app, &i, i.ask("drop", p["email"].as_str().unwrap_or(""))).await.map(drop)
}

pub const TABLE: &str = "create table if not exists _instances (
   id text primary key, name text not null unique, url text not null, host text, port bigint, database text not null,
   key text not null, wanted bigint not null, created_at bigint not null)";

pub async fn start(app: &App) -> anyhow::Result<()> {
    if app.panel.is_some() {
        app.db.admin(TABLE, &[]).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instance(port: Option<i64>, database: &str) -> Instance {
        Instance {
            id: "01a2c10e-0587-775d-a464-97e8b0abcdef".into(),
            name: "shop".into(),
            url: "https://shop.example.com".into(),
            host: Some(if port.is_some() { Host::Docker } else { Host::Uncloud("prod".into()) }),
            port,
            database: database.into(),
            key: "k".into(),
            wanted: true,
            created_at: 0,
        }
    }

    #[test]
    fn weighing_follows_links_and_passes_what_it_cannot_read() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let (dir, far) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (data, locked) = (dir.path().to_path_buf(), dir.path().join("lost+found"));
        std::fs::write(data.join("db"), [0; 10]).unwrap();
        std::fs::write(far.path().join("copy"), [0; 100]).unwrap();
        symlink(far.path(), data.join("backups")).unwrap();
        symlink(&data, data.join("loop")).unwrap();
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // The database is named again, as a path of its own.
        assert_eq!(weigh(vec![data.clone(), data.join("db"), data.join("gone")]), 110);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[tokio::test]
    async fn a_failed_attempt_takes_back_only_what_it_made() {
        let Ok(url) = std::env::var("VELESDB_TEST_PG") else {
            return eprintln!("skipped: VELESDB_TEST_PG is not set");
        };
        let s = parse_server(&url).unwrap();
        let c = connect(&s).await.unwrap();
        let name = format!("velesdb_old_{}", crypto::hex(&crypto::random::<6>()));
        let count = async |sql: &str| c.query_one(sql, &[&name]).await.unwrap().get::<_, i64>(0);
        let databases = "select count(*) from pg_database where datname = $1";
        let roles = "select count(*) from pg_roles where starts_with(rolname, $1)";
        c.batch_execute(&format!("create database {name}")).await.unwrap();
        let e = give_database(&s, &name).await.unwrap_err();
        assert!(format!("{e:#}").contains("already exists"), "{e:#}");
        assert_eq!((count(databases).await, count(roles).await), (1, 0));
        c.batch_execute(&format!("drop database {name}")).await.unwrap();

        // A role that was there before also stays.
        c.batch_execute(&format!("create role {name}_app")).await.unwrap();
        give_database(&s, &name).await.unwrap_err();
        assert_eq!((count(databases).await, count(roles).await), (0, 1));
        c.batch_execute(&format!("drop role {name}_app")).await.unwrap();

        // A right that a neighbour gave to the new roles does not keep them.
        give_database(&s, &name).await.unwrap();
        let near = format!("near_{}", &name[12..]);
        c.batch_execute(&format!("create database {near}")).await.unwrap();
        c.batch_execute(&format!("grant connect on database {near} to {name}, {name}_app")).await.unwrap();
        take_back(&c, &name, true).await;
        assert_eq!((count(databases).await, count(roles).await), (0, 0));
        c.batch_execute(&format!("drop database {near}")).await.unwrap();
    }

    #[test]
    fn a_compose_file_fits_its_host() {
        let n = New { machine: "one".into(), ..New::default() };
        let cloud = compose(&instance(None, "Postgres"), "shop.example.com", "velesdb:1", "{}", &n);
        for part in [
            "x-ports: [\"shop.example.com:8090/https\"]",
            "x-machines: [\"one\"]",
            "  velesdb-shop-abcdef-db:\n    image: pgvector/pgvector:0.8.3-pg18",
            "@velesdb-shop-abcdef-db:5432/velesdb?sslmode=disable",
            "  db: { name: velesdb-shop-abcdef-db }",
        ] {
            assert!(cloud.contains(part), "{part}\n{cloud}");
        }
        for part in ["\n    ports:", "security_opt", "restart", "extra_hosts", "pids_limit"] {
            assert!(!cloud.contains(part), "{part}\n{cloud}");
        }
        let near = compose(&instance(Some(18_100), "SQLite"), "", "velesdb:1", "{}", &New::default());
        assert!(near.contains("ports: [\"127.0.0.1:18100:8090\"]"), "{near}");
        assert!(!near.contains("postgres") && !near.contains("x-ports"), "{near}");
        assert!(near.contains("\n    pids_limit: 1024\n"), "{near}");
    }

    #[test]
    fn the_file_of_limits_names_every_service() {
        let services: Vec<_> = instance(Some(18_100), "Postgres").services().into_iter().zip([false, true]).collect();
        let first = Limits { memory_mb: Some(512), cpus: None, disk_mb: Some(1000) };
        let text = first.file(&services);
        assert_eq!(Limits::read(&text), first);
        // The second form only where `compose.yaml` has it already.
        assert_eq!((text.matches("mem_limit: 512m").count(), text.matches("memory: 512m").count()), (2, 1), "{text}");

        // What is not named stays, and 0 is a value of its own.
        let now = Limits { memory_mb: Some(0), cpus: Some(1.5), disk_mb: None }.over(first);
        assert_eq!(now, Limits { memory_mb: Some(0), cpus: Some(1.5), disk_mb: Some(1000) });
        assert_eq!(Limits::read(&now.file(&services)), now);

        let disk = Limits { disk_mb: Some(100), ..Limits::default() }.file(&services);
        assert!(!disk.contains("services"), "{disk}");
        assert!(now.check(true).is_ok() && now.check(false).is_err());
    }

    #[test]
    fn the_limits_follow_the_services_of_the_file() {
        let (i, dir) = (instance(Some(18_100), "Postgres"), tempfile::tempdir().unwrap());
        let (base, db) = (i.base(), format!("{}-db", i.base()));
        let file = |text: String| std::fs::write(dir.path().join(FILE), text).unwrap();
        let long = "    deploy:\n      resources:\n        limits:\n          pids: 1\n";
        file(format!("\u{feff}services:\n  {base}: # main\n    image: a\n  {db}: &db\n    image: b\n{long}"));
        assert_eq!(present(dir.path(), &i).unwrap(), [(base.clone(), false), (db.clone(), true)]);
        // The database moved elsewhere: a limit for it would be a service without an image.
        file(format!("services:\n  {base}: {{ image: a, environment: {{ DB: {db} }} }}\n"));
        assert_eq!(present(dir.path(), &i).unwrap(), [(base.clone(), false)]);
        file("services:\n  other:\n    image: a\n".into());
        assert!(present(dir.path(), &i).is_err());
    }

    #[test]
    fn only_what_makes_containers_loads_the_limits() {
        let cloud = Host::Uncloud("prod".into()).up_args(true, true);
        assert!(cloud.ends_with(&["-f", "compose.yaml", "-f", "limits.yaml"]), "{cloud:?}");
        assert_eq!(Host::Docker.up_args(true, false), ["-f", "limits.yaml", "up", "-d"]);
        assert!(!Host::Uncloud("prod".into()).up_args(false, false).contains(&"limits.yaml"));
    }

    #[test]
    fn a_value_cannot_leave_its_place_in_the_file() {
        let n = New { database_url: "postgres://a:p$x\"\n  evil: 1@db/x".into(), ..New::default() };
        let t = compose(&instance(Some(1), "Existing Postgres"), "", "velesdb:1", "{}", &n);
        assert!(t.contains(r#"VELESDB_DATABASE: "postgres://a:p$$x\"\n  evil: 1@db/x""#), "{t}");
    }

    #[test]
    fn a_cluster_that_is_not_known_is_no_missing_service() {
        assert!(gone("uc: Error: service 'shop-db' not found"));
        assert!(!gone("uc: Error: connect to cluster: cluster context 'gone' not found in the Uncloud config"));
    }

    #[test]
    fn an_error_has_no_colours() {
        assert_eq!(tail("\u{1b}[2mContainer \u{1b}[ma-1\u{1b}[1;38;5;152m on b\u{1b}[m\n\n"), "Container a-1 on b");
    }

    #[test]
    fn a_host_is_never_a_flag() {
        assert_eq!("docker".parse::<Host>(), Ok(Host::Docker));
        assert_eq!("prod-1".parse::<Host>(), Ok(Host::Uncloud("prod-1".into())));
        assert!("--connect=x".parse::<Host>().is_err() && "".parse::<Host>().is_err());
    }

    #[test]
    fn an_order_works_only_for_its_instance_and_in_time() {
        let l = Link { id: "a".into(), key: "k".into() };
        let o = Order {
            to: "a".into(),
            what: "enter".into(),
            until: 1_000,
            once: "x".into(),
            email: String::new(),
            name: String::new(),
            role: String::new(),
        };
        let t = sign("k", &o);
        assert!(check(&l, &t, 500).is_some());
        assert!(check(&l, &t, 1_000).is_none());
        assert!(check(&Link { id: "b".into(), key: "k".into() }, &t, 500).is_none());
        assert!(check(&Link { id: "a".into(), key: "other".into() }, &t, 500).is_none());
        assert!(check(&l, &sign("k", &Order { until: 10_000_000, ..o }), 500).is_none());
    }
}
