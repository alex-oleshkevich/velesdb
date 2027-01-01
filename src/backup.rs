use crate::app::App;
use crate::crypto;
use crate::db::{Db, Who};
use crate::ddl;
use crate::migrate::{self, Migration};
use crate::schema::Schema;
use crate::services::BlobStore;
use crate::sql::{Compiler, Dialect, Params, columns, ident, ty};
use crate::value::{Val, encode, iso, now_ms};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

/// Tables of the server that hold something worth keeping, with the column they are read by.
const SYSTEM: [(&str, &str); 16] = [
    ("_accounts", "user_id"),
    ("_identities", "subject"),
    ("_passkeys", "id"),
    ("_admins", "user_id"),
    ("_keys", "id"),
    ("_files", "id"),
    ("_templates", "name"),
    ("_suppressed", "recipient"),
    ("_webhooks", "id"),
    ("_schedules", "name"),
    ("_functions", "name"),
    ("_flags", "name"),
    ("_queries", "name"),
    ("_migrations", "name"),
    ("_changes", "name"),
    ("_boards", "name"),
];
const HISTORY: &str = "_history";
const INSTANCES: (&str, &str) = ("_instances", "id");
const PART: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub version: String,
    pub at: String,
    pub schema: String,
    pub settings: Option<String>,
    /// What functions, the link to a panel and the Postgres server of a panel keep, as it is in the database.
    #[serde(default)]
    state: BTreeMap<String, String>,
    /// The compose files of the instances of a panel, by name.
    #[serde(default)]
    compose: BTreeMap<String, String>,
    /// The limits of those instances that have their own.
    #[serde(default)]
    limits: BTreeMap<String, String>,
    secret: String,
    pub rows: BTreeMap<String, u64>,
    parts: Vec<String>,
    pub blobs: Vec<String>,
}

pub fn key(app: &App) -> [u8; 32] {
    crypto::derive(&app.secret, "backup")
}

pub fn key_text(key: &[u8; 32]) -> String {
    crypto::base32(key)
        .as_bytes()
        .chunks(4)
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect::<Vec<_>>()
        .join("-")
}

pub fn key_from_text(s: &str) -> Result<[u8; 32]> {
    let abc = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut bits = String::new();
    for c in s.trim().to_uppercase().bytes().filter(|c| *c != b'-' && *c != b' ') {
        let n = abc.iter().position(|a| *a == c).context("the recovery key has a wrong letter")?;
        bits += &format!("{n:05b}");
    }
    let bytes: Vec<u8> = bits
        .as_bytes()
        .as_chunks::<8>()
        .0
        .iter()
        .filter_map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 2).ok())
        .collect();
    bytes.try_into().map_err(|_| anyhow::anyhow!("the recovery key has a wrong length"))
}

struct Writer<'a> {
    store: &'a dyn BlobStore,
    key: &'a [u8; 32],
    name: &'a str,
    buf: Vec<u8>,
    parts: Vec<String>,
}

impl Writer<'_> {
    async fn line(&mut self, v: &Json) -> Result<()> {
        serde_json::to_writer(&mut self.buf, v)?;
        self.buf.push(b'\n');
        if self.buf.len() >= PART { self.flush().await } else { Ok(()) }
    }
    async fn flush(&mut self) -> Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let sealed = crypto::seal(self.key, &zstd::encode_all(&self.buf[..], 3)?);
        self.buf.clear();
        let n = self.parts.len();
        self.parts.push(crypto::sha(&sealed));
        self.store.put(&format!("{}/part-{n:05}", self.name), sealed).await
    }
}

/// Copies everything as one moment of the database. The manifest is written last: without it there is no backup.
pub async fn create(app: &App, store: &dyn BlobStore) -> Result<String> {
    let _one = app.backing.lock().await;
    let schema = app.schema();
    let d = app.db.dialect();
    let key = key(app);
    let name = format!("{}-{}", iso(now_ms())[..19].replace(':', "-"), crypto::hex(&crypto::random::<3>()));
    let mut w = Writer { store, key: &key, name: &name, buf: vec![], parts: vec![] };
    let mut tx = app.db.read(Who::Admin).await?;
    // Before the first part goes out: a file that cannot be read must not leave parts without a manifest.
    let [compose, limits] = crate::panel::composes(app, &mut tx).await?;
    let scope = app.scope(&schema, None);
    let mut rows = BTreeMap::new();
    for table in schema.tables.keys() {
        w.line(&json!({ "table": table })).await?;
        let mut after = String::new();
        let mut n = 0;
        loop {
            let page = scope.dump(&mut tx, table, &after, 2000).await?;
            let Some(last) = page.last() else { break };
            after = last["id"].as_str().unwrap_or_default().into();
            n += page.len() as u64;
            for r in page {
                w.line(&Json::Object(r)).await?;
            }
        }
        rows.insert(table.clone(), n);
    }
    let mut blobs = Vec::new();
    for (table, by) in SYSTEM.into_iter().chain(app.panel.is_some().then_some(INSTANCES)) {
        w.line(&json!({ "system": table })).await?;
        // ponytail: these tables are read whole; page them by `by` when one has millions of rows.
        let a = tx.answer(&format!("select * from {table} order by {by}"), &[], usize::MAX).await?;
        rows.insert(table.into(), a.rows.len() as u64);
        for r in a.rows {
            let r = crate::db::row_of(&a.columns, r);
            if table == "_files" {
                blobs.push(r["sha256"].as_str().unwrap_or_default().to_string());
            }
            w.line(&Json::Object(r)).await?;
        }
    }
    w.line(&json!({ "system": HISTORY })).await?;
    let (mut after, mut n) = (Val::Int(0), 0);
    loop {
        let sql = format!("select * from {HISTORY} where id > $1 order by id limit 2000");
        let a = tx.answer(&sql, &[after.clone()], usize::MAX).await?;
        let Some(last) = a.rows.last() else { break };
        after = last[a.columns.iter().position(|c| c == "id").context("a table without id")?].clone();
        n += a.rows.len() as u64;
        for r in a.rows {
            let mut r = crate::db::row_of(&a.columns, r);
            r.remove("id");
            // As the API shows it: each database writes the columns of its triggers in its own way.
            if let Some(Json::String(body)) = r.remove("body") {
                let table = r["table_name"].as_str().unwrap_or_default();
                let was = crate::events::plain(&schema, table, &crate::events::parse(&body).unwrap_or_default(), d);
                r.insert("was".into(), Json::Object(was));
            }
            w.line(&Json::Object(r)).await?;
        }
    }
    rows.insert(HISTORY.into(), n);
    let state =
        "select key, value from _state where key like 'secret %' or key in ('panel', 'postgres', 'postgres_vectors')";
    let state = tx.query(state, &[]).await?.into_iter().map(|r| (r[0].text(), r[1].text())).collect();
    drop(tx);
    w.flush().await?;
    blobs.sort();
    blobs.dedup();
    let kept: HashSet<String> = store.list("blobs/").await?.into_iter().map(|b| b.0).collect();
    for sha in &blobs {
        let to = format!("blobs/{sha}");
        if !kept.contains(&to) {
            let body = app.blobs.get(&crate::files::blob_key(sha)).await?;
            let body = body.with_context(|| format!("the file {sha} is lost"))?;
            store.put(&to, crypto::seal(&key, &body)).await?;
        }
    }
    let m = Manifest {
        format: 1,
        version: env!("CARGO_PKG_VERSION").into(),
        at: iso(now_ms()),
        schema: schema.to_toml(),
        settings: app.state("settings").await?,
        state,
        compose,
        limits,
        secret: crypto::hex(&app.secret),
        rows,
        parts: w.parts,
        blobs,
    };
    store.put(&format!("{name}/manifest"), crypto::seal(&key, &serde_json::to_vec(&m)?)).await?;
    Ok(name)
}

pub async fn list(store: &dyn BlobStore) -> Result<Vec<(String, u64)>> {
    let all = store.list("").await?;
    let mut out: Vec<(String, u64)> = Vec::new();
    for (k, _) in all.iter().filter(|(k, _)| k.ends_with("/manifest")) {
        let name = k.trim_end_matches("/manifest").to_string();
        let size = all.iter().filter(|(p, _)| p.starts_with(&format!("{name}/"))).map(|p| p.1).sum();
        out.push((name, size));
    }
    out.reverse();
    Ok(out)
}

impl Manifest {
    pub fn of_a_panel(&self) -> bool {
        self.rows.contains_key(INSTANCES.0)
    }
}

pub async fn manifest(store: &dyn BlobStore, name: &str, key: &[u8; 32]) -> Result<Manifest> {
    let raw = store.get(&format!("{name}/manifest")).await?.with_context(|| format!("no backup {name}"))?;
    let raw = crypto::open(key, &raw).context("the recovery key does not open this backup")?;
    let m: Manifest = serde_json::from_slice(&raw)?;
    ensure!(m.format == 1, "this backup needs a newer velesdb");
    Ok(m)
}

/// Fills an empty database. Gives the rows loaded per table.
async fn load(
    db: &Db,
    store: &dyn BlobStore,
    name: &str,
    key: &[u8; 32],
    m: &Manifest,
) -> Result<BTreeMap<String, u64>> {
    let schema = Schema::from_toml(&m.schema)?;
    let base = migrate::prepare(db).await?;
    let d = db.dialect();
    let used = db.admin_read("select count(*) from \"users\"", &[]).await?[0][0].int();
    ensure!(base == Schema::base() && used == 0, "this database is not empty");
    let step = Migration::diff(&base, &schema, vec![], vec![])?;
    migrate::run(db, &base, "restore", &step, false).await?;
    let mut tx = db.write(Who::Admin).await?;
    tx.without_links().await?;
    if d == Dialect::Postgres {
        tx.batch("set local statement_timeout = 0").await?;
        for (t, n, _) in ddl::foreign_keys(&schema) {
            tx.batch(&format!("alter table {} drop constraint {}", ident(&t), ident(&n))).await?;
        }
        for t in schema.tables.keys() {
            tx.batch(&format!("alter table {} disable trigger user", ident(t))).await?;
        }
    }
    if d == Dialect::Sqlite {
        migrate::drop_triggers(&mut tx).await?;
    }
    tx.query("delete from _migrations", &[]).await?;
    let mut table = (String::new(), false);
    let mut rows: BTreeMap<String, u64> = BTreeMap::new();
    for (n, want) in m.parts.iter().enumerate() {
        let raw = store.get(&format!("{name}/part-{n:05}")).await?.with_context(|| format!("part {n} is missing"))?;
        ensure!(crypto::sha(&raw) == *want, "part {n} is damaged");
        let raw = zstd::decode_all(&crypto::open(key, &raw).with_context(|| format!("part {n} is damaged"))?[..])?;
        for line in raw.split(|c| *c == b'\n').filter(|l| !l.is_empty()) {
            let mut v: serde_json::Map<String, Json> = serde_json::from_slice(line)?;
            if v.len() == 1
                && let Some(t) = v.get("table").or(v.get("system")).and_then(Json::as_str)
            {
                table = (t.into(), v.contains_key("system"));
                if t == INSTANCES.0 {
                    tx.batch(crate::panel::TABLE).await?;
                }
                rows.insert(t.into(), 0);
                continue;
            }
            let mut params = Vec::new();
            let (mut cols, mut vals) = (Vec::new(), Vec::new());
            if table.1 {
                ensure!(
                    table.0 == HISTORY || SYSTEM.iter().chain([&INSTANCES]).any(|s| s.0 == table.0),
                    "unknown table {}",
                    table.0
                );
                if let Some(Json::String(body)) = v.get("body").filter(|_| table.0 == HISTORY) {
                    // Copies made before 0.1.0 hold the columns of their database. Only SQLite writes times with a `Z`.
                    let body = crate::events::parse(body).unwrap_or_default();
                    let lite = body.get("created_at").is_some_and(|t| t.get().ends_with("Z\""));
                    let from = if lite { Dialect::Sqlite } else { Dialect::Postgres };
                    let of = v.get("table_name").and_then(Json::as_str).unwrap_or_default();
                    let was = crate::events::plain(&schema, of, &body, from);
                    v.insert("was".into(), Json::Object(was));
                }
                if let Some(Json::Object(was)) = v.remove("was") {
                    let t = v.get("table_name").and_then(|t| schema.tables.get(t.as_str()?));
                    let of = |(n, x): (&String, &Json)| Some(crate::events::columns_in(n, &t?.field(n)?, x, d));
                    let body: crate::events::Body = was.iter().filter_map(of).flatten().collect();
                    v.insert("body".into(), serde_json::to_string(&body)?.into());
                }
                for (k, v) in &v {
                    cols.push(ident(k));
                    params.push(match v {
                        Json::Null => Val::Null,
                        Json::Bool(b) => Val::Int(i64::from(*b)),
                        Json::Number(n) => n.as_i64().map_or_else(|| Val::Float(n.as_f64().unwrap_or(0.0)), Val::Int),
                        Json::String(s) => s.into(),
                        other => bail!("{} holds {other}", table.0),
                    });
                    vals.push(format!("${}", params.len()));
                }
                if table.0 == "_files" && !v.contains_key("personal") {
                    // An older copy does not say. `mark` opens the files of open fields below.
                    cols.push("personal".into());
                    params.push(1.into());
                    vals.push(format!("${}", params.len()));
                }
            } else {
                let t = schema.tables.get(&table.0).with_context(|| format!("unknown table {}", table.0))?;
                let mut c = Compiler {
                    schema: &schema,
                    dialect: d,
                    auth: crate::sql::AuthSrc::Session,
                    params: Params::Bound(&mut params),
                    bypass: true,
                    veil: false,
                    can: None,
                };
                for (k, v) in &v {
                    let f = t.field(k).with_context(|| format!("unknown field {}.{k}", table.0))?;
                    if f.computed.is_some() {
                        continue;
                    }
                    // Old rows may break limits that were set after them.
                    let enc = encode(&f.stored(), v).map_err(|e| anyhow::anyhow!("{}.{k} {e}", table.0))?;
                    for (col, val) in columns(k, &f).into_iter().zip(enc) {
                        cols.push(ident(&col));
                        vals.push(c.bind(val, ty(&f)));
                    }
                }
            }
            let sql = format!("insert into {} ({}) values ({})", ident(&table.0), cols.join(", "), vals.join(", "));
            tx.query(&sql, &params).await.with_context(|| format!("a row of {}", table.0))?;
            *rows.get_mut(&table.0).context("a row before its table")? += 1;
        }
    }
    crate::files::mark(&mut tx, &schema).await?;
    ensure!(rows == m.rows, "the backup holds other rows than its list says");
    if d == Dialect::Postgres {
        for (_, _, sql) in ddl::foreign_keys(&schema) {
            tx.batch(&sql).await?;
        }
        for t in schema.tables.keys() {
            tx.batch(&format!("alter table {} enable trigger user", ident(t))).await?;
        }
    } else {
        let broken = tx.query("select \"table\" from pragma_foreign_key_check limit 1", &[]).await?;
        ensure!(broken.is_empty(), "rows of {} link to rows that do not exist", broken[0][0].text());
        // Rows came without the triggers that keep the index of `search`.
        for (_, make, gone) in ddl::finds(&schema, d) {
            tx.batch(&(gone + &make)).await?;
        }
        tx.batch(&ddl::sqlite_events(&schema)).await?;
    }
    let settings = m.settings.iter().map(|s| ("settings", s));
    for (k, v) in settings.chain(m.state.iter().map(|(k, v)| (k.as_str(), v))) {
        tx.query("insert into _state (key, value) values ($1, $2)", &[k.into(), v.into()]).await?;
    }
    tx.commit().await?;
    Ok(rows)
}

/// Restores into a new data folder and an empty database.
pub async fn restore(
    store: &dyn BlobStore,
    name: &str,
    key: &[u8; 32],
    database: &str,
    data: &Path,
) -> Result<Manifest> {
    let m = manifest(store, name, key).await?;
    let secret = data.join("secret.key");
    ensure!(!secret.exists(), "{} already holds a project, give an empty folder", data.display());
    crate::app::private_dir(data)?;
    let raw: Vec<u8> =
        (0..m.secret.len() / 2).filter_map(|k| u8::from_str_radix(m.secret.get(k * 2..k * 2 + 2)?, 16).ok()).collect();
    ensure!(raw.len() == 32, "the backup holds a damaged secret");
    crate::panel::compose_folders(data, [&m.compose, &m.limits])?;
    let db = Db::open(database, &raw).await?;
    load(&db, store, name, key, &m).await?;
    let files = crate::services::Disk(data.join("files"));
    for sha in &m.blobs {
        let body = open_blob(store, sha, key).await?;
        files.put(&crate::files::blob_key(sha), body).await?;
    }
    crate::panel::put_composes(data, [&m.compose, &m.limits]).await?;
    // Last: with it in place the folder counts as a project.
    write_secret(&secret, &raw)?;
    Ok(m)
}

fn write_secret(path: &Path, raw: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    f.write_all(raw)?;
    Ok(f.sync_all()?)
}

async fn open_blob(store: &dyn BlobStore, sha: &str, key: &[u8; 32]) -> Result<Vec<u8>> {
    let raw = store.get(&format!("blobs/{sha}")).await?.with_context(|| format!("the file {sha} is missing"))?;
    let body = crypto::open(key, &raw).with_context(|| format!("the file {sha} is damaged"))?;
    ensure!(crypto::sha(&body) == sha, "the file {sha} is damaged");
    Ok(body)
}

/// Loads a backup into a throwaway database and opens every file: the only proof that it restores.
pub async fn check(store: &dyn BlobStore, name: &str, key: &[u8; 32], dir: &Path) -> Result<Manifest> {
    let m = manifest(store, name, key).await?;
    let tmp = Tmp::new(dir)?;
    let db = Db::open(tmp.0.join("check.db").to_str().context("the path is not text")?, &[0; 32]).await?;
    load(&db, store, name, key, &m).await?;
    for sha in &m.blobs {
        open_blob(store, sha, key).await?;
    }
    Ok(m)
}

/// Holds readable data, so it goes even when the check is cut short.
pub(crate) struct Tmp(pub(crate) std::path::PathBuf);

impl Tmp {
    pub(crate) fn new(dir: &Path) -> std::io::Result<Tmp> {
        let tmp = Tmp(dir.join(format!("check-{}", crypto::hex(&crypto::random::<6>()))));
        crate::app::private_dir(&tmp.0)?;
        Ok(tmp)
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What a killed server left of its checks.
pub fn clean(dir: &Path) {
    let old = std::fs::read_dir(dir).into_iter().flatten().flatten();
    for d in old.filter(|d| d.file_name().to_string_lossy().starts_with("check-")) {
        let _ = std::fs::remove_dir_all(d.path());
    }
}

pub async fn scheduled(app: &App) -> Result<()> {
    let store = app.backups.as_ref();
    let name = create(app, store).await?;
    // Of copies that do not pass only the last one stays: they must not fill the disk or push out good ones.
    let bad = app.state("backup_bad").await?.filter(|b| !b.is_empty());
    let tried = check(store, &name, &key(app), &app.config.data).await;
    app.put_state("backup_bad", if tried.is_ok() { "" } else { &name }).await?;
    if let Some(b) = bad {
        remove(store, &b).await?;
    }
    tried?;
    made(app, &name).await?;
    for (old, _) in list(store).await?.into_iter().skip(app.settings().backup_keep.max(1)) {
        remove(store, &old).await?;
    }
    drop_blobs(app, store).await
}

pub async fn made(app: &App, name: &str) -> Result<()> {
    Ok(app.put_state("backup", &json!({ "name": name, "at": iso(now_ms()) }).to_string()).await?)
}

/// The manifest goes first, so a half-removed backup is not shown as a good one.
pub async fn remove(store: &dyn BlobStore, name: &str) -> Result<()> {
    store.delete(&format!("{name}/manifest")).await?;
    for (k, _) in store.list(&format!("{name}/")).await? {
        store.delete(&k).await?;
    }
    Ok(())
}

async fn drop_blobs(app: &App, store: &dyn BlobStore) -> Result<()> {
    let _one = app.backing.lock().await;
    let mut used = HashSet::new();
    for (n, _) in list(store).await? {
        used.extend(manifest(store, &n, &key(app)).await?.blobs);
    }
    for (k, _) in store.list("blobs/").await? {
        if !used.contains(k.trim_start_matches("blobs/")) {
            store.delete(&k).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recovery_key_survives_paper() {
        let k = crypto::random::<32>();
        let t = key_text(&k);
        assert_eq!(key_from_text(&t).unwrap(), k);
        assert_eq!(key_from_text(&t.to_lowercase().replace('-', " ")).unwrap(), k);
        assert!(key_from_text("ABCD").is_err());
    }
}
