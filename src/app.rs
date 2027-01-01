use crate::db::{Db, Tx, Who};
use crate::error::{Error, Result};
use crate::records::Scope;
use crate::schema::Schema;
use crate::services::{BlobStore, Courier, Disk, IdentityProvider, Inbox, ModelProvider, TestIdentity, TestModel};
use crate::sql::Auth;
use crate::value::{Val, now_ms};
use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::{Notify, broadcast, mpsc};

#[derive(Debug, Clone)]
pub struct Config {
    pub database: String,
    pub data: PathBuf,
    pub public_url: String,
    /// Sign-in as anybody and other stand-ins for outside services.
    pub test_services: bool,
    pub trust_proxy: bool,
    pub panel: Option<crate::panel::Setup>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub name: String,
    /// Where the app of the project lives. Letters to people outside the studio lead there.
    pub app_url: String,
    pub sign_up: bool,
    pub password: bool,
    pub link: bool,
    pub passkey: bool,
    pub verify_email: bool,
    pub mail_domains: Vec<String>,
    pub session_days: i64,
    pub idle_days: i64,
    pub origins: Vec<String>,
    pub log_days: i64,
    pub event_days: i64,
    pub track_days: i64,
    pub file_limit_mb: u64,
    /// All files of one person together. 0 is no limit.
    pub file_quota_mb: u64,
    /// Requests a minute.
    pub requests_address: u32,
    pub requests_person: u32,
    pub requests_key: u32,
    /// Like `photos:60`, for every caller and every table on its own.
    pub requests_table: Vec<String>,
    pub read_only: bool,
    pub closed: String,
    pub analytics: bool,
    pub ai: bool,
    pub backup_hour: Option<i64>,
    pub backup_keep: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            name: "velesdb".into(),
            app_url: String::new(),
            sign_up: true,
            password: true,
            link: true,
            passkey: true,
            verify_email: false,
            mail_domains: vec![],
            session_days: 30,
            idle_days: 14,
            origins: vec![],
            log_days: 14,
            event_days: 7,
            track_days: 90,
            file_limit_mb: 50,
            file_quota_mb: 0,
            requests_address: 3600,
            requests_person: 3600,
            requests_key: 3600,
            requests_table: vec![],
            read_only: false,
            closed: String::new(),
            analytics: false,
            ai: false,
            backup_hour: Some(3),
            backup_keep: 14,
        }
    }
}

impl Settings {
    pub fn table_limits(&self) -> impl Iterator<Item = (&str, u32)> {
        self.requests_table.iter().filter_map(|l| l.split_once(':')).filter_map(|(t, n)| Some((t, n.parse().ok()?)))
    }
}

pub struct App {
    pub config: Config,
    pub db: Db,
    pub secret: [u8; 32],
    schema: RwLock<Arc<Schema>>,
    settings: RwLock<Arc<Settings>>,
    pub blobs: Arc<dyn BlobStore>,
    pub backups: Arc<dyn BlobStore>,
    pub couriers: BTreeMap<&'static str, Arc<dyn Courier>>,
    pub identities: BTreeMap<String, Arc<dyn IdentityProvider>>,
    pub test_identity: Option<Arc<TestIdentity>>,
    pub model: Arc<dyn ModelProvider>,
    /// One migration at a time.
    pub migrating: tokio::sync::Mutex<()>,
    /// Uploads share it, the sweep takes it alone: a blob must not vanish under a new file with the same content.
    pub files: tokio::sync::RwLock<()>,
    /// Held from the count of a person's files to their new row, or two uploads at once would both fit.
    pub quota: tokio::sync::Mutex<()>,
    /// Taken by the id of a resumable upload.
    pub finishing: [tokio::sync::Mutex<()>; 16],
    /// A backup in the making and the removal of unused backup files keep out of each other's way.
    pub backing: tokio::sync::Mutex<()>,
    /// One count of the size at a time, and what the last one found.
    pub sizing: tokio::sync::Mutex<()>,
    pub size: Mutex<Option<i64>>,
    pub job_ready: Notify,
    pub written: Notify,
    /// Somebody lost a session, a key or a place in the team: open streams ask again whether they may go on.
    pub rights: tokio::sync::watch::Sender<()>,
    pub feed: broadcast::Sender<Arc<crate::events::Event>>,
    pub channels: broadcast::Sender<Arc<crate::events::Said>>,
    pub present: Mutex<HashMap<String, HashMap<String, Json>>>,
    buckets: Mutex<HashMap<String, (f64, i64)>>,
    pub logs: mpsc::Sender<LogLine>,
    pub answers: crate::saved::Answers,
    pub started: i64,
    pub panel: Option<crate::panel::Panel>,
}

/// at, method, path, status, ms, user_id
pub type LogLine = [Val; 6];

/// One task writes them all: with a write per request, a slow disk would take every connection of the pool.
async fn write_logs(db: Db, mut lines: mpsc::Receiver<LogLine>) {
    let mut some = Vec::new();
    while lines.recv_many(&mut some, 200).await > 0 {
        let done: Result<()> = async {
            let mut tx = db.write(Who::Admin).await?;
            for l in &mut some {
                // This runs after the request: whoever deleted their account in it is gone by now.
                let who = l[5].opt().unwrap_or_default();
                for id in who.split(" as ").filter(|p| !p.is_empty() && !p.starts_with("key:") && *p != "visitor") {
                    if tx.query("select 1 from \"users\" where \"id\" = $1", &[id.into()]).await?.is_empty() {
                        l[5] = Val::Null;
                    }
                }
                let sql = "insert into _logs (at, method, path, status, ms, user_id, detail) values ($1, $2, $3, $4, $5, $6, '')";
                tx.query(sql, &l[..]).await?;
            }
            Ok(tx.commit().await?)
        }
        .await;
        if let Err(e) = done {
            tracing::error!("{} lines of the log are lost: {e}", some.len());
        }
        some.clear();
    }
}

/// New folders of a project are closed to other users of the machine. One that exists keeps its rights.
pub fn private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

fn secret(dir: &Path) -> anyhow::Result<[u8; 32]> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let path = dir.join("secret.key");
    if let Ok(b) = std::fs::read(&path) {
        return b.try_into().map_err(|_| anyhow::anyhow!("{} is damaged", path.display()));
    }
    let key = crate::crypto::random::<32>();
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
    f.write_all(&key)?;
    f.sync_all()?;
    Ok(key)
}

impl App {
    pub async fn open(config: Config) -> anyhow::Result<Arc<App>> {
        private_dir(&config.data).with_context(|| format!("cannot make the folder {}", config.data.display()))?;
        let secret = secret(&config.data)?;
        let db = Db::open(&config.database, &secret).await?;
        let schema = crate::migrate::prepare(&db).await?;
        for c in crate::drift::find(&db).await?.0 {
            tracing::warn!("changed outside migrations: {}", c.text());
        }
        let mark = db.admin_read("select value from _state where key = $1", &[crate::db::OWNER.into()]).await?;
        match mark.first() {
            Some(m) => crate::db::same_owner(&m[0].text(), &secret)?,
            None => {
                let sql = "insert into _state (key, value) values ($1, $2)";
                db.admin(sql, &[crate::db::OWNER.into(), crate::db::owner_mark(&secret).into()]).await?;
            }
        }
        let settings = db.admin_read("select value from _state where key = 'settings'", &[]).await?;
        let settings: Settings =
            settings.first().map(|r| serde_json::from_str(&r[0].text())).transpose()?.unwrap_or_default();
        let test_identity = config.test_services.then(|| {
            Arc::new(TestIdentity {
                key: crate::crypto::derive(&secret, "test-identity"),
                page: format!("{}/auth/test-provider", config.public_url),
            })
        });
        let mut identities: BTreeMap<String, Arc<dyn IdentityProvider>> = BTreeMap::new();
        if let Some(t) = &test_identity {
            identities.insert("test".into(), t.clone());
        }
        let inbox: Arc<dyn Courier> = Arc::new(Inbox);
        let (logs, lines) = mpsc::channel(10_000);
        tokio::spawn(write_logs(db.clone(), lines));
        let app = Arc::new(App {
            db,
            secret,
            schema: RwLock::new(Arc::new(schema)),
            settings: RwLock::new(Arc::new(settings)),
            blobs: Arc::new(Disk(config.data.join("files"))),
            backups: Arc::new(Disk(config.data.join("backups"))),
            couriers: ["mail", "sms", "push", "webhook"].into_iter().map(|c| (c, inbox.clone())).collect(),
            identities,
            test_identity,
            model: Arc::new(TestModel),
            migrating: tokio::sync::Mutex::new(()),
            files: tokio::sync::RwLock::new(()),
            quota: tokio::sync::Mutex::new(()),
            finishing: Default::default(),
            backing: tokio::sync::Mutex::new(()),
            sizing: tokio::sync::Mutex::new(()),
            size: Mutex::default(),
            job_ready: Notify::new(),
            written: Notify::new(),
            rights: tokio::sync::watch::channel(()).0,
            feed: broadcast::channel(4096).0,
            channels: broadcast::channel(4096).0,
            present: Mutex::default(),
            buckets: Mutex::default(),
            logs,
            answers: Default::default(),
            started: now_ms(),
            panel: config.panel.clone().map(|s| crate::panel::Panel::new(s, &config.data)).transpose()?,
            config,
        });
        Ok(app)
    }

    pub fn schema(&self) -> Arc<Schema> {
        self.schema.read().expect("not poisoned").clone()
    }
    pub fn set_schema(&self, s: Schema) {
        *self.schema.write().expect("not poisoned") = Arc::new(s);
        self.answers.clear();
    }
    pub fn settings(&self) -> Arc<Settings> {
        self.settings.read().expect("not poisoned").clone()
    }
    pub async fn set_settings(&self, s: Settings) -> Result<()> {
        self.put_state("settings", &serde_json::to_string(&s).expect("plain data")).await?;
        *self.settings.write().expect("not poisoned") = Arc::new(s);
        Ok(())
    }
    pub async fn put_state(&self, key: &str, value: &str) -> Result<()> {
        self.db
            .admin(
                "insert into _state (key, value) values ($1, $2) on conflict (key) do update set value = excluded.value",
                &[key.into(), value.into()],
            )
            .await?;
        Ok(())
    }
    pub async fn state(&self, key: &str) -> Result<Option<String>> {
        let rows = self.db.admin_read("select value from _state where key = $1", &[key.into()]).await?;
        Ok(rows.first().map(|r| r[0].text()))
    }

    pub fn scope<'a>(&'a self, schema: &'a Schema, person: Option<&'a Auth>) -> Scope<'a> {
        Scope { schema, db: &self.db, person, staff: false, me: None, veil: false, can: None }
    }

    /// The person as rules see them, or `None` when the account is gone.
    pub async fn auth_of(&self, id: &str, sudo_at: i64) -> Result<Option<Auth>> {
        let schema = self.schema();
        let mut tx = self.db.read(Who::Admin).await?;
        let row = self.scope(&schema, None).get_in(&mut tx, crate::schema::USERS, id, None).await?;
        Ok(row.map(|user| Auth {
            id: Some(id.into()),
            role: user.get("role").and_then(Json::as_str).unwrap_or("user").into(),
            user,
            sudo_at,
        }))
    }

    /// A bucket with `burst` tokens that fills in `per_ms`. The key names what is limited and for whom.
    pub fn limit(&self, key: String, burst: f64, per_ms: f64) -> Result<()> {
        let now = now_ms();
        let mut b = self.buckets.lock().expect("not poisoned");
        if b.len() > 100_000 {
            b.retain(|_, (_, at)| now - *at < 3_600_000);
        }
        let (tokens, at) = b.entry(key).or_insert((burst, now));
        *tokens = (*tokens + (now - *at) as f64 * burst / per_ms).min(burst);
        *at = now;
        if *tokens < 1.0 {
            let wait = ((1.0 - *tokens) * per_ms / burst / 1000.0).ceil();
            return Err(Error::new(
                axum::http::StatusCode::TOO_MANY_REQUESTS,
                "too_many",
                format!("too many tries, wait {wait} seconds"),
            ));
        }
        *tokens -= 1.0;
        Ok(())
    }

    /// A sixth of it may come at once.
    pub fn per_minute(&self, key: String, n: u32) -> Result<()> {
        let burst = (f64::from(n) / 6.0).max(1.0);
        self.limit(key, burst, burst * 60_000.0 / f64::from(n.max(1)))
    }

    pub async fn audit(&self, actor: &str, action: &str, target: &str, detail: Json) -> Result<()> {
        self.db.admin(AUDIT, &audit(actor, action, target, &detail)).await?;
        Ok(())
    }
}

const AUDIT: &str = "insert into _audit (at, actor, action, target, detail) values ($1, $2, $3, $4, $5)";

fn audit(actor: &str, action: &str, target: &str, detail: &Json) -> [Val; 5] {
    [now_ms().into(), actor.into(), action.into(), target.into(), detail.to_string().into()]
}

pub async fn audit_in(tx: &mut Tx, actor: &str, action: &str, target: &str, detail: Json) -> Result<()> {
    tx.query(AUDIT, &audit(actor, action, target, &detail)).await?;
    Ok(())
}
