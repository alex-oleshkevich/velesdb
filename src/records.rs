use crate::db::{Db, Tx, Who};
use crate::error::{Error, Result};
use crate::expr::{self, Expr};
use crate::schema::{Action, Field, Kind, Schema, Table, USERS, system_field};
use crate::sql::{Auth, AuthSrc, Base, Compiler, Dialect, Env, Params, Ty, columns, ident, ty};
use crate::value::{Row, Val, decode, encode, iso, now_ms};
use crate::views;
use axum::http::StatusCode;
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{Value as Json, json};
use std::collections::{BTreeSet, HashMap};

type Columns = Vec<(String, Field)>;

pub const CLOSED: &str = "is personal data, and your account in the studio may not see it";
pub const GRANTS: &str = "opens data in the app, and your account in the studio may not see personal data";
pub const MAX_LIMIT: usize = 1000;
const MAX_CHILDREN: usize = 100;

#[derive(Clone, Copy)]
pub struct Scope<'a> {
    pub schema: &'a Schema,
    pub db: &'a Db,
    /// `None` is an administrator or a server key: rules do not apply.
    pub person: Option<&'a Auth>,
    /// May change accounts of the studio team. Without it nobody becomes an owner by changing the address of one.
    pub staff: bool,
    /// The administrator who does it.
    pub me: Option<&'a str>,
    /// Personal fields are closed: they come back as null, and nothing may ask about them or change them.
    pub veil: bool,
    /// What a server key or a function may touch. `None` leaves it to the rules.
    pub can: Option<&'a crate::functions::Can>,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ListQuery {
    pub filter: Option<String>,
    pub search: Option<String>,
    pub sort: Option<String>,
    pub select: Option<String>,
    pub limit: Option<usize>,
    pub after: Option<String>,
    pub before: Option<String>,
    pub page: Option<usize>,
    pub offset: Option<usize>,
    pub count: Option<String>,
}

/// Fields to show: own ones, links to follow and tables that link back.
#[derive(Debug, Default, Clone, PartialEq)]
struct Select {
    own: Vec<String>,
    links: IndexMap<String, Select>,
    back: IndexMap<String, (String, String, Select)>,
}

struct Sort {
    sql: String,
    ty: Ty,
    desc: bool,
    nullable: bool,
}

fn split(s: &str) -> Vec<&str> {
    let (mut out, mut depth, mut from) = (Vec::new(), 0i32, 0);
    for (i, c) in s.char_indices() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            ',' if depth == 0 => {
                out.push(s[from..i].trim());
                from = i + 1;
            }
            _ => {}
        }
    }
    out.push(s[from..].trim());
    out.retain(|p| !p.is_empty());
    out
}

/// An output expression whose value both databases give in the same form.
fn shown(col: &str, t: Ty, d: Dialect) -> String {
    match (d, t) {
        (Dialect::Postgres, Ty::Time) => {
            format!("to_char({col} at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"')")
        }
        (Dialect::Postgres, Ty::Dec(_) | Ty::Date | Ty::Json | Ty::List | Ty::Vector) => format!("({col})::text"),
        _ => col.to_string(),
    }
}

pub fn changed() -> Error {
    Error {
        status: StatusCode::PRECONDITION_FAILED,
        ..Error::conflict("changed", "somebody changed this row after you read it")
    }
}

impl<'a> Scope<'a> {
    pub fn who(&self) -> Who<'a> {
        self.person.map_or(Who::Admin, Who::Person)
    }

    pub fn table(&self, name: &str) -> Result<&'a Table> {
        self.schema.tables.get(name).ok_or_else(|| {
            if self.schema.views.contains_key(name) {
                Error::new(StatusCode::METHOD_NOT_ALLOWED, "view", format!("{name} is a view, it is only read"))
            } else {
                Error::new(StatusCode::NOT_FOUND, "no_table", format!("no table {name}"))
            }
        })
    }

    /// A table or a view, for reading.
    fn shape(&self, name: &str) -> Result<&'a Table> {
        self.schema.views.get(name).map_or_else(|| self.table(name), Ok)
    }

    fn is_view(&self, name: &str) -> bool {
        self.schema.views.contains_key(name)
    }

    /// The query of a view runs where written SQL runs, without the tables of the server.
    async fn begin(&self, table: &str) -> Result<Tx> {
        Ok(if self.is_view(table) { self.db.read_written(self.who()).await? } else { self.db.read(self.who()).await? })
    }

    /// What `from` reads: the table, or the query of a view over what the caller sees of its tables.
    pub fn source(&self, name: &str, params: &mut Vec<Val>) -> Result<String> {
        let Some(view) = self.schema.views.get(name) else { return Ok(ident(name)) };
        let d = self.db.dialect();
        let src = view.sql.as_deref().unwrap_or_default();
        let parsed = views::parse(self.schema, src, d).map_err(Error::internal)?;
        let mut with = Vec::new();
        for tn in &parsed.tables {
            self.reach(tn)?;
            self.readable(tn)?;
            let t = self.table(tn)?;
            let env = Self::env(tn, Base::Alias("t".into()), false);
            let mut cols = Vec::new();
            for (n, f) in t.all_fields() {
                let closed = self.person.is_some() && f.hidden || self.veil && f.personal;
                let guard = match (&f.read, self.person) {
                    _ if closed => Some("(1=0)".to_string()),
                    (Some(rule), Some(_)) => {
                        Some(self.compiler(params).parse_condition(rule, &env).map_err(Error::internal)?)
                    }
                    _ => None,
                };
                for c in columns(&n, &f) {
                    let col = views::readable(format!("t.{}", ident(&c)), &f, d);
                    let col = match &guard {
                        Some(g) => format!("case when {g} then {col} end"),
                        None => col,
                    };
                    cols.push(format!("{col} as {}", ident(&c)));
                }
            }
            let wheres: Vec<String> = self.rls(tn, Action::Read, params)?.into_iter().collect();
            // SQLite would flatten this and may run the view's own expressions on a row before its rule.
            let fence = if d == Dialect::Sqlite && !wheres.is_empty() { "materialized " } else { "" };
            with.push(format!(
                "{} as {fence}(select {} from {} t{})",
                ident(&format!("{}{tn}", views::SHADOW)),
                cols.join(", "),
                ident(tn),
                where_of(&wheres)
            ));
        }
        let cols: Vec<String> = view
            .all_fields()
            .map(|(n, f)| {
                format!("{} as {}", views::typed(&format!("{}.{}", views::OUTER, ident(&n)), &f, d), ident(&n))
            })
            .collect();
        let with = if with.is_empty() { String::new() } else { format!("with {} ", with.join(", ")) };
        // A line break: a comment cannot be left, but nothing here should depend on that.
        // A row without an id is no record, and a page that starts after it would be empty.
        let (cols, sql, v) = (cols.join(", "), parsed.sql, views::OUTER);
        Ok(format!("({with}select {cols} from ({sql}\n) {v} where {v}.\"id\" is not null)"))
    }

    fn compiler<'p>(&self, params: &'p mut Vec<Val>) -> Compiler<'a, 'p> {
        static NOBODY: std::sync::LazyLock<Auth> = std::sync::LazyLock::new(Auth::default);
        Compiler {
            schema: self.schema,
            dialect: self.db.dialect(),
            auth: AuthSrc::Values(self.person.unwrap_or(&NOBODY)),
            params: Params::Bound(params),
            bypass: self.person.is_none(),
            veil: self.veil,
            can: self.can,
        }
    }

    fn reach(&self, table: &str) -> Result<()> {
        self.can.map_or(Ok(()), |c| c.need(table, "read"))
    }

    fn env(table: &str, record: Base<'a>, filter: bool) -> Env<'a> {
        Env { table: table.into(), record: Some(record), next: None, filter }
    }

    fn visible(&self, t: &Table, name: &str) -> Option<Field> {
        t.field(name).filter(|f| self.person.is_none() || !f.hidden)
    }

    /// The condition of a rule on SQLite. Postgres has the same one in its policies.
    fn rls(&self, table: &str, a: Action, params: &mut Vec<Val>) -> Result<Option<String>> {
        // A view has no rules of its own, `source` puts those of its tables inside of it.
        if self.person.is_none() || self.db.dialect() == Dialect::Postgres || self.is_view(table) {
            return Ok(None);
        }
        let rule = self.table(table)?.rules.get(a).unwrap_or("false");
        let env = Self::env(table, Base::Alias("t".into()), false);
        self.compiler(params).parse_condition(rule, &env).map(Some).map_err(Error::internal)
    }

    fn parse_select(&self, table: &str, src: Option<&str>) -> Result<Select> {
        let mut out = Select::default();
        match src {
            Some(s) if !s.trim().is_empty() => {
                for p in split(s) {
                    self.add_select(&mut out, table, p, 0)?;
                }
            }
            _ => self.add_select(&mut out, table, "*", 0)?,
        }
        Ok(out)
    }

    fn add_select(&self, out: &mut Select, table: &str, path: &str, depth: usize) -> Result<()> {
        let t = self.shape(table)?;
        let bad = || Error::bad(format!("select: no field {table}.{path}"));
        if path == "*" {
            for (n, _) in t.all_fields().filter(|(n, _)| self.visible(t, n).is_some()) {
                if !out.own.contains(&n) {
                    out.own.push(n);
                }
            }
            return Ok(());
        }
        let Some((head, rest)) = path.split_once('.') else {
            self.visible(t, path).ok_or_else(bad)?;
            if !out.own.iter().any(|n| n == path) {
                out.own.push(path.into());
            }
            return Ok(());
        };
        if depth == 3 {
            return Err(Error::bad("select: at most 3 links deep"));
        }
        if let Some(f) = self.visible(t, head) {
            let to = f.to.ok_or_else(|| Error::bad(format!("select: {table}.{head} is not a link")))?;
            self.reach(&to)?;
            return self.add_select(out.links.entry(head.into()).or_default(), &to, rest, depth + 1);
        }
        // `photos.url` or, when a table links here twice, `photos:visit.url`.
        let (child, by) = head.split_once(':').map_or((head, None), |(c, b)| (c, Some(b)));
        let c = self.schema.tables.get(child).ok_or_else(bad)?;
        let links: Vec<String> = c
            .fields
            .iter()
            .filter(|(n, f)| {
                f.to.as_deref() == Some(table) && by.is_none_or(|b| b == *n) && (self.person.is_none() || !f.hidden)
            })
            .map(|(n, _)| n.clone())
            .collect();
        let [link] = links.as_slice() else {
            return Err(if links.is_empty() {
                bad()
            } else {
                Error::bad(format!("select: {child} links here more than once, write {child}:{}", links.join(" or ")))
            });
        };
        self.reach(child)?;
        let e = out.back.entry(head.into()).or_insert_with(|| (child.into(), link.clone(), Select::default()));
        self.add_select(&mut e.2, child, rest, depth + 1)
    }

    /// Output columns for `names`. A field with its own read rule becomes null where the rule says no.
    fn outputs(&self, table: &str, names: &[String], params: &mut Vec<Val>) -> Result<(Vec<String>, Columns)> {
        let t = self.shape(table)?;
        let (mut sql, mut fields) = (Vec::new(), Vec::new());
        for n in names {
            let f = t.field(n).ok_or_else(|| Error::internal(format!("{table}.{n} vanished")))?;
            let guard = match (&f.read, self.person) {
                (Some(rule), Some(_)) => {
                    let env = Self::env(table, Base::Alias("t".into()), false);
                    Some(self.compiler(params).parse_condition(rule, &env).map_err(Error::internal)?)
                }
                _ => None,
            };
            let guard = if self.veil && f.personal { Some("false".into()) } else { guard };
            for c in columns(n, &f) {
                let col = shown(&format!("t.{}", ident(&c)), ty(&f), self.db.dialect());
                sql.push(match &guard {
                    Some(g) => format!("case when {g} then {col} end"),
                    None => col,
                });
            }
            fields.push((n.clone(), f));
        }
        Ok((sql, fields))
    }

    fn row(fields: &[(String, Field)], vals: &[Val]) -> Row {
        let mut at = 0;
        fields
            .iter()
            .map(|(n, f)| {
                let k = if f.kind == Kind::Point { 2 } else { 1 };
                at += k;
                (n.clone(), decode(f, &vals[at - k..at]))
            })
            .collect()
    }

    fn sorts(&self, table: &str, src: Option<&str>, params: &mut Vec<Val>) -> Result<Vec<Sort>> {
        let t = self.shape(table)?;
        let env = Self::env(table, Base::Alias("t".into()), true);
        let mut out = Vec::new();
        let mut by_id = false;
        for p in split(src.unwrap_or(if self.is_view(table) { "id" } else { "-created_at" })) {
            let (desc, p) = p.strip_prefix('-').map_or((false, p), |r| (true, r));
            let e = expr::parse(p).map_err(|e| Error::bad(format!("sort: {e}")))?;
            let (sql, ty) = self.compiler(params).sort_key(&e, &env).map_err(|e| Error::bad(format!("sort: {e}")))?;
            let nullable = match &e {
                Expr::Path(p) if p.len() == 1 => t.field(&p[0]).is_none_or(|f| !f.required || f.read.is_some()),
                _ => true,
            };
            by_id |= matches!(&e, Expr::Path(p) if p.len() == 1 && p[0] == "id");
            out.push(Sort { sql, ty, desc, nullable });
        }
        if out.len() > 5 {
            return Err(Error::bad("sort: at most 5 keys"));
        }
        if !by_id {
            let desc = out.last().is_some_and(|s| s.desc);
            out.push(Sort { sql: "t.\"id\"".into(), ty: Ty::Text, desc, nullable: false });
        }
        Ok(out)
    }

    fn filters(&self, table: &str, q: &ListQuery, params: &mut Vec<Val>) -> Result<Vec<String>> {
        let env = Self::env(table, Base::Alias("t".into()), true);
        let mut out: Vec<String> = self.rls(table, Action::Read, params)?.into_iter().collect();
        if let Some(f) = q.filter.as_deref().filter(|f| !f.trim().is_empty()) {
            let sql = self.compiler(params).parse_condition(f, &env);
            out.push(sql.map_err(|e| Error::bad(format!("filter: {e}")))?);
        }
        if let Some(s) = q.search.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let t = self.shape(table)?;
            let by_words = &t.options.search;
            if !by_words.is_empty()
                && !(self.veil && by_words.iter().any(|n| t.fields.get(n).is_none_or(|f| f.personal)))
            {
                // Words are cut as the index cuts them: Postgres after `lower`, SQLite with the marks inside a word.
                let pg = self.db.dialect() == Dialect::Postgres;
                let s = if pg { s.to_lowercase() } else { s.to_string() };
                let mark = |c: char| !pg && ('\u{300}'..='\u{36f}').contains(&c);
                let words: Vec<String> = s
                    .split(|c: char| !c.is_alphanumeric() && !mark(c))
                    .filter(|w| w.contains(char::is_alphanumeric))
                    .map(str::to_string)
                    .collect();
                if words.len() > 16 {
                    return Err(Error::bad("search: at most 16 words"));
                }
                out.push(if words.is_empty() {
                    "(1=0)".into()
                } else {
                    let (sql, q) = crate::ddl::find(table, &words, self.db.dialect());
                    sql.replacen('$', &self.compiler(params).bind(q.into(), Ty::Text), 1)
                });
                return Ok(out);
            }
            let mut any = Vec::new();
            for (n, f) in &t.fields {
                let open = self.visible(t, n).is_some() && !(self.veil && f.personal);
                if f.is_text() && open {
                    let e = Expr::Call("contains".into(), vec![Expr::Path(vec![n.clone()]), Expr::Text(s.into())]);
                    any.push(self.compiler(params).condition(&e, &env).map_err(Error::bad)?);
                }
            }
            out.push(if any.is_empty() { "(1=0)".into() } else { format!("({})", any.join(" or ")) });
        }
        Ok(out)
    }

    pub async fn list(&self, table: &str, q: &ListQuery) -> Result<Json> {
        let mut tx = self.begin(table).await?;
        self.page(&mut tx, table, q).await
    }

    /// Tables only: this transaction may be one a view must not run in.
    pub async fn list_in(&self, tx: &mut Tx, table: &str, q: &ListQuery) -> Result<Json> {
        self.table(table)?;
        self.page(tx, table, q).await
    }

    async fn page(&self, tx: &mut Tx, table: &str, q: &ListQuery) -> Result<Json> {
        let limit = q.limit.unwrap_or(50);
        if !(1..=MAX_LIMIT).contains(&limit) {
            return Err(Error::bad(format!("limit is from 1 to {MAX_LIMIT}")));
        }
        self.readable(table)?;
        let select = self.parse_select(table, q.select.as_deref())?;
        let d = self.db.dialect();
        let mut params = Vec::new();
        let (mut cols, fields) = self.outputs(table, &with_keys(&select), &mut params)?;
        let width = cols.len();
        let sorts = self.sorts(table, q.sort.as_deref(), &mut params)?;
        cols.extend(sorts.iter().map(|s| shown(&s.sql, s.ty, d)));
        let mut wheres = self.filters(table, q, &mut params)?;
        let back = q.before.is_some();
        let mark = crate::crypto::sha(q.sort.as_deref().unwrap_or(""))[..8].to_string();
        if let Some(c) = q.before.as_ref().or(q.after.as_ref()) {
            if q.page.is_some() || q.offset.is_some() {
                return Err(Error::bad("use a cursor or a page, not both"));
            }
            wheres.push(self.beyond(c, &mark, &sorts, back, &mut params)?);
        }
        let order: Vec<String> = sorts
            .iter()
            .map(|s| {
                let dir = if s.desc != back { " desc" } else { "" };
                let nulls = match (s.nullable, back) {
                    (false, _) => "",
                    (true, false) => " nulls last",
                    (true, true) => " nulls first",
                };
                format!("{}{dir}{nulls}", s.sql)
            })
            .collect();
        let offset = match (q.offset, q.page) {
            (Some(o), _) => o,
            (_, Some(p)) => p.max(1).saturating_sub(1).saturating_mul(limit),
            _ => 0,
        };
        if offset > 100_000 {
            return Err(Error::bad("this is too far for pages, use `after`"));
        }
        let sql = format!(
            "select {} from {} t{} order by {} limit {}{}",
            cols.join(", "),
            self.source(table, &mut params)?,
            where_of(&wheres),
            order.join(", "),
            limit + 1,
            if offset > 0 { format!(" offset {offset}") } else { String::new() }
        );
        let mut rows = tx.query(&sql, &params).await?;
        let more = rows.len() > limit;
        rows.truncate(limit);
        if back {
            rows.reverse();
        }
        let cursor = |r: Option<&Vec<Val>>| r.map(|r| encode_cursor(&mark, &r[width..]));
        let first =
            if back && !more || !back && q.after.is_none() && offset == 0 { None } else { cursor(rows.first()) };
        let next = if back || more { cursor(rows.last()) } else { None };
        let mut data: Vec<Row> = rows.iter().map(|r| Self::row(&fields, &r[..width])).collect();
        self.nest(tx, table, &select, &mut data, 0).await?;
        let mut out = json!({ "data": data, "next": next, "prev": first });
        match q.count.as_deref() {
            None | Some("none") => {}
            Some(kind @ ("exact" | "about")) => {
                let (n, exact) = self.count(tx, table, q, kind == "about").await?;
                out["count"] = n.into();
                out["count_exact"] = exact.into();
            }
            Some(_) => return Err(Error::bad("count is none, about or exact")),
        }
        Ok(out)
    }

    async fn count(&self, tx: &mut Tx, table: &str, q: &ListQuery, about: bool) -> Result<(i64, bool)> {
        const ENOUGH: i64 = 10_000;
        let mut params = Vec::new();
        let wheres = where_of(&self.filters(table, q, &mut params)?);
        let from = self.source(table, &mut params)?;
        let sql = if about {
            format!("select count(*) from (select 1 from {from} t{wheres} limit {}) c", ENOUGH + 1)
        } else {
            format!("select count(*) from {from} t{wheres}")
        };
        let n = tx.query(&sql, &params).await?[0][0].int();
        Ok(if about && n > ENOUGH { (ENOUGH, false) } else { (n, true) })
    }

    fn beyond(&self, cursor: &str, mark: &str, sorts: &[Sort], back: bool, params: &mut Vec<Val>) -> Result<String> {
        let bad = || Error::bad("the cursor does not fit this list");
        let raw = crate::crypto::unb64(cursor).ok_or_else(bad)?;
        let keys: Vec<Json> = serde_json::from_slice(&raw).map_err(|_| bad())?;
        if keys.len() != sorts.len() + 1 || keys[0] != mark {
            return Err(bad());
        }
        let mut c = self.compiler(params);
        let (mut any, mut same) = (Vec::new(), Vec::<String>::new());
        for (s, v) in sorts.iter().zip(&keys[1..]) {
            let v = match (v, s.ty) {
                (Json::Null, _) => None,
                (Json::Bool(b), Ty::Bool) => Some(Val::Bool(*b)),
                (Json::Number(n), Ty::Int) => Some(Val::Int(n.as_i64().ok_or_else(bad)?)),
                (Json::Number(n), Ty::Float) => Some(Val::Float(n.as_f64().ok_or_else(bad)?)),
                (Json::Number(n), Ty::Dec(k)) => Some(crate::value::unscaled(n.as_i64().ok_or_else(bad)?, k).into()),
                (Json::Number(n), Ty::Bool) => Some(Val::Bool(n.as_i64() == Some(1))),
                (Json::String(t), Ty::Text | Ty::Clock) => Some(t.into()),
                (Json::String(t), Ty::Dec(k)) => {
                    crate::value::scaled(t, k).map_err(|_| bad())?;
                    Some(t.into())
                }
                (Json::String(t), Ty::Time) => Some(crate::value::norm_time(t).map_err(|_| bad())?.into()),
                (Json::String(t), Ty::Date) => Some(crate::value::norm_date(t).map_err(|_| bad())?.into()),
                _ => return Err(bad()),
            };
            let k = &s.sql;
            let (next, eq) = match v {
                None => (back.then(|| format!("{k} is not null")), format!("{k} is null")),
                Some(v) => {
                    let v = c.bind(v, s.ty);
                    let sign = if s.desc == back { ">" } else { "<" };
                    let mut next = format!("{k} {sign} {v}");
                    if s.nullable && !back {
                        next = format!("({next} or {k} is null)");
                    }
                    (Some(next), format!("{k} = {v}"))
                }
            };
            if let Some(n) = next {
                any.push([same.as_slice(), &[n]].concat().join(" and "));
            }
            same.push(eq);
        }
        Ok(if any.is_empty() { "(1=0)".into() } else { format!("(({}))", any.join(") or (")) })
    }

    async fn nest(&self, tx: &mut Tx, table: &str, s: &Select, rows: &mut [Row], depth: usize) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        for (link, inner) in &s.links {
            let to = self.table(table)?.field(link).and_then(|f| f.to).ok_or_else(Error::not_found)?;
            let mut ids: Vec<String> = rows.iter().filter_map(|r| r.get(link)?.as_str().map(str::to_string)).collect();
            ids.sort();
            ids.dedup();
            let found = self.by_ids(tx, &to, "id", &ids, inner, depth).await?;
            let map: HashMap<String, Row> = found.into_iter().collect();
            for r in rows.iter_mut() {
                let v = r.get(link).and_then(Json::as_str).and_then(|id| map.get(id)).cloned();
                r.insert(link.clone(), v.map_or(Json::Null, Json::Object));
            }
        }
        for (name, (child, link, inner)) in &s.back {
            let ids: Vec<String> = rows.iter().filter_map(|r| r.get("id")?.as_str().map(str::to_string)).collect();
            let mut map: HashMap<String, Vec<Json>> = HashMap::new();
            for (id, row) in self.by_ids(tx, child, link, &ids, inner, depth).await? {
                map.entry(id).or_default().push(Json::Object(row));
            }
            for r in rows.iter_mut() {
                let list = r.get("id").and_then(Json::as_str).and_then(|id| map.remove(id)).unwrap_or_default();
                r.insert(name.clone(), list.into());
            }
        }
        for r in rows.iter_mut() {
            r.retain(|k, _| s.own.contains(k) || s.links.contains_key(k) || s.back.contains_key(k));
        }
        Ok(())
    }

    /// Rows whose `by` is one of `ids`, each with the value of `by`.
    async fn by_ids(
        &self,
        tx: &mut Tx,
        table: &str,
        by: &str,
        ids: &[String],
        s: &Select,
        depth: usize,
    ) -> Result<Vec<(String, Row)>> {
        let closed_link = self.veil && self.shape(table)?.field(by).is_some_and(|f| f.personal);
        if ids.is_empty()
            || closed_link
            || (self.person.is_some() && !self.is_view(table) && self.table(table)?.rules.read.is_none())
        {
            return Ok(vec![]);
        }
        let mut params = Vec::new();
        let (cols, fields) = self.outputs(table, &with_keys(s), &mut params)?;
        let mut wheres: Vec<String> = self.rls(table, Action::Read, &mut params)?.into_iter().collect();
        // Rows that link here: whoever may not see the link must not learn it from the other side.
        let hidden_link =
            self.shape(table)?.field(by).and_then(|f| f.read).filter(|_| by != "id" && self.person.is_some());
        if let Some(rule) = hidden_link {
            let env = Self::env(table, Base::Alias("t".into()), false);
            wheres.push(self.compiler(&mut params).parse_condition(&rule, &env).map_err(Error::internal)?);
        }
        params.push(serde_json::to_string(ids).expect("text").into());
        let list = match self.db.dialect() {
            Dialect::Sqlite => format!("(select value from json_each(${}))", params.len()),
            Dialect::Postgres => format!("(select jsonb_array_elements_text(${}::text::jsonb))", params.len()),
        };
        wheres.push(format!("t.{} in {list}", ident(by)));
        let sql = format!(
            "select * from (select t.{by}, row_number() over (partition by t.{by} order by t.\"id\") as rank_, {cols} from {t} t{w}) r where rank_ <= {MAX_CHILDREN} order by rank_",
            by = ident(by),
            cols = cols.iter().enumerate().map(|(k, c)| format!("{c} as c{k}")).collect::<Vec<_>>().join(", "),
            t = self.source(table, &mut params)?,
            w = where_of(&wheres),
        );
        let found = tx.query(&sql, &params).await?;
        let keys: Vec<String> = found.iter().map(|r| r[0].text()).collect();
        let mut rows: Vec<Row> = found.iter().map(|r| Self::row(&fields, &r[2..])).collect();
        Box::pin(self.nest(tx, table, s, &mut rows, depth + 1)).await?;
        Ok(keys.into_iter().zip(rows).collect())
    }

    /// Whole rows after an id, for backups.
    pub async fn dump(&self, tx: &mut Tx, table: &str, after: &str, limit: usize) -> Result<Vec<Row>> {
        let names: Vec<String> = self.table(table)?.all_fields().map(|f| f.0).collect();
        let mut params = Vec::new();
        let (cols, fields) = self.outputs(table, &names, &mut params)?;
        params.push(after.into());
        let sql = format!(
            "select {} from {} t where t.\"id\" > ${} order by t.\"id\" limit {limit}",
            cols.join(", "),
            ident(table),
            params.len()
        );
        Ok(tx.query(&sql, &params).await?.iter().map(|r| Self::row(&fields, r)).collect())
    }

    fn readable(&self, table: &str) -> Result<()> {
        if self.is_view(table) {
            return Ok(());
        }
        match self.person {
            Some(_) if self.table(table)?.rules.read.is_none() => {
                Err(Error::forbidden(format!("{table} has no read rule, so only a server key can read it")))
            }
            _ => self.table(table).map(drop),
        }
    }

    pub async fn get(&self, table: &str, id: &str, select: Option<&str>) -> Result<Row> {
        let mut tx = self.begin(table).await?;
        self.found(&mut tx, table, id, select).await?.ok_or_else(Error::not_found)
    }

    /// Tables only, like `list_in`.
    pub async fn get_in(&self, tx: &mut Tx, table: &str, id: &str, select: Option<&str>) -> Result<Option<Row>> {
        self.table(table)?;
        self.found(tx, table, id, select).await
    }

    async fn found(&self, tx: &mut Tx, table: &str, id: &str, select: Option<&str>) -> Result<Option<Row>> {
        self.readable(table)?;
        let s = self.parse_select(table, select)?;
        Ok(self.by_ids(tx, table, "id", &[id.to_string()], &s, 0).await?.pop().map(|p| p.1))
    }

    /// The person as they may see themselves, also when no rule opens `users` to them.
    pub async fn own(&self) -> Result<Row> {
        let id = self.person.and_then(|p| p.id.clone()).ok_or_else(Error::sign_in)?;
        let t = self.table(USERS)?;
        let names: Vec<String> = t.all_fields().map(|f| f.0).filter(|n| self.visible(t, n).is_some()).collect();
        let mut params = Vec::new();
        let (cols, fields) = self.outputs(USERS, &names, &mut params)?;
        params.push(id.into());
        let sql = format!("select {} from \"users\" t where t.\"id\" = ${}", cols.join(", "), params.len());
        let r = self.db.read(Who::Admin).await?.query(&sql, &params).await?.pop().ok_or_else(Error::sign_in)?;
        Ok(Self::row(&fields, &r))
    }

    async fn holds(self, tx: &mut Tx, table: &str, rule: &str, old: Option<&'a Row>, new: &'a Row) -> Result<bool> {
        let mut params = Vec::new();
        let env = Env {
            table: table.into(),
            record: Some(Base::Row(old.unwrap_or(new))),
            next: old.map(|_| Base::Row(new)),
            filter: false,
        };
        let sql = self.compiler(&mut params).parse_condition(rule, &env).map_err(Error::internal)?;
        let sql = match self.db.dialect() {
            Dialect::Sqlite => format!("select {sql}"),
            Dialect::Postgres => format!("select ({sql})::bool"),
        };
        Ok(tx.query(&sql, &params).await?[0][0].truthy())
    }

    /// Whoever sees no personal data gives nobody a role or a field that rules trust: signed in to the app
    /// as that person, they would read it. The values every new person has are free.
    pub fn may_grant(&self, n: &str, v: &Json, fresh: bool) -> bool {
        if n == "email" {
            // Whoever changes the address of an account can take it.
            return fresh || !self.veil;
        }
        if !self.veil || !self.schema.trusted_user_fields().iter().any(|t| t == n) {
            return true;
        }
        let usual = self.schema.tables[USERS].fields.get(n).and_then(|f| f.default.as_ref());
        usual.map_or(v.is_null(), |d| d == v)
    }

    /// A free file of somebody else waits for a field, and that may be a personal one. Whoever sees no personal data
    /// must not put it into an open field.
    pub async fn own_files(&self, tx: &mut Tx, table: &str, record: &str, row: &Row) -> Result<()> {
        if !self.veil {
            return Ok(());
        }
        for (n, _) in self.table(table)?.fields.iter().filter(|(_, f)| f.kind == Kind::Files) {
            for id in row.get(n).and_then(Json::as_array).into_iter().flatten().filter_map(Json::as_str) {
                let sql = "select 1 from _files where id = $1 and (owner = $2 or table_name = $3 and record_id = $4 and field = $5)";
                let p = [id.into(), self.me.map(str::to_string).into(), table.into(), record.into(), n.into()];
                if tx.query(sql, &p).await?.is_empty() {
                    return Err(Error::field(n, "names a file you did not upload"));
                }
            }
        }
        Ok(())
    }

    /// Checks what came from outside: known fields, types, own write rules.
    async fn checked(&self, tx: &mut Tx, table: &str, body: &Row, old: Option<&Row>) -> Result<Row> {
        let t = self.table(table)?;
        let mut errors = IndexMap::new();
        let mut out = Row::new();
        let trusted = if table == USERS && self.person.is_some() { self.schema.trusted_user_fields() } else { vec![] };
        for (n, v) in body {
            let own_id = n == "id" && old.is_none();
            let f = match self.visible(t, n) {
                Some(_) if system_field(n).is_some() && !own_id => {
                    errors.insert(n.clone(), "is set by the server".to_string());
                    continue;
                }
                Some(f) if f.made_here() => {
                    errors.insert(n.clone(), "is set by the server".to_string());
                    continue;
                }
                Some(f) => f,
                None => {
                    errors.insert(n.clone(), "does not exist".into());
                    continue;
                }
            };
            if self.veil && f.personal && old.is_some() {
                errors.insert(n.clone(), CLOSED.into());
                continue;
            }
            if table == USERS && !self.may_grant(n, v, old.is_none()) {
                errors.insert(n.clone(), GRANTS.into());
                continue;
            }
            if trusted.contains(n) {
                errors.insert(n.clone(), "only an administrator can change this".into());
                continue;
            }
            if own_id && v.as_str().is_none_or(|s| uuid::Uuid::parse_str(s).is_err()) {
                errors.insert(n.clone(), "must be a UUID".into());
                continue;
            }
            match encode(&f, v) {
                Ok(vals) => out.insert(n.clone(), decode(&f, &vals)),
                Err(e) => {
                    errors.insert(n.clone(), e);
                    continue;
                }
            };
        }
        if old.is_none() {
            for (n, f) in &t.fields {
                if !out.contains_key(n) && !errors.contains_key(n) {
                    match &f.default {
                        Some(d) => drop(out.insert(n.clone(), d.clone())),
                        None if f.required && !f.made_here() => drop(errors.insert(n.clone(), "is required".into())),
                        None => {}
                    }
                }
            }
        }
        if !errors.is_empty() {
            return Err(Error::invalid(errors));
        }
        if self.person.is_some() {
            for (n, v) in &out {
                let Some(to) = t.fields.get(n).and_then(|f| f.to.as_deref()).filter(|to| *to != USERS) else {
                    continue;
                };
                let new = v.as_str().filter(|_| old.and_then(|o| o.get(n)) != Some(v));
                let hides = self.table(to)?.rules.read.is_some();
                // Answers as for a row that is not there: a link would tell that it is, and keep its owner from deleting it.
                if let Some(id) = new.filter(|_| hides)
                    && self.get_in(tx, to, id, Some("id")).await?.is_none()
                {
                    return Err(crate::db::DbError::Link.into());
                }
            }
            let merged: Row = old.cloned().into_iter().flatten().chain(out.clone()).collect();
            for n in body.keys() {
                if let Some(rule) = t.fields.get(n).and_then(|f| f.write.as_ref())
                    && !self.holds(tx, table, rule, None, old.unwrap_or(&merged)).await?
                {
                    errors.insert(n.clone(), "you may not change this".to_string());
                }
            }
            if !errors.is_empty() {
                return Err(Error { fields: errors, ..Error::forbidden("the rules do not allow this") });
            }
        }
        Ok(out)
    }

    /// Values for `insert` or `update`, column by column.
    fn stored(&self, table: &str, row: &Row, params: &mut Vec<Val>) -> Result<Vec<(String, String)>> {
        let t = self.table(table)?;
        let mut out = Vec::new();
        for (n, v) in row {
            let f = t.field(n).ok_or_else(|| Error::field(n, "does not exist"))?;
            if f.computed.is_some() {
                continue;
            }
            let vals = encode(&f, v).map_err(|e| Error::field(n, e))?;
            for (c, v) in columns(n, &f).into_iter().zip(vals) {
                let v = self.compiler(params).bind(v, ty(&f));
                out.push((ident(&c), v));
            }
        }
        Ok(out)
    }

    /// A person learns nothing about fields they do not know.
    fn known(&self, t: &Table, mut e: Error) -> Error {
        if self.person.is_some() {
            e.fields.retain(|n, _| self.visible(t, n).is_some());
        }
        e
    }

    /// The answer of a check tells about every field it reads, so whoever may not read one of them changes none.
    /// A unique key tells as much when the caller guesses the closed value, so it lets nobody send one.
    /// It lets values pass that stay as they are. A closed one never counts as such, or that would tell it.
    async fn may_ask(
        &self,
        tx: &mut Tx,
        table: &str,
        row: &Row,
        old: &Row,
        checks: impl Iterator<Item = BTreeSet<String>>,
        key: bool,
    ) -> Result<()> {
        let t = self.table(table)?;
        let mut errors = IndexMap::new();
        let mut personal = false;
        for reads in checks {
            if !reads.iter().any(|n| row.contains_key(n)) {
                continue;
            }
            let mut closed = Vec::new();
            for (n, f) in reads.iter().filter_map(|r| Some((r, t.fields.get(r)?))) {
                let veiled = self.veil && f.personal;
                let shut = match f.read.as_deref().filter(|_| self.person.is_some()) {
                    Some(rule) => !self.holds(tx, table, rule, None, old).await?,
                    None => false,
                };
                if veiled || shut || self.person.is_some() && f.hidden {
                    closed.push((n, veiled));
                }
            }
            let new = |n: &String| row.get(n) != old.get(n) || closed.iter().any(|c| c.0 == n);
            if key && !reads.iter().any(|n| row.contains_key(n) && new(n)) {
                continue;
            }
            for (shut, veiled) in closed.iter().filter(|c| key || !row.contains_key(c.0)) {
                personal |= veiled;
                let why = if *veiled { "is checked against personal data" } else { "you may not change this" };
                for n in reads.iter().filter(|r| row.contains_key(*r)) {
                    errors.insert(n.clone(), if *veiled && n == *shut { CLOSED } else { why }.to_string());
                }
            }
        }
        match errors.is_empty() {
            true => Ok(()),
            false if personal => Err(self.known(t, Error::invalid(errors))),
            false => Err(self.known(t, Error { fields: errors, ..Error::forbidden("the rules do not allow this") })),
        }
    }

    /// A new row must not tell by "already taken" what the caller may not read.
    /// `account`: the address is what a developer adds one person by, and every try leaves a trace.
    pub async fn ask_keys(&self, tx: &mut Tx, table: &str, row: &Row, account: bool) -> Result<()> {
        if !self.veil && self.person.is_none() {
            return Ok(());
        }
        let t = self.table(table)?;
        let value = |n: &String, f: Field| row.get(n).cloned().or(f.default).unwrap_or_default();
        let whole: Row = t.all_fields().map(|(n, f)| (n.clone(), value(&n, f))).collect();
        // Nothing equals an empty value, and only a computed `bool` has one while its sources are empty.
        let set = |n: &&String| {
            t.fields.get(*n).is_some_and(|f| f.computed.is_some() && f.kind == Kind::Bool)
                || t.field_sources(n).iter().all(|n| whole.get(n).is_some_and(|v| !v.is_null()))
        };
        let other = |n: &String| n != "email" && t.fields.get(n).is_some_and(|f| f.personal);
        let keys = t.unique_keys().filter(|k| k.iter().all(set)).map(|k| t.key_sources(&k));
        let keys = keys.filter(|k| !(account && k.contains("email") && !k.iter().any(other)));
        self.may_ask(tx, table, &whole, &whole, keys, true).await
    }

    /// For a person it is called after the change is written: a caller the rules refuse learns nothing from a check.
    async fn hold_checks(&self, tx: &mut Tx, table: &str, row: &Row, old: Option<&Row>) -> Result<()> {
        let t = self.table(table)?;
        let whole: Row = old.cloned().into_iter().flatten().chain(row.clone()).collect();
        // What the caller did not touch may be older than the check.
        let asks = |src: &str| old.is_none() || t.sources(src).iter().any(|n| row.contains_key(n));
        let list: Vec<(&String, &str)> =
            t.fields.iter().filter_map(|(n, f)| Some((n, f.check.as_deref()?))).filter(|c| asks(c.1)).collect();
        if list.is_empty() {
            return Ok(());
        }
        if let Some(old) = old {
            self.may_ask(tx, table, row, old, list.iter().map(|(_, src)| t.sources(src)), false).await?;
        }
        let mut params = Vec::new();
        let sql = crate::sql::checks(self.schema, table, &whole, &list, self.db.dialect(), &mut params);
        let said = tx.query(&sql.map_err(Error::internal)?, &params).await?.swap_remove(0);
        // The text of the check may name fields the caller does not know.
        let failed = list.iter().zip(said).filter(|(_, ok)| !ok.truthy());
        let errors: IndexMap<String, String> =
            failed.map(|((n, _), _)| ((*n).clone(), "does not pass its check".into())).collect();
        if errors.is_empty() { Ok(()) } else { Err(self.known(t, Error::invalid(errors))) }
    }

    fn fill(t: &Table, row: &mut Row, fresh: bool, now: &str) {
        for (n, f) in &t.fields {
            let v = match f.auto {
                Some(crate::schema::Auto::Create) if !fresh => continue,
                Some(_) if f.kind == Kind::Uuid => uuid::Uuid::now_v7().to_string(),
                Some(_) => now.to_string(),
                None => continue,
            };
            row.insert(n.clone(), v.into());
        }
    }

    pub async fn create_in(&self, tx: &mut Tx, table: &str, body: &Row) -> Result<Row> {
        let t = self.table(table)?;
        if self.person.is_some() {
            if table == USERS {
                return Err(Error::forbidden("people are added by signing up"));
            }
            if t.rules.create.is_none() {
                return Err(Error::forbidden(format!("{table} has no create rule, so only a server key can add rows")));
            }
        }
        let mut row = self.checked(tx, table, body, None).await?;
        let now = iso(now_ms());
        let id =
            row.get("id").and_then(Json::as_str).map_or_else(|| uuid::Uuid::now_v7().to_string(), str::to_lowercase);
        row.insert("id".into(), id.clone().into());
        row.insert("created_at".into(), now.clone().into());
        row.insert("updated_at".into(), now.clone().into());
        self.ask_keys(tx, table, &row, false).await?;
        Self::fill(t, &mut row, true, &now);
        if self.person.is_some() && self.db.dialect() == Dialect::Sqlite {
            let rule = t.rules.create.as_deref().unwrap_or("false");
            if !self.holds(tx, table, rule, None, &row).await? {
                return Err(Error::forbidden("the create rule does not allow this"));
            }
        }
        let mut params = Vec::new();
        let (cols, vals): (Vec<_>, Vec<_>) = self.stored(table, &row, &mut params)?.into_iter().unzip();
        let sql = format!("insert into {} ({}) values ({})", ident(table), cols.join(", "), vals.join(", "));
        if self.person.is_none() {
            // Before the database finds a taken address: signing up must not tell that it is known.
            self.hold_checks(tx, table, &row, None).await?;
        }
        tx.query(&sql, &params).await.map_err(|e| self.known(t, e.into()))?;
        if self.person.is_some() {
            self.hold_checks(tx, table, &row, None).await?;
        }
        if table == USERS {
            tx.query(
                "insert into _accounts (user_id, created_at) values ($1, $2)",
                &[id.clone().into(), now_ms().into()],
            )
            .await?;
        }
        self.own_files(tx, table, &id, &row).await?;
        crate::files::claim(tx, t, table, &id, &row, None, self.person).await?;
        // The creator may have no right to read the row: then only its id comes back.
        let open = if self.person.is_none() { self.reach(table).is_ok() } else { t.rules.read.is_some() };
        let seen = if open { self.get_in(tx, table, &id, None).await? } else { None };
        Ok(seen.unwrap_or_else(|| Row::from_iter([("id".to_string(), id.into())])))
    }

    /// Writes values into a row without asking anything: what the server fills itself, and links that waited for
    /// their row. Only for a copy from another database.
    pub async fn put_in(&self, tx: &mut Tx, table: &str, id: &str, values: &Row) -> Result<()> {
        let mut params = Vec::new();
        let set: Vec<String> =
            self.stored(table, values, &mut params)?.into_iter().map(|(c, v)| format!("{c} = {v}")).collect();
        let id = self.compiler(&mut params).bind(id.into(), Ty::Text);
        let sql = format!("update {} set {} where \"id\" = {id}", ident(table), set.join(", "));
        tx.query(&sql, &params).await?;
        Ok(())
    }

    /// The row that holds this value of a unique field.
    pub async fn same(&self, tx: &mut Tx, table: &str, name: &str, v: &Json) -> Result<Option<String>> {
        let f = self.table(table)?.field(name).ok_or_else(|| Error::field(name, "does not exist"))?;
        if self.veil && f.personal {
            return Err(Error::field(name, CLOSED));
        }
        let v = encode(&f, v).map_err(|e| Error::field(name, e))?.swap_remove(0);
        let mut params = Vec::new();
        let v = self.compiler(&mut params).bind(v, ty(&f));
        let sql = format!("select \"id\" from {} where {} = {v}", ident(table), ident(name));
        Ok(tx.query(&sql, &params).await?.first().map(|r| r[0].text()))
    }

    /// Puts a deleted row back as it was. Its files were never let go.
    pub async fn bring_back(&self, tx: &mut Tx, table: &str, row: &Row) -> Result<Row> {
        let t = self.table(table)?;
        let mut row = row.clone();
        // Fields that were made after it was deleted.
        for (n, f) in t.fields.iter().filter(|(_, f)| !f.made_here()) {
            match &f.default {
                _ if row.contains_key(n) => {}
                Some(d) => drop(row.insert(n.clone(), d.clone())),
                None if f.required => return Err(Error::field(n, "is required")),
                None => {}
            }
        }
        let now = iso(now_ms());
        row.insert("updated_at".into(), now.clone().into());
        Self::fill(t, &mut row, false, &now);
        self.hold_checks(tx, table, &row, None).await?;
        let mut params = Vec::new();
        let (cols, vals): (Vec<_>, Vec<_>) = self.stored(table, &row, &mut params)?.into_iter().unzip();
        let sql = format!("insert into {} ({}) values ({})", ident(table), cols.join(", "), vals.join(", "));
        tx.query(&sql, &params).await?;
        let id = row["id"].as_str().unwrap_or_default();
        crate::files::claim(tx, t, table, id, &row, Some(&row), None).await?;
        self.get_in(tx, table, id, None).await?.ok_or_else(Error::not_found)
    }

    async fn shield(&self, tx: &mut Tx, table: &str, id: &str) -> Result<()> {
        if table != USERS || self.person.is_some() || self.staff {
            return Ok(());
        }
        let r = tx.query("select 1 from _admins where user_id = $1", &[id.into()]).await?;
        if r.is_empty() { Ok(()) } else { Err(Error::forbidden("only an owner can change people of the studio")) }
    }

    pub async fn update_in(
        &self,
        tx: &mut Tx,
        table: &str,
        id: &str,
        body: &Row,
        unless_changed: Option<&str>,
    ) -> Result<Row> {
        let t = self.table(table)?;
        self.shield(tx, table, id).await?;
        let whole = Scope { person: None, veil: false, ..*self };
        // Both checks below read the row, so nobody may change it until this transaction ends. SQLite has one writer.
        if tx.dialect() == Dialect::Postgres
            && (self.person.is_none() || (t.rules.read.is_some() && t.rules.update.is_some()))
        {
            let sql = format!("select 1 from {} where \"id\" = $1 for update", ident(table));
            tx.query(&sql, &[id.into()]).await?;
        }
        let seen = self.get_in(tx, table, id, None).await?.ok_or_else(Error::not_found)?;
        if self.person.is_some() && t.rules.update.is_none() {
            return Err(Error::forbidden(format!("{table} has no update rule, so only a server key can change rows")));
        }
        if let Some(want) = unless_changed
            && seen.get("updated_at").and_then(Json::as_str) != Some(want)
        {
            return Err(changed());
        }
        // Rules see fields the caller cannot. On Postgres this is still the transaction of the caller.
        let old = whole.get_in(tx, table, id, None).await?.unwrap_or(seen);
        let mut row = self.checked(tx, table, body, Some(&old)).await?;
        if self.reach(table).is_err() && row.is_empty() {
            return Ok(Row::from_iter([("id".to_string(), id.into())]));
        }
        if row.is_empty() {
            return self.get_in(tx, table, id, None).await?.ok_or_else(Error::not_found);
        }
        let moved = table == USERS && row.get("email").is_some_and(|e| old.get("email") != Some(e));
        if moved && !row.contains_key("verified") {
            row.insert("verified".into(), false.into());
        }
        let now = iso(now_ms());
        row.insert("updated_at".into(), now.clone().into());
        Self::fill(t, &mut row, false, &now);
        if self.person.is_some() && self.db.dialect() == Dialect::Sqlite {
            let new: Row = old.clone().into_iter().chain(row.clone()).collect();
            let rule = t.rules.update.as_deref().unwrap_or("false");
            let ok = if expr::parse(rule).is_ok_and(|e| e.mentions("next")) {
                self.holds(tx, table, rule, Some(&old), &new).await?
            } else {
                self.holds(tx, table, rule, None, &old).await? && self.holds(tx, table, rule, None, &new).await?
            };
            if !ok {
                return Err(Error::forbidden("the update rule does not allow this"));
            }
        }
        // A unique constraint can answer a question about an unchanged field before the update returns.
        if self.veil || self.person.is_some() {
            self.may_ask(tx, table, &row, &old, t.unique_sources(), true).await?;
        }
        let mut params = Vec::new();
        let set: Vec<String> =
            self.stored(table, &row, &mut params)?.into_iter().map(|(c, v)| format!("{c} = {v}")).collect();
        params.push(id.into());
        let sql =
            format!("update {} set {} where \"id\" = ${} returning \"id\"", ident(table), set.join(", "), params.len());
        if tx.query(&sql, &params).await.map_err(|e| self.known(t, e.into()))?.is_empty() {
            return Err(Error::forbidden("the update rule does not allow this"));
        }
        self.hold_checks(tx, table, &row, Some(&old)).await?;
        self.own_files(tx, table, id, &row).await?;
        crate::files::claim(tx, t, table, id, &row, Some(&old), self.person).await?;
        if moved {
            // Letters and sessions of the old address must not open the account any more.
            for t in ["_codes", "_sessions"] {
                tx.query(&format!("delete from {t} where user_id = $1"), &[id.into()]).await?;
            }
            // Nor may a password or a passkey of whoever had the account before outlive the proof of the new address.
            // An owner who changes their own would lock themselves out.
            if row["email"] != Json::Null && row["verified"] != true && self.me != Some(id) {
                crate::auth::drop_ways_in_tx(tx, id).await?;
            }
        }
        if self.reach(table).is_err() {
            return Ok(Row::from_iter([("id".to_string(), id.into())]));
        }
        self.get_in(tx, table, id, None)
            .await?
            .ok_or_else(|| Error::forbidden("you could not read the row after this change"))
    }

    pub async fn delete_in(&self, tx: &mut Tx, table: &str, id: &str, unless_changed: Option<&str>) -> Result<()> {
        self.delete_where(tx, table, id, unless_changed, None).await
    }

    /// Deletes the row if this filter finds it.
    pub async fn delete_where(
        &self,
        tx: &mut Tx,
        table: &str,
        id: &str,
        unless_changed: Option<&str>,
        filter: Option<&str>,
    ) -> Result<()> {
        let t = self.table(table)?;
        if self.person.is_some() {
            if table == USERS {
                return Err(Error::forbidden("an account is deleted by DELETE /auth/me"));
            }
            self.get_in(tx, table, id, Some("id")).await?.ok_or_else(Error::not_found)?;
            if t.rules.delete.is_none() {
                return Err(Error::forbidden(format!(
                    "{table} has no delete rule, so only a server key can delete rows"
                )));
            }
        }
        self.shield(tx, table, id).await?;
        let person = if table == USERS {
            crate::http::keep_an_owner(tx, id).await?;
            Some(crate::privacy::Leaving::of(tx, id).await?)
        } else {
            None
        };
        let mut params = Vec::new();
        let mut rule = self.rls(table, Action::Delete, &mut params)?.map(|r| format!(" and {r}")).unwrap_or_default();
        if let Some(f) = filter {
            let env = Self::env(table, Base::Alias("t".into()), true);
            rule += &format!(" and {}", self.compiler(&mut params).parse_condition(f, &env).map_err(Error::bad)?);
        }
        params.push(id.into());
        let mut same = String::new();
        if let Some(seen) = unless_changed {
            params.push(crate::value::norm_time(seen).map_err(|_| changed())?.into());
            let cast = if tx.dialect() == Dialect::Postgres { "::timestamptz" } else { "" };
            same = format!(" and t.\"updated_at\" = ${}{cast}", params.len());
        }
        let at = params.len() - usize::from(unless_changed.is_some());
        let sql = format!("delete from {} as t where t.\"id\" = ${at}{same}{rule} returning \"id\"", ident(table));
        let none = tx.query(&sql, &params).await?.is_empty();
        if none && unless_changed.is_some() {
            let same = same.replace(&format!("${}", params.len()), "$2");
            let sql = format!("select 1 from {} as t where t.\"id\" = $1{same}", ident(table));
            if tx.query(&sql, &params[at - 1..]).await?.is_empty() {
                return Err(changed());
            }
        }
        match none {
            true if self.person.is_some() => Err(Error::forbidden("the delete rule does not allow this")),
            true => Err(Error::not_found()),
            false => match person {
                Some(p) => p.forget(tx, self.schema).await,
                None => Ok(()),
            },
        }
    }

    /// Ids of rows a filter finds, for changing many rows at once.
    pub async fn ids(&self, tx: &mut Tx, table: &str, filter: &str) -> Result<Vec<String>> {
        if filter.trim().is_empty() {
            return Err(Error::bad("a filter is needed to change many rows"));
        }
        let q = ListQuery {
            filter: Some(filter.into()),
            select: Some("id".into()),
            sort: Some("id".into()),
            limit: Some(MAX_LIMIT),
            ..ListQuery::default()
        };
        let page = self.list_in(tx, table, &q).await?;
        if !page["next"].is_null() {
            return Err(Error::bad(format!("the filter finds more than {MAX_LIMIT} rows")));
        }
        Ok(page["data"].as_array().into_iter().flatten().filter_map(|r| r["id"].as_str().map(str::to_string)).collect())
    }

    pub async fn group(&self, table: &str, by: &str, show: &str, q: &ListQuery) -> Result<Json> {
        self.readable(table)?;
        let d = self.db.dialect();
        let env = Self::env(table, Base::Alias("t".into()), true);
        let mut params = Vec::new();
        let (mut names, mut cols, mut kinds) = (Vec::new(), Vec::new(), Vec::new());
        let mut c = self.compiler(&mut params);
        let mut groups = 0;
        for p in split(by) {
            let bad = |e| Error::bad(format!("group: {e}"));
            let (part, src) = match p.split_once('(').filter(|(f, _)| ["hour", "day", "week", "month"].contains(f)) {
                Some((f, rest)) => (Some(f), rest.trim_end_matches(')')),
                None => (None, p),
            };
            let (sql, t) = c.sort_key(&expr::parse(src).map_err(|e| bad(e.to_string()))?, &env).map_err(bad)?;
            let (sql, t) = match part {
                None => (sql, t),
                Some(_) if t != Ty::Time && t != Ty::Date => return Err(bad(format!("{src} is not a time"))),
                Some(part) => (bucket(&sql, part, t, d), Ty::Text),
            };
            cols.push(shown(&sql, t, d));
            names.push(p.to_string());
            kinds.push(t);
            groups += 1;
        }
        for p in split(show) {
            let bad = |e: String| Error::bad(format!("show: {e}"));
            if p == "count" {
                cols.push("count(*)".into());
                kinds.push(Ty::Int);
            } else {
                let (f, src) = p
                    .strip_suffix(')')
                    .and_then(|p| p.split_once('('))
                    .filter(|(f, _)| ["sum", "avg", "min", "max"].contains(f))
                    .ok_or_else(|| bad(format!("{p} is not count, sum, avg, min or max")))?;
                let (sql, t) = c.sort_key(&expr::parse(src).map_err(|e| bad(e.to_string()))?, &env).map_err(bad)?;
                let number = matches!(t, Ty::Int | Ty::Float | Ty::Dec(_));
                if !number && matches!(f, "sum" | "avg") {
                    return Err(bad(format!("{src} is not a number")));
                }
                let (sql, t) = match (f, t) {
                    ("avg", Ty::Dec(k)) if d == Dialect::Sqlite => {
                        (format!("avg({sql}) / {:.1}", 10f64.powi(k as i32)), Ty::Float)
                    }
                    ("avg", _) if d == Dialect::Postgres => (format!("avg({sql})::float8"), Ty::Float),
                    ("avg", _) => (format!("avg({sql})"), Ty::Float),
                    ("sum", Ty::Int) if d == Dialect::Postgres => (format!("sum({sql})::int8"), Ty::Int),
                    _ => (format!("{f}({sql})"), t),
                };
                cols.push(shown(&sql, t, d));
                kinds.push(t);
            }
            names.push(p.to_string());
        }
        if cols.is_empty() || groups > 3 {
            return Err(Error::bad("group: up to 3 fields and at least one thing to show"));
        }
        let wheres = where_of(&self.filters(table, q, &mut params)?);
        let from = self.source(table, &mut params)?;
        let group = (1..=groups).map(|k| k.to_string()).collect::<Vec<_>>().join(", ");
        let tail = if groups > 0 { format!(" group by {group} order by {group}") } else { String::new() };
        let sql = format!("select {} from {from} t{wheres}{tail} limit {MAX_LIMIT}", cols.join(", "));
        let rows = self.begin(table).await?.query(&sql, &params).await?;
        let data: Vec<Row> = rows
            .into_iter()
            .map(|r| {
                r.into_iter()
                    .enumerate()
                    .map(|(k, v)| {
                        let f = match kinds[k] {
                            Ty::Bool => Field::of(Kind::Bool),
                            Ty::Int => Field::of(Kind::Int),
                            Ty::Float => Field::of(Kind::Float),
                            Ty::Dec(s) => Field { scale: Some(s), ..Field::of(Kind::Decimal) },
                            _ => Field::of(Kind::Text),
                        };
                        (names[k].clone(), decode(&f, &[v]))
                    })
                    .collect()
            })
            .collect();
        Ok(json!({ "data": data }))
    }
}

fn bucket(sql: &str, part: &str, t: Ty, d: Dialect) -> String {
    match (d, part) {
        (Dialect::Sqlite, "hour") => format!("strftime('%Y-%m-%dT%H:00:00.000Z', {sql})"),
        (Dialect::Sqlite, "day") => format!("date({sql})"),
        (Dialect::Sqlite, "week") => format!("date({sql}, '-6 days', 'weekday 1')"),
        (Dialect::Sqlite, _) => format!("date({sql}, 'start of month')"),
        (Dialect::Postgres, _) => {
            let at = if t == Ty::Time { format!("({sql} at time zone 'UTC')") } else { format!("({sql})::timestamp") };
            let form = if part == "hour" { "YYYY-MM-DD\"T\"HH24:00:00.000\"Z\"" } else { "YYYY-MM-DD" };
            format!("to_char(date_trunc('{part}', {at}), '{form}')")
        }
    }
}

fn where_of(w: &[String]) -> String {
    if w.is_empty() { String::new() } else { format!(" where {}", w.join(" and ")) }
}

/// Fields to read: what is asked for, and the keys needed to put linked rows in place.
fn with_keys(s: &Select) -> Vec<String> {
    let mut out = s.own.clone();
    out.extend(s.links.keys().cloned());
    if !s.back.is_empty() {
        out.push("id".into());
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|n| seen.insert(n.clone()));
    out
}

fn encode_cursor(mark: &str, keys: &[Val]) -> String {
    let mut list = vec![Json::from(mark)];
    list.extend(keys.iter().map(|v| match v {
        Val::Null => Json::Null,
        Val::Bool(b) => (*b).into(),
        Val::Int(n) => (*n).into(),
        Val::Float(n) => (*n).into(),
        Val::Text(s) => s.as_str().into(),
    }));
    crate::crypto::b64(&serde_json::to_vec(&list).expect("plain values"))
}
