use crate::app::{App, audit_in};
use crate::crypto;
use crate::db::{Db, Pg, Tx, Who};
use crate::error::{Error, Result};
use crate::sql::ident;
use crate::value::{Val, now_ms};
use serde::Deserialize;
use serde_json::{Value as Json, json};
use std::sync::Arc;
use std::time::Duration;

#[derive(Deserialize)]
pub struct New {
    pub name: String,
    /// Sees what this person sees.
    pub user: Option<String>,
    /// Or what somebody with this role and without an account sees.
    pub role: Option<String>,
}

fn pg(app: &App) -> Result<&Pg> {
    match &app.db {
        Db::Postgres(p) => Ok(p),
        Db::Sqlite(_) => Err(Error::conflict("postgres", "only Postgres has logins")),
    }
}

/// Every login of this project starts so, and eight hex digits follow.
fn prefix(p: &Pg) -> String {
    format!("{}_l_", p.app_role.strip_suffix("_app").unwrap_or(&p.app_role))
}

pub async fn create(app: &App, who: &str, n: New) -> Result<Json> {
    let p = pg(app)?;
    let schema = app.schema();
    if n.name.trim().is_empty() {
        return Err(Error::field("name", "is required"));
    }
    let (at, role) = match (&n.user, &n.role) {
        (Some(u), None) => {
            let a = app.auth_of(u, 0).await?.ok_or_else(|| Error::field("user", "does not exist"))?;
            ("user", a.role)
        }
        (None, Some(r)) if schema.roles.contains_key(r) => ("role", r.clone()),
        (None, Some(_)) => return Err(Error::field("role", "is not a role of this project")),
        _ => return Err(Error::bad("send user or role")),
    };
    if schema.roles.get(&role).is_some_and(|r| r.mfa) {
        return Err(Error::field(at, "needs a second factor, and a login in Postgres has none"));
    }
    let login = format!("{}{}", prefix(p), crypto::hex(&crypto::random::<4>()));
    let password = crypto::hex(&crypto::random::<24>());
    let l = ident(&login);
    let mut tx = app.db.write(Who::Admin).await?;
    tx.batch(&format!(
        "create role {l} login nosuperuser nocreatedb nocreaterole noreplication nobypassrls connection limit 5 password '{password}' in role {};
         alter role {l} set search_path = velesdb_data; alter role {l} set default_transaction_read_only = on;
         alter role {l} set statement_timeout = '60s'; alter role {l} set idle_in_transaction_session_timeout = '60s';
         grant {l} to current_user",
        ident(&crate::db::direct_of(&p.app_role))
    ))
    .await?;
    tx.query(
        "insert into _logins (login, name, user_id, role, created_at) values ($1, $2, $3, $4, $5)",
        &[login.clone().into(), n.name.trim().into(), n.user.clone().into(), n.role.clone().into(), now_ms().into()],
    )
    .await?;
    let target = n.user.or(n.role).unwrap_or_default();
    audit_in(&mut tx, who, "login.add", &target, json!({ "login": login, "name": n.name.trim() })).await?;
    tx.commit().await?;
    let url = p.url_of(&login, &password)?;
    Ok(json!({ "login": login, "url": url }))
}

pub async fn drop_one(app: &App, who: &str, login: &str) -> Result<()> {
    pg(app)?;
    if app.db.admin("delete from _logins where login = $1 returning login", &[login.into()]).await?.is_empty() {
        return Err(Error::not_found());
    }
    app.audit(who, "login.drop", login, json!({})).await?;
    // Trouble with another login is for the log: this one is what the person asked about.
    match sweep(app).await?.into_iter().find(|(l, _)| l == login) {
        Some((_, e)) => Err(e),
        None => Ok(()),
    }
}

/// Removes logins of people who are gone. Without its row in `_logins` a login already sees nothing of anybody.
pub async fn tidy(app: &App) -> Result<()> {
    sweep(app).await?.into_iter().next().map_or(Ok(()), |(_, e)| Err(e))
}

/// Gives the logins that are still open.
async fn sweep(app: &App) -> Result<Vec<(String, Error)>> {
    let Ok(p) = pg(app) else { return Ok(vec![]) };
    let start = prefix(p);
    // On a shared server a neighbour can make a role with such a name, but not a member of this one.
    let sql = "select rolname::text from pg_roles r where starts_with(rolname, $1) and length(rolname) = $2
               and right(rolname, 8) !~ '[^0-9a-f]' and rolname::text not in (select login from _logins)
               and exists (select 1 from pg_auth_members m join pg_roles d on d.oid = m.roleid where m.member = r.oid and d.rolname::text = $3)";
    let size = i64::try_from(start.len() + 8).map_err(Error::internal)?;
    let gone = app.db.admin_read(sql, &[start.into(), size.into(), crate::db::direct_of(&p.app_role).into()]).await?;
    // Every door shuts first, each on its own: a role that cannot be shut or dropped must not keep the others open.
    let mut open = Vec::new();
    for r in &gone {
        if let Err(e) = shut(app, r).await {
            tracing::error!("{} is still open: {e}", r[0].text());
            open.push((r[0].text(), e));
        }
    }
    for r in &gone {
        let l = ident(&r[0].text());
        let mut tx = app.db.write(Who::Admin).await?;
        let done = match tx.batch(&format!("drop owned by {l}; drop role {l}")).await {
            Ok(()) => tx.commit().await,
            Err(e) => Err(e),
        };
        if let Err(e) = done {
            tracing::warn!("{l} could not be dropped: {e}");
        }
    }
    Ok(open)
}

async fn shut(app: &App, login: &[Val]) -> Result<()> {
    let mut tx = app.db.write(Who::Admin).await?;
    tx.batch(&format!("alter role {} nologin", ident(&login[0].text()))).await?;
    tx.commit().await?;
    app.db.admin("select pg_terminate_backend(pid) from pg_stat_activity where usename::text = $1", login).await?;
    Ok(())
}

pub fn start(app: &Arc<App>) {
    if pg(app).is_err() {
        return;
    }
    let app = app.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            if let Err(e) = overdue(&app, 5).await {
                tracing::warn!("logins: {e}");
            }
        }
    });
}

/// A login can lift the time limits of its role, and an open transaction with a number holds back every event.
pub async fn overdue(app: &App, secs: i64) -> Result<()> {
    let sql = "select pg_terminate_backend(pid) from pg_stat_activity where usename::text in (select login from _logins)
               and xact_start < clock_timestamp() - make_interval(secs => case when backend_xid is null then 60 else $1::int8 end)";
    app.db.admin(sql, &[secs.into()]).await?;
    Ok(())
}

/// An open query of a login holds its view, and a change of the schema has to replace every view.
pub async fn hang_up(tx: &mut Tx) -> std::result::Result<(), crate::db::DbError> {
    let sql = "select pg_terminate_backend(pid) from pg_stat_activity
               where state <> 'idle' and usename::text in (select login from public._logins)";
    tx.query(sql, &[]).await.map(drop)
}
