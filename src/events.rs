use crate::app::App;
use crate::db::{Db, Tx, Who};
use crate::error::{Error, Result};
use crate::expr;
use crate::records::Scope;
use crate::schema::{Action, Field, Kind, Schema};
use crate::sql::{Auth, AuthSrc, Base, Compiler, Dialect, Env, Params, columns};
use crate::value::{Row, Val, decode, encode, norm_time, scaled, unscaled};
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::value::{RawValue, to_raw_value};
use serde_json::{Value as Json, json};
use std::sync::Arc;
use std::time::Duration;

/// A change of a row, in the order it was committed.
#[derive(Debug, Clone, Serialize)]
pub struct Event {
    /// Where to continue from: number of the transaction and of the event.
    pub at: (i64, i64),
    pub table: String,
    pub id: String,
    pub action: String,
    #[serde(skip)]
    pub body: Body,
    /// The row before an update: a person who loses it has to learn that.
    #[serde(skip)]
    pub before: Option<Body>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Said {
    pub channel: String,
    pub from: Option<String>,
    pub body: Json,
}

const PAGE: usize = 500;

/// Events after a mark. On Postgres those of a transaction wait until all earlier ones have ended,
/// otherwise one that commits late would be skipped.
pub async fn after(tx: &mut Tx, mark: (i64, i64)) -> Result<Vec<Event>> {
    let sql = match tx.dialect() {
        Dialect::Sqlite => format!(
            "select 0, seq, table_name, record_id, action, body, before from _events where seq > $2 and 0 = $1 order by seq limit {PAGE}"
        ),
        Dialect::Postgres => format!(
            "select xid::text::int8, seq, table_name, record_id, action, body::text, before::text from _events
             where (xid, seq) > ($1::text::xid8, $2) and xid < pg_snapshot_xmin(pg_current_snapshot())
             order by xid, seq limit {PAGE}"
        ),
    };
    let first: Val = if tx.dialect() == Dialect::Sqlite { 0i64.into() } else { mark.0.to_string().into() };
    let rows = tx.query(&sql, &[first, mark.1.into()]).await?;
    Ok(rows
        .into_iter()
        .map(|r| Event {
            at: (r[0].int(), r[1].int()),
            table: r[2].text(),
            id: r[3].text(),
            action: r[4].text(),
            body: parse(&r[5].text()).unwrap_or_default(),
            before: r[6].opt().and_then(|s| parse(&s)),
        })
        .collect())
}

pub async fn last_mark(db: &Db) -> Result<(i64, i64)> {
    let sql = match db {
        Db::Sqlite(_) => "select 0, coalesce(max(seq), 0) from _events",
        Db::Postgres(_) => "select pg_snapshot_xmin(pg_current_snapshot())::text::int8 - 1, 9223372036854775807",
    };
    let r = db.admin_read(sql, &[]).await?;
    Ok((r[0][0].int(), r[0][1].int()))
}

/// Reads the journal once and hands every event to listeners, hooks and file cleanup.
pub fn start(app: &Arc<App>) {
    let app = app.clone();
    tokio::spawn(async move {
        let mut mark = loop {
            match start_mark(&app).await {
                Ok(m) => break m,
                Err(e) => tracing::error!("events: {e}"),
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        };
        loop {
            match pass(&app, &mut mark).await {
                Ok(true) => {}
                Ok(false) => {
                    let _ = tokio::time::timeout(Duration::from_millis(500), app.written.notified()).await;
                }
                Err(e) => {
                    tracing::error!("events: {e}");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        }
    });
}

async fn start_mark(app: &App) -> Result<(i64, i64)> {
    if let Some(s) = app.state("events").await?
        && let Ok(m) = serde_json::from_str(&s)
    {
        return Ok(m);
    }
    let m = last_mark(&app.db).await?;
    app.put_state("events", &json!(m).to_string()).await?;
    Ok(m)
}

async fn pass(app: &Arc<App>, mark: &mut (i64, i64)) -> Result<bool> {
    let list = after(&mut app.db.read(Who::Admin).await?, *mark).await?;
    let Some(last) = list.last().map(|e| e.at) else { return Ok(false) };
    for e in &list {
        if e.action == "delete" {
            if e.table == crate::schema::USERS {
                app.answers.clear();
            }
            // Files of a row in the trash go when its days are over.
            if app.schema().tables.get(&e.table).is_none_or(|t| t.options.trash.or(t.options.history).is_none()) {
                let sql = "update _files set table_name = null, record_id = null, field = null, created_at = 0 where table_name = $1 and record_id = $2";
                app.db.admin(sql, &[e.table.clone().into(), e.id.clone().into()]).await?;
            }
            if e.table == crate::schema::USERS
                && let Err(e) = crate::logins::tidy(app).await
            {
                tracing::warn!("a login stays until the night: {e}");
            }
        }
        let email = |b: &Body| b.get("email").map(|v| v.get().to_string());
        // Also for changes made by SQL, which go past the cleanup of the API.
        let moved = e.action == "update" && e.before.as_ref().is_some_and(|b| email(b) != email(&e.body));
        if e.table == crate::schema::USERS && (e.action == "delete" || moved) {
            let mut tx = app.db.write(Who::Admin).await?;
            crate::privacy::forget_sql(&mut tx, &e.id, "").await?;
            tx.commit().await?;
        }
        crate::hooks::on_event(app, e).await?;
        crate::functions::on_event(app, e).await?;
    }
    // The mark is saved after the work: a crash repeats events, and jobs have unique keys against that.
    app.put_state("events", &json!(last).to_string()).await?;
    *mark = last;
    for e in list {
        let _ = app.feed.send(Arc::new(e));
    }
    Ok(true)
}

/// One subscription: a table, maybe one row or a filter, and the person who listens.
pub struct Listener {
    pub table: String,
    pub id: Option<String>,
    pub filter: Option<String>,
    pub person: Option<Auth>,
    pub veil: bool,
    pub can: Option<crate::functions::Can>,
}

impl Listener {
    pub fn check(&self, schema: &Schema) -> Result<()> {
        let t = schema.tables.get(&self.table).ok_or_else(Error::not_found)?;
        if self.person.is_some() && t.rules.read.is_none() {
            return Err(Error::forbidden(format!("{} has no read rule", self.table)));
        }
        if let Some(f) = &self.filter {
            expr::parse(f).map_err(|e| Error::bad(format!("filter: {e}")))?;
        }
        Ok(())
    }

    /// What this listener gets for an event. The row is read again as the listener, so rules hold as they are now.
    pub async fn see(&self, app: &App, e: &Event) -> Result<Option<Json>> {
        if e.table != self.table || self.id.as_ref().is_some_and(|id| *id != e.id) {
            return Ok(None);
        }
        let schema = app.schema();
        let scope = Scope { veil: self.veil, can: self.can.as_ref(), ..app.scope(&schema, self.person.as_ref()) };
        if e.action != "delete" {
            let mut tx = app.db.read(self.person.as_ref().map_or(Who::Admin, Who::Person)).await?;
            let filter = match &self.filter {
                Some(f) => format!("({f}) && id == {}", text(&e.id)),
                None => format!("id == {}", text(&e.id)),
            };
            let q = crate::records::ListQuery { filter: Some(filter), limit: Some(1), ..Default::default() };
            let page = scope.list_in(&mut tx, &self.table, &q).await?;
            if let Some(row) = page["data"].get(0) {
                return Ok(Some(json!({ "action": e.action, "table": e.table, "id": e.id, "row": row })));
            }
        }
        // The row is gone or not for this listener any more. Whoever could see it learns that, and only its id.
        let could = self.could_see(app, &schema, e).await?;
        Ok(could.then(|| json!({ "action": "delete", "table": e.table, "id": e.id })))
    }

    /// The read rule against the row as this listener last knew it.
    async fn could_see(&self, app: &App, schema: &Schema, e: &Event) -> Result<bool> {
        if e.action == "insert" {
            return Ok(false);
        }
        let row = plain(schema, &e.table, e.before.as_ref().unwrap_or(&e.body), app.db.dialect());
        let nobody = Auth::default();
        let mut params = Vec::new();
        let mut c = Compiler {
            schema,
            dialect: app.db.dialect(),
            auth: AuthSrc::Values(self.person.as_ref().unwrap_or(&nobody)),
            params: Params::Bound(&mut params),
            bypass: self.person.is_none(),
            veil: self.veil,
            can: self.can.as_ref(),
        };
        let mut all = Vec::new();
        if self.person.is_some() {
            let env = Env { table: e.table.clone(), record: Some(Base::Row(&row)), next: None, filter: false };
            let rule = schema.tables[&e.table].rules.get(Action::Read).unwrap_or("false");
            all.push(c.parse_condition(rule, &env).map_err(Error::internal)?);
        }
        if let Some(f) = &self.filter {
            let env = Env { table: e.table.clone(), record: Some(Base::Row(&row)), next: None, filter: true };
            all.push(c.parse_condition(f, &env).map_err(Error::bad)?);
        }
        if all.is_empty() {
            return Ok(true);
        }
        let sql = format!(
            "select ({}){}",
            all.join(" and "),
            if app.db.dialect() == Dialect::Postgres { "::bool" } else { "" }
        );
        let who = self.person.as_ref().map_or(Who::Admin, Who::Person);
        Ok(app.db.read(who).await?.query(&sql, &params).await?[0][0].truthy())
    }
}

fn text(s: &str) -> String {
    Json::from(s).to_string()
}

/// A body as a trigger wrote it. Its numbers stay text until the kind of the field is known: `f64` rounds long decimals.
pub type Body = IndexMap<String, Box<RawValue>>;

pub fn parse(body: &str) -> Option<Body> {
    serde_json::from_str(body).ok()
}

/// One field of a body, or `None` when the table did not have it then.
pub fn field_in(n: &str, f: &Field, body: &Body, d: Dialect) -> Option<Json> {
    let val = |v: &RawValue| match serde_json::from_str(v.get()).unwrap_or_default() {
        Json::Null => Val::Null,
        Json::Bool(b) => b.into(),
        Json::Number(n) => match n.as_i64() {
            Some(n) => n.into(),
            None if f.kind == Kind::Decimal => v.get().into(),
            None => Val::Float(n.as_f64().unwrap_or(0.0)),
        },
        Json::String(s) => s.into(),
        other => other.to_string().into(),
    };
    let cols = columns(n, f).iter().map(|c| body.get(c).map(|v| val(v))).collect::<Option<Vec<Val>>>()?;
    Some(match (d, f.kind, &cols[0]) {
        (_, _, Val::Null) => Json::Null,
        (Dialect::Postgres, Kind::Decimal, v) => {
            scaled(&v.text(), f.scale()).map_or(Json::Null, |n| unscaled(n, f.scale()).into())
        }
        (Dialect::Postgres, Kind::Json, _) => serde_json::from_str(body[n].get()).unwrap_or_default(),
        (Dialect::Postgres, Kind::Datetime, v) => norm_time(&v.text()).map_or(Json::Null, Json::String),
        _ => decode(f, &cols),
    })
}

/// The opposite of `field_in`: the columns of a value as the triggers of this database write them.
pub fn columns_in(n: &str, f: &Field, v: &Json, d: Dialect) -> Vec<(String, Box<RawValue>)> {
    let cols = columns(n, f);
    let vals = encode(&f.stored(), v).unwrap_or_else(|_| vec![Val::Null; cols.len()]);
    let json = |val: Val| match (d, f.kind, val) {
        (_, _, Val::Null) => Json::Null,
        (Dialect::Postgres, Kind::Json | Kind::Choices | Kind::Files, _) => v.clone(),
        (Dialect::Sqlite, Kind::Decimal, Val::Text(s)) => scaled(&s, f.scale()).map_or(Json::Null, Json::from),
        (Dialect::Sqlite, _, Val::Bool(b)) => i64::from(b).into(),
        (_, _, Val::Bool(b)) => b.into(),
        (_, _, Val::Int(n)) => n.into(),
        (_, _, Val::Float(n)) => n.into(),
        (_, _, Val::Text(s)) => s.into(),
    };
    let raw = vals.into_iter().map(|v| to_raw_value(&json(v)).expect("plain data"));
    cols.into_iter().zip(raw).collect()
}

/// A body as the API would show it, without the fields the table did not have then.
pub fn plain(schema: &Schema, table: &str, body: &Body, d: Dialect) -> Row {
    let fields = schema.tables.get(table).into_iter().flat_map(|t| t.all_fields());
    fields.filter_map(|(n, f)| field_in(&n, &f, body, d).map(|v| (n, v))).collect()
}

impl<'a> Scope<'a> {
    /// What a webhook or a function gets: the whole row without hidden fields.
    pub fn open_part(&self, table: &str, body: &Body) -> Row {
        let mut r = plain(self.schema, table, body, self.db.dialect());
        if let Some(t) = self.schema.tables.get(table) {
            r.retain(|k, _| t.field(k).is_some_and(|f| !f.hidden));
        }
        r
    }
}
