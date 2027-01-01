use crate::sql::{Auth, Dialect};
use crate::value::{Row, Val};
use serde_json::Value as Json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};
use tokio::task::block_in_place;
use tokio_postgres::config::{Host, SslMode};
use tokio_postgres::types::{ToSql, Type};

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("this value is already taken")]
    Unique(String),
    #[error("a linked row does not exist or is still in use")]
    Link,
    #[error("not allowed")]
    Denied,
    #[error("a value does not fit: {0}")]
    Bad(String),
    #[error("the query took too long")]
    Timeout,
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, DbError>;

impl From<rusqlite::Error> for DbError {
    fn from(e: rusqlite::Error) -> Self {
        if let rusqlite::Error::SqliteFailure(c, msg) = &e {
            return match c.extended_code.get() {
                1555 | 2067 => DbError::Unique(msg.clone().unwrap_or_default()),
                787 | 1811 => DbError::Link,
                9 => DbError::Timeout,
                _ => DbError::Other(e.to_string()),
            };
        }
        // It prints the whole statement, which holds the server's own SQL around what a person wrote.
        if let rusqlite::Error::SqlInputError { msg, .. } = &e {
            return DbError::Other(msg.clone());
        }
        DbError::Other(e.to_string())
    }
}

impl From<tokio_postgres::Error> for DbError {
    fn from(e: tokio_postgres::Error) -> Self {
        let Some(d) = e.as_db_error() else { return DbError::Other(e.to_string()) };
        match d.code().code() {
            // With row policies there is no detail, but the name of the index is made of the names of its fields.
            "23505" => {
                let by_name = || {
                    let c = d.constraint().unwrap_or_default();
                    if c.ends_with("_pkey") {
                        return "failed: id".into();
                    }
                    let fields = c.strip_suffix(".key").and_then(|c| c.split_once('.'));
                    fields.map(|(_, f)| format!("failed: {}", f.replace('.', ","))).unwrap_or_default()
                };
                DbError::Unique(d.detail().map_or_else(by_name, str::to_string))
            }
            // 21000: a subquery for one value gave two rows.
            c if c.starts_with("22") || c == "21000" => DbError::Bad(d.message().to_string()),
            "23503" | "23001" => DbError::Link,
            "42501" => DbError::Denied,
            "57014" => DbError::Timeout,
            c => DbError::Other(format!("{} ({c})", d.message())),
        }
    }
}

impl From<deadpool_postgres::PoolError> for DbError {
    fn from(e: deadpool_postgres::PoolError) -> Self {
        DbError::Other(format!("Postgres does not answer: {e}"))
    }
}

#[derive(Clone)]
pub enum Db {
    Sqlite(Arc<Lite>),
    Postgres(Arc<Pg>),
}

pub struct Lite {
    path: PathBuf,
    writer: Arc<Mutex<rusqlite::Connection>>,
    readers: Readers,
    /// Apart from `readers`: a statement the server prepared would skip the checks of written SQL.
    written: Readers,
    /// Who writes now, for the history.
    who: Arc<StdMutex<String>>,
}

impl Lite {
    /// Bytes the database takes, with what is not yet written back into it.
    pub fn size(&self) -> std::io::Result<u64> {
        let mut wal = self.path.clone().into_os_string();
        wal.push("-wal");
        Ok(std::fs::metadata(&self.path)?.len() + std::fs::metadata(wal).map_or(0, |m| m.len()))
    }

    /// Page for page, so row numbers stay and the search index fits them. The server goes on writing.
    pub fn copy_to(&self, to: &Path) -> rusqlite::Result<()> {
        block_in_place(|| {
            let from = rusqlite::Connection::open(&self.path)?;
            let mut to = rusqlite::Connection::open(to)?;
            let copy = rusqlite::backup::Backup::new(&from, &mut to)?;
            copy.run_to_completion(i32::MAX, Duration::from_millis(10), None)
        })
    }
}

struct Readers {
    list: Arc<StdMutex<Vec<rusqlite::Connection>>>,
    free: Arc<Semaphore>,
}

impl Readers {
    fn open(path: &Path, mode: Mode) -> rusqlite::Result<Readers> {
        let list = (0..READERS).map(|_| open_lite(path, mode)).collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Readers { list: Arc::new(StdMutex::new(list)), free: Arc::new(Semaphore::new(READERS)) })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Write,
    Read,
    Written,
}

/// Tables of the server that written SQL may read. The others hold password hashes, sessions and secrets.
pub const OPEN: [&str; 5] = ["_audit", "_events", "_files", "_logs", "_track"];

pub struct Pg {
    pub admin: deadpool_postgres::Pool,
    app: StdMutex<Option<deadpool_postgres::Pool>>,
    reader: StdMutex<Option<deadpool_postgres::Pool>>,
    pub url: String,
    pub app_role: String,
}

/// On whose behalf a transaction runs. On Postgres a person goes through a login that policies bind.
#[derive(Clone, Copy)]
pub enum Who<'a> {
    Admin,
    /// SQL a developer wrote. On Postgres it has a login that can only select: a read-only transaction of
    /// a superuser still runs programs with `copy to program`.
    Reader,
    Person(&'a Auth),
}

pub const OWNER: &str = "owner";

pub fn reader_of(app_role: &str) -> String {
    format!("{}_read", app_role.strip_suffix("_app").unwrap_or(app_role))
}

/// Holds the rights of every login made for a person or a role.
pub fn direct_of(app_role: &str) -> String {
    format!("{}_direct", app_role.strip_suffix("_app").unwrap_or(app_role))
}

pub fn owner_mark(secret: &[u8]) -> String {
    crate::crypto::derive_hex(secret, "owner")
}

pub fn same_owner(mark: &str, secret: &[u8]) -> anyhow::Result<()> {
    anyhow::ensure!(mark == owner_mark(secret), "this database belongs to a project with another secret.key");
    Ok(())
}

const READERS: usize = 8;
const QUERY_LIMIT: Duration = Duration::from_secs(30);

fn open_lite(path: &Path, mode: Mode) -> rusqlite::Result<rusqlite::Connection> {
    let mut c = rusqlite::Connection::open(path)?;
    c.execute_batch(&format!(
        "pragma journal_mode=wal; pragma synchronous=full; pragma busy_timeout=5000; pragma foreign_keys=on;
         pragma trusted_schema=off; pragma cache_size=-16000; pragma query_only={};",
        (mode != Mode::Write) as u8
    ))?;
    crate::geo::register(&c)?;
    if mode != Mode::Write {
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
        // SQL of a developer runs here too, and a pragma would turn writing on.
        c.authorizer(Some(move |a: AuthContext<'_>| match a.action {
            // The index of `search` asks for it.
            AuthAction::Pragma { pragma_name: "data_version", pragma_value: None } => Authorization::Allow,
            AuthAction::Pragma { .. } | AuthAction::Attach { .. } | AuthAction::Detach { .. } => Authorization::Deny,
            AuthAction::Read { table_name: t, .. }
                if mode == Mode::Written && t.starts_with('_') && !OPEN.contains(&t) =>
            {
                Authorization::Deny
            }
            _ => Authorization::Allow,
        }))?;
    }
    Ok(c)
}

/// A database in memory, to build something in and look at it.
pub async fn scratch() -> Result<Tx> {
    let c = rusqlite::Connection::open_in_memory()?;
    crate::geo::register(&c)?;
    let conn = Arc::new(Mutex::new(c)).lock_owned().await;
    Ok(Tx::Write { conn, open: false, who: Arc::default() })
}

impl Db {
    pub async fn open(url: &str, secret: &[u8]) -> anyhow::Result<Db> {
        if url.starts_with("postgres://") || url.starts_with("postgresql://") {
            let admin = pool(url, None)?;
            let name: String = admin.get().await?.query_one("select current_database()::text", &[]).await?.get(0);
            let app_role = format!("{}_app", name.chars().take(50).collect::<String>());
            let pg = Pg { admin, app: StdMutex::new(None), reader: StdMutex::new(None), url: url.into(), app_role };
            pg.prepare(secret).await?;
            return Ok(Db::Postgres(Arc::new(pg)));
        }
        use std::os::unix::fs::OpenOptionsExt;
        let path = PathBuf::from(url);
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            crate::app::private_dir(dir)?;
        }
        // SQLite gives its side files the rights of the main one.
        std::fs::OpenOptions::new().append(true).create(true).mode(0o600).open(&path)?;
        let writer = open_lite(&path, Mode::Write)?;
        let who = Arc::new(StdMutex::new(String::new()));
        let name = who.clone();
        let flags =
            rusqlite::functions::FunctionFlags::SQLITE_UTF8 | rusqlite::functions::FunctionFlags::SQLITE_INNOCUOUS;
        writer
            .create_scalar_function("velesdb_who", 0, flags, move |_| Ok(name.lock().expect("not poisoned").clone()))?;
        Ok(Db::Sqlite(Arc::new(Lite {
            writer: Arc::new(Mutex::new(writer)),
            path: path.clone(),
            readers: Readers::open(&path, Mode::Read)?,
            written: Readers::open(&path, Mode::Written)?,
            who,
        })))
    }

    pub fn dialect(&self) -> Dialect {
        match self {
            Db::Sqlite(_) => Dialect::Sqlite,
            Db::Postgres(_) => Dialect::Postgres,
        }
    }

    pub async fn read(&self, who: Who<'_>) -> Result<Tx> {
        match self {
            Db::Sqlite(l) => {
                let from = if matches!(who, Who::Reader) { &l.written } else { &l.readers };
                let permit = from.free.clone().acquire_owned().await.expect("never closed");
                let conn = from.list.lock().expect("not poisoned").pop().expect("a permit means a free reader");
                let mut tx = Tx::Read { conn: Some(conn), home: from.list.clone(), _permit: permit };
                tx.batch("begin").await?;
                Ok(tx)
            }
            Db::Postgres(p) => p.begin(who, "begin isolation level repeatable read read only").await,
        }
    }

    /// A read with SQL a developer wrote inside: never as an administrator of Postgres, and on SQLite
    /// without the tables of the server.
    pub async fn read_written(&self, who: Who<'_>) -> Result<Tx> {
        let who = if matches!(who, Who::Admin) { Who::Reader } else { who };
        match self {
            Db::Sqlite(_) => self.read(Who::Reader).await,
            Db::Postgres(_) => self.read(who).await,
        }
    }

    pub async fn write(&self, who: Who<'_>) -> Result<Tx> {
        match self {
            Db::Sqlite(l) => {
                let mut tx = Tx::Write { conn: l.writer.clone().lock_owned().await, open: false, who: l.who.clone() };
                if let Tx::Write { who, .. } = &tx {
                    who.lock().expect("not poisoned").clear();
                }
                tx.batch("begin immediate").await?;
                if let Tx::Write { open, .. } = &mut tx {
                    *open = true;
                }
                Ok(tx)
            }
            Db::Postgres(p) => p.begin(who, "begin").await,
        }
    }

    /// Runs one administrator query outside of any other transaction.
    pub async fn admin(&self, sql: &str, params: &[Val]) -> Result<Vec<Vec<Val>>> {
        let mut tx = self.write(Who::Admin).await?;
        let rows = tx.query(sql, params).await?;
        tx.commit().await?;
        Ok(rows)
    }

    pub async fn admin_read(&self, sql: &str, params: &[Val]) -> Result<Vec<Vec<Val>>> {
        self.read(Who::Admin).await?.query(sql, params).await
    }
}

/// Another machine is reached only by TLS, unless the address says `sslmode=disable`.
pub fn ssl_mode(cfg: &tokio_postgres::Config) -> SslMode {
    let near = |h: &Host| match h {
        Host::Tcp(h) => h == "localhost" || h.parse::<std::net::IpAddr>().is_ok_and(|a| a.is_loopback()),
        Host::Unix(_) => true,
    };
    let local = cfg.get_hosts().iter().all(near) && cfg.get_hostaddrs().iter().all(std::net::IpAddr::is_loopback);
    match cfg.get_ssl_mode() {
        SslMode::Prefer if local => SslMode::Disable,
        SslMode::Prefer => SslMode::Require,
        m => m,
    }
}

/// Trusts what the system trusts. `SSL_CERT_FILE` names the own authority of a cloud database.
fn tls() -> anyhow::Result<tokio_postgres_rustls::MakeRustlsConnect> {
    let mut roots = rustls::RootCertStore::empty();
    let found = rustls_native_certs::load_native_certs();
    roots.add_parsable_certificates(found.certs);
    anyhow::ensure!(!roots.is_empty(), "the system has no trusted certificates: {:?}", found.errors);
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let c = rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions()?;
    Ok(tokio_postgres_rustls::MakeRustlsConnect::new(c.with_root_certificates(roots).with_no_client_auth()))
}

fn pool(url: &str, login: Option<(&str, &str)>) -> anyhow::Result<deadpool_postgres::Pool> {
    let mut cfg: tokio_postgres::Config = url.parse()?;
    if let Some((user, password)) = login {
        cfg.user(user).password(password);
    }
    pool_of(cfg)
}

pub fn pool_of(mut cfg: tokio_postgres::Config) -> anyhow::Result<deadpool_postgres::Pool> {
    cfg.application_name("velesdb");
    let mode = ssl_mode(&cfg);
    cfg.ssl_mode(mode);
    let m = if mode == SslMode::Disable {
        deadpool_postgres::Manager::new(cfg, tokio_postgres::NoTls)
    } else {
        deadpool_postgres::Manager::new(cfg, tls()?)
    };
    Ok(deadpool_postgres::Pool::builder(m)
        .max_size(16)
        .runtime(deadpool_postgres::Runtime::Tokio1)
        .wait_timeout(Some(Duration::from_secs(10)))
        .build()?)
}

/// On a shared server a neighbour that may create roles can take a name first. It keeps the admin option then, and with it
/// the way to a new password and into the data.
async fn no_other_admin(c: &tokio_postgres::Client, role: &str) -> anyhow::Result<()> {
    let sql = "select m.rolname::text from pg_auth_members a join pg_roles m on m.oid = a.member
               where a.roleid = (select oid from pg_roles where rolname = $1) and a.admin_option and not m.rolsuper
                 and m.rolname <> current_user and m.oid <> (select datdba from pg_database where datname = current_database())";
    let r = c.query_opt(&format!("{sql} order by 1 limit 1"), &[&role]).await?;
    let Some(who) = r.map(|r| r.get::<_, String>(0)) else { return Ok(()) };
    let (role, who) = (crate::sql::ident(role), crate::sql::ident(&who));
    anyhow::bail!(
        "the role {role} of this database is in the hands of {who}, who could read all data with it. \
         If you do not know {who}, let an administrator of the server drop {role}. \
         If you do, let the administrator run: revoke {role} from {who} cascade"
    )
}

/// Postgres 16 notes who made a role as a grant from its first superuser, and nobody else can make such a grant.
async fn made_by_me(c: &tokio_postgres::Client, role: &str) -> anyhow::Result<bool> {
    let sql = "select 1 from pg_auth_members a join pg_roles r on r.oid = a.roleid join pg_roles m on m.oid = a.member
               where r.rolname = $1 and m.rolname = current_user and a.admin_option and a.grantor = 10";
    Ok(c.query_opt(sql, &[&role]).await?.is_some())
}

impl Pg {
    /// Makes the login that serves people: it owns nothing and cannot skip row policies.
    async fn prepare(&self, secret: &[u8]) -> anyhow::Result<()> {
        let c = self.admin.get().await?;
        // Before the password of the login changes: another server may be using it.
        let used: bool = c.query_one("select to_regclass('public._state') is not null", &[]).await?.get(0);
        if used {
            let r = c.query_opt("select value from public._state where key = $1", &[&OWNER]).await?;
            if let Some(r) = r {
                same_owner(&r.get::<_, String>(0), secret)?;
            }
        }
        let reader = reader_of(&self.app_role);
        let direct = direct_of(&self.app_role);
        // `create` fails for a name that somebody takes after this look.
        let logins = [
            (&self.app_role, crate::crypto::derive_hex(secret, "postgres-app-login"), &self.app),
            (&reader, crate::crypto::derive_hex(secret, "postgres-read-login"), &self.reader),
        ];
        let mut known = Vec::new();
        for r in [&self.app_role, &reader, &direct] {
            if c.query_opt("select 1 from pg_roles where rolname = $1", &[r]).await?.is_some() {
                no_other_admin(&c, r).await?;
                known.push(r.as_str());
            }
        }
        // A role that somebody else made is never taken over. A session that once did `set role` stays that role and can
        // change its password, also when no grant is left and no list of sessions shows it.
        let (mut ours, mut by_password) = (true, 0);
        for (name, password, _) in &logins {
            if known.contains(&name.as_str()) && !made_by_me(&c, name).await? {
                let yes = self.takes(name, password, used).await?;
                (ours, by_password) = (ours && yes, by_password + i32::from(yes));
            }
        }
        // This one has no password. All three are made at once, so it goes with the other two.
        ours = ours && (!known.contains(&direct.as_str()) || by_password == 2 || made_by_me(&c, &direct).await?);
        if !ours {
            let all = known.iter().map(|r| crate::sql::ident(r)).collect::<Vec<_>>().join(", ");
            // In a database that was in use rights hang on the roles. The next start gives them again.
            let rights = if used { format!("drop owned by {all}; ") } else { String::new() };
            anyhow::bail!(
                "this Postgres server already has {all}, and this project cannot tell that it made them: whoever did could read \
                 all data. If nothing else uses them, let an administrator of the server run in this database: {rights}drop role {all}"
            );
        }
        let verb = |r: &str| if known.contains(&r) { "alter" } else { "create" };
        let mut sql = format!("{} role {} nologin password null", verb(&direct), crate::sql::ident(&direct));
        for (name, password, _) in &logins {
            // Without `nosuperuser`, which is the default: Postgres lets only a superuser name it in `alter`.
            sql += &format!("; {} role {} login noinherit password '{password}'", verb(name), crate::sql::ident(name));
        }
        // One batch is one transaction: a crash leaves all three or none.
        c.batch_execute(&sql).await?;
        for (name, password, to) in &logins {
            *to.lock().expect("not poisoned") = Some(pool(&self.url, Some((name, password)))?);
        }
        c.batch_execute(&format!(
            "create schema if not exists velesdb; grant usage on schema velesdb, public to {}, {}",
            crate::sql::ident(&self.app_role),
            crate::sql::ident(&reader)
        ))
        .await?;
        // Without these a login leaves nothing behind and cannot put its own type before one of Postgres.
        let db: String = c.query_one("select current_database()::text", &[]).await?.get(0);
        // Public may have no right to connect, then the logins need their own. The functions belong to a superuser:
        // when public has lost them already, somebody else gets an error here and not a warning.
        c.batch_execute(&format!(
            "revoke create on schema public from public; revoke temporary on database {db} from public;
             grant connect on database {db} to {}, {}, {};
             do $$ declare f text; begin
               foreach f in array array['lo_create(oid)', 'lo_creat(int)', 'lo_from_bytea(oid, bytea)'] loop
                 if has_function_privilege('public', f, 'execute') then execute format('revoke execute on function %s from public', f); end if;
               end loop;
             end $$",
            crate::sql::ident(&self.app_role),
            crate::sql::ident(&reader),
            crate::sql::ident(&direct),
            db = crate::sql::ident(&db)
        ))
        .await?;
        Ok(())
    }

    /// Only this project knows the password. A server that takes any proves nothing, but one that is in use may go on.
    async fn takes(&self, role: &str, password: &str, used: bool) -> anyhow::Result<bool> {
        use tokio_postgres::error::SqlState as S;
        let enter = async |password: &str| match pool(&self.url, Some((role, password)))?.get().await {
            Ok(_) => Ok(true),
            // Postgres looks at the right to connect after the password.
            Err(deadpool_postgres::PoolError::Backend(e)) if e.code() == Some(&S::INSUFFICIENT_PRIVILEGE) => Ok(true),
            Err(deadpool_postgres::PoolError::Backend(e))
                if e.code()
                    .is_some_and(|c| [S::INVALID_PASSWORD, S::INVALID_AUTHORIZATION_SPECIFICATION].contains(c)) =>
            {
                Ok(false)
            }
            Err(e) => Err(anyhow::Error::from(e).context(format!("cannot tell whose role {role} is"))),
        };
        Ok(enter(password).await? && (used || !enter(&crate::crypto::token("no")).await?))
    }

    /// The address of this database for another login.
    pub fn url_of(&self, login: &str, password: &str) -> anyhow::Result<String> {
        let cfg: tokio_postgres::Config = self.url.parse()?;
        let host = match cfg.get_hosts().first() {
            Some(Host::Tcp(h)) if h.contains(':') => format!("[{h}]"),
            Some(Host::Tcp(h)) => h.clone(),
            _ => "localhost".into(),
        };
        let port = cfg.get_ports().first().copied().unwrap_or(5432);
        let db = cfg.get_dbname().or(cfg.get_user()).unwrap_or("postgres");
        let ssl = if ssl_mode(&cfg) == SslMode::Require { "?sslmode=require" } else { "" };
        Ok(format!("postgres://{login}:{password}@{host}:{port}/{}{ssl}", crate::services::urlencode(db)))
    }

    async fn begin(&self, who: Who<'_>, start: &str) -> Result<Tx> {
        let conn = match who {
            Who::Admin => self.admin.get().await?,
            Who::Person(_) | Who::Reader => {
                let from = if matches!(who, Who::Reader) { &self.reader } else { &self.app };
                let pool = from.lock().expect("not poisoned").clone().expect("made at start");
                pool.get().await?
            }
        };
        let mut tx = Tx::Pg { conn: Some(conn) };
        tx.batch(&format!(
            "{start}; set local statement_timeout = '30s'; set local search_path = public; set local timezone = 'UTC'"
        ))
        .await?;
        if let Who::Person(a) = who {
            let mut claims = a.user.clone();
            claims.insert("id".into(), a.id.clone().into());
            claims.insert("role".into(), if a.id.is_some() { a.role.clone().into() } else { Json::Null });
            claims.insert("sudo".into(), a.sudo_at.into());
            let claims = Json::Object(claims).to_string();
            tx.query("select set_config('velesdb.auth', $1, true)", &[claims.into()]).await?;
        }
        Ok(tx)
    }
}

/// A transaction. Dropped without `commit`, it leaves nothing behind.
pub enum Tx {
    Read {
        conn: Option<rusqlite::Connection>,
        home: Arc<StdMutex<Vec<rusqlite::Connection>>>,
        _permit: OwnedSemaphorePermit,
    },
    Write {
        conn: OwnedMutexGuard<rusqlite::Connection>,
        open: bool,
        who: Arc<StdMutex<String>>,
    },
    Pg {
        conn: Option<deadpool_postgres::Object>,
    },
}

impl Drop for Tx {
    fn drop(&mut self) {
        match self {
            Tx::Read { conn, home, .. } => {
                if let Some(c) = conn.take() {
                    let _ = c.execute_batch("rollback");
                    home.lock().expect("not poisoned").push(c);
                }
            }
            Tx::Write { conn, open, .. } => {
                if *open {
                    let _ = conn.execute_batch("rollback");
                }
                let _ = conn.execute_batch("pragma foreign_keys=on");
            }
            Tx::Pg { conn } => {
                // The transaction is still open: it ends first, and only then the connection goes back to the pool.
                let Some(c) = conn.take() else { return };
                match tokio::runtime::Handle::try_current() {
                    Ok(h) => drop(h.spawn(async move {
                        if c.batch_execute("rollback").await.is_err() {
                            drop(deadpool_postgres::Object::take(c));
                        }
                    })),
                    Err(_) => drop(deadpool_postgres::Object::take(c)),
                }
            }
        }
    }
}

/// `$1` is a named parameter for SQLite, `?1` is a numbered one.
fn numbered(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut quote = None;
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) if c == q => quote = None,
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c == '$' && chars.peek().is_some_and(char::is_ascii_digit) => {
                out.push('?');
                continue;
            }
            _ => {}
        }
        out.push(c);
    }
    out
}

impl rusqlite::ToSql for Val {
    fn to_sql(&self, a: rusqlite::types::Assign) -> rusqlite::Result<()> {
        match self {
            Val::Null => a.assign_null(),
            Val::Bool(b) => a.assign_int(i64::from(*b)),
            Val::Int(n) => a.assign_int(*n),
            Val::Float(n) => a.assign_real(*n),
            Val::Text(s) => a.assign_transient_text(s),
        }
    }
}

pub struct Answer {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Val>>,
}

/// While rows are read, SQLite's general error is about what is in them: bad JSON, an overflow, a bad frame.
fn reading(e: rusqlite::Error) -> DbError {
    match e {
        // A table or a column that is gone is no fault of the data.
        rusqlite::Error::SqliteFailure(c, Some(msg)) if c.extended_code.get() == 1 && !msg.starts_with("no such ") => {
            DbError::Bad(msg)
        }
        e => e.into(),
    }
}

fn lite_query(c: &mut rusqlite::Connection, sql: &str, params: &[Val], limit: usize) -> Result<Answer> {
    let until = Instant::now() + QUERY_LIMIT;
    c.progress_handler(10_000, Some(move || Instant::now() > until))?;
    let out = (|c: &rusqlite::Connection| {
        let mut st = c.prepare_cached(&numbered(sql))?;
        let columns: Vec<String> = st.column_names().map(ToString::to_string).collect();
        let mut rows = st.query(rusqlite::params_from_iter(params))?;
        let mut out = Vec::new();
        while let Some(r) = rows.next().map_err(reading)? {
            if out.len() == limit {
                break;
            }
            let row = (0..columns.len()).map(|k| {
                use rusqlite::types::ValueRef;
                Ok(match r.get_ref(k)? {
                    ValueRef::Null => Val::Null,
                    ValueRef::Integer(n) => Val::Int(n),
                    ValueRef::Real(n) => Val::Float(n),
                    ValueRef::Text(t) => Val::Text(String::from_utf8_lossy(t).into_owned()),
                    ValueRef::Blob(b) => Val::Text(format!("{} bytes", b.len())),
                })
            });
            out.push(row.collect::<rusqlite::Result<Vec<_>>>()?);
        }
        Ok(Answer { columns, rows: out })
    })(c);
    c.progress_handler(0, None::<fn() -> bool>)?;
    out
}

/// Types only written SQL gives, as text. The server itself asks for text.
struct AsText(String);

impl<'a> tokio_postgres::types::FromSql<'a> for AsText {
    fn from_sql(t: &Type, b: &'a [u8]) -> std::result::Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        const Y2000_MS: i64 = 946_684_800_000;
        Ok(AsText(match *t {
            Type::TIMESTAMPTZ | Type::TIMESTAMP => match i64::from_be_bytes(b.try_into()?) {
                i64::MAX => "infinity".into(),
                i64::MIN => "-infinity".into(),
                n => crate::value::iso(n.div_euclid(1000) + Y2000_MS),
            },
            Type::DATE => {
                let days = i64::from(i32::from_be_bytes(b.try_into()?));
                crate::value::iso(days * 86_400_000 + Y2000_MS).chars().take(10).collect()
            }
            Type::NUMERIC => numeric(b).ok_or("a broken number")?,
            Type::JSONB => std::str::from_utf8(b.get(1..).ok_or("empty json")?)?.into(),
            Type::UUID => uuid::Uuid::from_slice(b)?.to_string(),
            Type::XID8 => u64::from_be_bytes(b.try_into()?).to_string(),
            _ if is_vector(t) => vector(b).ok_or("a broken vector")?,
            _ => std::str::from_utf8(b)?.into(),
        }))
    }
    fn accepts(t: &Type) -> bool {
        matches!(
            *t,
            Type::TIMESTAMPTZ
                | Type::TIMESTAMP
                | Type::DATE
                | Type::NUMERIC
                | Type::JSONB
                | Type::JSON
                | Type::UUID
                | Type::XID8
        ) || is_vector(t)
    }
}

/// The type of pgvector has another number in every database.
fn is_vector(t: &Type) -> bool {
    // A row of a table with this name has a type of the same name.
    t.name() == "vector" && *t.kind() == tokio_postgres::types::Kind::Simple
}

/// The count and an unused field, two bytes each, then the numbers.
fn vector(b: &[u8]) -> Option<String> {
    let all: Vec<String> = b.get(4..)?.as_chunks::<4>().0.iter().map(|n| f32::from_be_bytes(*n).to_string()).collect();
    Some(format!("[{}]", all.join(",")))
}

/// A value as text, which Postgres reads by the type of the parameter.
#[derive(Debug)]
struct Written<'a>(&'a str);

impl ToSql for Written<'_> {
    fn to_sql(
        &self,
        _: &Type,
        out: &mut bytes::BytesMut,
    ) -> std::result::Result<tokio_postgres::types::IsNull, Box<dyn std::error::Error + Sync + Send>> {
        out.extend_from_slice(self.0.as_bytes());
        Ok(tokio_postgres::types::IsNull::No)
    }
    fn accepts(_: &Type) -> bool {
        true
    }
    fn encode_format(&self, _: &Type) -> tokio_postgres::types::Format {
        tokio_postgres::types::Format::Text
    }
    tokio_postgres::types::to_sql_checked!();
}

/// Digits of a numeric come in groups of four, `weight` is the place of the first group.
fn numeric(b: &[u8]) -> Option<String> {
    let part = |k: usize| Some(i16::from_be_bytes(b.get(k * 2..k * 2 + 2)?.try_into().ok()?));
    let (n, weight, sign, scale) = (part(0)?, part(1)?, part(2)? as u16, usize::try_from(part(3)?).ok()?);
    match sign {
        0xC000 => return Some("NaN".into()),
        0xD000 => return Some("Infinity".into()),
        0xF000 => return Some("-Infinity".into()),
        _ => {}
    }
    let group = |k: i16| if (0..n).contains(&k) { part(4 + usize::try_from(k).ok()?) } else { Some(0) };
    let mut whole = String::new();
    for k in 0..=weight.max(0) {
        whole += &format!("{:04}", if weight < 0 { 0 } else { group(k)? });
    }
    let mut rest = String::new();
    let mut k = weight + 1;
    while rest.len() < scale {
        rest += &format!("{:04}", group(k)?);
        k += 1;
    }
    rest.truncate(scale);
    let whole = whole.trim_start_matches('0');
    let whole = if whole.is_empty() { "0" } else { whole };
    let dot = if scale > 0 { "." } else { "" };
    Some(format!("{}{whole}{dot}{rest}", if sign == 0x4000 { "-" } else { "" }))
}

fn pg_val(r: &tokio_postgres::Row, k: usize) -> Result<Val> {
    let t = r.columns()[k].type_();
    Ok(match *t {
        Type::BOOL => r.try_get::<_, Option<bool>>(k)?.into(),
        Type::INT8 => r.try_get::<_, Option<i64>>(k)?.into(),
        Type::INT4 => r.try_get::<_, Option<i32>>(k)?.map(i64::from).into(),
        Type::INT2 => r.try_get::<_, Option<i16>>(k)?.map(i64::from).into(),
        Type::FLOAT8 => r.try_get::<_, Option<f64>>(k)?.map_or(Val::Null, Val::Float),
        Type::FLOAT4 => r.try_get::<_, Option<f32>>(k)?.map_or(Val::Null, |n| Val::Float(n.into())),
        Type::TEXT | Type::VARCHAR | Type::NAME | Type::BPCHAR | Type::UNKNOWN => {
            r.try_get::<_, Option<String>>(k)?.into()
        }
        Type::VOID => Val::Null,
        ref t if <AsText as tokio_postgres::types::FromSql>::accepts(t) => {
            r.try_get::<_, Option<AsText>>(k)?.map(|t| t.0).into()
        }
        _ => return Err(DbError::Other(format!("column {} has type {t}, cast it to text", r.columns()[k].name()))),
    })
}

impl Tx {
    pub async fn query(&mut self, sql: &str, params: &[Val]) -> Result<Vec<Vec<Val>>> {
        Ok(self.answer(sql, params, usize::MAX).await?.rows)
    }

    pub async fn answer(&mut self, sql: &str, params: &[Val], limit: usize) -> Result<Answer> {
        self.answer_as(sql, params, &[], limit).await
    }

    /// `types` name what a text stands for on Postgres: it does not compare a date with a text.
    pub async fn answer_as(&mut self, sql: &str, params: &[Val], types: &[Type], limit: usize) -> Result<Answer> {
        match self {
            Tx::Read { conn, .. } => block_in_place(|| lite_query(conn.as_mut().expect("open"), sql, params, limit)),
            Tx::Write { conn, .. } => block_in_place(|| lite_query(conn, sql, params, limit)),
            Tx::Pg { conn } => {
                let c = conn.as_ref().expect("open");
                let written: Vec<Option<Written>> = params
                    .iter()
                    .zip(types)
                    .map(|(v, t)| match v {
                        Val::Text(s) if *t != Type::TEXT => Some(Written(s)),
                        _ => None,
                    })
                    .collect();
                let typed: Vec<(&(dyn ToSql + Sync), Type)> = params
                    .iter()
                    .enumerate()
                    .map(|(k, v)| match v {
                        _ if let Some(Some(w)) = written.get(k) => (w as _, types[k].clone()),
                        // An unknown type is worked out from the place of the parameter, text would not fit a number.
                        Val::Null => (&None::<String> as &(dyn ToSql + Sync), Type::UNKNOWN),
                        Val::Bool(b) => (b as _, Type::BOOL),
                        Val::Int(n) => (n as _, Type::INT8),
                        Val::Float(n) => (n as _, Type::FLOAT8),
                        Val::Text(s) => (s as _, Type::TEXT),
                    })
                    .collect();
                let rows = c.query_typed(sql, &typed).await?;
                let columns = rows
                    .first()
                    .map(|r| r.columns().iter().map(|c| c.name().to_string()).collect())
                    .unwrap_or_default();
                let rows = rows
                    .iter()
                    .take(limit)
                    .map(|r| (0..r.len()).map(|k| pg_val(r, k)).collect())
                    .collect::<Result<Vec<Vec<Val>>>>()?;
                Ok(Answer { columns, rows })
            }
        }
    }

    /// How the database would run a query. It never runs, and what a reader may not run has no plan either.
    pub async fn plan(&mut self, sql: &str) -> Result<Vec<String>> {
        if let Tx::Pg { .. } = self {
            // The brackets keep an `analyze` at the start of the text from being an option.
            let a = self.answer(&format!("explain (analyze false) {sql}"), &[], usize::MAX).await?;
            return Ok(a.rows.iter().map(|r| r[0].text()).collect());
        }
        if let Tx::Read { conn, .. } = self {
            let c = conn.as_ref().expect("open");
            if !block_in_place(|| Ok::<_, DbError>(c.prepare(&numbered(sql))?.readonly()))? {
                return Err(DbError::Other("only a query that reads has a plan".into()));
            }
        }
        let a = self.answer(&format!("explain query plan {sql}"), &[], usize::MAX).await?;
        let mut deep = std::collections::HashMap::new();
        let line = |r: &Vec<Val>| {
            let d = deep.get(&r[1].int()).map_or(0, |d| d + 1);
            deep.insert(r[0].int(), d);
            format!("{}{}", "  ".repeat(d), r[3].text())
        };
        Ok(a.rows.iter().map(line).collect())
    }

    /// Reads the text of a query without running it. The parameters have the types `answer_as` sends.
    pub async fn check(&mut self, sql: &str, types: &[Type]) -> Result<()> {
        let params = types.len();
        let count = |c: &rusqlite::Connection| Ok::<_, DbError>(c.prepare(&numbered(sql))?.parameter_count());
        let needs = match self {
            Tx::Read { conn, .. } => block_in_place(|| count(conn.as_ref().expect("open")))?,
            Tx::Write { conn, .. } => block_in_place(|| count(conn))?,
            Tx::Pg { conn } => {
                let conn = conn.as_ref().expect("open");
                let mut needs = conn.prepare_typed(sql, types).await?.params().len();
                // Postgres counts a declared parameter that the text never uses. A refused try ends the transaction.
                while needs > 0
                    && let Ok(s) = conn.prepare_typed(sql, &types[..params.min(needs - 1)]).await
                    && s.params().len() < needs
                {
                    needs = s.params().len();
                }
                needs
            }
        };
        if needs == params {
            return Ok(());
        }
        Err(DbError::Bad(format!("the text uses {needs} parameters, {params} are named")))
    }

    pub async fn batch(&mut self, sql: &str) -> Result<()> {
        match self {
            Tx::Read { conn, .. } => block_in_place(|| Ok(conn.as_ref().expect("open").execute_batch(sql)?)),
            Tx::Write { conn, .. } => block_in_place(|| Ok(conn.execute_batch(sql)?)),
            Tx::Pg { conn } => Ok(conn.as_ref().expect("open").batch_execute(sql).await?),
        }
    }

    /// SQL of a person inside a migration. It may not end the transaction or change the connection: a trial would stay.
    pub async fn raw(&mut self, sql: &str) -> Result<()> {
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
        match self {
            Tx::Write { conn, .. } => block_in_place(|| {
                conn.authorizer(Some(|a: AuthContext<'_>| match a.action {
                    AuthAction::Transaction { .. }
                    | AuthAction::Savepoint { .. }
                    | AuthAction::Pragma { .. }
                    | AuthAction::Attach { .. }
                    | AuthAction::Detach { .. } => Authorization::Deny,
                    _ => Authorization::Allow,
                }))?;
                let done = conn.execute_batch(sql);
                conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>)?;
                Ok(done?)
            }),
            // Postgres refuses `commit` inside of `execute`.
            Tx::Pg { .. } => {
                let t = crate::crypto::hex(&crate::crypto::random::<8>());
                self.batch(&format!("do $a{t}$ begin execute $b{t}${sql}$b{t}$; end $a{t}$")).await
            }
            Tx::Read { .. } => self.batch(sql).await,
        }
    }

    /// Link checks of SQLite are switched outside of a transaction, so this one starts again. It ends with the checks on.
    pub async fn without_links(&mut self) -> Result<()> {
        if let Tx::Write { .. } = self {
            self.batch("commit; pragma foreign_keys=off; begin immediate").await?;
        }
        Ok(())
    }

    /// Whose name the history gets for what this transaction writes.
    pub async fn by(&mut self, name: &str) -> Result<()> {
        match self {
            Tx::Write { who, .. } => name.clone_into(&mut who.lock().expect("not poisoned")),
            Tx::Pg { .. } => drop(self.query("select set_config('velesdb.who', $1, true)", &[name.into()]).await?),
            Tx::Read { .. } => {}
        }
        Ok(())
    }

    pub async fn commit(mut self) -> Result<()> {
        self.batch("commit").await?;
        match &mut self {
            Tx::Write { open, .. } => *open = false,
            Tx::Pg { conn } => drop(conn.take()),
            Tx::Read { .. } => {}
        }
        Ok(())
    }

    pub fn dialect(&self) -> Dialect {
        if matches!(self, Tx::Pg { .. }) { Dialect::Postgres } else { Dialect::Sqlite }
    }
}

pub fn json_of(v: Val) -> Json {
    match v {
        Val::Null => Json::Null,
        Val::Bool(b) => b.into(),
        Val::Int(n) => n.into(),
        Val::Float(n) => n.into(),
        Val::Text(s) => s.into(),
    }
}

pub fn row_of(columns: &[String], vals: Vec<Val>) -> Row {
    columns.iter().cloned().zip(vals.into_iter().map(json_of)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_machine_is_reached_without_tls() {
        let mode = |u: &str| ssl_mode(&u.parse().unwrap());
        assert_eq!(mode("postgres://a@127.0.0.1/x"), SslMode::Disable);
        assert_eq!(mode("postgres://a@localhost/x"), SslMode::Disable);
        assert_eq!(mode("postgres://a@localhost/x?sslmode=require"), SslMode::Require);
        assert_eq!(mode("postgres://a@db.example.com/x"), SslMode::Require);
        assert_eq!(mode("postgres://a@127.0.0.1,db.example.com/x"), SslMode::Require);
        assert_eq!(mode("postgres://a@localhost/x?hostaddr=10.0.0.1"), SslMode::Require);
        assert_eq!(mode("postgres://a@db/x?sslmode=disable"), SslMode::Disable);
        assert!(tls().is_ok());
    }

    #[test]
    fn numbers_of_postgres() {
        let n = |p: &[i16]| numeric(&p.iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<_>>()).unwrap();
        assert_eq!(n(&[2, 0, 0, 2, 185, 5000]), "185.50");
        assert_eq!(n(&[1, 1, 0, 0, 3]), "30000");
        assert_eq!(n(&[1, -1, 0x4000, 4, 12]), "-0.0012");
        assert_eq!(n(&[1, -2, 0, 6, 1200]), "0.000012");
        assert_eq!(n(&[0, 0, 0, 2]), "0.00");
    }

    #[test]
    fn parameters_inside_quotes_are_left_alone() {
        assert_eq!(numbered(r#"select '$1', "$2", $3 || '''$4'"#), r#"select '$1', "$2", ?3 || '''$4'"#);
    }
}
