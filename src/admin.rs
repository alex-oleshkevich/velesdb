use crate::access;
use crate::app::{App, Settings, audit_in};
use crate::auth::{self, Client, Session};
use crate::db::Who;
use crate::error::{Error, Result};
use crate::functions::{Can, Setup};
use crate::http::{Body2, Caller, St};
use crate::migrate::{self, Migration, Rename, RenameField};
use crate::schema::{Schema, USERS};
use crate::value::{Row, Val, iso, now_ms};
use crate::{backup, crypto, drift, saved, track};
use anyhow::Context;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::http::header::CONTENT_TYPE;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

type Out = Result<Json<Value>>;

pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/admin/setup", get(setup_open).post(setup))
        .route("/admin/overview", get(overview))
        .route("/admin/schema", get(schema))
        .route("/admin/schema/diff", post(schema_diff))
        .route("/admin/schema/check", post(schema_check))
        .route("/admin/schema/apply", post(schema_apply))
        .route("/admin/migrations", get(migrations))
        .route("/admin/migrations/undo", post(undo))
        .route("/admin/drift", get(drift_show))
        .route("/admin/drift/record", post(drift_record))
        .route("/admin/drift/revert", post(drift_revert))
        .route("/admin/changes", get(changes).post(change_open))
        .route("/admin/changes/{name}", get(change_show).put(change_save).delete(change_drop))
        .route("/admin/changes/{name}/apply", post(change_apply))
        .route("/admin/access", get(matrix))
        .route("/admin/access/probe", post(access_probe))
        .route("/admin/access/close", post(access_close))
        .route("/admin/rules/test", post(rules_test))
        .route("/admin/rules/explain", post(rules_explain))
        .route("/admin/rules/sql", get(rules_sql))
        .route("/admin/people", get(people).post(person_add))
        .route("/admin/people/{id}", get(person).patch(person_change).delete(person_drop))
        .route("/admin/people/{id}/enter", post(person_enter))
        .route("/admin/people/{id}/sign-out", post(person_sign_out))
        .route("/admin/team", get(team))
        .route("/admin/team/{id}", put(team_set).delete(team_drop))
        .route("/admin/keys", get(keys).post(key_add))
        .route("/admin/keys/{id}", delete(key_drop))
        .route("/admin/history", get(history))
        .route("/admin/history/{id}/restore", post(history_restore))
        .route("/admin/logins", get(logins).post(login_add))
        .route("/admin/logins/{login}", delete(login_drop))
        .route("/admin/settings", get(settings).patch(settings_set))
        .route("/admin/secrets", get(secrets))
        .route("/admin/secrets/{name}", put(secret_set).delete(secret_drop))
        .route("/admin/logs", get(logs))
        .route("/admin/audit", get(audit))
        .route("/admin/jobs", get(jobs))
        .route("/admin/jobs/{id}/retry", post(job_retry))
        .route("/admin/inbox", get(inbox))
        .route("/admin/send", post(send))
        .route("/admin/templates", get(templates))
        .route("/admin/templates/{name}", get(template).put(template_set).delete(template_drop))
        .route("/admin/templates/{name}/preview", post(template_preview))
        .route("/admin/stops", get(stops))
        .route("/admin/stops/{to}", delete(stop_drop))
        .route("/admin/people/{id}/link", post(person_link))
        .route("/admin/webhooks", get(hooks).post(hook_add))
        .route("/admin/webhooks/{id}", delete(hook_drop))
        .route("/admin/functions", get(functions))
        .route("/admin/functions/{name}", put(function_set).delete(function_drop))
        .route("/admin/functions/{name}/run", post(function_run))
        .route("/admin/files", get(files))
        .route("/admin/backups", get(backups).post(backup_make))
        .route("/admin/backups/key", get(backup_key))
        .route("/admin/backups/{name}/check", post(backup_check))
        .route("/admin/backups/{name}", delete(backup_drop))
        .route("/admin/sql", post(sql))
        .route("/admin/sql/history", get(sql_history))
        .route("/admin/queries", get(queries))
        .route("/admin/queries/{name}", put(query_set).delete(query_drop))
        .route("/admin/boards", get(boards))
        .route("/admin/boards/{name}", put(board_set).delete(board_drop))
        .route("/admin/flags", get(flags))
        .route("/admin/flags/{name}", put(flag_set).delete(flag_drop))
        .route("/admin/advisor", get(advisor))
        .route("/admin/analytics", get(analytics))
        .route("/admin/analytics/funnel", post(funnel))
        .route("/admin/analytics/retention", get(retention))
        .route("/admin/ask", post(ask))
        .route("/admin/codegen/{what}", get(codegen))
        .route("/admin/import/{table}", post(import))
        .route("/admin/export/{table}", post(export))
        .layer(axum::extract::DefaultBodyLimit::max(64 * 1024 * 1024))
}

/// `viewer` reads, `developer` changes the project, `owner` also people of the studio, keys, secrets and settings.
pub fn admin<'a>(c: &'a Caller, need: &str) -> Result<&'a Session> {
    let Caller::Admin { session, .. } = c else {
        return Err(match c {
            Caller::Visitor(_) => Error::sign_in(),
            Caller::Person { session, .. } if session.admin.is_some() => {
                Error::forbidden("send the header x-velesdb-admin: 1 to use your rights in the studio")
            }
            _ => Error::forbidden("this is only for administrators"),
        });
    };
    let rank = |r: &str| ["viewer", "developer", "owner"].iter().position(|x| *x == r);
    if rank(session.admin.as_deref().unwrap_or("")) >= rank(need) {
        return Ok(session);
    }
    Err(Error::forbidden(format!("this needs the studio role {need}")))
}

pub fn careful<'a>(c: &'a Caller, need: &str) -> Result<&'a Session> {
    let s = admin(c, need)?;
    auth::need_sudo(s)?;
    Ok(s)
}

fn personal(s: &Session) -> Result<()> {
    if s.personal { Ok(()) } else { Err(Error::forbidden("this shows personal data, and your account may not see it")) }
}

fn hide(list: &mut Value, names: &[&str]) {
    for r in list["data"].as_array_mut().into_iter().flatten() {
        for n in names {
            r[*n] = Value::Null;
        }
    }
}

fn rows(a: Vec<Vec<Val>>, names: &[&str]) -> Vec<Value> {
    let list: Vec<String> = names.iter().map(ToString::to_string).collect();
    a.into_iter()
        .map(|r| {
            let mut o = crate::db::row_of(&list, r);
            for (k, v) in o.iter_mut() {
                if (k == "at" || k.ends_with("_at") || k.ends_with("_until") || k == "last_seen")
                    && let Some(ms) = v.as_i64()
                {
                    *v = iso(ms).into();
                }
            }
            Value::Object(o)
        })
        .collect()
}

/// One page of a server table, newest first, by its own number.
#[derive(Deserialize, Default)]
#[serde(default)]
struct PageQuery {
    before: Option<i64>,
    search: Option<String>,
    status: Option<String>,
    limit: Option<i64>,
}

async fn page(app: &App, table: &str, cols: &[&str], q: &PageQuery, look: &[&str], cond: &str) -> Out {
    let mut p: Vec<Val> = vec![q.before.unwrap_or(i64::MAX).into()];
    let mut sql = format!("select {} from {table} where id < $1 and {cond}", cols.join(", "));
    if let Some(s) = q.search.as_deref().filter(|s| !s.is_empty()) {
        p.push(format!("%{}%", s.to_lowercase().replace('%', "")).into());
        let any: Vec<String> = look.iter().map(|c| format!("lower(coalesce({c}, '')) like $2")).collect();
        sql += &format!(" and ({})", any.join(" or "));
    }
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let r = app.db.admin_read(&format!("{sql} order by id desc limit {limit}"), &p).await?;
    let next = (r.len() as i64 == limit).then(|| r.last().map(|r| r[0].int())).flatten();
    Ok(Json(json!({ "data": rows(r, cols), "next": next })))
}

/// The one-time token `serve` prints while the project has no owner.
pub async fn setup_token(app: &App) -> Result<Option<String>> {
    let owners = app.db.admin_read("select user_id from _admins limit 1", &[]).await?;
    Ok(owners.is_empty().then(|| crypto::b64(&crypto::derive(&app.secret, "setup")[..15])))
}

async fn setup_open(State(app): St) -> Out {
    Ok(Json(json!({ "needed": setup_token(&app).await?.is_some(), "name": app.settings().name })))
}

#[derive(Deserialize)]
struct Setup1 {
    token: String,
    email: String,
    password: String,
    name: Option<String>,
}

async fn setup(State(app): St, c: Client, Body2(s): Body2<Setup1>) -> Result<Response> {
    app.limit(format!("setup {}", c.net()), 10.0, 600_000.0)?;
    let _one = app.migrating.lock().await;
    let want = setup_token(&app).await?.ok_or_else(|| Error::conflict("done", "this project already has an owner"))?;
    if !crypto::same(want.as_bytes(), s.token.trim().as_bytes()) {
        return Err(Error::field("token", "is not the one the server printed"));
    }
    let id = make_owner(&app, &s.email, s.password).await?;
    if let Some(n) = s.name.filter(|n| !n.trim().is_empty()) {
        app.set_settings(Settings { name: n, ..(*app.settings()).clone() }).await?;
    }
    let e = auth::open_session(&app, &id, &c, "password", false, None, &[]).await?;
    Ok(crate::http::entered(&app, e, true))
}

pub async fn make_owner(app: &App, email: &str, password: String) -> Result<String> {
    let email = auth::good_email(email)?;
    let f = Row::from_iter([("email".to_string(), email.into()), ("verified".into(), true.into())]);
    let id = auth::add_user(app, f, Some(password), true).await?;
    set_role(app, &id, "owner", true).await?;
    Ok(id)
}

async fn set_role(app: &App, id: &str, role: &str, personal: bool) -> Result<()> {
    if !["owner", "developer", "viewer"].contains(&role) {
        return Err(Error::field("role", "is owner, developer or viewer"));
    }
    let mut tx = app.db.write(Who::Admin).await?;
    if role != "owner" {
        crate::http::keep_an_owner(&mut tx, id).await?;
    }
    tx.query(
        "insert into _admins (user_id, role, created_at, personal) values ($1, $2, $3, $4)
         on conflict (user_id) do update set role = excluded.role, personal = excluded.personal",
        &[id.into(), role.into(), now_ms().into(), i64::from(personal).into()],
    )
    .await?;
    // Kept answers were made with the rights of before.
    tx.query("delete from _idempotency where key like $1 || ':%'", &[id.into()]).await?;
    tx.commit().await?;
    app.rights.send_replace(());
    Ok(())
}

async fn overview(State(app): St, c: Caller) -> Out {
    admin(&c, "viewer")?;
    let schema = app.schema();
    let mut tables = Vec::new();
    for t in schema.tables.keys() {
        let n = app.db.admin_read(&format!("select count(*) from {}", crate::sql::ident(t)), &[]).await?[0][0].int();
        tables.push(json!({ "name": t, "rows": n }));
    }
    let day = now_ms() - 86_400_000;
    let one = |sql: &'static str| {
        let app = app.clone();
        async move { app.db.admin_read(sql, &[day.into()]).await.map(|r| r[0].clone()) }
    };
    let req = one("select count(*), coalesce(sum(case when status >= 500 then 1 else 0 end), 0), coalesce(avg(ms), 0.0) from _logs where at > $1 and method <> 'LOG'").await?;
    let failed = one("select count(*) from _jobs where status = 'failed' and created_at > $1").await?;
    let new = one("select count(*) from _accounts where created_at > $1").await?;
    let hours = app
        .db
        .admin_read(
            "select at / 3600000 * 3600000, count(*), sum(case when status >= 500 then 1 else 0 end) from _logs
             where at > $1 and method <> 'LOG' group by 1 order by 1",
            &[day.into()],
        )
        .await?;
    let backup = app.state("backup").await?.and_then(|s| serde_json::from_str::<Value>(&s).ok());
    Ok(Json(json!({
        "name": app.settings().name, "panel": app.panel.is_some(), "version": env!("CARGO_PKG_VERSION"), "database": match app.db.dialect() { crate::sql::Dialect::Sqlite => "SQLite", crate::sql::Dialect::Postgres => "PostgreSQL" },
        "started_at": iso(app.started), "tables": tables,
        "requests": { "count": req[0].int(), "errors": req[1].int(), "ms": match &req[2] { Val::Float(f) => *f, v => v.int() as f64 } },
        "hours": rows(hours, &["at", "requests", "errors"]), "failed_jobs": failed[0].int(), "new_people": new[0].int(), "backup": backup,
    })))
}

async fn schema(State(app): St, c: Caller) -> Out {
    admin(&c, "viewer")?;
    let s = app.schema();
    Ok(Json(json!({ "schema": *s, "toml": s.to_toml(), "hash": crypto::sha(s.to_toml()) })))
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Step {
    name: String,
    /// The schema to reach, as an object or as TOML. Or a ready migration.
    schema: Option<Schema>,
    toml: Option<String>,
    migration: Option<String>,
    rename_table: Vec<Rename>,
    rename_field: Vec<RenameField>,
    /// Why a table or a channel is opened to everybody. Needed when it is.
    reason: String,
    /// When the change set was read, so that a save does not undo the edits of somebody else.
    updated_at: String,
}

fn wrong(e: anyhow::Error) -> Error {
    Error::new(StatusCode::UNPROCESSABLE_ENTITY, "migration", format!("{e:#}"))
}

fn migration_of(app: &App, s: &Step) -> Result<Migration> {
    if let Some(m) = &s.migration {
        return Migration::from_toml(m).map_err(wrong);
    }
    let to = match (&s.schema, &s.toml) {
        (Some(s), _) => Schema::from_toml(&s.to_toml()).map_err(wrong)?,
        (_, Some(t)) => Schema::from_toml(t).map_err(wrong)?,
        _ => return Err(Error::bad("send schema, toml or migration")),
    };
    Migration::diff(&app.schema(), &to, s.rename_table.clone(), s.rename_field.clone()).map_err(wrong)
}

fn report(app: &App, m: &Migration) -> Result<Value> {
    let old = app.schema();
    let (new, was) = (m.apply_to(&old).map_err(wrong)?, m.renamed(&old).map_err(wrong)?);
    Ok(json!({
        "migration": m.to_toml(), "empty": m.is_empty(), "risky": m.is_risky(), "problems": new.problems(),
        "wider": access::wider(&was, &new), "narrower": access::narrower(&was, &new), "schema": new.to_toml(),
    }))
}

async fn schema_diff(State(app): St, c: Caller, Body2(s): Body2<Step>) -> Out {
    admin(&c, "developer")?;
    report(&app, &migration_of(&app, &s)?).map(Json)
}

/// Runs the migration for real and rolls it back, so what it says is what will happen.
async fn schema_check(State(app): St, c: Caller, Body2(s): Body2<Step>) -> Out {
    let who = admin(&c, "developer")?;
    let m = migration_of(&app, &s)?;
    may_migrate(&app, &c, &m)?;
    if !m.raw.is_empty() {
        app.audit(&who.user, "schema.check", "", json!({ "migration": m.to_toml() })).await?;
    }
    let mut r = report(&app, &m)?;
    if r["problems"].as_array().is_some_and(Vec::is_empty) {
        let _one = app.migrating.lock().await;
        match migrate::run(&app.db, &app.schema(), "check", &m, true).await {
            Ok(o) => {
                r["sql"] = json!(o.sql);
                r["took_ms"] = o.took_ms.into();
            }
            Err(e) => r["error"] = format!("{e:#}").into(),
        }
    }
    Ok(Json(r))
}

async fn schema_apply(State(app): St, c: Caller, Body2(s): Body2<Step>) -> Out {
    let who = careful(&c, "developer")?;
    let _one = app.migrating.lock().await;
    let m = migration_of(&app, &s)?;
    may_migrate(&app, &c, &m)?;
    let name = if s.name.is_empty() { migrate::stamped("studio") } else { s.name.clone() };
    apply(&app, &who.user, &name, &m, &s.reason).await.map(Json)
}

/// Raw SQL is for owners, and personal data is opened only by those who see it.
fn may_migrate(app: &App, c: &Caller, m: &Migration) -> Result<()> {
    if !m.raw.is_empty() {
        careful(c, "owner")?;
    }
    if c.veiled() {
        let old = app.schema();
        // A function or a webhook made for the new name would get this table.
        if let Some(r) = m.rename_table.iter().find(|r| old.is_personal(&r.from)) {
            return Err(Error::forbidden(format!("{} holds personal data, and your account may not see it", r.from)));
        }
        let (was, new) = (m.renamed(&old).map_err(wrong)?, m.apply_to(&old).map_err(wrong)?);
        if let Some(at) = access::unveils(&was, &new) {
            return Err(Error::forbidden(format!("{at} holds personal data, and your account may not see it")));
        }
    }
    Ok(())
}

/// The only way a schema changes on a running server.
pub async fn apply(app: &App, who: &str, name: &str, m: &Migration, reason: &str) -> Result<Value> {
    if m.is_empty() {
        return Err(Error::bad("nothing changes"));
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) || name.len() > 100 {
        return Err(Error::field("name", "is letters, digits, - and _"));
    }
    let old = app.schema();
    let new = m.apply_to(&old).map_err(wrong)?;
    let was = m.renamed(&old).map_err(wrong)?;
    let open: Vec<Value> =
        access::wider(&was, &new).into_iter().filter(|w| w["open"] == true && w["now"] == "always").collect();
    if !open.is_empty() && reason.trim().is_empty() {
        return Err(Error {
            fields: open
                .iter()
                .map(|w| {
                    (
                        format!("{}.{}", w["table"].as_str().unwrap_or(""), w["action"].as_str().unwrap_or("")),
                        "opens to everybody".to_string(),
                    )
                })
                .collect(),
            ..Error::new(StatusCode::UNPROCESSABLE_ENTITY, "reason", "this opens access to everybody, say why")
        });
    }
    // Lost data comes back only from a copy made before.
    let kept = match m.loses(&old).then(|| backup::create(app, app.backups.as_ref())) {
        None => None,
        Some(copy) => match copy.await {
            Ok(name) => Some(name),
            Err(e) => {
                // A column or a table removed by hand is what a copy trips over first.
                let (hand, _) = drift::find(&app.db).await?;
                if hand.is_empty() {
                    return Err(e.into());
                }
                let what: Vec<String> = hand.iter().map(drift::Change::text).collect();
                return Err(wrong(anyhow::anyhow!(
                    "the copy before this change failed: {e:#}. Changed by hand: {}; if that is the cause, record or revert it first",
                    what.join(", ")
                )));
            }
        },
    };
    let o = migrate::run(&app.db, &old, name, m, false).await.map_err(wrong)?;
    app.set_schema(o.schema);
    if !m.rename_table.is_empty() {
        let mut s = (*app.settings()).clone();
        for l in &mut s.requests_table {
            if let Some((t, n)) = l.split_once(':')
                && let Some(r) = m.rename_table.iter().find(|r| r.from == t)
            {
                *l = format!("{}:{n}", r.to);
            }
        }
        app.set_settings(s).await?;
    }
    app.audit(who, "schema.apply", name, json!({ "reason": reason, "backup": kept })).await?;
    app.written.notify_waiters();
    Ok(json!({ "name": name, "took_ms": o.took_ms, "backup": kept }))
}

const MIGRATIONS: [&str; 5] = ["name", "hash", "body", "at", "took_ms"];

async fn migrations(State(app): St, c: Caller) -> Out {
    admin(&c, "viewer")?;
    let r = app
        .db
        .admin_read("select name, hash, body, at, took_ms from _migrations order by at desc, name desc", &[])
        .await?;
    Ok(Json(json!({ "data": rows(r, &MIGRATIONS) })))
}

#[derive(Deserialize)]
struct Last {
    /// The migration the caller saw as the last one.
    name: String,
}

async fn undo(State(app): St, c: Caller, Body2(last): Body2<Last>) -> Out {
    let who = careful(&c, "developer")?;
    let _one = app.migrating.lock().await;
    let sql = "select name, body, schema from _migrations order by at desc, name desc limit 1";
    let r = app.db.admin_read(sql, &[]).await?.pop().ok_or_else(|| Error::bad("nothing to undo"))?;
    if r[0].text() != last.name {
        return Err(Error::conflict("moved", format!("the last migration is {} now", r[0].text())));
    }
    let (m, before) =
        (Migration::from_toml(&r[1].text()).map_err(wrong)?, Schema::from_toml(&r[2].text()).map_err(wrong)?);
    let mut back = m.undo(&before, &app.schema()).map_err(wrong)?;
    back.note = format!("Undo of {}", r[0].text());
    let empty: Vec<String> = back.add_field.iter().map(|f| format!("{}.{}", f.table, f.name)).collect();
    if !empty.is_empty() {
        back.note += &format!(". Empty now: {}", empty.join(", "));
    }
    may_migrate(&app, &c, &back)?;
    let mut done = apply(&app, &who.user, &migrate::stamped("undo"), &back, "undo").await?;
    done["migration"] = back.to_toml().into();
    Ok(Json(done))
}

/// What was changed in the database outside migrations, and the migration that would say it.
async fn drift_show(State(app): St, c: Caller) -> Out {
    admin(&c, "viewer")?;
    // A migration between the two looks of `find` would show as a change by hand.
    let _one = app.migrating.lock().await;
    let (changes, hash) = drift::find(&app.db).await?;
    let m = (!changes.is_empty()).then(|| drift::migration(&app.schema(), app.db.dialect(), &changes));
    let data: Vec<Value> = changes
        .iter()
        .map(|c| {
            let mut v = json!(c);
            v["text"] = c.text().into();
            v
        })
        .collect();
    Ok(Json(json!({
        "data": data, "hash": hash,
        "migration": m.as_ref().and_then(|m| m.as_ref().ok()).map(Migration::to_toml),
        "cannot_record": m.and_then(|m| m.err()).map(|e| e.to_string()),
    })))
}

#[derive(Deserialize)]
struct Seen {
    /// The mark of the changes the caller has seen.
    hash: String,
}

async fn drifted(app: &App, seen: &Seen) -> Result<Vec<drift::Change>> {
    let (changes, hash) = drift::find(&app.db).await?;
    if hash != seen.hash {
        return Err(Error::conflict("moved", "the database changed again, look once more"));
    }
    if changes.is_empty() {
        return Err(Error::bad("nothing was changed by hand"));
    }
    Ok(changes)
}

async fn drift_record(State(app): St, c: Caller, Body2(seen): Body2<Seen>) -> Out {
    let who = careful(&c, "developer")?;
    let _one = app.migrating.lock().await;
    let changes = drifted(&app, &seen).await?;
    let old = app.schema();
    let m = drift::migration(&old, app.db.dialect(), &changes).map_err(wrong)?;
    may_migrate(&app, &c, &m)?;
    let name = migrate::stamped("record");
    let o = drift::record(&app.db, &old, &name, &m, &changes).await.map_err(wrong)?;
    app.set_schema(o.schema);
    app.audit(&who.user, "schema.record", &name, json!({})).await?;
    app.written.notify_waiters();
    Ok(Json(json!({ "name": name, "migration": m.to_toml() })))
}

/// Owners only: it undoes what somebody did in the database.
async fn drift_revert(State(app): St, c: Caller, Body2(seen): Body2<Seen>) -> Out {
    let who = careful(&c, "owner")?;
    let _one = app.migrating.lock().await;
    let changes = drifted(&app, &seen).await?;
    drift::revert(&app.db, &app.schema(), &drift::mark(&changes)).await.map_err(wrong)?;
    let what: Vec<String> = changes.iter().map(drift::Change::text).collect();
    app.audit(&who.user, "schema.revert", "database", json!({ "changes": what })).await?;
    app.written.notify_waiters();
    Ok(Json(json!({ "reverted": what })))
}

const CHANGE: [&str; 6] = ["name", "title", "author", "status", "created_at", "updated_at"];

async fn changes(State(app): St, c: Caller) -> Out {
    admin(&c, "viewer")?;
    let sql = format!("select {} from _changes order by updated_at desc limit 200", CHANGE.join(", "));
    Ok(Json(json!({ "data": rows(app.db.admin_read(&sql, &[]).await?, &CHANGE) })))
}

#[derive(Deserialize)]
struct Open {
    name: String,
    #[serde(default)]
    title: String,
}

async fn change_open(State(app): St, c: Caller, Body2(o): Body2<Open>) -> Out {
    let who = admin(&c, "developer")?;
    if o.name.is_empty()
        || o.name.len() > 60
        || !o.name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Err(Error::field("name", "is lowercase letters, digits and -"));
    }
    let s = app.schema().to_toml();
    let now = now_ms();
    app.db
        .admin(
            "insert into _changes (name, title, base, schema, author, status, created_at, updated_at) values ($1, $2, $3, $3, $4, 'open', $5, $5)",
            &[o.name.clone().into(), o.title.into(), s.into(), who.user.clone().into(), now.into()],
        )
        .await?;
    app.audit(&who.user, "change.open", &o.name, json!({})).await?;
    Ok(Json(json!({ "name": o.name })))
}

#[derive(Default, Deserialize, serde::Serialize)]
#[serde(default)]
struct Renames {
    table: Vec<Rename>,
    field: Vec<RenameField>,
}

struct ChangeSet {
    renames: Renames,
    base: Schema,
    schema: Schema,
    status: String,
    updated_at: i64,
}

async fn change(app: &App, name: &str) -> Result<ChangeSet> {
    let r = app
        .db
        .admin_read("select base, schema, status, renames, updated_at from _changes where name = $1", &[name.into()])
        .await?
        .pop();
    let r = r.ok_or_else(Error::not_found)?;
    Ok(ChangeSet {
        base: Schema::from_toml(&r[0].text())?,
        schema: Schema::from_toml(&r[1].text())?,
        status: r[2].text(),
        renames: serde_json::from_str(&r[3].text()).unwrap_or_default(),
        updated_at: r[4].int(),
    })
}

/// Three-way merge by object. What both sides changed in different ways is a conflict for a person.
fn rebase(c: &ChangeSet, main: &Schema) -> (Schema, Vec<String>) {
    let mut out = main.clone();
    let mut clash = Vec::new();
    macro_rules! part {
        ($at:expr, $base:expr, $mine:expr, $main:expr, $set:expr) => {
            if $base != $mine && $mine != $main {
                if $main == $base { $set } else { clash.push($at) }
            }
        };
    }
    for n in c.base.roles.keys().chain(c.schema.roles.keys()) {
        let (b, m, x) = (c.base.roles.get(n), c.schema.roles.get(n), main.roles.get(n));
        part!(format!("roles.{n}"), b, m, x, {
            match m {
                Some(r) => drop(out.roles.insert(n.clone(), r.clone())),
                None => drop(out.roles.remove(n)),
            }
        });
    }
    for n in c.base.channels.keys().chain(c.schema.channels.keys()) {
        let (b, m, x) = (c.base.channels.get(n), c.schema.channels.get(n), main.channels.get(n));
        part!(format!("channels.{n}"), b, m, x, {
            match m {
                Some(r) => drop(out.channels.insert(n.clone(), r.clone())),
                None => drop(out.channels.remove(n)),
            }
        });
    }
    for n in c.base.views.keys().chain(c.schema.views.keys()) {
        let (b, m, x) = (c.base.views.get(n), c.schema.views.get(n), main.views.get(n));
        part!(format!("views.{n}"), b, m, x, {
            match m {
                Some(v) => drop(out.views.insert(n.clone(), v.clone())),
                None => drop(out.views.remove(n)),
            }
        });
    }
    for n in c.base.tables.keys().chain(c.schema.tables.keys()) {
        let (b, m, x) = (c.base.tables.get(n), c.schema.tables.get(n), main.tables.get(n));
        let (Some(b), Some(m), Some(x)) = (b, m, x) else {
            part!(n.clone(), b, m, x, {
                match m {
                    Some(t) => drop(out.tables.insert(n.clone(), t.clone())),
                    None => drop(out.tables.remove(n)),
                }
            });
            continue;
        };
        let Some(t) = out.tables.get_mut(n) else { continue };
        part!(format!("{n}.rules"), b.rules, m.rules, x.rules, t.rules.clone_from(&m.rules));
        part!(format!("{n}.indexes"), b.indexes, m.indexes, x.indexes, t.indexes.clone_from(&m.indexes));
        part!(format!("{n}.options"), b.options, m.options, x.options, t.options.clone_from(&m.options));
        part!(format!("{n}.note"), b.note, m.note, x.note, t.note.clone_from(&m.note));
        for f in b.fields.keys().chain(m.fields.keys()) {
            let (bf, mf, xf) = (b.fields.get(f), m.fields.get(f), x.fields.get(f));
            part!(format!("{n}.{f}"), bf, mf, xf, {
                match mf {
                    Some(v) => drop(t.fields.insert(f.clone(), v.clone())),
                    None => drop(t.fields.shift_remove(f)),
                }
            });
        }
    }
    clash.sort();
    clash.dedup();
    (out, clash)
}

async fn change_show(State(app): St, c: Caller, Path(name): Path<String>) -> Out {
    admin(&c, "viewer")?;
    let set = change(&app, &name).await?;
    let main = app.schema();
    let (to, clash) = rebase(&set, &main);
    let m = if clash.is_empty() {
        Migration::diff(&main, &to, set.renames.table.clone(), set.renames.field.clone())
    } else {
        Ok(Migration::default())
    };
    let mut r = report(&app, &m.map_err(wrong)?)?;
    r["hash"] = crypto::sha(r["migration"].as_str().unwrap_or("")).into();
    r["updated_at"] = iso(set.updated_at).into();
    r["renames"] = json!(set.renames);
    r["name"] = name.into();
    r["status"] = set.status.into();
    r["conflicts"] = json!(clash);
    r["own"] = json!(set.schema);
    Ok(Json(r))
}

async fn change_save(State(app): St, c: Caller, Path(name): Path<String>, Body2(s): Body2<Step>) -> Out {
    admin(&c, "developer")?;
    let to = match (&s.schema, &s.toml) {
        (Some(s), _) => Schema::from_toml(&s.to_toml()).map_err(wrong)?,
        (_, Some(t)) => Schema::from_toml(t).map_err(wrong)?,
        _ => return Err(Error::bad("send schema or toml")),
    };
    let set = change(&app, &name).await?;
    let changed = || Error::conflict("changed", "somebody else changed this change set");
    if !s.updated_at.is_empty() && s.updated_at != iso(set.updated_at) {
        return Err(changed());
    }
    Migration::diff(&set.base, &to, s.rename_table.clone(), s.rename_field.clone()).map_err(wrong)?;
    let renames = json!(Renames { table: s.rename_table, field: s.rename_field }).to_string();
    let sql = "update _changes set schema = $1, renames = $2, updated_at = $3 where name = $4 and status = 'open' and updated_at = $5 returning name";
    let now = now_ms().max(set.updated_at + 1);
    let p = [to.to_toml().into(), renames.into(), now.into(), name.clone().into(), set.updated_at.into()];
    if app.db.admin(sql, &p).await?.is_empty() {
        return Err(changed());
    }
    change_show(State(app), c, Path(name)).await
}

async fn change_drop(State(app): St, c: Caller, Path(name): Path<String>) -> Result<StatusCode> {
    let who = admin(&c, "developer")?;
    app.db.admin("delete from _changes where name = $1", &[name.clone().into()]).await?;
    app.audit(&who.user, "change.drop", &name, json!({})).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Reason {
    reason: String,
    /// Of the migration the caller saw. Without it whatever the change set holds now is applied.
    hash: String,
}

async fn change_apply(State(app): St, c: Caller, Path(name): Path<String>, Body2(r): Body2<Reason>) -> Out {
    let who = careful(&c, "developer")?;
    let _one = app.migrating.lock().await;
    let set = change(&app, &name).await?;
    if set.status != "open" {
        return Err(Error::conflict("applied", "this change is already applied"));
    }
    let main = app.schema();
    let (to, clash) = rebase(&set, &main);
    if !clash.is_empty() {
        return Err(Error {
            fields: clash.into_iter().map(|c| (c, "was also changed on main".to_string())).collect(),
            ..Error::conflict("conflict", "somebody changed the same things on main")
        });
    }
    let m = Migration::diff(&main, &to, set.renames.table, set.renames.field).map_err(wrong)?;
    if !r.hash.is_empty() && r.hash != crypto::sha(m.to_toml()) {
        return Err(Error::conflict("changed", "this change set is not what you saw any more"));
    }
    may_migrate(&app, &c, &m)?;
    let step = migrate::stamped(&name);
    let out = apply(&app, &who.user, &step, &m, &r.reason).await?;
    app.db
        .admin(
            "update _changes set status = 'applied', updated_at = $1 where name = $2",
            &[now_ms().into(), name.into()],
        )
        .await?;
    Ok(Json(out))
}

async fn matrix(State(app): St, c: Caller) -> Out {
    admin(&c, "viewer")?;
    Ok(Json(access::matrix(&app.schema())))
}

async fn access_probe(State(app): St, c: Caller) -> Out {
    admin(&c, "developer")?;
    let schema = app.schema();
    Ok(Json(json!({ "data": access::probe(&app.scope(&schema, None)).await? })))
}

#[derive(Deserialize)]
struct Shut {
    table: String,
    reason: String,
}

async fn access_close(State(app): St, c: Caller, Body2(s): Body2<Shut>) -> Out {
    let who = careful(&c, "developer")?;
    if s.reason.trim().is_empty() {
        return Err(Error::field("reason", "is required"));
    }
    let _one = app.migrating.lock().await;
    let old = app.schema();
    let mut new = (*old).clone();
    let t = new.tables.get_mut(&s.table).ok_or_else(|| Error::field("table", "does not exist"))?;
    // The words stay: fields of people that rules look at must not become theirs to change while the table is shut.
    for r in [&mut t.rules.read, &mut t.rules.create, &mut t.rules.update, &mut t.rules.delete].into_iter().flatten() {
        use crate::expr::{Expr, Op};
        let shut = |e: &Expr| matches!(e, Expr::Bin(Op::And, _, b) if **b == Expr::Bool(false));
        if !crate::expr::parse(r).is_ok_and(|e| shut(&e)) {
            *r = format!("({r}) && false");
        }
    }
    let m = Migration::diff(&old, &new, vec![], vec![]).map_err(wrong)?;
    apply(&app, &who.user, &migrate::stamped(&format!("close-{}", s.table)), &m, &s.reason).await.map(Json)
}

#[derive(Deserialize)]
struct Toml {
    toml: String,
}

async fn rules_test(State(app): St, c: Caller, Body2(t): Body2<Toml>) -> Out {
    admin(&c, "developer")?;
    let suite: access::Suite = toml::from_str(&t.toml).map_err(|e| Error::bad(e.to_string()))?;
    let schema = app.schema();
    let r = access::run_tests(&c.scope(&app, &schema), &suite).await?;
    Ok(Json(json!({ "ok": r.iter().all(|t| t["ok"] == true), "tests": r })))
}

#[derive(Deserialize)]
struct Explain {
    table: String,
    id: String,
    #[serde(rename = "do")]
    what: crate::schema::Action,
    /// Nobody means a visitor.
    user: Option<String>,
    next: Option<Row>,
}

async fn rules_explain(State(app): St, c: Caller, Body2(x): Body2<Explain>) -> Out {
    admin(&c, "viewer")?;
    let schema = app.schema();
    let scope = app.scope(&schema, None);
    let who = match &x.user {
        Some(u) => app.auth_of(u, 0).await?.ok_or_else(|| Error::field("user", "does not exist"))?,
        None => crate::sql::Auth::default(),
    };
    let mut tx = app.db.read(Who::Admin).await?;
    let old = scope.get_in(&mut tx, &x.table, &x.id, None).await?.ok_or_else(Error::not_found)?;
    let Some(rule) = scope.table(&x.table)?.rules.get(x.what) else {
        return Ok(Json(json!({ "rule": null, "value": false, "parts": [] })));
    };
    let e = crate::expr::parse(rule).map_err(|e| Error::bad(e.to_string()))?;
    if c.veiled() && x.next.is_some() {
        // `next.phone == record.phone` answers a guess, and it is a part of its own here.
        crate::sql::open_rule(&schema, &x.table, rule).map_err(|e| Error::field("next", e))?;
    }
    let next: Row = old.clone().into_iter().chain(x.next.unwrap_or_default()).collect();
    let next = (x.what == crate::schema::Action::Update).then_some(&next);
    access::explain(&scope, &mut tx, &x.table, &e, &who, &old, next).await.map(Json)
}

async fn rules_sql(State(app): St, c: Caller) -> Out {
    admin(&c, "viewer")?;
    let role = if let crate::db::Db::Postgres(p) = &app.db { p.app_role.clone() } else { "app".into() };
    let mut sql = crate::ddl::policies(&app.schema(), &role)?;
    if let crate::db::Db::Postgres(_) = &app.db {
        for r in app.db.admin_read(crate::ddl::OWN_POLICIES, &[]).await? {
            sql += &format!("-- of the project\n{};\n", r[0].text());
        }
    }
    Ok(Json(json!({ "sql": sql })))
}

async fn people(State(app): St, c: Caller, Query(mut q): Query<crate::records::ListQuery>) -> Out {
    admin(&c, "viewer")?;
    q.count.get_or_insert_with(|| "about".into());
    let schema = app.schema();
    let mut out = c.scope(&app, &schema).list(USERS, &q).await?;
    let ids: Vec<Value> = out["data"].as_array().into_iter().flatten().map(|r| r["id"].clone()).collect();
    let list = match app.db.dialect() {
        crate::sql::Dialect::Sqlite => "(select value from json_each($1))",
        crate::sql::Dialect::Postgres => "(select jsonb_array_elements_text($1::text::jsonb))",
    };
    let sql = format!(
        "select a.user_id, a.last_seen, a.banned_until, case when a.totp is null then 0 else 1 end,
         (select count(*) from _passkeys p where p.user_id = a.user_id), d.role
         from _accounts a left join _admins d on d.user_id = a.user_id where a.user_id in {list}"
    );
    let extra = app.db.admin_read(&sql, &[Value::Array(ids).to_string().into()]).await?;
    let extra = rows(extra, &["id", "last_seen", "banned_until", "totp", "passkeys", "studio"]);
    for r in out["data"].as_array_mut().into_iter().flatten() {
        r["account"] = extra.iter().find(|e| e["id"] == r["id"]).cloned().unwrap_or(Value::Null);
    }
    Ok(Json(out))
}

async fn person(State(app): St, c: Caller, Path(id): Path<String>) -> Out {
    admin(&c, "viewer")?;
    let schema = app.schema();
    let user = c.scope(&app, &schema).get(USERS, &id, None).await?;
    let p: [Val; 1] = [id.clone().into()];
    let acc = app
        .db
        .admin_read("select created_at, last_seen, banned_until, case when totp is null then 0 else 1 end from _accounts where user_id = $1", &p)
        .await?;
    let ses = app
        .db
        .admin_read("select id, created_at, seen_at, method, ip, agent from _sessions where user_id = $1 order by seen_at desc limit 50", &p)
        .await?;
    let ids = app.db.admin_read("select provider, email, created_at from _identities where user_id = $1", &p).await?;
    let mut ses = json!({ "data": rows(ses, &["id", "created_at", "seen_at", "method", "ip", "agent"]) });
    let mut ids = json!({ "data": rows(ids, &["provider", "email", "created_at"]) });
    if c.veiled() {
        hide(&mut ses, &["ip", "agent"]);
        hide(&mut ids, &["email"]);
    }
    let keys = app.db.admin_read("select id, name, created_at, used_at from _passkeys where user_id = $1", &p).await?;
    Ok(Json(json!({
        "user": user, "account": rows(acc, &["created_at", "last_seen", "banned_until", "totp"]).pop(),
        "sessions": ses["data"], "identities": ids["data"], "passkeys": rows(keys, &["id", "name", "created_at", "used_at"]),
    })))
}

async fn person_add(State(app): St, c: Caller, Body2(mut r): Body2<Row>) -> Out {
    let who = admin(&c, "developer")?;
    let password = r.shift_remove("password").and_then(|p| p.as_str().map(str::to_string)).filter(|p| !p.is_empty());
    let invite = r.shift_remove("invite") == Some(true.into());
    let schema = app.schema();
    let scope = c.scope(&app, &schema);
    if let Some(n) = r.iter().find(|(n, v)| !scope.may_grant(n, v, true)).map(|x| x.0) {
        return Err(Error::field(n, crate::records::GRANTS));
    }
    let mut tx = app.db.read(Who::Admin).await?;
    scope.own_files(&mut tx, USERS, "", &r).await?;
    scope.ask_keys(&mut tx, USERS, &r, true).await?;
    drop(tx);
    let added = auth::add_user(&app, r.clone(), password, true).await;
    let detail = if added.is_ok() { json!({}) } else { json!({ "refused": true }) };
    app.audit(&who.user, "people.add", added.as_deref().unwrap_or(""), detail).await?;
    let id = added?;
    if invite && let Some(email) = r.get("email").and_then(Value::as_str) {
        let email = auth::good_email(email)?;
        let token = auth::put_code(&app, "invite", Some(&id), Some(&email), "", 7 * 86_400_000).await?.0;
        let link = auth::letter_link(&app, "link", Some(&id), &token).await?;
        crate::mail::queue(&app, "mail", &email, "invite", &json!({ "link": link })).await?;
    }
    Ok(Json(json!({ "id": id })))
}

async fn person_change(State(app): St, c: Caller, Path(id): Path<String>, Body2(mut r): Body2<Row>) -> Out {
    // Whoever sets the address can reset the password.
    let email = r.contains_key("email");
    let who = if email { careful(&c, "developer")? } else { admin(&c, "developer")? };
    shield(&app, who, &id).await?;
    if email && who.user == id && who.admin.as_deref() != Some("owner") {
        // Instances of a panel know people by the address.
        return Err(Error::forbidden("only an owner can change the address of a person of the studio"));
    }
    let schema = app.schema();
    let until = r.shift_remove("banned_until");
    if until.as_ref().is_some_and(|u| !u.is_null()) || r.contains_key("email") {
        crate::panel::dismiss(&app, &id).await?;
    }
    let mut tx = app.db.write(Who::Admin).await?;
    tx.by(&who.user).await?;
    let ms: Option<Val> = match &until {
        None => None,
        Some(Value::Null) => Some(Val::Null),
        Some(v) => {
            let t = v
                .as_str()
                .and_then(|s| crate::value::norm_time(s).ok())
                .ok_or_else(|| Error::field("banned_until", "must be a time"))?;
            Some(t.parse::<jiff::Timestamp>().map_err(Error::internal)?.as_millisecond().into())
        }
    };
    // Everybody locks the owners first, then the person, then the account.
    if ms.as_ref().is_some_and(|m| *m != Val::Null) {
        crate::http::keep_an_owner(&mut tx, &id).await?;
    }
    let row = crate::records::Scope { staff: true, ..c.scope(&app, &schema) }
        .update_in(&mut tx, USERS, &id, &r, None)
        .await?;
    if let Some(ms) = ms {
        tx.query("update _accounts set banned_until = $1 where user_id = $2", &[ms, id.clone().into()]).await?;
        tx.query("delete from _sessions where user_id = $1", &[id.clone().into()]).await?;
    }
    let fields: Vec<&String> = r.keys().collect();
    audit_in(&mut tx, &who.user, "people.change", &id, json!({ "fields": fields, "banned_until": until })).await?;
    tx.commit().await?;
    app.rights.send_replace(());
    app.written.notify_waiters();
    Ok(Json(Value::Object(row)))
}

/// A developer must not become an owner by taking over the account of one.
async fn shield(app: &App, who: &Session, id: &str) -> Result<()> {
    if who.admin.as_deref() == Some("owner") || who.user == id {
        return Ok(());
    }
    let r = app.db.admin_read("select role from _admins where user_id = $1", &[id.into()]).await?;
    if r.is_empty() { Ok(()) } else { Err(Error::forbidden("only an owner can change people of the studio")) }
}

async fn person_drop(State(app): St, c: Caller, Path(id): Path<String>) -> Result<StatusCode> {
    let who = careful(&c, "developer")?;
    shield(&app, who, &id).await?;
    crate::http::remove_user(&app, &id).await?;
    app.audit(&who.user, "people.delete", &id, json!({})).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Signs an administrator in as a person for an hour. The person sees it in the list of sessions.
async fn person_enter(State(app): St, c: Caller, cl: Client, Path(id): Path<String>, Body2(r): Body2<Reason>) -> Out {
    let who = careful(&c, "owner")?;
    if r.reason.trim().is_empty() {
        return Err(Error::field("reason", "is required"));
    }
    let staff = app.db.admin_read("select role from _admins where user_id = $1", &[id.clone().into()]).await?;
    if !staff.is_empty() {
        return Err(Error::forbidden("nobody can enter as a person of the studio"));
    }
    app.audit(&who.user, "people.enter", &id, json!({ "reason": r.reason })).await?;
    let e = auth::open_session(&app, &id, &cl, "admin", false, Some(who.user.clone()), &[]).await?;
    Ok(Json(json!(e)))
}

/// A link with which a person sets a password, for an owner to hand over when no letter can.
async fn person_link(State(app): St, c: Caller, Path(id): Path<String>) -> Out {
    let who = careful(&c, "owner")?;
    let r = app.db.admin_read("select \"email\" from \"users\" where \"id\" = $1", &[id.clone().into()]).await?;
    let email = r.first().ok_or_else(Error::not_found)?[0].opt();
    let email = email.ok_or_else(|| Error::field("email", "is needed for a link"))?;
    let token = auth::put_code(&app, "reset", Some(&id), Some(&email), "", 86_400_000).await?.0;
    app.audit(&who.user, "people.link", &id, json!({})).await?;
    Ok(Json(json!({ "url": auth::letter_link(&app, "reset", Some(&id), &token).await? })))
}

async fn person_sign_out(State(app): St, c: Caller, Path(id): Path<String>) -> Result<StatusCode> {
    let who = admin(&c, "developer")?;
    shield(&app, who, &id).await?;
    auth::sign_out_all(&app, &id).await?;
    app.audit(&who.user, "people.sign-out", &id, json!({})).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn team(State(app): St, c: Caller) -> Out {
    admin(&c, "viewer")?;
    let sql = "select a.user_id, u.\"email\", u.\"name\", a.role, a.created_at, c.last_seen, case when a.role = 'owner' then 1 else a.personal end from _admins a
               join \"users\" u on u.\"id\" = a.user_id join _accounts c on c.user_id = a.user_id order by a.created_at";
    let mut list = rows(
        app.db.admin_read(sql, &[]).await?,
        &["id", "email", "name", "role", "created_at", "last_seen", "personal"],
    );
    for r in &mut list {
        r["personal"] = (r["personal"] == 1).into();
    }
    Ok(Json(json!({ "data": list })))
}

#[derive(Deserialize)]
struct Member {
    role: String,
    /// Sees personal fields. An owner always does.
    personal: Option<bool>,
}

async fn team_set(State(app): St, c: Caller, Path(id): Path<String>, Body2(r): Body2<Member>) -> Result<StatusCode> {
    let who = careful(&c, "owner")?;
    let had = app.db.admin_read("select personal from _admins where user_id = $1", &[id.clone().into()]).await?;
    let personal = r.personal.unwrap_or_else(|| had.first().is_some_and(|h| h[0].int() != 0));
    set_role(&app, &id, &r.role, personal).await?;
    crate::panel::dismiss(&app, &id).await?;
    app.audit(&who.user, "team.set", &id, json!({ "role": r.role, "personal": personal })).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn team_drop(State(app): St, c: Caller, Path(id): Path<String>) -> Result<StatusCode> {
    let who = careful(&c, "owner")?;
    crate::panel::dismiss(&app, &id).await?;
    let mut tx = app.db.write(Who::Admin).await?;
    crate::http::keep_an_owner(&mut tx, &id).await?;
    tx.query("delete from _admins where user_id = $1", &[id.clone().into()]).await?;
    audit_in(&mut tx, &who.user, "team.drop", &id, json!({})).await?;
    tx.commit().await?;
    app.rights.send_replace(());
    Ok(StatusCode::NO_CONTENT)
}

async fn logins(State(app): St, c: Caller) -> Out {
    admin(&c, "viewer")?;
    let sql = "select login, name, user_id, role, created_at from _logins order by created_at desc";
    let list = rows(app.db.admin_read(sql, &[]).await?, &["login", "name", "user_id", "role", "created_at"]);
    Ok(Json(json!({ "data": list })))
}

async fn login_add(State(app): St, c: Caller, Body2(n): Body2<crate::logins::New>) -> Out {
    let who = careful(&c, "owner")?;
    crate::logins::create(&app, &who.user, n).await.map(Json)
}

async fn history(State(app): St, c: Caller, Query(a): Query<crate::history::Ask>) -> Out {
    admin(&c, "viewer")?;
    crate::history::list(&app, &c, &a).await.map(Json)
}

async fn history_restore(State(app): St, c: Caller, Path(id): Path<i64>) -> Out {
    let who = admin(&c, "developer")?;
    crate::history::restore(&app, &c, &who.user, id).await.map(Json)
}

async fn login_drop(State(app): St, c: Caller, Path(l): Path<String>) -> Result<StatusCode> {
    let who = careful(&c, "owner")?;
    crate::logins::drop_one(&app, &who.user, &l).await?;
    Ok(StatusCode::NO_CONTENT)
}

const KEY: [&str; 9] = ["id", "name", "hint", "can", "nets", "created_at", "used_at", "expires_at", "revoked_at"];

async fn keys(State(app): St, c: Caller) -> Out {
    admin(&c, "viewer")?;
    let r = app.db.admin_read(&format!("select {} from _keys order by created_at desc", KEY.join(", ")), &[]).await?;
    let mut list = rows(r, &KEY);
    for k in &mut list {
        for n in ["can", "nets"] {
            k[n] = k[n].as_str().and_then(|s| serde_json::from_str(s).ok()).unwrap_or(Value::Null);
        }
    }
    Ok(Json(json!({ "data": list })))
}

#[derive(Deserialize)]
struct NewKey {
    name: String,
    can: Can,
    days: Option<i64>,
    /// Addresses and networks it works from. Without them it works from everywhere.
    #[serde(default)]
    nets: Vec<String>,
}

async fn key_add(State(app): St, c: Caller, Body2(k): Body2<NewKey>) -> Out {
    let who = careful(&c, "owner")?;
    if k.name.trim().is_empty() {
        return Err(Error::field("name", "is required"));
    }
    if k.can.0.is_empty() {
        return Err(Error::field("can", "is a list like visits:read"));
    }
    k.can.check(&app.schema())?;
    if let Some(n) = k.nets.iter().find(|n| n.parse::<crate::auth::Net>().is_err()) {
        return Err(Error::field("nets", format!("{n} is not an address or a network like 10.0.0.0/8")));
    }
    let (token, id, now) = (crypto::token("vk"), uuid::Uuid::now_v7().to_string(), now_ms());
    app.db
        .admin(
            "insert into _keys (id, name, hash, hint, can, created_at, expires_at, nets) values ($1, $2, $3, $4, $5, $6, $7, $8)",
            &[
                id.clone().into(),
                k.name.clone().into(),
                crypto::sha(&token).into(),
                token[..7].into(),
                json!(k.can).to_string().into(),
                now.into(),
                k.days.map(|d| now + d.clamp(1, 3650) * 86_400_000).into(),
                json!(k.nets).to_string().into(),
            ],
        )
        .await?;
    app.audit(&who.user, "key.add", &id, json!({ "name": k.name, "can": k.can, "nets": k.nets })).await?;
    Ok(Json(json!({ "id": id, "key": token })))
}

async fn key_drop(State(app): St, c: Caller, Path(id): Path<String>) -> Result<StatusCode> {
    let who = admin(&c, "owner")?;
    app.db
        .admin(
            "update _keys set revoked_at = $1 where id = $2 and revoked_at is null",
            &[now_ms().into(), id.clone().into()],
        )
        .await?;
    app.rights.send_replace(());
    app.audit(&who.user, "key.revoke", &id, json!({})).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn settings(State(app): St, c: Caller) -> Out {
    admin(&c, "viewer")?;
    Ok(Json(json!({
        "settings": *app.settings(), "providers": app.identities.keys().collect::<Vec<_>>(),
        "services": { "files": app.blobs.name(), "backups": app.backups.name(),
            "couriers": app.couriers.iter().map(|(k, c)| (k.to_string(), Value::from(c.name()))).collect::<serde_json::Map<_, _>>() },
        "public_url": app.config.public_url,
    })))
}

pub fn changed(now: &Settings, r: &Row) -> Result<Settings> {
    let mut v = json!(now);
    for (k, x) in r {
        if v.get(k).is_none() {
            return Err(Error::field(k, "does not exist"));
        }
        v[k] = x.clone();
    }
    let s: Settings = serde_json::from_value(v).map_err(|e| Error::bad(e.to_string()))?;
    let days = [
        ("session_days", s.session_days),
        ("idle_days", s.idle_days),
        ("log_days", s.log_days),
        ("event_days", s.event_days),
        ("track_days", s.track_days),
    ];
    if let Some((n, _)) = days.iter().find(|(_, d)| !(1..=3650).contains(d)) {
        return Err(Error::field(n, "is from 1 to 3650"));
    }
    if s.backup_hour.is_some_and(|h| !(0..24).contains(&h)) {
        return Err(Error::field("backup_hour", "is from 0 to 23"));
    }
    if !(1..=1000).contains(&s.backup_keep) {
        return Err(Error::field("backup_keep", "is from 1 to 1000"));
    }
    if !(1..=1024).contains(&s.file_limit_mb) {
        return Err(Error::field("file_limit_mb", "is from 1 to 1024"));
    }
    if s.file_quota_mb > 1_000_000 {
        return Err(Error::field("file_quota_mb", "is from 0 to 1000000"));
    }
    let limits = [
        ("requests_address", s.requests_address),
        ("requests_person", s.requests_person),
        ("requests_key", s.requests_key),
    ];
    if let Some((n, _)) = limits.iter().find(|(_, n)| !(1..=1_000_000).contains(n)) {
        return Err(Error::field(n, "is from 1 to 1000000"));
    }
    if s.table_limits().filter(|(_, n)| (1..=1_000_000).contains(n)).count() != s.requests_table.len() {
        return Err(Error::field("requests_table", "is a list like photos:60"));
    }
    if s.origins
        .iter()
        .any(|o| o == "*" || !(o.starts_with("https://") || o.starts_with("http://")) || o.matches('/').count() != 2)
    {
        return Err(Error::field("origins", "are addresses like https://app.example.com"));
    }
    if !s.app_url.is_empty() && !crate::http::safe_address(&s.app_url) {
        return Err(Error::field("app_url", "is an address like https://app.example.com"));
    }
    Ok(Settings { app_url: s.app_url.trim_end_matches('/').into(), ..s })
}

async fn settings_set(State(app): St, c: Caller, Body2(r): Body2<Row>) -> Out {
    let who = careful(&c, "owner")?;
    let s = changed(&app.settings(), &r)?;
    if let Some((t, _)) = s.table_limits().find(|(t, _)| !app.schema().tables.contains_key(*t))
        && r.contains_key("requests_table")
    {
        return Err(Error::field("requests_table", format!("there is no table {t}")));
    }
    app.set_settings(s).await?;
    app.audit(&who.user, "settings.set", "", json!({ "fields": r.keys().collect::<Vec<_>>() })).await?;
    settings(State(app), c).await
}

async fn secrets(State(app): St, c: Caller) -> Out {
    admin(&c, "developer")?;
    let r = app.db.admin_read("select key from _state where key like 'secret %' order by key", &[]).await?;
    let names: Vec<String> = r.iter().map(|r| r[0].text()["secret ".len()..].to_string()).collect();
    Ok(Json(json!({ "data": names })))
}

#[derive(Deserialize)]
struct ValueOnly {
    value: String,
}

async fn secret_set(
    State(app): St,
    c: Caller,
    Path(n): Path<String>,
    Body2(v): Body2<ValueOnly>,
) -> Result<StatusCode> {
    let who = careful(&c, "owner")?;
    if n.is_empty() || !n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(Error::field("name", "is letters, digits and _"));
    }
    crate::functions::set_secret(&app, &n, &v.value).await?;
    app.audit(&who.user, "secret.set", &n, json!({})).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn secret_drop(State(app): St, c: Caller, Path(n): Path<String>) -> Result<StatusCode> {
    let who = careful(&c, "owner")?;
    app.db.admin("delete from _state where key = $1", &[format!("secret {n}").into()]).await?;
    app.audit(&who.user, "secret.drop", &n, json!({})).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn logs(State(app): St, c: Caller, Query(q): Query<PageQuery>) -> Out {
    admin(&c, "viewer")?;
    let cond = match q.status.as_deref() {
        Some("errors") => "status >= 400",
        Some("broken") => "status >= 500",
        Some("functions") => "method = 'LOG'",
        _ => "1 = 1",
    };
    let look: &[&str] = if c.veiled() {
        &["case when path like '/files/%' then '' else path end", "user_id"]
    } else {
        &["path", "user_id", "detail"]
    };
    let cols = ["id", "at", "method", "path", "status", "ms", "user_id", "detail"];
    let Json(mut r) = page(&app, "_logs", &cols, &q, look, cond).await?;
    if c.veiled() {
        hide(&mut r, &["detail"]);
        for l in r["data"].as_array_mut().into_iter().flatten() {
            if l["path"].as_str().is_some_and(|p| p.starts_with("/files/")) {
                l["path"] = "/files/…".into();
            }
        }
    }
    Ok(Json(r))
}

async fn audit(State(app): St, c: Caller, Query(q): Query<PageQuery>) -> Out {
    let s = admin(&c, "viewer")?;
    let mut list = page(
        &app,
        "_audit",
        &["id", "at", "actor", "action", "target", "detail"],
        &q,
        &["actor", "action", "target"],
        "1 = 1",
    )
    .await?;
    if s.admin.as_deref() == Some("viewer") {
        hide(&mut list, &["detail"]);
    }
    Ok(list)
}

fn status_is(q: &PageQuery, known: &[&'static str]) -> String {
    known.iter().find(|k| q.status.as_deref() == Some(**k)).map_or("1 = 1".into(), |k| format!("status = '{k}'"))
}

async fn jobs(State(app): St, c: Caller, Query(q): Query<PageQuery>) -> Out {
    admin(&c, "viewer")?;
    let cond = status_is(&q, &["ready", "running", "done", "failed"]);
    let look: &[&str] = if c.veiled() { &["kind"] } else { &["kind", "payload", "error"] };
    let cols = ["id", "kind", "payload", "run_at", "tries", "max_tries", "status", "error", "created_at", "done_at"];
    let Json(mut r) = page(&app, "_jobs", &cols, &q, look, &cond).await?;
    if c.veiled() {
        hide(&mut r, &["payload", "error"]);
    }
    Ok(Json(r))
}

async fn job_retry(State(app): St, c: Caller, Path(id): Path<i64>) -> Result<StatusCode> {
    admin(&c, "developer")?;
    let sql =
        "update _jobs set status = 'ready', tries = 0, run_at = $1 where id = $2 and status = 'failed' returning id";
    if app.db.admin(sql, &[now_ms().into(), id.into()]).await?.is_empty() {
        return Err(Error::not_found());
    }
    app.job_ready.notify_one();
    Ok(StatusCode::ACCEPTED)
}

async fn inbox(State(app): St, c: Caller, Query(q): Query<PageQuery>) -> Out {
    admin(&c, "developer")?;
    let cond = status_is(&q, &["queued", "sent", "failed", "suppressed"]);
    let cols = [
        "id",
        "at",
        "channel",
        "recipient",
        "subject",
        "body",
        "html",
        "template",
        "status",
        "error",
        "tries",
        "sent_at",
    ];
    let look: &[&str] = if c.veiled() { &["template"] } else { &["recipient", "subject"] };
    let Json(mut r) = page(&app, "_inbox", &cols, &q, look, &cond).await?;
    if c.veiled() {
        hide(&mut r, &["recipient", "subject", "body", "html", "error"]);
    }
    for m in r["data"].as_array_mut().into_iter().flatten() {
        if m["body"].as_str().is_some_and(|b| b.starts_with(crate::mail::SEALED)) {
            m["body"] = Value::Null;
        }
    }
    Ok(Json(r))
}

#[derive(Deserialize)]
struct Send {
    #[serde(default = "mail_channel")]
    channel: String,
    to: String,
    template: String,
    #[serde(default)]
    params: Value,
}
fn mail_channel() -> String {
    "mail".into()
}

async fn send(State(app): St, c: Caller, Body2(s): Body2<Send>) -> Result<StatusCode> {
    match &c {
        Caller::Key { can, .. } => can.need(&s.channel, "send")?,
        _ => drop(admin(&c, "developer")?),
    }
    let params = if s.params.is_object() { s.params } else { json!({}) };
    crate::mail::queue(&app, &s.channel, &s.to, &s.template, &params).await?;
    app.audit(&c.name(), "mail.send", &s.template, json!({})).await?;
    Ok(StatusCode::ACCEPTED)
}

/// Addresses that refused a letter for good. Nothing is sent to them.
async fn stops(State(app): St, c: Caller) -> Out {
    admin(&c, "developer")?;
    let sql = "select recipient, reason, at from _suppressed order by at desc limit 1000";
    let mut r = json!({ "data": rows(app.db.admin_read(sql, &[]).await?, &["recipient", "reason", "at"]) });
    if c.veiled() {
        hide(&mut r, &["recipient", "reason"]);
    }
    Ok(Json(r))
}

async fn stop_drop(State(app): St, c: Caller, Path(to): Path<String>) -> Result<StatusCode> {
    let who = admin(&c, "developer")?;
    app.db.admin("delete from _suppressed where recipient = $1", &[to.into()]).await?;
    app.audit(&who.user, "stop.drop", "", json!({})).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn templates(State(app): St, c: Caller) -> Out {
    admin(&c, "viewer")?;
    let r = app.db.admin_read("select name, subject, updated_at from _templates order by name", &[]).await?;
    let mut list = rows(r, &["name", "subject", "updated_at"]);
    for (n, s, _) in crate::mail::OWN {
        if !list.iter().any(|t| t["name"] == n) {
            list.push(json!({ "name": n, "subject": s, "updated_at": null }));
        }
    }
    Ok(Json(json!({ "data": list })))
}

async fn template(State(app): St, c: Caller, Path(n): Path<String>) -> Out {
    admin(&c, "viewer")?;
    let t = crate::mail::template(&app, &n).await?;
    Ok(Json(json!({ "name": n, "subject": t.subject, "text": t.text, "html": t.html })))
}

#[derive(Deserialize)]
struct NewTemplate {
    subject: String,
    text: String,
    #[serde(default)]
    html: String,
    #[serde(default)]
    params: Value,
}

impl NewTemplate {
    fn parts(&self) -> crate::mail::Template {
        crate::mail::Template { subject: self.subject.clone(), text: self.text.clone(), html: self.html.clone() }
    }
}

async fn template_set(
    State(app): St,
    c: Caller,
    Path(n): Path<String>,
    Body2(t): Body2<NewTemplate>,
) -> Result<StatusCode> {
    // With another text such a letter could carry its link elsewhere.
    let who = admin(&c, if crate::mail::holds_key(&n) { "owner" } else { "developer" })?;
    let mut env = minijinja::Environment::new();
    for (k, v) in [("subject", &t.subject), ("text", &t.text), ("html", &t.html)] {
        env.add_template_owned(k, v.clone()).map_err(|e| Error::field(k, format!("{e:#}")))?;
    }
    app.db
        .admin(
            "insert into _templates (name, subject, body, html, updated_at) values ($1, $2, $3, $4, $5)
             on conflict (name) do update set subject = excluded.subject, body = excluded.body, html = excluded.html, updated_at = excluded.updated_at",
            &[n.clone().into(), t.subject.into(), t.text.into(), t.html.into(), now_ms().into()],
        )
        .await?;
    app.audit(&who.user, "template.set", &n, json!({})).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn template_drop(State(app): St, c: Caller, Path(n): Path<String>) -> Result<StatusCode> {
    let who = admin(&c, if crate::mail::holds_key(&n) { "owner" } else { "developer" })?;
    app.db.admin("delete from _templates where name = $1", &[n.clone().into()]).await?;
    app.audit(&who.user, "template.drop", &n, json!({})).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn template_preview(State(app): St, c: Caller, Path(_): Path<String>, Body2(t): Body2<NewTemplate>) -> Out {
    admin(&c, "developer")?;
    let mut p = if t.params.is_object() { t.params.clone() } else { json!({}) };
    p["app"] = app.settings().name.clone().into();
    let m = crate::mail::render(&t.parts(), &p)?;
    Ok(Json(json!(m)))
}

async fn hooks(State(app): St, c: Caller) -> Out {
    let s = admin(&c, "viewer")?;
    let mut r = app
        .db
        .admin_read("select id, url, events, enabled, created_at from _webhooks order by created_at", &[])
        .await?;
    // For many services the address of a webhook is its key.
    if s.admin.as_deref() == Some("viewer") {
        for h in &mut r {
            let host = reqwest::Url::parse(&h[1].text()).ok().and_then(|u| u.host_str().map(str::to_string));
            h[1] = format!("https://{}/…", host.unwrap_or_default()).into();
        }
    }
    Ok(Json(json!({ "data": rows(r, &["id", "url", "events", "enabled", "created_at"]) })))
}

#[derive(Deserialize)]
struct NewHook {
    url: String,
    events: Vec<String>,
}

async fn hook_add(State(app): St, c: Caller, Body2(h): Body2<NewHook>) -> Out {
    let who = careful(&c, "developer")?;
    if !reqwest::Url::parse(&h.url).is_ok_and(|u| u.scheme() == "https" && u.username().is_empty()) {
        return Err(Error::field("url", "must start with https://"));
    }
    if h.events.is_empty() {
        return Err(Error::field("events", "is a list like visits.update"));
    }
    let events = crate::hooks::known(&app.schema(), &h.events).map_err(|e| Error::field("events", e))?;
    if crate::hooks::personal(&app.schema(), &events) {
        personal(who)?;
    }
    let (id, secret) = (uuid::Uuid::now_v7().to_string(), crypto::token("wh"));
    app.db
        .admin(
            "insert into _webhooks (id, url, events, secret, enabled, created_at) values ($1, $2, $3, $4, 1, $5)",
            &[
                id.clone().into(),
                h.url.into(),
                json!(events).to_string().into(),
                crate::functions::seal(&app, &secret).into(),
                now_ms().into(),
            ],
        )
        .await?;
    app.audit(&who.user, "webhook.add", &id, json!({})).await?;
    Ok(Json(json!({ "id": id, "secret": secret })))
}

async fn hook_drop(State(app): St, c: Caller, Path(id): Path<String>) -> Result<StatusCode> {
    let who = admin(&c, "developer")?;
    app.db.admin("delete from _webhooks where id = $1", &[id.clone().into()]).await?;
    app.audit(&who.user, "webhook.drop", &id, json!({})).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn functions(State(app): St, c: Caller) -> Out {
    admin(&c, "viewer")?;
    let r = app
        .db
        .admin_read("select name, config, length(wasm), version, updated_at from _functions order by name", &[])
        .await?;
    let mut list = rows(r, &["name", "config", "size", "version", "updated_at"]);
    for f in &mut list {
        f["config"] = f["config"].as_str().and_then(|s| serde_json::from_str(s).ok()).unwrap_or(Value::Null);
    }
    Ok(Json(json!({ "data": list })))
}

#[derive(Deserialize)]
struct NewFunction {
    /// The module in base64. Empty keeps the stored one.
    #[serde(default)]
    wasm: String,
    #[serde(default)]
    config: Setup,
}

async fn function_set(
    State(app): St,
    c: Caller,
    Path(n): Path<String>,
    Body2(mut f): Body2<NewFunction>,
) -> Result<StatusCode> {
    let who = careful(&c, "developer")?;
    use base64::Engine;
    let old =
        app.db.admin_read("select wasm, config from _functions where name = $1", &[n.clone().into()]).await?.pop();
    let had: Setup = old.as_ref().and_then(|r| serde_json::from_str(&r[1].text()).ok()).unwrap_or_default();
    let fresh = !f.wasm.is_empty() && !f.config.secrets.is_empty();
    if (fresh || f.config.secrets.iter().any(|s| !had.secrets.contains(s))) && who.admin.as_deref() != Some("owner") {
        // The code of a function can hand out every secret it is given.
        return Err(Error::field("secrets", "only an owner gives secrets to a function or changes one that has them"));
    }
    f.config.on = crate::hooks::known(&app.schema(), &f.config.on).map_err(|e| Error::field("on", e))?;
    if f.config.can.personal(&app.schema()) || crate::hooks::personal(&app.schema(), &f.config.on) {
        personal(who)?;
    }
    let wasm = if f.wasm.is_empty() {
        old.and_then(|r| crypto::unb64(&r[0].text())).ok_or_else(|| Error::field("wasm", "is required"))?
    } else {
        base64::engine::general_purpose::STANDARD
            .decode(f.wasm.trim())
            .ok()
            .or_else(|| crypto::unb64(f.wasm.trim()))
            .ok_or_else(|| Error::field("wasm", "must be base64"))?
    };
    crate::functions::save(&app, &n, wasm, &f.config).await?;
    app.audit(&who.user, "function.set", &n, json!(f.config)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn function_drop(State(app): St, c: Caller, Path(n): Path<String>) -> Result<StatusCode> {
    let who = careful(&c, "developer")?;
    app.db.admin("delete from _functions where name = $1", &[n.clone().into()]).await?;
    app.db.admin("delete from _schedules where name = $1", &[format!("fn:{n}").into()]).await?;
    app.audit(&who.user, "function.drop", &n, json!({})).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn function_run(State(app): St, c: Caller, Path(n): Path<String>, Body2(input): Body2<Value>) -> Out {
    let who = admin(&c, "developer")?;
    let r = app.db.admin_read("select config from _functions where name = $1", &[n.clone().into()]).await?;
    let config: Setup = r.first().and_then(|r| serde_json::from_str(&r[0].text()).ok()).unwrap_or_default();
    if config.can.personal(&app.schema()) {
        personal(who)?;
    }
    app.audit(&who.user, "function.run", &n, json!({})).await?;
    crate::functions::run(&app, &n, input).await.map(Json)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FileQuery {
    before: Option<String>,
    search: String,
    record: Option<String>,
}

async fn files(State(app): St, c: Caller, Query(q): Query<FileQuery>) -> Out {
    admin(&c, "viewer")?;
    let cols = ["id", "name", "mime", "size", "owner", "table_name", "record_id", "field", "created_at", "personal"];
    // Dropped files have the time 0 and wait for the sweep.
    let mut sql = format!("select {} from _files where created_at > 0 and lower(name) like $1", cols.join(", "));
    let mut p: Vec<Val> = vec![format!("%{}%", q.search.to_lowercase().replace('%', "")).into()];
    for (cond, v) in [("id < ", q.before), ("record_id = ", q.record)] {
        if let Some(v) = v {
            p.push(v.into());
            sql += &format!(" and {cond}${}", p.len());
        }
    }
    if let Some(me) = c.behind_veil() {
        // The id of a free file is enough to have a function put it into an open field.
        p.push(me.into());
        sql += &format!(" and (record_id is not null or owner = ${})", p.len());
        if !q.search.is_empty() {
            sql += " and personal = 0";
        }
    }
    let mut r = app.db.admin_read(&format!("{sql} order by id desc limit 100"), &p).await?;
    if c.veiled() {
        r.iter_mut().filter(|f| f[9].int() != 0).for_each(|f| f[1] = Val::Null);
    }
    let next = (r.len() == 100).then(|| r[99][0].text());
    let sum = app
        .db
        .admin_read("select count(*), cast(coalesce(sum(size), 0) as bigint) from _files where created_at > 0", &[])
        .await?;
    Ok(Json(json!({ "data": rows(r, &cols), "next": next, "count": sum[0][0].int(), "size": sum[0][1].int() })))
}

async fn backups(State(app): St, c: Caller) -> Out {
    admin(&c, "viewer")?;
    let list: Vec<Value> =
        backup::list(app.backups.as_ref()).await?.into_iter().map(|(n, s)| json!({ "name": n, "size": s })).collect();
    Ok(Json(json!({ "data": list, "store": app.backups.name() })))
}

async fn backup_make(State(app): St, c: Caller) -> Out {
    let who = admin(&c, "developer")?;
    let name = backup::create(&app, app.backups.as_ref()).await?;
    backup::made(&app, &name).await?;
    app.audit(&who.user, "backup.make", &name, json!({})).await?;
    Ok(Json(json!({ "name": name })))
}

async fn backup_key(State(app): St, c: Caller) -> Out {
    let who = careful(&c, "owner")?;
    app.audit(&who.user, "backup.key", "", json!({})).await?;
    Ok(Json(json!({ "key": backup::key_text(&backup::key(&app)) })))
}

async fn backup_check(State(app): St, c: Caller, Path(n): Path<String>) -> Out {
    admin(&c, "developer")?;
    let r = backup::check(app.backups.as_ref(), &n, &backup::key(&app), &app.config.data).await;
    let m = r.map_err(|e| Error::conflict("backup", format!("{e:#}")))?;
    Ok(Json(json!({ "ok": true, "at": m.at, "rows": m.rows, "files": m.blobs.len() })))
}

async fn backup_drop(State(app): St, c: Caller, Path(n): Path<String>) -> Result<StatusCode> {
    let who = careful(&c, "owner")?;
    backup::remove(app.backups.as_ref(), &n).await.map_err(|e| Error::bad(e.to_string()))?;
    app.audit(&who.user, "backup.drop", &n, json!({})).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Sql {
    sql: String,
    #[serde(default)]
    write: bool,
    /// Only the plan, always with the rights of reading.
    #[serde(default)]
    plan: bool,
}

/// The audit is kept for long, so it holds the shape of a statement and none of the values in it.
fn without_values(sql: &str) -> String {
    let mut out = String::new();
    let mut rest = sql;
    // Everything up to and with `end`, or the rest of the text.
    let upto = |s: &str, from: usize, end: &str| s[from..].find(end).map_or(s.len(), |n| from + n + end.len());
    while let Some(c) = rest.chars().next() {
        let last = out.chars().last();
        let word = last.is_some_and(|l| l.is_alphanumeric() || l == '_' || l == '$');
        let dollar = (c == '$' && !word).then(|| rest[1..].find('$').map(|n| &rest[..n + 2])).flatten().filter(|t| {
            t[1..t.len() - 1].chars().all(|c| c.is_alphanumeric() || c == '_')
                && !t[1..].starts_with(|c: char| c.is_ascii_digit())
        });
        let (n, put) = if c == '\'' {
            let slashes = matches!(last, Some('e' | 'E'));
            let mut skip = false;
            let end = rest.char_indices().skip(1).find(|(_, c)| {
                let ends = *c == '\'' && !skip;
                skip = slashes && *c == '\\' && !skip;
                ends
            });
            (end.map_or(rest.len(), |(n, _)| n + 1), "'…'")
        } else if let Some(tag) = dollar {
            (upto(rest, tag.len(), tag), "'…'")
        } else if rest.starts_with("--") {
            (upto(rest, 0, "\n"), "\n")
        } else if rest.starts_with("/*") {
            (upto(rest, 2, "*/"), " ")
        } else if c == '"' {
            let n = upto(rest, 1, "\"");
            (n, &rest[..n])
        } else if c.is_ascii_digit() && !word {
            (rest.find(|c: char| !c.is_ascii_alphanumeric() && c != '.').unwrap_or(rest.len()), "…")
        } else {
            (c.len_utf8(), &rest[..c.len_utf8()])
        };
        out.push_str(put);
        rest = &rest[n..];
    }
    out.chars().take(4000).collect()
}

/// Raw SQL goes past all rules, so it is only for owners and developers, and changes need a fresh proof.
async fn sql(State(app): St, c: Caller, Body2(q): Body2<Sql>) -> Out {
    let write = q.write && !q.plan;
    // Written SQL can make anybody an owner.
    let who = if write { careful(&c, "owner")? } else { admin(&c, "developer")? };
    personal(who)?;
    let start = std::time::Instant::now();
    let took = || start.elapsed().as_secs_f64() * 1000.0;
    let fail = |e: crate::db::DbError| Error::new(StatusCode::UNPROCESSABLE_ENTITY, "sql", e.to_string());
    let text = q.sql.trim().trim_end_matches(';');
    if q.plan {
        let plan = app.db.read(Who::Reader).await?.plan(text).await.map_err(fail)?;
        return Ok(Json(json!({ "plan": plan, "ms": took() })));
    }
    if let Err(e) = remember(&app, &who.user, text, write).await {
        tracing::error!("the history of SQL: {e}");
    }
    let mut tx = if write { app.db.write(Who::Admin).await? } else { app.db.read(Who::Reader).await? };
    let a = tx.answer(text, &[], 1001).await.map_err(fail)?;
    if write {
        tx.commit().await.map_err(fail)?;
        app.answers.clear();
        app.written.notify_waiters();
        app.audit(&who.user, "sql.write", "", json!({ "sql": without_values(&q.sql) })).await?;
    }
    let more = a.rows.len() > 1000;
    let list: Vec<Vec<Value>> =
        a.rows.into_iter().take(1000).map(|r| r.into_iter().map(crate::db::json_of).collect()).collect();
    Ok(Json(json!({ "columns": a.columns, "rows": list, "more": more, "ms": took() })))
}

/// The last 100 different texts of a person. They hold values, so nobody else reads them.
async fn remember(app: &App, user: &str, sql: &str, write: bool) -> Result<()> {
    if sql.is_empty() || sql.len() > 64 * 1024 {
        return Ok(());
    }
    let mut tx = app.db.write(Who::Admin).await?;
    if tx.dialect() == crate::sql::Dialect::Postgres {
        // One request of a person at a time, or two of them both add the same text. A deletion locks this row first too.
        let lock = "select 1 from \"users\" where \"id\" = $1 for no key update";
        if tx.query(lock, &[user.into()]).await?.is_empty() {
            return Ok(());
        }
    }
    tx.query("delete from _sql_history where user_id = $1 and sql = $2", &[user.into(), sql.into()]).await?;
    tx.query(
        "insert into _sql_history (at, user_id, sql, wrote) values ($1, $2, $3, $4)",
        &[now_ms().into(), user.into(), sql.into(), i64::from(write).into()],
    )
    .await?;
    tx.query(
        "delete from _sql_history where user_id = $1 and id not in
         (select id from _sql_history where user_id = $1 order by id desc limit 100)",
        &[user.into()],
    )
    .await?;
    Ok(tx.commit().await?)
}

async fn sql_history(State(app): St, c: Caller) -> Out {
    let who = admin(&c, "developer")?;
    personal(who)?;
    let sql = "select at, sql, wrote from _sql_history where user_id = $1 order by id desc";
    let r = app.db.admin_read(sql, &[who.user.clone().into()]).await?;
    Ok(Json(json!({ "data": rows(r, &["at", "sql", "wrote"]) })))
}

/// Saved queries: SQL of a developer behind an address, with checked parameters.
async fn queries(State(app): St, c: Caller) -> Out {
    admin(&c, "viewer")?;
    let sql = "select name, sql, params, who, note, updated_at, cache from _queries order by name";
    let r = app.db.admin_read(sql, &[]).await?;
    Ok(Json(json!({ "data": rows(r, &["name", "sql", "params", "who", "note", "updated_at", "cache"]) })))
}

#[derive(Deserialize)]
struct NewQuery {
    sql: String,
    /// Names in the order of `$1`, `$2`…, each with a type like `day:date`; `auth.id` is filled by the server.
    #[serde(default)]
    params: Vec<String>,
    who: String,
    #[serde(default)]
    note: String,
    /// Seconds an answer is kept.
    #[serde(default)]
    cache: i64,
}

async fn query_set(State(app): St, c: Caller, Path(n): Path<String>, Body2(q): Body2<NewQuery>) -> Result<StatusCode> {
    let who = careful(&c, "developer")?;
    personal(who)?;
    let known = ["anyone", "user", "key"].contains(&q.who.as_str()) || app.schema().roles.contains_key(&q.who);
    if !known {
        return Err(Error::field("who", "is anyone, user, key or a role"));
    }
    if !crate::schema::valid_name(&n) {
        return Err(Error::field("name", "is up to 28 lowercase letters, digits and _"));
    }
    if !(0..=saved::LONGEST).contains(&q.cache) {
        return Err(Error::field("cache", format!("is 0 to {} seconds", saved::LONGEST)));
    }
    let types =
        q.params.iter().map(|p| saved::param(p).map(|(_, k)| k.pg())).collect::<std::result::Result<Vec<_>, _>>();
    let types = types.map_err(|e| Error::field("params", e))?;
    let mut tx = app.db.read(Who::Reader).await?;
    tx.check(&q.sql, &types).await.map_err(|e| Error::field("sql", e.to_string()))?;
    drop(tx);
    app.db
        .admin(
            "insert into _queries (name, sql, params, who, note, updated_at, cache) values ($1, $2, $3, $4, $5, $6, $7)
             on conflict (name) do update set sql = excluded.sql, params = excluded.params, who = excluded.who, note = excluded.note,
             updated_at = excluded.updated_at, cache = excluded.cache",
            &[
                n.clone().into(),
                q.sql.into(),
                json!(q.params).to_string().into(),
                q.who.clone().into(),
                q.note.into(),
                now_ms().into(),
                q.cache.into(),
            ],
        )
        .await?;
    app.answers.clear();
    app.audit(&who.user, "query.set", &n, json!({ "who": q.who })).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn query_drop(State(app): St, c: Caller, Path(n): Path<String>) -> Result<StatusCode> {
    let who = admin(&c, "developer")?;
    app.db.admin("delete from _queries where name = $1", &[n.clone().into()]).await?;
    app.answers.clear();
    app.audit(&who.user, "query.drop", &n, json!({})).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn run_saved(
    State(app): St,
    c: Caller,
    Path(n): Path<String>,
    Query(given): Query<std::collections::HashMap<String, String>>,
) -> Result<Response> {
    let sql = "select sql, params, who, cache from _queries where name = $1";
    let r = app.db.admin_read(sql, &[n.clone().into()]).await?.pop();
    let r = r.ok_or_else(Error::not_found)?;
    let who = r[2].text();
    let ok = match &c {
        Caller::Admin { .. } => true,
        Caller::Key { can, .. } => can.allows(&n, "query"),
        _ => who == "anyone" || c.person().is_some_and(|a| a.id.is_some() && (who == "user" || who == a.role)),
    };
    if !ok {
        return Err(Error::not_found());
    }
    if let Caller::Admin { session, .. } | Caller::As { session, .. } = &c {
        personal(session)?;
    }
    let names: Vec<String> = serde_json::from_str(&r[1].text()).unwrap_or_default();
    let mut params: Vec<Val> = Vec::new();
    let mut types = Vec::new();
    for p in &names {
        let (name, kind) = saved::stored(p);
        types.push(kind.pg());
        params.push(match name {
            "auth.id" => c.person().and_then(|a| a.id.clone()).into(),
            "auth.role" => c.person().map(|a| a.role.clone()).into(),
            name => {
                let v = given.get(name).ok_or_else(|| Error::field(name, "is required"))?;
                kind.read(v).map_err(|e| Error::field(name, e))?
            }
        });
    }
    let send = |body: Arc<str>| ([(CONTENT_TYPE, "application/json")], body.to_string()).into_response();
    // The rights were checked above, on every request. The key keeps callers apart even when their parameters are the same.
    let (round, keep) = (app.answers.round(), r[3].int());
    let given: Vec<Value> = params.iter().cloned().map(crate::db::json_of).collect();
    let key = json!([n, r[0].text(), names, c.name(), given]).to_string();
    if keep > 0
        && let Some(body) = app.answers.get(&key)
    {
        return Ok(send(body));
    }
    let mut tx = app.db.read(Who::Reader).await?;
    let a = tx.answer_as(&r[0].text(), &params, &types, 1000).await.map_err(|e| match e {
        // Postgres puts the value of a row into its message, and the caller may be a visitor.
        crate::db::DbError::Bad(_) => Error::bad("the query does not work with these values"),
        e => e.into(),
    })?;
    let list: Vec<Row> = a.rows.into_iter().map(|r| crate::db::row_of(&a.columns, r)).collect();
    let body: Arc<str> = json!({ "data": list }).to_string().into();
    if keep > 0 {
        app.answers.put(round, key, body.clone(), now_ms() + keep * 1000);
    }
    Ok(send(body))
}

async fn boards(State(app): St, c: Caller) -> Out {
    admin(&c, "viewer")?;
    let mut list = rows(
        app.db.admin_read("select name, body, updated_at from _boards order by name", &[]).await?,
        &["name", "body", "updated_at"],
    );
    for b in &mut list {
        b["body"] = b["body"].as_str().and_then(|s| serde_json::from_str(s).ok()).unwrap_or(Value::Null);
    }
    Ok(Json(json!({ "data": list })))
}

async fn board_set(State(app): St, c: Caller, Path(n): Path<String>, Body2(v): Body2<Value>) -> Result<StatusCode> {
    admin(&c, "developer")?;
    let sql = "insert into _boards (name, body, updated_at) values ($1, $2, $3) on conflict (name) do update set body = excluded.body, updated_at = excluded.updated_at";
    app.db.admin(sql, &[n.into(), v.to_string().into(), now_ms().into()]).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn board_drop(State(app): St, c: Caller, Path(n): Path<String>) -> Result<StatusCode> {
    admin(&c, "developer")?;
    app.db.admin("delete from _boards where name = $1", &[n.into()]).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn flags(State(app): St, c: Caller) -> Out {
    admin(&c, "viewer")?;
    let r = app.db.admin_read("select name, rule, note, enabled from _flags order by name", &[]).await?;
    Ok(Json(json!({ "data": rows(r, &["name", "rule", "note", "enabled"]) })))
}

#[derive(Deserialize)]
struct NewFlag {
    rule: String,
    #[serde(default)]
    note: String,
    enabled: bool,
}

async fn flag_set(State(app): St, c: Caller, Path(n): Path<String>, Body2(f): Body2<NewFlag>) -> Result<StatusCode> {
    let who = admin(&c, "developer")?;
    crate::sql::alone(&app.schema(), app.db.dialect(), &crate::sql::Auth::default(), &f.rule, &mut vec![])
        .map_err(|e| Error::field("rule", e))?;
    app.db
        .admin(
            "insert into _flags (name, rule, note, enabled) values ($1, $2, $3, $4)
             on conflict (name) do update set rule = excluded.rule, note = excluded.note, enabled = excluded.enabled",
            &[n.clone().into(), f.rule.into(), f.note.into(), i64::from(f.enabled).into()],
        )
        .await?;
    app.audit(&who.user, "flag.set", &n, json!({ "enabled": f.enabled })).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn flag_drop(State(app): St, c: Caller, Path(n): Path<String>) -> Result<StatusCode> {
    let who = admin(&c, "developer")?;
    app.db.admin("delete from _flags where name = $1", &[n.clone().into()]).await?;
    app.audit(&who.user, "flag.drop", &n, json!({})).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// What is worth fixing, each with the thing it is about.
async fn advisor(State(app): St, c: Caller) -> Out {
    admin(&c, "viewer")?;
    let schema = app.schema();
    let mut out = Vec::new();
    for ((at, action), rule) in access::places(&schema) {
        if access::verdict(&schema, rule, None) == access::Verdict::Always {
            let level = if ["read", "listen"].contains(&action) { "warning" } else { "danger" };
            out.push(json!({ "level": level, "kind": "open", "at": at, "action": action }));
        }
    }
    for (tn, t) in &schema.tables {
        for (n, _) in t.fields.iter().filter(|(_, f)| f.personal && !f.hidden && f.read.is_none()) {
            if access::verdict(&schema, t.rules.read.as_deref(), None) == access::Verdict::Always {
                out.push(json!({ "level": "danger", "kind": "personal_open", "at": format!("{tn}.{n}") }));
            }
        }
    }
    let slow = app
        .db
        .admin_read(
            "select path, count(*), avg(ms) from _logs where at > $1 and method <> 'LOG' and path not like '/admin/%' group by path having avg(ms) > 300 order by 3 desc limit 10",
            &[(now_ms() - 86_400_000).into()],
        )
        .await?;
    out.extend(slow.iter().map(
        |r| json!({ "level": "warning", "kind": "slow", "at": r[0].text(), "count": r[1].int(), "ms": r[2].int() }),
    ));
    if app.state("backup").await?.is_none() {
        out.push(json!({ "level": "warning", "kind": "no_backup", "at": "backups" }));
    }
    let weak = app
        .db
        .admin_read(
            "select u.\"email\" from _admins a join \"users\" u on u.\"id\" = a.user_id join _accounts c on c.user_id = a.user_id
             where c.totp is null and not exists (select 1 from _passkeys p where p.user_id = a.user_id)",
            &[],
        )
        .await?;
    out.extend(weak.iter().map(|r| json!({ "level": "warning", "kind": "no_mfa", "at": r[0].text() })));
    Ok(Json(json!({ "data": out })))
}

#[derive(Deserialize)]
struct Span {
    days: Option<i64>,
}

async fn analytics(State(app): St, c: Caller, Query(s): Query<Span>) -> Out {
    admin(&c, "viewer")?;
    track::overview(&app, s.days.unwrap_or(30)).await.map(Json)
}
async fn funnel(State(app): St, c: Caller, Body2(f): Body2<track::Funnel>) -> Out {
    admin(&c, "viewer")?;
    track::funnel(&app, &f).await.map(Json)
}
async fn retention(State(app): St, c: Caller, Query(s): Query<Span>) -> Out {
    admin(&c, "viewer")?;
    track::retention(&app, s.days.unwrap_or(56) / 7).await.map(Json)
}

#[derive(Deserialize)]
struct Question {
    text: String,
}

async fn ask(State(app): St, c: Caller, Body2(q): Body2<Question>) -> Out {
    admin(&c, "developer")?;
    if !app.settings().ai {
        return Err(Error::forbidden("AI is off in the settings"));
    }
    // Only the schema goes to the model, never rows.
    let prompt = format!("Schema:\n{}\n\nQuestion:\n{}", app.schema().to_toml(), q.text);
    Ok(Json(json!({ "text": app.model.complete(&prompt).await? })))
}

async fn codegen(State(app): St, c: Caller, Path(what): Path<String>) -> Result<Response> {
    admin(&c, "viewer")?;
    let s = app.schema();
    Ok(crate::codegen::by_name(&s, &what, &app.settings().name, &app.config.public_url)
        .ok_or_else(Error::not_found)?
        .into_response())
}

#[derive(Deserialize)]
struct Import {
    /// Rows as objects. The studio and the command line turn CSV into them.
    rows: Vec<Row>,
    #[serde(default)]
    skip_bad: bool,
    /// Tries every row and saves none.
    #[serde(default)]
    check: bool,
    /// A row with the same value of this unique field is changed instead of adding one. Without it `id` decides.
    key: Option<String>,
}

/// The studio asks before it saves a file with personal fields.
async fn export(State(app): St, c: Caller, Path(t): Path<String>, Body2(r): Body2<Reason>) -> Result<StatusCode> {
    let who = careful(&c, "viewer")?;
    personal(who)?;
    if !app.schema().tables.contains_key(&t) {
        return Err(Error::not_found());
    }
    if r.reason.trim().is_empty() {
        return Err(Error::field("reason", "is required"));
    }
    app.audit(&who.user, "export", &t, json!({ "reason": r.reason })).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn import(State(app): St, c: Caller, Path(t): Path<String>, Body2(i): Body2<Import>) -> Out {
    let who = if t == USERS { careful(&c, "developer")? } else { admin(&c, "developer")? };
    let schema = app.schema();
    let scope = c.scope(&app, &schema);
    if let Some(t) = schema.tables.get(&t).filter(|_| c.veiled()) {
        // Every answer about a taken value confirms a guess, and a trial leaves no trace of them.
        let shut = |n: &String| t.fields.get(n).is_some_and(|f| f.personal);
        let given = |n: &String| i.rows.iter().any(|r| r.get(n).is_some_and(|v| !v.is_null()));
        if let Some(n) = t.unique_sources().flatten().find(|n| shut(n) && given(n)) {
            return Err(Error::field(&n, crate::records::CLOSED));
        }
    }
    let mut errors = Vec::new();
    let mut good = 0;
    let mut tx = app.db.write(Who::Admin).await?;
    tx.by(&who.user).await?;
    let made = |n: &str| schema.tables.get(&t).and_then(|t| t.fields.get(n)).is_some_and(|f| f.made_here());
    if let Some(k) = i.key.as_ref().filter(|k| *k != "id") {
        let f = schema.tables.get(&t).ok_or_else(Error::not_found)?.fields.get(k);
        if f.is_none_or(|f| !f.unique || made(k)) {
            return Err(Error::field("key", "is not a unique field of this table"));
        }
    }
    for (n, r) in i.rows.iter().enumerate() {
        let mut r = r.clone();
        r.retain(|n, _| !made(n));
        let id = match i.key.as_ref().filter(|k| *k != "id") {
            Some(k) if r.get(k).is_some_and(|v| !v.is_null()) => match scope.same(&mut tx, &t, k, &r[k]).await {
                Ok(id) => id,
                Err(e) => {
                    if errors.len() < 100 {
                        errors.push(json!({ "row": n + 1, "message": e.message, "fields": e.fields }));
                    }
                    continue;
                }
            },
            Some(_) => None,
            None => r.get("id").and_then(Value::as_str).map(str::to_string),
        };
        tx.batch("savepoint row_").await?;
        let done = match id {
            Some(id) if scope.get_in(&mut tx, &t, &id, Some("id")).await?.is_some() => {
                r.retain(|k, _| !crate::schema::SYSTEM_FIELDS.contains(&k.as_str()));
                scope.update_in(&mut tx, &t, &id, &r, None).await
            }
            _ => scope.create_in(&mut tx, &t, &r).await,
        };
        match done {
            Ok(_) => {
                good += 1;
                tx.batch("release savepoint row_").await?;
            }
            Err(e) => {
                tx.batch("rollback to savepoint row_").await?;
                if errors.len() < 100 {
                    errors.push(json!({ "row": n + 1, "message": e.message, "fields": e.fields }));
                }
            }
        }
    }
    let ok = !i.check && (errors.is_empty() || i.skip_bad);
    if ok {
        audit_in(&mut tx, &who.user, "import", &t, json!({ "rows": good })).await?;
        tx.commit().await?;
        app.written.notify_waiters();
    }
    Ok(Json(json!({ "saved": if ok { good } else { 0 }, "errors": errors })))
}

/// Applies migrations from a folder that this database does not have yet, in the order of their names.
pub async fn apply_folder(app: &App, dir: &std::path::Path, trial: bool) -> anyhow::Result<Vec<String>> {
    let mut files: Vec<_> = match std::fs::read_dir(dir) {
        Ok(d) => {
            d.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "toml")).collect()
        }
        Err(_) => return Ok(vec![]),
    };
    files.sort();
    let known = app.db.admin_read("select name, hash from _migrations", &[]).await?;
    let mut done = Vec::new();
    for f in files {
        let name = f.file_stem().and_then(|s| s.to_str()).context("a bad file name")?.to_string();
        let m = Migration::from_toml(&std::fs::read_to_string(&f)?).with_context(|| format!("{}", f.display()))?;
        if let Some(k) = known.iter().find(|k| k[0].text() == name) {
            anyhow::ensure!(k[1].text() == crypto::sha(m.to_toml()), "{name} was changed after it was applied");
            continue;
        }
        if m.is_empty() {
            tracing::warn!("{name} is empty, skipped");
            continue;
        }
        let _one = app.migrating.lock().await;
        if trial {
            migrate::run(&app.db, &app.schema(), &name, &m, true).await.with_context(|| name.clone())?;
            done.push(name);
            break;
        }
        apply(app, "cli", &name, &m, "file").await.map_err(|e| anyhow::anyhow!("{name}: {e}"))?;
        done.push(name);
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_merge_by_object_and_clash_only_on_the_same_one() {
        let s = |x: &str| Schema::from_toml(&format!("[tables.v.fields]\na = {{ type = \"text\" }}\n{x}")).unwrap();
        let set = ChangeSet {
            base: s(""),
            schema: s("b = { type = \"int\" }"),
            status: "open".into(),
            renames: Renames::default(),
            updated_at: 0,
        };
        let (to, clash) = rebase(&set, &s("c = { type = \"int\" }"));
        assert!(clash.is_empty());
        assert!(to.tables["v"].fields.contains_key("b") && to.tables["v"].fields.contains_key("c"));
        let (_, clash) = rebase(&set, &s("b = { type = \"text\" }"));
        assert_eq!(clash, ["v.b"]);
        let (_, same) = rebase(&set, &s("b = { type = \"int\" }"));
        assert!(same.is_empty());
    }
}
