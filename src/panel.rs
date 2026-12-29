use crate::app::{App, Config, Settings};
use crate::auth::{self, Client, Entry};
use crate::crypto::{self, b64, unb64};
use crate::db::Who;
use crate::error::{Error, Result};
use crate::http::{Body2, Caller, St, redirect, set_cookie};
use crate::jobs;
use crate::value::{Row, iso, now_ms};
use anyhow::{Context, ensure};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path as File, PathBuf};
use std::sync::Arc;
use std::time::Duration;

type Out = Result<Json<Value>>;
const FIRST_PORT: i64 = 18_100;
const TOKEN_MS: i64 = 60_000;

/// Where instances run. A call must not wait for the instance to be ready.
pub trait Host: Send + Sync {
    fn name(&self) -> &'static str;
    /// `Err` means it is not known, which must never be read as "no".
    fn running(&self, dir: &File) -> anyhow::Result<bool>;
    fn start(&self, dir: &File, port: i64, url: &str, database: Option<&str>) -> anyhow::Result<()>;
    fn stop(&self, dir: &File) -> anyhow::Result<()>;
}

/// Processes on this machine. They outlive the panel, and a new panel finds them by their pid files.
pub struct Processes;

impl Processes {
    fn pid(dir: &File) -> anyhow::Result<Option<String>> {
        let pid = match std::fs::read_to_string(dir.join("pid")) {
            Ok(p) => p.trim().to_string(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).context("cannot read the pid file"),
        };
        if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(None);
        }
        // Slim containers have no `ps`, other systems have no `/proc`.
        let args = if File::new("/proc/self/cmdline").exists() {
            std::fs::read(format!("/proc/{pid}/cmdline"))
                .unwrap_or_default()
                .iter()
                .map(|b| if *b == 0 { b' ' } else { *b })
                .collect()
        } else {
            std::process::Command::new("ps")
                .args(["-ww", "-o", "args=", "-p", &pid])
                .output()
                .context("cannot run ps")?
                .stdout
        };
        // The system gives old numbers to new processes, so the command line must name this folder.
        let mine = String::from_utf8_lossy(&args).contains(&format!(" --data {} --listen ", dir.display()));
        Ok(mine.then_some(pid))
    }

    /// `kill` is part of every shell, but not a program of its own everywhere.
    fn signal(name: &str, pid: &str) -> anyhow::Result<()> {
        std::process::Command::new("sh")
            .args(["-c", "kill -\"$1\" \"$2\"", "sh", name, pid])
            .status()
            .context("cannot run sh")?;
        Ok(())
    }
}

impl Host for Processes {
    fn name(&self) -> &'static str {
        "processes"
    }
    fn running(&self, dir: &File) -> anyhow::Result<bool> {
        Ok(Self::pid(dir)?.is_some())
    }
    fn start(&self, dir: &File, port: i64, url: &str, database: Option<&str>) -> anyhow::Result<()> {
        use std::os::unix::process::CommandExt;
        if self.running(dir)? {
            return Ok(());
        }
        let log = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("server.log"))?;
        let mut c = std::process::Command::new(std::env::current_exe()?);
        for (k, _) in std::env::vars_os().filter(|(k, _)| k.to_string_lossy().starts_with("VELESDB_")) {
            c.env_remove(k);
        }
        if let Some(d) = database {
            c.env("VELESDB_DATABASE", d);
        }
        let mut child = c
            .arg("serve")
            .arg("--data")
            .arg(dir)
            .args(["--listen", &format!("127.0.0.1:{port}"), "--url", url, "--trust-proxy"])
            .current_dir(dir)
            .process_group(0)
            .stdin(std::process::Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()?;
        std::fs::write(dir.join("pid"), child.id().to_string())?;
        std::thread::spawn(move || child.wait());
        Ok(())
    }
    fn stop(&self, dir: &File) -> anyhow::Result<()> {
        let Some(pid) = Self::pid(dir)? else { return Ok(()) };
        Self::signal("TERM", &pid)?;
        for _ in 0..150 {
            if !self.running(dir)? {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Self::signal("KILL", &pid)
    }
}

pub struct Panel {
    /// Address of an instance, with `{name}` and `{port}`.
    pub address: String,
    pub folder: PathBuf,
    pub host: Arc<dyn Host>,
    http: reqwest::Client,
}

impl Panel {
    pub fn new(address: String, data: &File) -> anyhow::Result<Panel> {
        ensure!(
            address.contains("{name}") || address.contains("{port}"),
            "the address of instances needs {{name}} or {{port}}"
        );
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(4))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let folder = std::path::absolute(data)?.join("instances");
        Ok(Panel { address, folder, host: Arc::new(Processes), http })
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
    match auth::enter(&app, &id, &c, method, false).await? {
        Entry::In { token, .. } => {
            redirect("/studio", Some(set_cookie(&app, &token, app.settings().session_days * 86_400)))
        }
        Entry::More { mfa, .. } => redirect(&format!("/studio#mfa={mfa}"), None),
    }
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
        .route("/panel/instances/{id}", delete(remove))
        .route("/panel/instances/{id}/open", post(open))
        .route("/panel/instances/{id}/{act}", post(act))
}

struct Instance {
    id: String,
    name: String,
    url: String,
    port: Option<i64>,
    database: Option<String>,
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
    let sql = "select id, name, url, port, database, key, wanted, created_at from _instances order by name";
    app.db
        .admin_read(sql, &[])
        .await?
        .into_iter()
        .map(|r| {
            Ok(Instance {
                id: r[0].text(),
                name: r[1].text(),
                url: r[2].text(),
                port: r[3].opt().map(|_| r[3].int()),
                database: r[4].opt().map(|d| unseal(app, &d)).transpose()?,
                key: unseal(app, &r[5].text())?,
                wanted: r[6].int() != 0,
                created_at: r[7].int(),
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

/// Gives a started instance five seconds to answer, so the list does not show it as broken.
async fn ready(app: &App, i: &Instance) {
    let wait = async {
        while send(app, i, i.ask("state", "")).await.is_err() {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(5), wait).await;
}

async fn list(State(app): St, c: Caller) -> Out {
    crate::admin::admin(&c, "viewer")?;
    let p = panel(&app)?;
    let rows = all(&app).await?.into_iter().map(|i| {
        let app = app.clone();
        async move {
            let (seen, why) =
                match if i.wanted { send(&app, &i, i.ask("state", "")).await } else { Err(anyhow::anyhow!("stopped")) }
                {
                    Ok(v) => (v, None),
                    Err(e) => (Value::Null, Some(e.to_string())),
                };
            json!({
                "id": i.id, "name": i.name, "url": i.url, "port": i.port, "own": i.port.is_some(), "wanted": i.wanted,
                "database": if i.port.is_none() { "" } else if i.database.is_some() { "Postgres" } else { "SQLite" },
                "created_at": iso(i.created_at), "state": seen, "error": why,
            })
        }
    });
    let data = futures_util::future::join_all(rows).await;
    Ok(Json(json!({ "data": data, "host": p.host.name(), "version": env!("CARGO_PKG_VERSION") })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct New {
    name: String,
    /// A Postgres address. Without it the instance gets a SQLite file.
    #[serde(default)]
    database: String,
    /// For a server that already runs: its address and the code from `velesdb panel code`.
    #[serde(default)]
    url: String,
    #[serde(default)]
    code: String,
}

async fn add(State(app): St, c: Caller, Body2(n): Body2<New>) -> Out {
    let who = crate::admin::careful(&c, "owner")?;
    let p = panel(&app)?;
    let _one = app.migrating.lock().await;
    let good = n.name.len() <= 40
        && n.name.starts_with(|c: char| c.is_ascii_lowercase())
        && !n.name.ends_with('-')
        && n.name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !good {
        return Err(Error::field("name", "is lowercase letters, digits and -"));
    }
    let known = all(&app).await?;
    if known.iter().any(|i| i.name == n.name) {
        return Err(Error::field("name", "is already taken"));
    }
    let i = if n.url.is_empty() {
        let mut port = known.iter().filter_map(|i| i.port).max().map_or(FIRST_PORT, |p| p + 1);
        while std::net::TcpListener::bind(("127.0.0.1", port as u16)).is_err() {
            port += 1;
            if port > 60_000 {
                return Err(Error::internal("no free port"));
            }
        }
        let url = p.address.replace("{name}", &n.name).replace("{port}", &port.to_string());
        let dir = p.folder.join(&n.name);
        if dir.exists() {
            return Err(Error::field("name", "has a folder already"));
        }
        let database = Some(n.database.trim().to_string()).filter(|d| !d.is_empty());
        if database.as_ref().is_some_and(|d| !d.starts_with("postgres://") && !d.starts_with("postgresql://")) {
            return Err(Error::field("database", "must start with postgres://"));
        }
        let made = prepare(&dir, &n.name, &url, database.as_deref()).await;
        let code = made.map_err(|e| {
            let _ = std::fs::remove_dir_all(&dir);
            Error::field(if n.database.is_empty() { "name" } else { "database" }, e.root_cause().to_string())
        })?;
        let (id, key) = code.split_once('.').expect("made above");
        p.host.start(&dir, port, &url, database.as_deref())?;
        Instance {
            id: id.into(),
            key: key.into(),
            name: n.name,
            url,
            port: Some(port),
            database,
            wanted: true,
            created_at: now_ms(),
        }
    } else {
        let url = n.url.trim().trim_end_matches('/').to_string();
        if !crate::http::safe_address(&url) {
            return Err(Error::field("url", "must start with https://"));
        }
        let (id, key) =
            n.code.trim().split_once('.').ok_or_else(|| Error::field("code", "is what `velesdb panel code` prints"))?;
        let i = Instance {
            id: id.into(),
            key: key.into(),
            name: n.name,
            url,
            port: None,
            database: None,
            wanted: true,
            created_at: now_ms(),
        };
        send(&app, &i, i.ask("state", "")).await.map_err(|e| Error::field("url", format!("{e:#}")))?;
        i
    };
    app.db
        .admin(
            "insert into _instances (id, name, url, port, database, key, wanted, created_at) values ($1, $2, $3, $4, $5, $6, 1, $7)",
            &[
                i.id.clone().into(),
                i.name.clone().into(),
                i.url.clone().into(),
                i.port.into(),
                i.database.as_ref().map(|d| seal(&app, d)).into(),
                seal(&app, &i.key).into(),
                i.created_at.into(),
            ],
        )
        .await?;
    app.audit(&who.user, "instance.add", &i.name, json!({ "url": i.url })).await?;
    ready(&app, &i).await;
    Ok(Json(json!({ "id": i.id, "url": i.url })))
}

/// Makes the database and tells it its name and the key of the panel, before the first start.
async fn prepare(dir: &File, name: &str, url: &str, database: Option<&str>) -> anyhow::Result<String> {
    crate::app::private_dir(dir)?;
    let config = Config {
        database: database.map_or_else(|| dir.join("velesdb.db").to_string_lossy().into_owned(), str::to_string),
        data: dir.into(),
        public_url: url.into(),
        test_services: false,
        trust_proxy: true,
        panel: None,
    };
    let app = App::open(config).await?;
    let old = app.state("panel").await?;
    ensure!(
        old.is_none() && app.db.admin_read("select 1 from _admins limit 1", &[]).await?.is_empty(),
        "this database already holds a project"
    );
    app.set_settings(Settings { name: name.into(), ..Settings::default() }).await?;
    Ok(code(&app).await?)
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
    let Some(port) = i.port else { return Err(Error::bad("this instance runs on its own")) };
    if !["start", "stop", "restart"].contains(&act.as_str()) {
        return Err(Error::not_found());
    }
    let wanted = i64::from(act != "stop");
    app.db.admin("update _instances set wanted = $1 where id = $2", &[wanted.into(), id.clone().into()]).await?;
    let (host, dir) = (panel(&app)?.host.clone(), panel(&app)?.folder.join(&i.name));
    let what = act.clone();
    tokio::task::spawn_blocking(move || {
        if what != "start" {
            host.stop(&dir)?;
        }
        if what != "stop" { host.start(&dir, port, &i.url, i.database.as_deref()) } else { Ok(()) }
    })
    .await
    .map_err(Error::internal)??;
    if act != "stop" {
        ready(&app, &find(&app, &id).await?).await;
    }
    app.audit(&who.user, &format!("instance.{act}"), &i.name, json!({})).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Data is never deleted here: the folder moves aside and a person clears it by hand.
async fn remove(State(app): St, c: Caller, Path(id): Path<String>) -> Out {
    let who = crate::admin::careful(&c, "owner")?;
    let p = panel(&app)?;
    let i = find(&app, &id).await?;
    // Not wanted first, or the watch would start it again. The row goes last: without it nobody would find what is left.
    app.db.admin("update _instances set wanted = 0 where id = $1", &[id.clone().into()]).await?;
    let mut kept = None;
    if i.port.is_some() {
        let (host, dir) = (p.host.clone(), p.folder.join(&i.name));
        let to = p.folder.join(format!("removed-{}-{}", i.name, now_ms()));
        kept = Some(to.to_string_lossy().into_owned());
        tokio::task::spawn_blocking(move || {
            host.stop(&dir)?;
            std::fs::rename(&dir, &to).with_context(|| format!("cannot move {}", dir.display()))
        })
        .await
        .map_err(Error::internal)??;
    }
    app.db.admin("delete from _instances where id = $1", &[id.into()]).await?;
    app.audit(&who.user, "instance.remove", &i.name, json!({ "kept": kept })).await?;
    Ok(Json(json!({ "kept": kept })))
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
   id text primary key, name text not null unique, url text not null, port bigint, database text,
   key text not null, wanted bigint not null, created_at bigint not null)";

pub async fn start(app: &Arc<App>) -> anyhow::Result<()> {
    if app.panel.is_none() {
        return Ok(());
    }
    app.db.admin(TABLE, &[]).await?;
    let app = app.clone();
    tokio::spawn(async move {
        loop {
            if let Err(e) = keep(&app).await {
                tracing::error!("instances: {e:#}");
            }
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    });
    Ok(())
}

/// Starts again what should run and does not.
async fn keep(app: &App) -> anyhow::Result<()> {
    let list: Vec<Instance> = all(app).await?.into_iter().filter(|i| i.wanted && i.port.is_some()).collect();
    let (host, folder) = (panel(app)?.host.clone(), panel(app)?.folder.clone());
    tokio::task::spawn_blocking(move || {
        for i in list {
            let dir = folder.join(&i.name);
            let up = host.running(&dir).and_then(|up| {
                if up {
                    return Ok(());
                }
                tracing::warn!("starting {}", i.name);
                host.start(&dir, i.port.unwrap_or_default(), &i.url, i.database.as_deref())
            });
            if let Err(e) = up {
                tracing::error!("instance {}: {e:#}", i.name);
            }
        }
    })
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
