//! Rows and people of another database, copied into the tables of this one. Nothing is changed there.

use crate::app::App;
use crate::db::Who;
use crate::error::Error;
use crate::introspect::{Made, is_postgres};
use crate::records::Scope;
use crate::schema::{Field, Kind, SYSTEM_FIELDS, USERS, system_field};
use crate::sql::ident;
use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

type Row = Map<String, Value>;

#[derive(Debug, Default)]
pub struct Copied {
    /// Rows added, by table.
    pub saved: BTreeMap<String, usize>,
    /// Rows that were here already.
    pub there: usize,
    pub notes: Vec<String>,
    pub errors: Vec<String>,
}

/// What the other database holds.
#[derive(Default)]
struct Source {
    /// By the old name of a table.
    rows: BTreeMap<String, Vec<Row>>,
    /// `auth.users` of Supabase.
    accounts: Vec<Row>,
    second_factors: i64,
    /// What of the values does not come over as it was.
    lost: BTreeSet<String>,
    /// SQLite keeps JSON as text, and PocketBase an empty text where there is no value.
    as_text: bool,
}

/// Whether a number of this JSON has more digits than a number here keeps.
fn rounded(json: &str) -> bool {
    let (mut inside, mut escaped) = (false, false);
    let mut number = String::new();
    for c in json.chars().chain([' ']) {
        if !inside && (c.is_ascii_digit() || c == '.') {
            number.push(c);
            continue;
        }
        let digits = |n: &str| n.replace('.', "").trim_matches('0').to_string();
        // A whole number is kept as it is, another one as the float next to it.
        let lost = number.parse::<f64>().is_ok_and(|x| digits(&x.to_string()) != digits(&number));
        if lost && number.parse::<u64>().is_err() {
            return true;
        }
        number.clear();
        if c == '"' && !escaped {
            inside = !inside;
        }
        escaped = inside && c == '\\' && !escaped;
    }
    false
}

const ROUNDED: &str = "a number of JSON with more digits than a float holds is rounded";

/// Whether a time has more than the three digits of a second that a time here keeps.
fn finer(v: &Value) -> bool {
    let part = v.as_str().and_then(|s| s.split_once('.')).map_or("", |x| x.1);
    part.chars().take_while(char::is_ascii_digit).skip(3).any(|c| c != '0')
}

fn sqlite(path: &str, made: &Made) -> Result<Source> {
    use rusqlite::{Connection, OpenFlags, types::ValueRef};
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let c = Connection::open_with_flags(path, flags).with_context(|| format!("cannot open {path}"))?;
    // One moment of the whole database.
    c.execute_batch("begin")?;
    let mut out = Source { as_text: true, ..Source::default() };
    for (table, mapped) in &made.tables {
        let json = |column: &str| {
            let field = mapped.fields.get(column).and_then(|f| made.schema.tables[&mapped.to].fields.get(f));
            field.is_some_and(|f| f.kind == Kind::Json)
        };
        let mut s = c.prepare(&format!("select * from {}", ident(table)))?;
        let names: Vec<String> = s.column_names().map(String::from).collect();
        let mut rows = s.query([])?;
        let mut all = Vec::new();
        while let Some(r) = rows.next()? {
            let mut row = Row::new();
            for (k, name) in names.iter().enumerate() {
                let v = match r.get_ref(k)? {
                    ValueRef::Integer(n) => n.into(),
                    ValueRef::Real(x) => x.into(),
                    ValueRef::Text(t) => {
                        let t = String::from_utf8_lossy(t).into_owned();
                        if json(name) && rounded(&t) {
                            out.lost.insert(format!("{table}.{name}: {ROUNDED}"));
                        }
                        t.into()
                    }
                    ValueRef::Null => Value::Null,
                    // SQLite keeps a text as bytes when it was written so.
                    ValueRef::Blob(b) => match std::str::from_utf8(b) {
                        Ok(t) => t.into(),
                        Err(_) => {
                            if mapped.fields.contains_key(name) {
                                out.lost.insert(format!("{table}.{name}: bytes that are no text are not copied"));
                            }
                            Value::Null
                        }
                    },
                };
                row.insert(name.clone(), v);
            }
            all.push(row);
        }
        out.rows.insert(table.clone(), all);
    }
    Ok(out)
}

async fn postgres(url: &str, made: &Made) -> Result<Source> {
    let cfg: tokio_postgres::Config =
        url.parse().map_err(|_| anyhow::anyhow!("the address of Postgres is not valid"))?;
    let pool = crate::db::pool_of(cfg)?;
    let mut client = pool.get().await.context("cannot connect to Postgres")?;
    let level = tokio_postgres::IsolationLevel::RepeatableRead;
    let tx = client.build_transaction().read_only(true).isolation_level(level).start().await?;
    // A login that row level security hides rows from gets an error, not a part of the rows.
    tx.batch_execute("set local row_security = off; set local search_path = public").await?;
    // The rows, and whether one of them holds a number that is rounded here.
    let read = async |sql: &str| -> Result<(Vec<Row>, bool)> {
        let rows = tx.query(sql, &[]).await?;
        let long = rows.iter().any(|r| rounded(r.get(0)));
        let rows = rows.iter().map(|r| Ok(serde_json::from_str(r.get(0))?)).collect::<Result<_>>()?;
        Ok((rows, long))
    };
    let mut out = Source::default();
    for table in made.tables.keys() {
        // A long number loses digits as a number of JSON.
        let sql = "select a.attname::text from pg_attribute a join pg_type t on t.oid = a.atttypid
            where a.attrelid = to_regclass(format('public.%I', $1::text)) and a.attnum > 0 and not a.attisdropped
            and (case when t.typtype = 'd' then t.typbasetype else t.oid end) = 'numeric'::regtype";
        let exact: String = tx
            .query(sql, &[table])
            .await?
            .iter()
            .map(|r| {
                let c: &str = r.get(0);
                format!(" || jsonb_build_object('{}', t.{}::text)", c.replace('\'', "''"), ident(c))
            })
            .collect();
        let rows = read(&format!("select (to_jsonb(t){exact})::text from public.{} t", ident(table))).await;
        let (rows, long) = rows.with_context(|| format!("cannot read the rows of {table}"))?;
        if long {
            out.lost.insert(format!("{table}: {ROUNDED}"));
        }
        out.rows.insert(table.clone(), rows);
    }
    let there = async |name: &str| -> Result<bool> {
        Ok(tx.query_one("select to_regclass($1::text) is not null", &[&name]).await?.get(0))
    };
    if there("auth.users").await? {
        let sql = "select to_jsonb(u)::text from auth.users u";
        out.accounts = read(sql).await.context("cannot read auth.users")?.0;
    }
    if there("auth.mfa_factors").await? {
        let sql = "select count(distinct user_id) from auth.mfa_factors where status::text = 'verified'";
        out.second_factors = tx.query_one(sql, &[]).await?.get(0);
    }
    Ok(out)
}

/// The old key of a row as one text.
fn old_key(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) if s.is_empty() => None,
        Value::String(s) => Some(s.clone()),
        v => Some(v.to_string()),
    }
}

/// A uuid stays. Anything else becomes the same uuid every time, so links and a second run meet the same rows.
fn new_id(table: &str, old: &str) -> String {
    if let Ok(id) = uuid::Uuid::parse_str(old) {
        return id.to_string();
    }
    let hash = Sha256::digest(format!("{table}\0{old}"));
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash[..16]);
    uuid::Builder::from_custom_bytes(bytes).into_uuid().to_string()
}

/// A value of the other database as the field takes it. `None` when it says there is nothing.
fn fit(f: &Field, v: &Value, as_text: bool) -> Option<Value> {
    let v = match (f.kind, v) {
        (_, Value::Null) => return None,
        (k, Value::String(s))
            if as_text
                && s.is_empty()
                && !matches!(k, Kind::Text | Kind::Markdown)
                && !f.choices.iter().any(String::is_empty) =>
        {
            return None;
        }
        (Kind::Bool, Value::Number(n)) => Value::Bool(n.as_i64() != Some(0)),
        (Kind::Int, Value::String(s)) => s.parse::<i64>().map_or_else(|_| v.clone(), Into::into),
        // `NaN` and infinity stay text, which the field refuses: as a number they would be nothing.
        (Kind::Float, Value::String(s)) => {
            s.parse::<f64>().ok().filter(|x| x.is_finite()).map_or_else(|| v.clone(), Into::into)
        }
        // A JSON string of Postgres is a value already, read again it would be another one.
        (Kind::Json | Kind::Choices, Value::String(s)) if as_text => {
            serde_json::from_str(s).unwrap_or_else(|_| v.clone())
        }
        // `to_jsonb` gives a vector as text.
        (Kind::Vector, Value::String(s)) => serde_json::from_str(s).unwrap_or_else(|_| v.clone()),
        // A time without a zone is taken as UTC, not cut to its day.
        (Kind::Datetime, Value::String(s)) if s.len() > 10 => {
            let zoned = s.get(10..).is_none_or(|t| t.contains(['Z', '+', '-']));
            if zoned { v.clone() } else { format!("{s}Z").into() }
        }
        // Only a time of day is cut off: a year before our era or a very long one stays, and is refused.
        (Kind::Date, Value::String(s))
            if s.get(10..)
                .is_some_and(|t| t.starts_with(['T', ' ']) && t[1..].starts_with(|c: char| c.is_ascii_digit())) =>
        {
            s[..10].into()
        }
        (Kind::Text | Kind::Markdown | Kind::Email | Kind::Url | Kind::Choice, Value::Number(n)) => {
            n.to_string().into()
        }
        _ => v.clone(),
    };
    Some(v)
}

/// A person of the other database.
struct Account {
    password: Option<String>,
    banned_until: Option<i64>,
}

/// Only bcrypt, which PocketBase and Supabase use, and no cost that would stall a sign-in.
fn usable(hash: &str) -> bool {
    let cost = hash.get(4..6).and_then(|c| c.parse::<u32>().ok());
    crate::crypto::is_bcrypt(hash) && cost.is_some_and(|c| c <= 12)
}

/// The year 9999.
const FOR_GOOD: i64 = 253_370_764_800_000;

/// Until when a ban holds. One that cannot be read, as `infinity`, is for good.
fn banned(v: Option<&Value>) -> Option<i64> {
    let v = v.filter(|v| !v.is_null() && *v != "-infinity")?;
    let time = v.as_str().and_then(|s| s.parse::<jiff::Timestamp>().ok());
    Some(time.map_or(FOR_GOOD, |t| t.as_millisecond()))
}

/// A row on its way, by the old names where it came from.
struct Incoming {
    id: Option<String>,
    row: Row,
    account: Option<Account>,
}

/// The people: rows of `users` there, and what `auth.users` of Supabase says of them.
fn people(source: &mut Source, made: &Made, notes: &mut Vec<String>) -> Vec<Incoming> {
    let old = made.tables.iter().find(|(_, m)| m.to == USERS);
    let rows = old.and_then(|(n, _)| source.rows.remove(n)).unwrap_or_default();
    let key = old.and_then(|(_, m)| m.key.first()).map_or("id", String::as_str);
    let column = |field: &str| {
        let found = old.and_then(|(_, m)| m.fields.iter().find(|(_, f)| *f == field));
        found.map_or_else(|| field.to_string(), |(c, _)| c.clone())
    };
    let mut accounts: BTreeMap<String, Row> =
        std::mem::take(&mut source.accounts).into_iter().filter_map(|a| Some((old_key(a.get("id")?)?, a))).collect();
    let supabase = !accounts.is_empty();
    // Without a table of the people, what `auth.users` says of them is all there is. With one, it is their row:
    // whoever may read it must not find there what was only in `auth.users`.
    let public = old.is_some();
    let mut without = 0;
    let mut differs = false;
    let mut out = Vec::new();
    let mut take = |mut row: Row, id: Option<String>, account: Option<Row>| {
        let mut password = None;
        let mut banned_until = None;
        if let Some(a) = account {
            let gone = !a.get("deleted_at").unwrap_or(&Value::Null).is_null();
            let Some(email) = a.get("email").and_then(Value::as_str).filter(|e| !e.is_empty() && !gone) else {
                without += 1;
                return;
            };
            let verified = !a.get("email_confirmed_at").unwrap_or(&Value::Null).is_null();
            let had = |field: &str| row.get(&column(field)).filter(|v| !v.is_null());
            let other_address =
                had("email").and_then(Value::as_str).is_some_and(|e| !e.trim().eq_ignore_ascii_case(email));
            let other_proof =
                had("verified").is_some_and(|v| v != &Value::Bool(verified) && v != &json!(i32::from(verified)));
            if public && (other_address || other_proof) {
                differs = true;
            }
            row.insert(column("email"), email.into());
            row.insert(column("verified"), verified.into());
            let name = column("name");
            if !public
                && row.get(&name).and_then(Value::as_str).is_none_or(str::is_empty)
                && let Some(meta) = a.get("raw_user_meta_data")
                && let Some(n) = meta["name"].as_str().or_else(|| meta["full_name"].as_str())
            {
                row.insert(name, n.into());
            }
            for (field, theirs) in [("created_at", "created_at"), ("updated_at", "updated_at")] {
                if let Some(t) = a.get(theirs).filter(|t| !public && !t.is_null()) {
                    row.entry(column(field)).or_insert_with(|| t.clone());
                }
            }
            password = a.get("encrypted_password").and_then(Value::as_str).map(str::to_string);
            banned_until = banned(a.get("banned_until"));
        } else if !supabase {
            password = ["password", "encrypted_password", "password_hash", "passwordHash"]
                .iter()
                .find_map(|c| row.get(*c).and_then(Value::as_str))
                .map(str::to_string);
        }
        if let Some(e) = row.get(&column("email")).and_then(Value::as_str) {
            let low = e.trim().to_lowercase();
            row.insert(column("email"), low.into());
        }
        let account = Account { password: password.filter(|p| !p.is_empty()), banned_until };
        out.push(Incoming { id, row, account: Some(account) });
    };
    for row in rows {
        let id = row.get(key).and_then(old_key);
        let account = id.as_ref().and_then(|id| accounts.remove(id));
        take(row, id, account);
    }
    for (id, account) in accounts {
        take(Row::new(), Some(id), Some(account));
    }
    if differs {
        let what = "users.email and users.verified are those of auth.users";
        notes.push(format!("{what}: what public.users said of some people differs and is not kept"));
    }
    if without > 0 {
        notes.push(format!("{without} accounts without an email, or deleted there, are not copied"));
    }
    out
}

/// Tables in the order their required links can be filled.
fn order(schema: &crate::schema::Schema, names: BTreeSet<String>) -> Vec<String> {
    // The people first: who has an account here already is known before a row points at them.
    let mut out: Vec<String> = names.get(USERS).cloned().into_iter().collect();
    let mut left = names.clone();
    left.remove(USERS);
    while !left.is_empty() {
        let ready = |t: &&String| {
            schema.tables[*t].fields.values().all(|f| {
                let waits = f.to.as_ref().filter(|to| f.required && *to != *t && names.contains(*to));
                waits.is_none_or(|to| !left.contains(to))
            })
        };
        // A circle of required links has no right order, the database says which rows it cannot take.
        let next = left.iter().find(ready).or_else(|| left.first()).cloned().expect("not empty");
        left.remove(&next);
        out.push(next);
    }
    out
}

/// Why a row is not taken.
fn why(e: Error) -> String {
    let fields: Vec<String> = e.fields.iter().map(|(k, v)| format!("{k} {v}")).collect();
    if fields.is_empty() { e.message } else { fields.join(", ") }
}

/// Copies the rows and the people of the database at `from`. Without `skip_bad` all of it is saved or nothing.
pub async fn copy(app: &App, from: &str, skip_bad: bool) -> Result<Copied> {
    let made = crate::introspect::read(from).await?;
    let mut source = if is_postgres(from) { postgres(from, &made).await? } else { sqlite(from, &made)? };
    let schema = app.schema();
    let mut out = Copied::default();
    let mut notes = BTreeSet::new();
    if source.second_factors > 0 {
        let n = source.second_factors;
        notes.insert(format!("{n} people had a second factor, it is not carried over: they set it up again"));
    }

    // By the new name of a table: its old name.
    let mut tables: BTreeMap<String, Option<&str>> = BTreeMap::new();
    for (old, m) in &made.tables {
        if schema.tables.contains_key(&m.to) {
            tables.insert(m.to.clone(), Some(old));
        } else {
            notes.insert(format!("there is no table {} here, the rows of {old} are not copied", m.to));
        }
    }
    ensure!(
        !tables.is_empty() || made.tables.is_empty(),
        "none of the tables is here yet: start the server once, it applies the migrations"
    );
    notes.extend(std::mem::take(&mut source.lost));
    // Supabase with people in a table of its own beside `auth.users`.
    let two_tables = !source.accounts.is_empty() && made.tables.values().any(|m| m.to == USERS);
    let persons = people(&mut source, &made, &mut out.notes);
    // The ids the people of the other database get here.
    let theirs: BTreeSet<String> = persons.iter().filter_map(|p| Some(new_id(USERS, p.id.as_deref()?))).collect();
    tables.entry(USERS.into()).or_insert(None);
    let mut persons = Some(persons);

    let scope = Scope { schema: &schema, db: &app.db, person: None, staff: false, me: None, veil: false, can: None };
    let mut tx = app.db.write(Who::Admin).await?;
    // People who have an account here already, by the id they would have got.
    let mut known: BTreeMap<String, String> = BTreeMap::new();
    let mut claimed = BTreeSet::new();
    // Ids of this run: keys that differ only in how a uuid is written become one.
    let mut taken = BTreeSet::new();
    // Optional links wait until every row is in: rows may point at each other.
    let mut later: Vec<(String, String, String, String, String)> = Vec::new();
    let mut passwords = 0;
    let mut unreadable = 0;
    for table in order(&schema, tables.keys().cloned().collect()) {
        let old = tables[&table];
        let mapped = old.map(|o| &made.tables[o]);
        let shape = &schema.tables[&table];
        let rows: Vec<Incoming> = if table == USERS {
            persons.take().unwrap_or_default()
        } else {
            let key = &mapped.expect("only users has no table there").key;
            let rows = source.rows.remove(old.expect("as above")).unwrap_or_default();
            let joined = |row: &Row| {
                let parts: Option<Vec<String>> = key.iter().map(|c| row.get(c).and_then(old_key)).collect();
                parts.filter(|p| !p.is_empty()).map(|p| p.join("\0"))
            };
            if key.is_empty() && !rows.is_empty() {
                notes.insert(format!("{table} had no primary key: a second run copies its rows again"));
            }
            rows.into_iter().map(|row| Incoming { id: joined(&row), row, account: None }).collect()
        };
        // Old names of columns to fields.
        let mut fields: Vec<(String, String)> =
            mapped.into_iter().flat_map(|m| &m.fields).map(|(a, b)| (a.clone(), b.clone())).collect();
        // `auth.users` of Supabase has these, whether the table of the people has them or not.
        if table == USERS {
            for name in ["email", "name", "verified", "created_at", "updated_at"] {
                if !fields.iter().any(|f| f.1 == name) {
                    fields.push((name.into(), name.into()));
                }
            }
        }
        for incoming in rows {
            let Incoming { id: old_id, row, account } = incoming;
            let mut id = old_id.as_deref().map_or_else(|| uuid::Uuid::now_v7().to_string(), |o| new_id(&table, o));
            // A row about a person, as a profile, follows their account.
            if table != USERS && made.people.contains(&table) {
                id = known.get(&id).cloned().unwrap_or(id);
            }
            let at = format!("{table} {}", old_id.as_deref().unwrap_or("without a key").replace('\0', ", "));
            if !taken.insert((table.clone(), id.clone())) {
                out.errors.push(format!("{at}: another row there has the same id here"));
                continue;
            }
            if scope.get_in(&mut tx, &table, &id, Some("id")).await?.is_some() {
                out.there += 1;
                continue;
            }
            let mut body = Row::new();
            body.insert("id".into(), id.clone().into());
            // What the server fills is written after the row is in.
            let mut after = Row::new();
            let mut links = Vec::new();
            for (theirs, name) in &fields {
                let Some(v) = row.get(theirs) else { continue };
                if name == "id" {
                    continue;
                }
                if SYSTEM_FIELDS.contains(&name.as_str()) {
                    let f = system_field(name).expect("a system field");
                    if finer(v) {
                        notes.insert(format!("{table}.{name}: times are kept to the millisecond"));
                    }
                    after.extend(fit(&f, v, source.as_text).map(|v| (name.clone(), v)));
                    continue;
                }
                // A role of the other database would be a right in the studio of this one.
                if table == USERS && name == "role" {
                    notes.insert("roles are not copied, give them in the studio".into());
                    continue;
                }
                let Some(f) = shape.fields.get(name) else {
                    notes.insert(format!("there is no field {table}.{name} here, it is not copied"));
                    continue;
                };
                if matches!(f.kind, Kind::Datetime | Kind::Time) && finer(v) {
                    notes.insert(format!("{table}.{name}: times are kept to the millisecond"));
                }
                let Some(mut v) = fit(f, v, source.as_text) else {
                    // Nothing there stays nothing here: a default or the time of the copy would say something new,
                    // and a rule might open on it.
                    if f.auto.is_some() {
                        after.insert(name.clone(), Value::Null);
                    // `null` of JSON in a column that requires a value is refused, a default would replace it.
                    } else if (!f.required || f.kind == Kind::Json) && f.computed.is_none() && f.kind != Kind::Link {
                        body.insert(name.clone(), Value::Null);
                    }
                    continue;
                };
                if f.kind == Kind::Files {
                    notes.insert(format!("{table}.{name}: files are not copied"));
                    continue;
                }
                if f.computed.is_some() {
                    continue;
                }
                if f.auto.is_some() {
                    after.insert(name.clone(), v);
                    continue;
                }
                if let Some(to) = mapped.and_then(|m| m.many.get(name))
                    && let Value::Array(ids) = &mut v
                {
                    for one in ids.iter_mut() {
                        let Some(key) = old_key(one) else { continue };
                        let target = new_id(to, &key);
                        let mine = known.get(&target).filter(|_| made.people.contains(to));
                        *one = mine.cloned().unwrap_or(target).into();
                    }
                }
                if f.kind == Kind::Link {
                    let to = f.to.as_deref().expect("a link has a table");
                    let Some(key) = old_key(&v) else { continue };
                    let target = new_id(to, &key);
                    let target = known.get(&target).filter(|_| made.people.contains(to)).cloned().unwrap_or(target);
                    if !f.required {
                        links.push((name.clone(), to.to_string(), target));
                        continue;
                    }
                    v = target.into();
                }
                // The id of a person in a column that is no link follows their account too.
                if f.kind == Kind::Uuid
                    && let Some(mine) = v.as_str().and_then(|s| known.get(s))
                {
                    v = mine.clone().into();
                }
                body.insert(name.clone(), v);
            }
            if table == USERS
                && let Some(email) = body.get("email").and_then(Value::as_str)
            {
                let sql = "select \"id\", \"verified\" from \"users\" where \"email\" = $1";
                if let Some(mine) = tx.query(sql, &[email.into()]).await?.first() {
                    let (mine, proven) = (mine[0].text(), mine[1].truthy());
                    // Only an account that was here before and proved the address is taken for the same person:
                    // anybody may sign up with an address of another.
                    let shown = body.get("verified").and_then(Value::as_bool) == Some(true);
                    let why = if theirs.contains(&mine) || !claimed.insert(mine.clone()) {
                        if two_tables && theirs.contains(&mine) {
                            "two people there have this address: if public.users has a key of its own instead of the \
                             id of auth.users, rename that table before the move"
                        } else {
                            "two people there have this address"
                        }
                    } else if !proven {
                        "an account here has this address and has not confirmed it: delete it, or confirm it"
                    } else if !shown {
                        "an account here has this address, and the one there has not confirmed it"
                    } else {
                        notes.insert(format!("{email} has an account here already, it stays as it is"));
                        known.insert(id, mine);
                        out.there += 1;
                        continue;
                    };
                    out.errors.push(format!("{at}, {email}: {why}"));
                    continue;
                }
            }
            tx.batch("savepoint row_").await?;
            let mut done = scope.create_in(&mut tx, &table, &body).await.map(drop).map_err(why);
            if done.is_ok() && !after.is_empty() {
                done = scope.put_in(&mut tx, &table, &id, &after).await.map_err(why);
            }
            if done.is_ok()
                && let Some(a) = &account
            {
                match &a.password {
                    Some(hash) if usable(hash) => {
                        let sql = "update _accounts set password = $1 where user_id = $2";
                        tx.query(sql, &[hash.as_str().into(), id.as_str().into()]).await?;
                        passwords += 1;
                    }
                    Some(_) => unreadable += 1,
                    None => {}
                }
                if let Some(until) = a.banned_until {
                    let sql = "update _accounts set banned_until = $1 where user_id = $2";
                    tx.query(sql, &[until.into(), id.as_str().into()]).await?;
                }
            }
            match done {
                Ok(()) => {
                    tx.batch("release savepoint row_").await?;
                    *out.saved.entry(table.clone()).or_default() += 1;
                    later.extend(links.into_iter().map(|(n, f, to)| (table.clone(), id.clone(), n, f, to)));
                }
                Err(e) => {
                    tx.batch("rollback to savepoint row_").await?;
                    out.errors.push(format!("{at}: {e}"));
                }
            }
        }
    }
    let mut dangling = BTreeSet::new();
    for (table, id, name, to, target) in later {
        if scope.get_in(&mut tx, &to, &target, Some("id")).await?.is_none() {
            dangling.insert(format!("{table}.{name}: some rows pointed at rows that are not here, they are empty"));
            continue;
        }
        tx.batch("savepoint row_").await?;
        let link = Row::from_iter([(name, Value::from(target))]);
        match scope.put_in(&mut tx, &table, &id, &link).await {
            Ok(()) => tx.batch("release savepoint row_").await?,
            Err(e) => {
                tx.batch("rollback to savepoint row_").await?;
                out.errors.push(format!("{table} {id}: {}", why(e)));
            }
        }
    }
    if passwords > 0 {
        notes.insert(format!("{passwords} people keep their passwords"));
    }
    if unreadable > 0 {
        notes.insert(format!(
            "{unreadable} people have a password of another kind: they set a new one by \"Forgot password\""
        ));
    }
    out.notes.extend(notes.into_iter().chain(dangling));
    // Names come from the other side and go to the terminal.
    for line in out.notes.iter_mut().chain(&mut out.errors) {
        *line = line.replace(char::is_control, " ");
    }
    ensure!(
        out.errors.is_empty() || skip_bad,
        "nothing is saved, {} rows are not taken:\n{}",
        out.errors.len(),
        out.errors.iter().take(100).cloned().collect::<Vec<_>>().join("\n")
    );
    let total: usize = out.saved.values().sum();
    crate::app::audit_in(&mut tx, "command line", "import", "database", json!({ "rows": total })).await?;
    tx.commit().await?;
    Ok(out)
}
