use crate::app::{App, audit_in};
use crate::db::{Tx, Who};
use crate::error::{Error, Result};
use crate::events::{Body, columns_in, field_in, parse, plain};
use crate::http::Caller;
use crate::migrate::{Migration, turn};
use crate::records::ListQuery;
use crate::schema::{Field, Kind, SYSTEM_FIELDS, Schema};
use crate::sql::{Dialect, columns, ident};
use crate::value::{Val, decode, iso, now_ms};
use serde::Deserialize;
use serde_json::{Value as Json, json};

#[derive(Deserialize)]
pub struct Ask {
    pub table: String,
    pub record: Option<String>,
    /// Only rows that are deleted now.
    #[serde(default)]
    pub trash: bool,
    pub before: Option<i64>,
    pub limit: Option<i64>,
}

fn parsed(body: &Val) -> Body {
    body.opt().and_then(|b| parse(&b)).unwrap_or_default()
}

/// The time before which `days` are over. Without days everything is old.
fn ago(days: Option<i64>) -> Val {
    days.map_or(i64::MAX, |d| now_ms() - d * 86_400_000).into()
}

// Match the sweep even between its two deletes, when only the old versions may be left.
fn retained(table: &str) -> String {
    format!(
        "(h.action = 'delete' and h.at >= $2 or h.action <> 'delete' and h.at >= $3 and (
          exists (select 1 from {} t where t.\"id\" = h.record_id) or
          exists (select 1 from _history d where d.table_name = h.table_name and d.record_id = h.record_id
                  and d.action = 'delete' and d.at >= $2)))",
        ident(table)
    )
}

pub async fn list(app: &App, c: &Caller, a: &Ask) -> Result<Json> {
    let schema = app.schema();
    let t = schema.tables.get(&a.table).ok_or_else(Error::not_found)?;
    let o = &t.options;
    let mut params =
        vec![a.table.clone().into(), ago(o.trash.or(o.history)), ago(o.history), a.before.unwrap_or(i64::MAX).into()];
    let mut sql = format!(
        "select h.id, h.at, h.record_id, h.action, h.who, h.body from _history h
        where h.table_name = $1 and {} and h.id < $4",
        retained(&a.table)
    );
    if let Some(r) = &a.record {
        params.push(r.clone().into());
        sql += " and h.record_id = $5";
    }
    if a.trash {
        // The last time it was deleted: it may have been brought back and deleted again.
        sql += &format!(
            " and h.action = 'delete' and not exists (select 1 from {} t where t.\"id\" = h.record_id)
              and not exists (select 1 from _history l where l.table_name = h.table_name and l.record_id = h.record_id and l.id > h.id)",
            ident(&a.table)
        );
    }
    let limit = a.limit.unwrap_or(50).clamp(1, 200);
    sql += &format!(" order by h.id desc limit {}", limit + 1);
    let mut rows = app.db.admin_read(&sql, &params).await?;
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next = rows.last().filter(|_| more).map(|r| r[0].int());
    let veil = c.veiled();
    let show = |r: Vec<Val>| {
        let was = (r[5] != Val::Null).then(|| {
            let mut row = plain(&schema, &a.table, &parsed(&r[5]), app.db.dialect());
            for (n, _) in t.fields.iter().filter(|(_, f)| veil && f.personal) {
                row.insert(n.clone(), Json::Null);
            }
            row
        });
        json!({ "id": r[0].int(), "at": iso(r[1].int()), "record": r[2].text(), "action": r[3].text(), "who": r[4].text(), "was": was })
    };
    Ok(json!({ "data": rows.into_iter().map(show).collect::<Vec<_>>(), "next": next }))
}

/// Brings a row back to what it was before this change.
pub async fn restore(app: &App, c: &Caller, who: &str, id: i64) -> Result<Json> {
    let schema = app.schema();
    let mut tx = app.db.write(Who::Admin).await?;
    // The sweep waits for this version, and then it sees the row and leaves its files.
    let lock = if tx.dialect() == Dialect::Postgres { " for update" } else { "" };
    let sql = format!("select table_name, record_id, action, body from _history where id = $1{lock}");
    let r = tx.query(&sql, &[id.into()]).await?.pop().ok_or_else(Error::not_found)?;
    let (table, record, action) = (r[0].text(), r[1].text(), r[2].text());
    let t = schema.tables.get(&table).ok_or_else(Error::not_found)?;
    let o = &t.options;
    let sql = format!("select 1 from _history h where h.id = $1 and {}", retained(&table));
    if tx.query(&sql, &[id.into(), ago(o.trash.or(o.history)), ago(o.history)]).await?.is_empty() {
        return Err(Error::not_found());
    }
    if c.veiled() && schema.is_personal(&table) {
        return Err(Error::forbidden(format!("{table} holds personal data, and your account may not see it")));
    }
    if r[3] == Val::Null {
        return Err(Error::bad("there was nothing before this change"));
    }
    let mut was = plain(&schema, &table, &parsed(&r[3]), app.db.dialect());
    for (n, _) in t.fields.iter().filter(|(_, f)| f.kind == Kind::Files) {
        let Some(Json::Array(list)) = was.get(n) else { continue };
        let mut left = Vec::new();
        for f in list {
            let id = f.as_str().unwrap_or_default().into();
            if !tx
                .query("select 1 from _files where id = $1 and (record_id is not null or created_at > 0)", &[id])
                .await?
                .is_empty()
            {
                left.push(f.clone());
            }
        }
        was.insert(n.clone(), left.into());
    }
    let scope = c.scope(app, &schema);
    tx.by(who).await?;
    let row = match scope.get_in(&mut tx, &table, &record, None).await? {
        Some(now) => {
            if action == "delete" {
                return Err(Error::conflict("exists", "this record is back already"));
            }
            let made = |k: &str| SYSTEM_FIELDS.contains(&k) || t.fields.get(k).is_some_and(Field::made_here);
            was.retain(|k, v| !made(k) && now.get(k) != Some(v));
            if was.is_empty() {
                return Err(Error::bad("the record is the same now"));
            }
            c.may_touch(&table, Some(&was), false)?;
            scope.update_in(&mut tx, &table, &record, &was, None).await?
        }
        None if table == crate::schema::USERS => return Err(Error::bad("a deleted person is gone for good")),
        None => scope.bring_back(&mut tx, &table, &was).await?,
    };
    audit_in(&mut tx, who, "record.restore", &record, json!({ "table": table, "version": id })).await?;
    tx.commit().await?;
    app.written.notify_waiters();
    Ok(Json::Object(row))
}

/// Old versions follow what a migration does to tables and fields.
pub async fn follow(tx: &mut Tx, m: &Migration, mid: &Schema) -> std::result::Result<(), crate::db::DbError> {
    for r in &m.rename_table {
        let p = [r.to.clone().into(), r.from.clone().into()];
        tx.query("update _history set table_name = $1 where table_name = $2", &p).await?;
    }
    for t in &m.drop_table {
        tx.query("delete from _history where table_name = $1", &[t.name.clone().into()]).await?;
    }
    let pg = tx.dialect() == Dialect::Postgres;
    let of = |t: &str, n: &str, now: &str| {
        let f = mid.tables.get(t).and_then(|t| t.field(now));
        f.map(|f| columns(n, &f)).unwrap_or_default()
    };
    let mut moves: Vec<(&str, String, Option<String>)> = Vec::new();
    for r in &m.rename_field {
        let to = of(&r.table, &r.to, &r.to).into_iter().map(Some);
        moves.extend(of(&r.table, &r.from, &r.to).into_iter().zip(to).map(|(a, b)| (r.table.as_str(), a, b)));
    }
    // A field made later under the same name must not show what was here.
    for d in &m.drop_field {
        moves.extend(of(&d.table, &d.name, &d.name).into_iter().map(|c| (d.table.as_str(), c, None)));
    }
    // The copies of a link to a person are found by the formula of today, so none may outlive theirs.
    for c in &m.change_field {
        let Some((t, was)) = mid.tables.get(&c.table).and_then(|t| Some((t, t.fields.get(&c.name)?))) else { continue };
        let of = |f: &Field| f.computed.as_deref().map(|src| t.sources(src)).unwrap_or_default();
        let now = |n: String| {
            let r = m.rename_field.iter().find(|r| r.table == c.table && r.from == n);
            r.map_or(n, |r| r.to.clone())
        };
        let kept = of(&c.field);
        let person = |n: &String| t.fields.get(n).is_some_and(|f| f.to.as_deref() == Some(crate::schema::USERS));
        if of(was).into_iter().map(now).any(|n| person(&n) && !kept.contains(&n)) {
            moves.extend(columns(&c.name, was).into_iter().map(|n| (c.table.as_str(), n, None)));
        }
    }
    for (table, from, to) in moves {
        let sql = match (pg, to) {
            (true, None) => format!("update _history set body = (body::jsonb - '{from}')::text where table_name = $1"),
            (true, Some(to)) => format!(
                "update _history set body = ((body::jsonb - '{from}') || jsonb_build_object('{to}', body::jsonb -> '{from}'))::text
                 where table_name = $1 and jsonb_exists(body::jsonb, '{from}')"
            ),
            (false, None) => format!("update _history set body = json_remove(body, '$.{from}') where table_name = $1"),
            (false, Some(to)) => format!(
                "update _history set body = json_set(json_remove(body, '$.{from}'), '$.{to}', json(body -> '$.{from}'))
                 where table_name = $1 and body -> '$.{from}' is not null"
            ),
        };
        tx.query(&sql, &[table.into()]).await?;
    }
    for c in &m.change_field {
        let Some(was) = mid.tables.get(&c.table).and_then(|t| t.field(&c.name)) else { continue };
        if was.kind != c.field.kind || was.scale() != c.field.scale() || was.dimensions != c.field.dimensions {
            convert(tx, &c.table, &c.name, &was, &c.field).await?;
        }
    }
    Ok(())
}

async fn convert(
    tx: &mut Tx,
    table: &str,
    name: &str,
    was: &Field,
    now: &Field,
) -> std::result::Result<(), crate::db::DbError> {
    let d = tx.dialect();
    let mut after = 0;
    loop {
        let page = "select id, body from _history where table_name = $1 and id > $2 and body is not null order by id limit 1000";
        let rows = tx.query(page, &[table.into(), after.into()]).await?;
        let Some(last) = rows.last() else { return Ok(()) };
        after = last[0].int();
        for r in rows {
            let mut body = parsed(&r[1]);
            let Some(old) = field_in(name, was, &body, d) else { continue };
            // An old value that does not fit must not stop the migration, so it becomes empty.
            let new = turn(now, &old).map_or(Json::Null, |v| decode(now, &v));
            for c in columns(name, was) {
                body.shift_remove(&c);
            }
            body.extend(columns_in(name, now, &new, d));
            let p = [serde_json::to_string(&body).unwrap_or_default().into(), r[0].clone()];
            tx.query("update _history set body = $1 where id = $2", &p).await?;
        }
    }
}

/// Forgets versions and deleted rows whose time is over, with their files.
pub async fn sweep(app: &App) -> Result<()> {
    let schema = app.schema();
    for (tn, t) in &schema.tables {
        let o = &t.options;
        let p = [tn.clone().into(), ago(o.trash.or(o.history)), ago(o.history)];
        let old = "delete from _history where table_name = $1 and (action = 'delete' and at < $2 or action <> 'delete' and at < $3)";
        app.db.admin(old, &p).await?;
        // The versions of a deleted row go together with it.
        let rest = format!(
            "delete from _history where table_name = $1 and not exists (select 1 from {} t where t.\"id\" = _history.record_id)
             and not exists (select 1 from _history d where d.table_name = $1 and d.record_id = _history.record_id and d.action = 'delete')",
            ident(tn)
        );
        app.db.admin(&rest, &[tn.clone().into()]).await?;
        // A row made again with the id of a deleted one does not name the files of that one.
        for (n, _) in t.fields.iter().filter(|(_, f)| f.kind == Kind::Files) {
            let named = match app.db.dialect() {
                Dialect::Postgres => format!("jsonb_exists(t.{}, _files.id)", ident(n)),
                Dialect::Sqlite => format!("_files.id in (select value from json_each(t.{}))", ident(n)),
            };
            let sql = format!(
                "update _files set table_name = null, record_id = null, field = null, created_at = 0 where table_name = $1 and field = $2
                 and not exists (select 1 from {} t where t.\"id\" = _files.record_id and {named})
                 and not exists (select 1 from _history h where h.table_name = $1 and h.record_id = _files.record_id and h.action = 'delete')",
                ident(tn)
            );
            app.db.admin(&sql, &[tn.clone().into(), n.clone().into()]).await?;
        }
    }
    Ok(())
}

/// Deletes the rows that the filter of their table calls old, one by one: a row that something holds stays alone.
pub async fn expire(app: &App) -> Result<()> {
    let schema = app.schema();
    let scope = app.scope(&schema, None);
    for (tn, t) in &schema.tables {
        let Some(f) = &t.options.expire else { continue };
        let mut q = ListQuery {
            filter: Some(f.clone()),
            select: Some("id,updated_at".into()),
            sort: Some("id".into()),
            limit: Some(1000),
            ..ListQuery::default()
        };
        let (mut gone, mut held) = (0, 0);
        loop {
            let page = scope.list(tn, &q).await?;
            for r in page["data"].as_array().into_iter().flatten() {
                let Some(id) = r["id"].as_str() else { continue };
                let mut tx = app.db.write(Who::Admin).await?;
                tx.by("expiry").await?;
                // The filter is asked once more: another row it reads may have changed since the page was read.
                match scope.delete_where(&mut tx, tn, id, r["updated_at"].as_str(), Some(f)).await {
                    Ok(()) => {
                        tx.commit().await?;
                        if crate::privacy::takes_people(&schema, tn) {
                            app.answers.clear();
                        }
                        gone += 1;
                    }
                    Err(_) => held += 1,
                }
            }
            app.written.notify_waiters();
            match page["next"].as_str() {
                Some(n) => q.after = Some(n.into()),
                None => break,
            }
        }
        if gone + held > 0 {
            tracing::info!("{tn}: {gone} old rows deleted, {held} are still in use");
        }
    }
    Ok(())
}
