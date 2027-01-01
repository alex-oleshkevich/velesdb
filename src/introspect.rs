//! Reads the schema of a database somebody else made and writes what velesdb would call it. Nothing is changed there.

use crate::policy::{Policy, Who};
use crate::schema::{
    Action, Auto, Field, Index, Kind, OnDelete, Rules, SYSTEM_FIELDS, Schema, Table, USER_FIELDS, USERS, valid_name,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
struct Column {
    name: String,
    /// As the database writes it: `numeric(10,2)`, `character varying(20)`.
    kind: String,
    /// Labels of an enum, or of the enum of an array.
    choices: Vec<String>,
    array: bool,
    required: bool,
    /// The expression as the database keeps it.
    default: Option<String>,
    /// The database computes or numbers it.
    made: bool,
    /// Nobody may write it there: computed, or numbered `always`.
    sealed: bool,
    /// The field it becomes, when that is not its own name.
    here: Option<&'static str>,
    /// PocketBase shows it to nobody.
    hidden: bool,
    /// The table whose ids a list of PocketBase holds.
    many: Option<String>,
}

struct Key {
    columns: Vec<String>,
    unique: bool,
    primary: bool,
}

struct Foreign {
    columns: Vec<String>,
    /// `auth.users` of Supabase is given as `users`.
    table: String,
    refs: Vec<String>,
    on_delete: OnDelete,
}

#[derive(Default)]
struct Source {
    name: String,
    columns: Vec<Column>,
    keys: Vec<Key>,
    foreign: Vec<Foreign>,
    /// Row level security is on.
    secured: bool,
    policies: Vec<Policy>,
    /// Privileges of `anon` and `authenticated` on the whole table.
    granted: Vec<(Action, &'static str)>,
    /// A trigger runs on these and may refuse or change what is written.
    triggered: Vec<Action>,
    /// A person is shown their whole row there, as PocketBase does.
    own_record: bool,
}

/// What was read of another database.
#[derive(Debug)]
pub struct Made {
    pub schema: Schema,
    /// What did not come over.
    pub notes: Vec<String>,
    /// SQL comments and statements a person has to look at, empty when there is nothing.
    pub review: String,
    /// By the old name of a table: where its rows go.
    pub tables: BTreeMap<String, Mapped>,
    /// New names of the tables whose `id` is the id of a person, `users` among them.
    pub people: BTreeSet<String>,
}

#[derive(Debug)]
pub struct Mapped {
    pub to: String,
    /// Old names of columns to the fields.
    pub fields: BTreeMap<String, String>,
    /// The old primary key.
    pub key: Vec<String>,
    /// Fields that hold a list of ids, with the table the ids are of.
    pub many: BTreeMap<String, String>,
}

pub fn is_postgres(from: &str) -> bool {
    from.starts_with("postgres://") || from.starts_with("postgresql://")
}

/// The schema of the database at `from`.
pub async fn read(from: &str) -> Result<Made> {
    let mut notes = Vec::new();
    let mut review = Vec::new();
    let tables = if is_postgres(from) {
        postgres(from, &mut notes).await?
    } else {
        // The text is not repeated: an address written another way still holds its password.
        ensure!(
            std::path::Path::new(from).is_file(),
            "there is no such file, and an address of Postgres starts with postgres://"
        );
        sqlite(from, &mut notes, &mut review)?
    };
    let made = if tables.is_empty() { None } else { Some(build(tables, &mut notes, &mut review)?) };
    // Names come from the other side and go to the terminal.
    notes.iter_mut().for_each(|n| *n = n.replace(char::is_control, " "));
    let (schema, tables, people) =
        made.with_context(|| [vec!["this database has no tables to read".into()], notes.clone()].concat().join("\n"))?;
    let review = review.iter().map(|r| r.replace(|c: char| c.is_control() && c != '\n', " ") + "\n").collect();
    Ok(Made { schema, notes, review, tables, people })
}

fn action(word: &str) -> OnDelete {
    match word {
        "c" | "CASCADE" => OnDelete::Cascade,
        "n" | "SET NULL" => OnDelete::Clear,
        _ => OnDelete::Block,
    }
}

fn sqlite(path: &str, notes: &mut Vec<String>, review: &mut Vec<String>) -> Result<Vec<Source>> {
    use rusqlite::{Connection, OpenFlags, Row};
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let c = Connection::open_with_flags(path, flags).with_context(|| format!("cannot open {path}"))?;
    fn all<T>(c: &Connection, sql: &str, p: &str, f: impl FnMut(&Row) -> rusqlite::Result<T>) -> Result<Vec<T>> {
        let mut s = c.prepare(sql)?;
        let p: Vec<&str> = if s.parameter_count() == 0 { vec![] } else { vec![p] };
        let rows = s.query_map(rusqlite::params_from_iter(p), f)?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }
    let sql = "select name, type from pragma_table_list where schema = 'main' and name not like 'sqlite\\_%' escape '\\' order by name";
    let names = all(&c, sql, "", |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .with_context(|| format!("cannot read {path} as a SQLite database"))?;
    let mut out = Vec::new();
    for (name, kind) in names {
        if kind != "table" {
            if kind != "shadow" {
                notes.push(format!("{name} is a {kind} table or view, not read"));
            }
            continue;
        }
        let mut t = Source { name: name.clone(), ..Source::default() };
        let sql = "select type, coalesce(sql, '') from sqlite_schema where tbl_name = $1 collate nocase and type in ('table', 'trigger')";
        for (kind, text) in all(&c, sql, &name, |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            if kind == "trigger" {
                notes.push(format!("a trigger of {name} is not kept"));
            } else if has_check(&text) {
                notes.push(format!("the CHECK constraints of {name} are not kept"));
            }
        }
        let mut primary = BTreeMap::new();
        let sql = "select name, type, \"notnull\", dflt_value, pk, hidden from pragma_table_xinfo($1) order by cid";
        t.columns = all(&c, sql, &name, |r| {
            let column = Column {
                name: r.get(0)?,
                kind: r.get(1)?,
                required: r.get(2)?,
                default: r.get(3)?,
                made: r.get::<_, i64>(5)? > 1,
                sealed: r.get::<_, i64>(5)? > 1,
                ..Column::default()
            };
            match r.get::<_, i64>(4)? {
                0 => {}
                at => drop(primary.insert(at, column.name.clone())),
            }
            Ok(column)
        })?;
        if !primary.is_empty() {
            t.keys.push(Key { columns: primary.into_values().collect(), unique: true, primary: true });
        }
        let sql = "select name, \"unique\", origin, partial from pragma_index_list($1) order by name";
        let indexes = all(&c, sql, &name, |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?, r.get::<_, String>(2)?, r.get::<_, bool>(3)?))
        })?;
        for (index, unique, origin, partial) in indexes {
            if origin == "pk" {
                continue;
            }
            let sql = "select name, coll from pragma_index_xinfo($1) where key = 1 order by seqno";
            let columns = all(&c, sql, &index, |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?)))?;
            if unique && columns.iter().any(|(_, coll)| coll != "BINARY") {
                notes.push(format!("the unique key {index} of {name} ignores letter case or spaces, here it does not"));
            }
            match columns.into_iter().map(|(column, _)| column).collect::<Option<Vec<_>>>() {
                Some(columns) if !partial => t.keys.push(Key { columns, unique, primary: false }),
                _ => notes.push(format!("the index {index} of {name} is partial or on an expression, not read")),
            }
        }
        let sql = "select id, \"table\", \"from\", \"to\", on_delete from pragma_foreign_key_list($1) order by id, seq";
        let links = all(&c, sql, &name, |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get(3)?, r.get::<_, String>(4)?))
        })?;
        let mut last = None;
        for (id, table, column, to, on_delete) in links {
            if last != Some(id) {
                if on_delete == "SET DEFAULT" {
                    notes.push(format!("{name}.{column}: a delete sets no default here, it is refused"));
                }
                last = Some(id);
                t.foreign.push(Foreign { columns: vec![], table, refs: vec![], on_delete: action(&on_delete) });
            }
            let f = t.foreign.last_mut().expect("pushed above");
            f.columns.push(column);
            // Without a column it points at the primary key.
            f.refs.extend::<Option<String>>(to);
        }
        out.push(t);
    }
    // SQLite takes a name in any case.
    let known: Vec<(String, Vec<String>)> =
        out.iter().map(|t| (t.name.clone(), t.columns.iter().map(|c| c.name.clone()).collect())).collect();
    let spelled = |names: &[String], n: &mut String| {
        if let Some(x) = names.iter().find(|x| x.eq_ignore_ascii_case(n)) {
            n.clone_from(x);
        }
    };
    for t in &mut out {
        let own: Vec<String> = t.columns.iter().map(|c| c.name.clone()).collect();
        for f in &mut t.foreign {
            f.columns.iter_mut().for_each(|c| spelled(&own, c));
            if let Some((table, columns)) = known.iter().find(|x| x.0.eq_ignore_ascii_case(&f.table)) {
                f.table.clone_from(table);
                f.refs.iter_mut().for_each(|c| spelled(columns, c));
            }
        }
    }
    let sql = "select count(*) from pragma_table_info('_collections') where name = 'fields'";
    if c.query_row(sql, [], |r| r.get::<_, i64>(0))? > 0 {
        pocketbase(&c, &mut out, notes, review)?;
    }
    Ok(out)
}

/// PocketBase keeps in `_collections` what its columns mean and who may do what.
fn pocketbase(
    c: &rusqlite::Connection,
    out: &mut [Source],
    notes: &mut Vec<String>,
    review: &mut Vec<String>,
) -> Result<()> {
    let sql = "select id, name, type, fields, listRule, viewRule, createRule, updateRule, deleteRule
               from _collections order by name";
    let mut s = c.prepare(sql)?;
    let rows = s.query_map([], |r| {
        let rules = (4..9).map(|k| r.get::<_, Option<String>>(k)).collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, rules))
    })?;
    let all: Vec<_> = rows.collect::<rusqlite::Result<_>>()?;
    let names: BTreeMap<&str, &str> = all.iter().map(|x| (x.0.as_str(), x.1.as_str())).collect();
    for (_, name, kind, fields, rules) in &all {
        let Some(t) = out.iter_mut().find(|t| t.name == *name) else { continue };
        t.own_record = true;
        if name.starts_with('_') {
            continue;
        }
        if kind == "auth" && name != USERS {
            notes.push(format!("the people of {name} cannot sign in here, only those of users can"));
        }
        let fields: Vec<Json> = serde_json::from_str(fields).with_context(|| format!("the fields of {name}"))?;
        for f in &fields {
            let of = |k: &str| f[k].as_str().unwrap_or("");
            let has: BTreeSet<String> = t.columns.iter().map(|c| c.name.clone()).collect();
            let Some(column) = t.columns.iter_mut().find(|c| c.name == of("name")) else { continue };
            let many = f["maxSelect"].as_i64().unwrap_or(0) > 1;
            // PocketBase keeps an empty text instead of nothing, so its column defaults say nothing.
            column.default = None;
            column.required = f["required"] == json!(true);
            column.hidden = f["hidden"] == json!(true);
            column.kind = match of("type") {
                "bool" => "boolean",
                "number" if f["onlyInt"] == json!(true) => "integer",
                "number" => "double",
                "date" | "autodate" => "datetime",
                "json" | "geoPoint" => "json",
                "select" | "relation" | "file" if many => "json",
                _ => "text",
            }
            .into();
            match of("type") {
                "select" => {
                    let values = f["values"].as_array().into_iter().flatten();
                    column.choices = values.filter_map(|v| v.as_str().map(String::from)).collect();
                    column.array = many;
                }
                "autodate" => {
                    let here = match of("name") {
                        "created" => "created_at",
                        "updated" => "updated_at",
                        _ => continue,
                    };
                    column.here = (!has.contains(here)).then_some(here);
                }
                "relation" if many => {
                    column.many = names.get(of("collectionId")).map(|to| to.to_string());
                    notes.push(format!("{name}.{} holds the ids of many rows, here it is json", column.name));
                }
                "relation" => {
                    let Some(to) = names.get(of("collectionId")) else { continue };
                    let on_delete = match f["cascadeDelete"] == json!(true) {
                        true => OnDelete::Cascade,
                        false if column.required => OnDelete::Block,
                        false => OnDelete::Clear,
                    };
                    let columns = vec![column.name.clone()];
                    t.foreign.push(Foreign { columns, table: to.to_string(), refs: vec!["id".into()], on_delete });
                }
                "file" => notes.push(format!("{name}.{}: the files themselves are not copied", column.name)),
                _ => {}
            }
        }
        for (what, rule) in ["listRule", "viewRule", "createRule", "updateRule", "deleteRule"].iter().zip(rules) {
            // No rule means only a superuser there.
            if let Some(rule) = rule {
                let rule = if rule.is_empty() { "(empty: everybody)" } else { rule };
                review.push(format!("-- {name}.{what}: {}", rule.replace('\n', " ")));
            }
        }
    }
    if !review.is_empty() {
        let head =
            "-- The rules of PocketBase. Nothing of them is applied: every table is closed until it has rules here.";
        review.insert(0, head.into());
        notes.push("the rules of PocketBase are not translated, they are in the review file".into());
    }
    Ok(())
}

/// Whether the text that made a table has a `check (...)`.
fn has_check(sql: &str) -> bool {
    let low = sql.to_ascii_lowercase();
    low.match_indices("check").any(|(k, _)| {
        !low[..k].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            && low[k + 5..].trim_start().starts_with('(')
    })
}

async fn postgres(url: &str, notes: &mut Vec<String>) -> Result<Vec<Source>> {
    // The error of a bad address may repeat its password.
    let cfg: tokio_postgres::Config =
        url.parse().map_err(|_| anyhow::anyhow!("the address of Postgres is not valid"))?;
    let pool = crate::db::pool_of(cfg)?;
    let mut client = pool.get().await.context("cannot connect to Postgres")?;
    let tx = client.build_transaction().read_only(true).start().await?;
    // Expressions are printed with the schemas that are not on the path, `auth.uid()` among them.
    tx.batch_execute("set local search_path = public").await?;
    let mut out: BTreeMap<String, Source> = BTreeMap::new();

    let sql = "select c.relname::text, c.relkind::text from pg_class c join pg_namespace n on n.oid = c.relnamespace
        where n.nspname = 'public' and c.relkind in ('r', 'p', 'v', 'm', 'f') and not c.relispartition
          and not exists (select 1 from pg_depend d where d.objid = c.oid and d.deptype = 'e') order by 1";
    for r in tx.query(sql, &[]).await? {
        let (name, kind): (String, String) = (r.get(0), r.get(1));
        if kind == "r" || kind == "p" {
            out.insert(name.clone(), Source { name, ..Source::default() });
        } else {
            notes.push(format!("{name} is a view or a foreign table, not read"));
        }
    }

    let sql = "select n.nspname::text, count(*) from pg_class c join pg_namespace n on n.oid = c.relnamespace
        where c.relkind in ('r', 'p', 'v', 'm', 'f') and not c.relispartition
          and n.nspname not in ('public', 'information_schema') and n.nspname not like 'pg\\_%'
          and not exists (select 1 from pg_depend d where d.objid = c.oid and d.deptype = 'e') group by 1 order by 1";
    for r in tx.query(sql, &[]).await? {
        let (space, n): (&str, i64) = (r.get(0), r.get(1));
        notes.push(format!("the schema {space} is not read ({n} tables and views), only public is"));
    }

    // A type may be a domain over a domain, or an array of one.
    let sql = "with recursive under(rel, att, typ) as (
          select attrelid, attname, atttypid from pg_attribute where attnum > 0 and not attisdropped
          union select u.rel, u.att, case when t.typtype = 'd' then t.typbasetype else t.typelem end
          from under u join pg_type t on t.oid = u.typ where t.typtype = 'd' or t.typcategory = 'A')
        select c.relname::text, 'the CHECK constraint ' || k.conname
        from pg_constraint k join pg_class c on c.oid = k.conrelid join pg_namespace n on n.oid = c.relnamespace
        where n.nspname = 'public' and k.contype = 'c'
        union all select c.relname::text, 'the exclusion constraint ' || k.conname
        from pg_constraint k join pg_class c on c.oid = k.conrelid join pg_namespace n on n.oid = c.relnamespace
        where n.nspname = 'public' and k.contype = 'x'
        union all select c.relname::text, 'the trigger ' || g.tgname
        from pg_trigger g join pg_class c on c.oid = g.tgrelid join pg_namespace n on n.oid = c.relnamespace
        where n.nspname = 'public' and not g.tgisinternal
        union all select c.relname::text, 'the CHECK of the type ' || t.typname || ' on ' || u.att
        from under u join pg_class c on c.oid = u.rel join pg_namespace n on n.oid = c.relnamespace
        join pg_type t on t.oid = u.typ join pg_constraint k on k.contypid = t.oid and k.contype = 'c'
        where n.nspname = 'public'
        order by 1, 2";
    for r in tx.query(sql, &[]).await? {
        let (table, what): (&str, &str) = (r.get(0), r.get(1));
        // Views and partitions are not read, so they are not named again.
        if out.contains_key(table) {
            notes.push(format!("{what} of {table} is not kept"));
        }
    }

    // A domain is read as the type under it.
    let sql = "select c.relname::text, a.attname::text,
          format_type(coalesce(e.oid, b.oid), case when t.typtype = 'd' then t.typtypmod else a.atttypmod end),
          e.oid is not null,
          -- A domain over a domain keeps the `not null` of the inner one.
          a.attnotnull or exists (with recursive d(typ) as (select a.atttypid
              union all select p.typbasetype from d join pg_type p on p.oid = d.typ where p.typtype = 'd')
            select 1 from d join pg_type p on p.oid = d.typ where p.typnotnull),
          coalesce(pg_get_expr(d.adbin, d.adrelid), t.typdefault),
          a.attgenerated <> '' or a.attidentity <> '', a.attgenerated <> '' or a.attidentity = 'a',
          array(select l.enumlabel::text from pg_enum l where l.enumtypid = coalesce(e.oid, b.oid) order by l.enumsortorder)
        from pg_attribute a
        join pg_class c on c.oid = a.attrelid
        join pg_namespace n on n.oid = c.relnamespace
        join pg_type t on t.oid = a.atttypid
        join pg_type b on b.oid = case when t.typtype = 'd' then t.typbasetype else t.oid end
        left join pg_type e on e.oid = b.typelem and b.typcategory = 'A'
        left join pg_attrdef d on d.adrelid = a.attrelid and d.adnum = a.attnum
        where n.nspname = 'public' and a.attnum > 0 and not a.attisdropped order by c.relname, a.attnum";
    for r in tx.query(sql, &[]).await? {
        let Some(t) = out.get_mut(r.get::<_, &str>(0)) else { continue };
        t.columns.push(Column {
            name: r.get(1),
            kind: r.get(2),
            array: r.get(3),
            required: r.get(4),
            default: r.get(5),
            made: r.get(6),
            sealed: r.get(7),
            choices: r.get(8),
            here: None,
            hidden: false,
            many: None,
        });
    }

    let sql = "select c.relname::text, i.indisunique, i.indisprimary, i.indpred is not null or i.indexprs is not null,
          array(select a.attname::text from unnest(i.indkey::int2[]) with ordinality k(n, at)
                join pg_attribute a on a.attrelid = c.oid and a.attnum = k.n where k.at <= i.indnkeyatts order by k.at),
          x.relname::text, i.indisexclusion, m.amname::text
        from pg_index i
        join pg_class c on c.oid = i.indrelid
        join pg_class x on x.oid = i.indexrelid
        join pg_am m on m.oid = x.relam
        join pg_namespace n on n.oid = c.relnamespace
        where n.nspname = 'public' order by c.relname, x.relname";
    for r in tx.query(sql, &[]).await? {
        let Some(t) = out.get_mut(r.get::<_, &str>(0)) else { continue };
        // Already named with the constraints.
        if r.get(6) {
            continue;
        }
        // A B-tree refuses a long value that a GIN or a hash index takes.
        let way: &str = r.get(7);
        if way != "btree" {
            notes.push(format!("the {way} index {} of {} is not read", r.get::<_, &str>(5), t.name));
            continue;
        }
        if r.get(3) {
            notes.push(format!(
                "the index {} of {} is partial or on an expression, not read",
                r.get::<_, &str>(5),
                t.name
            ));
            continue;
        }
        t.keys.push(Key { unique: r.get(1), primary: r.get(2), columns: r.get(4) });
    }

    let sql = "select c.relname::text, f.relname::text, m.nspname::text, k.confdeltype::text,
          array(select a.attname::text from unnest(k.conkey) with ordinality u(n, at)
                join pg_attribute a on a.attrelid = c.oid and a.attnum = u.n order by u.at),
          array(select a.attname::text from unnest(k.confkey) with ordinality u(n, at)
                join pg_attribute a on a.attrelid = f.oid and a.attnum = u.n order by u.at)
        from pg_constraint k
        join pg_class c on c.oid = k.conrelid
        join pg_namespace n on n.oid = c.relnamespace
        join pg_class f on f.oid = k.confrelid
        join pg_namespace m on m.oid = f.relnamespace
        where k.contype = 'f' and k.conparentid = 0 and n.nspname = 'public' order by c.relname, k.conname";
    for r in tx.query(sql, &[]).await? {
        let Some(t) = out.get_mut(r.get::<_, &str>(0)) else { continue };
        let (table, space): (String, String) = (r.get(1), r.get(2));
        let table = match space.as_str() {
            "public" => table,
            "auth" if table == USERS => table,
            _ => format!("{space}.{table}"),
        };
        let columns: Vec<String> = r.get(4);
        if r.get::<_, &str>(3) == "d" {
            notes.push(format!("{}.{}: a delete sets no default here, it is refused", t.name, columns.join(",")));
        }
        t.foreign.push(Foreign { table, on_delete: action(r.get(3)), columns, refs: r.get(5) });
    }
    policies(&tx, &mut out, notes).await?;
    Ok(out.into_values().collect())
}

/// Only Supabase says with its policies what people of an app may do. Elsewhere they speak of logins of the database.
async fn policies(
    tx: &tokio_postgres::Transaction<'_>,
    out: &mut BTreeMap<String, Source>,
    notes: &mut Vec<String>,
) -> Result<()> {
    let sql = "select to_regprocedure('auth.uid()') is not null
        and (select count(*) from pg_roles where rolname in ('anon', 'authenticated')) = 2";
    let supabase: bool = tx.query_one(sql, &[]).await?.get(0);
    // A policy reaches a role through membership too. Without Supabase there are no such roles to ask about.
    let reached = |role: &str| match supabase {
        true => format!(
            "exists (select 1 from unnest(roles) r
             where case when r = 'public' then true else pg_has_role('{role}', r, 'usage') end)"
        ),
        false => "false".into(),
    };
    let sql = format!(
        "select tablename::text, policyname::text, permissive = 'PERMISSIVE', roles::text[], cmd::text, qual,
         with_check, {}, {} from pg_policies where schemaname = 'public' order by tablename, policyname",
        reached("anon"),
        reached("authenticated")
    );
    for r in tx.query(&sql, &[]).await? {
        let Some(t) = out.get_mut(r.get::<_, &str>(0)) else { continue };
        if !supabase {
            notes.push(format!("the row level policy {} of {} is not kept", r.get::<_, &str>(1), t.name));
            continue;
        }
        t.policies.push(Policy {
            name: r.get(1),
            permissive: r.get(2),
            roles: r.get(3),
            cmd: r.get(4),
            using: r.get(5),
            check: r.get(6),
            who: Who { anon: r.get(7), authenticated: r.get(8) },
        });
    }
    if !supabase {
        return Ok(());
    }
    let sql = "select c.relname::text, c.relrowsecurity from pg_class c join pg_namespace n on n.oid = c.relnamespace
        where n.nspname = 'public'";
    for r in tx.query(sql, &[]).await? {
        if let Some(t) = out.get_mut(r.get::<_, &str>(0)) {
            t.secured = r.get(1);
        }
    }
    let sql = "select c.relname::text, p.privilege, r.rolname::text
        from pg_class c join pg_namespace n on n.oid = c.relnamespace
        cross join unnest(array['SELECT', 'INSERT', 'UPDATE', 'DELETE']) p(privilege)
        join pg_roles r on r.rolname in ('anon', 'authenticated')
        where n.nspname = 'public' and has_table_privilege(r.oid, c.oid, p.privilege)
          and has_schema_privilege(r.oid, n.oid, 'USAGE')";
    for r in tx.query(sql, &[]).await? {
        let Some(t) = out.get_mut(r.get::<_, &str>(0)) else { continue };
        let action = match r.get::<_, &str>(1) {
            "SELECT" => Action::Read,
            "INSERT" => Action::Create,
            "UPDATE" => Action::Update,
            _ => Action::Delete,
        };
        t.granted.push((action, if r.get::<_, &str>(2) == "anon" { "anon" } else { "authenticated" }));
    }
    // A rewrite rule is a trigger by another name, and a partition runs its own for the table above it.
    let sql = "with x(rel, action) as (
          select coalesce(pg_partition_root(g.tgrelid)::oid, g.tgrelid), e.action from pg_trigger g
          join (values (4, 'INSERT'), (8, 'DELETE'), (16, 'UPDATE')) e(bit, action) on g.tgtype::int & e.bit <> 0
          where not g.tgisinternal and g.tgenabled in ('O', 'A')
          union select w.ev_class, e.action from pg_rewrite w
          join (values ('2', 'UPDATE'), ('3', 'INSERT'), ('4', 'DELETE')) e(kind, action) on w.ev_type::text = e.kind)
        select c.relname::text, x.action from x join pg_class c on c.oid = x.rel
        join pg_namespace n on n.oid = c.relnamespace where n.nspname = 'public'";
    for r in tx.query(sql, &[]).await? {
        let Some(t) = out.get_mut(r.get::<_, &str>(0)) else { continue };
        t.triggered.push(match r.get::<_, &str>(1) {
            "INSERT" => Action::Create,
            "UPDATE" => Action::Update,
            _ => Action::Delete,
        });
    }
    Ok(())
}

/// `createdAt` and `Created At` are `created_at`. `None` when nothing of the name is left.
fn called(name: &str) -> Option<String> {
    let mut out = String::new();
    let mut small = false;
    for c in name.chars() {
        if c.is_ascii_uppercase() && small {
            out.push('_');
        }
        small = c.is_ascii_lowercase() || c.is_ascii_digit();
        out.push(if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' });
    }
    let mut out = out.trim_start_matches(|c: char| !c.is_ascii_lowercase()).to_string();
    out.truncate(crate::schema::MAX_NAME);
    valid_name(&out).then_some(out)
}

/// The field a column becomes, and a remark when something of its type is lost. `Err` when it cannot be a field.
fn field_of(c: &Column) -> Result<(Field, Option<String>), String> {
    let whole = c.kind.to_ascii_lowercase();
    let (base, args) =
        whole.split_once('(').map_or((whole.as_str(), ""), |(b, a)| (b, a.split(')').next().unwrap_or("")));
    let args: Vec<&str> = args.split(',').map(str::trim).filter(|a| !a.is_empty()).collect();
    if !c.choices.is_empty() {
        let kind = if c.array { Kind::Choices } else { Kind::Choice };
        return Ok((Field { choices: c.choices.clone(), ..Field::of(kind) }, None));
    }
    if c.array {
        return Ok((Field::of(Kind::Json), None));
    }
    let mut note = None;
    let f = match base.trim().trim_end_matches(" unsigned") {
        "int" | "integer" | "int2" | "int4" | "int8" | "smallint" | "bigint" | "tinyint" | "mediumint" | "serial"
        | "bigserial" | "smallserial" => Field::of(Kind::Int),
        "real" | "float" | "float4" | "float8" | "double" | "double precision" => Field::of(Kind::Float),
        "numeric" | "decimal" => match args.get(1).and_then(|s| s.parse::<u32>().ok()) {
            Some(scale) if scale <= 9 => {
                note = too_long(&whole, &args, 18);
                Field { scale: Some(scale), ..Field::of(Kind::Decimal) }
            }
            None if args.len() == 1 => {
                note = too_long(&whole, &args, 18);
                Field::of(Kind::Int)
            }
            _ => {
                note = Some(format!("{whole} is float here, a decimal has at most 9 digits after the point"));
                Field::of(Kind::Float)
            }
        },
        "money" => Field { scale: Some(2), ..Field::of(Kind::Decimal) },
        "bool" | "boolean" => Field::of(Kind::Bool),
        "" | "text" | "varchar" | "char" | "bpchar" | "character" | "character varying" | "nvarchar" | "nchar"
        | "clob" | "citext" | "name" => {
            if base == "citext" {
                note = Some("citext is text here, and letter case counts".into());
            }
            Field { max: args.first().and_then(|n| n.parse().ok()), ..Field::of(Kind::Text) }
        }
        "datetime" | "timestamptz" => Field::of(Kind::Datetime),
        b if b.starts_with("timestamp") => Field::of(Kind::Datetime),
        "date" => Field::of(Kind::Date),
        b if b == "timetz" || b == "time" || b.starts_with("time ") => Field::of(Kind::Time),
        "uuid" => Field::of(Kind::Uuid),
        "json" | "jsonb" => Field::of(Kind::Json),
        // pgvector and PostGIS may live in a schema of their own.
        b if b.ends_with("vector") && args.len() == 1 => match args[0].parse() {
            Ok(n) => Field { dimensions: Some(n), ..Field::of(Kind::Vector) },
            Err(_) => return Err(format!("{whole} is not read")),
        },
        b if (b.ends_with("geography") || b.ends_with("geometry")) && args.first() == Some(&"point") => {
            Field::of(Kind::Point)
        }
        "blob" | "bytea" => return Err("velesdb keeps no bytes in a row, upload them as files".into()),
        _ => {
            note = Some(format!("{whole} is text here"));
            Field::of(Kind::Text)
        }
    };
    Ok((f, note))
}

/// What a column of `users` had that the field velesdb gives has not.
fn lost_on_users(c: &Column, at: &str, n: &str, own: &Field) -> Vec<String> {
    let mut out = Vec::new();
    let kind = field_of(c).map(|(f, _)| f.kind);
    let same = match own.kind {
        Kind::Bool => matches!(kind, Ok(Kind::Bool | Kind::Int)),
        _ => matches!(kind, Ok(Kind::Text | Kind::Email)),
    };
    if !same {
        out.push(format!("{at} is {} there, users.{n} keeps the type velesdb gives it", c.kind));
    }
    if let Some(d) = &c.default {
        let mut read = Field { default: None, ..own.clone() };
        if !take_default(&mut read, c.array, d) || read.default.is_some() && read.default != own.default {
            out.push(format!("{at}: the default {d} is not kept"));
        }
    }
    if c.required && !own.required {
        out.push(format!("{at} may be empty here"));
    }
    out
}

fn too_long(whole: &str, args: &[&str], most: u32) -> Option<String> {
    let digits: u32 = args.first()?.parse().ok()?;
    (digits > most).then(|| format!("{whole} has at most {most} digits here"))
}

/// The text of one string literal, not of an expression that starts and ends with one.
fn literal(s: &str) -> Option<String> {
    let inner = s.strip_prefix('\'')?.strip_suffix('\'')?;
    (!inner.replace("''", "").contains('\'')).then(|| inner.replace("''", "'"))
}

/// The default of a column as a value or as `auto`. `false` when the field cannot keep it.
pub fn take_default(f: &mut Field, array: bool, sql: &str) -> bool {
    let mut s = sql.trim();
    // `'new'::status`, `(0)::numeric`, `((1))`
    loop {
        let a_type = |t: &str| t.chars().all(|c| c.is_alphanumeric() || "_ (),.[]\"".contains(c));
        let cut = s.rfind("::").filter(|k| a_type(&s[k + 2..]));
        let next = match cut {
            Some(k) => &s[..k],
            None => s.strip_prefix('(').and_then(|x| x.strip_suffix(')')).unwrap_or(s),
        };
        if next == s {
            break;
        }
        s = next.trim();
    }
    let low = s.to_ascii_lowercase();
    if low == "null" {
        return true;
    }
    let now = ["now()", "current_timestamp", "transaction_timestamp()", "statement_timestamp()", "datetime('now')"];
    if f.kind == Kind::Datetime && now.contains(&low.as_str()) {
        f.auto = Some(Auto::Create);
        return true;
    }
    if f.kind == Kind::Uuid && ["gen_random_uuid()", "uuid_generate_v4()"].contains(&low.as_str()) {
        f.auto = Some(Auto::Create);
        return true;
    }
    let text = literal(s);
    let word = text.clone().unwrap_or_else(|| low.clone());
    let value: Option<Json> = match f.kind {
        // `'{}'` is the empty array of Postgres, not an empty object.
        _ if array => (word == "{}").then(|| json!([])),
        Kind::Int => word.parse::<i64>().ok().map(Into::into),
        Kind::Float => word.parse::<f64>().ok().map(Into::into),
        Kind::Decimal => word.parse::<f64>().ok().map(|_| word.clone().into()),
        Kind::Bool => match word.as_str() {
            "true" | "t" | "1" => Some(true.into()),
            "false" | "f" | "0" => Some(false.into()),
            _ => None,
        },
        Kind::Json => text.and_then(|t| serde_json::from_str(&t).ok()),
        Kind::Choices => (word == "{}").then(|| json!([])),
        _ => text.map(Into::into),
    };
    // TOML has no null and no infinity, however deep.
    let writable = |v: &Json| toml::to_string(&BTreeMap::from([("d", v)])).is_ok();
    let fits = value.filter(|v| crate::value::check(f, v).is_ok() && writable(v));
    let kept = fits.is_some();
    f.default = fits;
    kept
}

/// Columns every table of Postgres has, so no table can have them again.
const PG_COLUMNS: [&str; 6] = ["tableoid", "cmin", "cmax", "xmin", "xmax", "ctid"];

fn build(
    tables: Vec<Source>,
    notes: &mut Vec<String>,
    review: &mut Vec<String>,
) -> Result<(Schema, BTreeMap<String, Mapped>, BTreeSet<String>)> {
    let mut mapped: BTreeMap<String, Mapped> = BTreeMap::new();
    let mut schema = Schema::base();
    // Old names of tables to the new ones.
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    for t in &tables {
        // PocketBase, Prisma and velesdb keep their own here.
        if t.name.starts_with('_') {
            notes.push(format!("the table {} is a service table, not read", t.name));
            continue;
        }
        // SQLite keeps `sqlite_` for itself, and Postgres looks for `pg_` in its catalog first.
        let free = |n: String| {
            if !n.starts_with("sqlite_") && !n.starts_with("pg_") {
                return n;
            }
            let mut n = format!("old_{n}");
            n.truncate(crate::schema::MAX_NAME);
            n
        };
        match called(&t.name).map(free) {
            Some(n) if !names.values().any(|x| *x == n) => {
                if n != t.name {
                    notes.push(format!("the table {} is {n} here", t.name));
                }
                names.insert(t.name.clone(), n);
            }
            _ => notes.push(format!("the table {} is skipped, its name is taken or has no latin letters", t.name)),
        }
    }
    let primary = |t: &Source| t.keys.iter().find(|k| k.primary).map(|k| k.columns.clone()).unwrap_or_default();
    let mut numbered = Vec::new();
    for t in &tables {
        let Some(tn) = names.get(&t.name) else { continue };
        let mut table = if tn == USERS { schema.tables[USERS].clone() } else { Table::default() };
        // Old names of columns to the fields, the system ones included.
        let mut fields: BTreeMap<&str, String> = BTreeMap::new();
        for c in &t.columns {
            let at = format!("{}.{}", t.name, c.name);
            let bare: String = c.name.to_ascii_lowercase().chars().filter(char::is_ascii_alphanumeric).collect();
            if ["password", "passwd", "pwd", "passhash"].iter().any(|w| bare.contains(w))
                || tn == USERS && ["pass", "pw", "pwhash", "hash", "salt", "tokenkey"].contains(&bare.as_str())
            {
                notes.push(format!("{at} is skipped: passwords and their parts are not fields"));
                continue;
            }
            let Some(mut n) = c.here.map(String::from).or_else(|| called(&c.name)) else {
                notes.push(format!("{at} is skipped, its name has no latin letters"));
                continue;
            };
            if PG_COLUMNS.contains(&n.as_str()) {
                n.push('_');
            }
            let system = SYSTEM_FIELDS.contains(&n.as_str());
            if system || tn == USERS && USER_FIELDS.contains(&n.as_str()) {
                let kind = field_of(c).map(|(f, _)| f.kind);
                if n == "id" && primary(t) != [c.name.clone()] {
                    notes.push(format!("{at} is skipped: every row here has an `id` of its own"));
                    continue;
                }
                if n == "id" && !matches!(kind, Ok(Kind::Uuid | Kind::Text)) {
                    numbered.push(t.name.clone());
                }
                if system && n != "id" && !matches!(kind, Ok(Kind::Datetime)) {
                    notes.push(format!("{at} is skipped: {n} is a time the server fills here"));
                    continue;
                }
                if fields.values().any(|x| *x == n) {
                    notes.push(format!("{at} is skipped, the name {n} is taken"));
                    continue;
                }
                if n != c.name {
                    notes.push(format!("{at} is {tn}.{n} here"));
                }
                if !system {
                    notes.extend(lost_on_users(c, &at, &n, &table.fields[&n]));
                }
                if n == "name" {
                    table.fields[&n].hidden = c.hidden;
                }
                fields.insert(&c.name, n);
                continue;
            }
            if table.fields.contains_key(&n) {
                notes.push(format!("{at} is skipped, the name {n} is taken"));
                continue;
            }
            if n != c.name {
                notes.push(format!("{at} is {tn}.{n} here"));
            }
            let (mut f, note) = match field_of(c) {
                Ok(x) => x,
                Err(why) => {
                    notes.push(format!("{at} is skipped: {why}"));
                    continue;
                }
            };
            notes.extend(note.map(|n| format!("{at}: {n}")));
            f.hidden = c.hidden;
            let filled = match &c.default {
                _ if c.made => false,
                Some(d) => take_default(&mut f, c.array, d),
                None => true,
            };
            match &c.default {
                _ if c.sealed => notes.push(format!(
                    "{at}: the database computes it, here nobody writes it: it is empty in new rows and stays as it was"
                )),
                _ if c.made => notes.push(format!("{at}: the database numbers it, here the caller does")),
                Some(d) if !filled => {
                    notes.push(format!("{at}: the default {d} is not read, here the caller fills it"));
                }
                _ => {}
            }
            // A column the database fills must not become one the caller cannot leave out.
            f.required = c.required && (filled || !c.made && c.default.is_none());
            fields.insert(&c.name, n.clone());
            table.fields.insert(n, f);
        }

        for link in &t.foreign {
            let at = format!("{}.{}", t.name, link.columns.join(","));
            let to = names.get(&link.table).map(String::as_str);
            // `auth.users` of Supabase has no table here, `users` stands for it.
            let to = to.or_else(|| (link.table == USERS).then_some(USERS));
            let target = tables.iter().find(|x| x.name == link.table);
            let on_key = link.refs.is_empty() || link.refs == ["id"] || target.is_some_and(|x| link.refs == primary(x));
            // The fields velesdb gives `users` stay as they are.
            let taken =
                |c: &String| tn == USERS && fields.get(c.as_str()).is_some_and(|n| USER_FIELDS.contains(&n.as_str()));
            let field = match (&link.columns[..], to, on_key) {
                ([c], Some(to), true) if !taken(c) => {
                    fields.get(c.as_str()).and_then(|n| table.fields.get_mut(n)).map(|f| (f, to))
                }
                _ => None,
            };
            let Some((f, to)) = field else {
                notes.push(format!("{at} points at {}, here it is not a link", link.table));
                continue;
            };
            let default = t.columns.iter().find(|c| c.name == link.columns[0]).and_then(|c| c.default.as_ref());
            let default = default.filter(|d| !d.to_ascii_lowercase().starts_with("null"));
            if let Some(d) = default {
                notes.push(format!("{at}: the default {d} is not kept, a link has none here"));
            }
            let required = f.required && default.is_none() && link.on_delete != OnDelete::Clear;
            *f = Field {
                required,
                unique: f.unique,
                hidden: f.hidden,
                write: f.write.clone(),
                to: Some(to.into()),
                on_delete: link.on_delete,
                ..Field::of(Kind::Link)
            };
        }

        for key in &t.keys {
            let here: Option<Vec<String>> = key.columns.iter().map(|c| fields.get(c.as_str()).cloned()).collect();
            let Some(here) = here.filter(|h| !h.is_empty()) else {
                let columns = key.columns.join(", ");
                notes.push(format!("the key of {} on {columns} is skipped, not all of its columns came over", t.name));
                continue;
            };
            if here == ["id"] {
                continue;
            }
            let plain = |n: &String| {
                !matches!(
                    table.field(n).map(|f| f.kind),
                    None | Some(Kind::Json | Kind::Choices | Kind::Point | Kind::Files | Kind::Vector)
                )
            };
            if !here.iter().all(plain) {
                notes.push(format!(
                    "the key of {} on {} is skipped, its type cannot have one",
                    t.name,
                    here.join(", ")
                ));
                continue;
            }
            let starts_alike = |n: &String| table.fields.get(n).is_some_and(|f| f.default.is_some());
            if tn == USERS && key.unique && here.iter().all(starts_alike) {
                notes.push(format!(
                    "the unique key of {} on {} is skipped: every new person starts with the same value",
                    t.name,
                    here.join(", ")
                ));
                continue;
            }
            match (&here[..], key.unique) {
                ([n], true) if table.fields.contains_key(n) => table.fields[n].unique = true,
                _ => {
                    let ix = Index { fields: here, unique: key.unique };
                    if !table.indexes.contains(&ix) {
                        table.indexes.push(ix);
                    }
                }
            }
        }
        for (n, f) in &mut table.fields {
            if !f.required {
                continue;
            }
            let why = match &f.default {
                Some(d) if crate::value::check(f, d).is_err() => "its default is empty",
                None if tn == USERS && f.auto.is_none() => "a person is made with an email only",
                _ => continue,
            };
            f.required = false;
            notes.push(format!("{tn}.{n} is not required here: {why}"));
        }
        schema.tables.insert(tn.clone(), table);
        let fields: BTreeMap<String, String> = fields.into_iter().map(|(old, new)| (old.to_string(), new)).collect();
        let many = t.columns.iter().filter_map(|c| {
            let to = names.get(c.many.as_ref()?)?;
            Some((fields.get(&c.name)?.clone(), to.clone()))
        });
        let many = many.collect();
        mapped.insert(t.name.clone(), Mapped { to: tn.clone(), fields, key: primary(t), many });
    }
    if !numbered.is_empty() {
        notes.push(format!(
            "every row here has a uuid `id`: the numbers of the old rows are not kept in {}",
            numbered.join(", ")
        ));
    }
    // What is left that velesdb refuses, as a point next to a column named like its parts.
    let bad: BTreeSet<(String, String)> = schema.problems().iter().map(|p| (p.at.clone(), p.problem.clone())).collect();
    for (at, problem) in bad {
        let mut parts = at.split('.');
        let (Some(t), Some(f)) = (parts.next(), parts.next()) else { continue };
        let Some(table) = schema.tables.get_mut(t) else { continue };
        if table.fields.shift_remove(f).is_some() {
            table.indexes.retain(|ix| !ix.fields.iter().any(|x| x == f));
            notes.push(format!("{t}.{f} is skipped: {problem}"));
        }
    }
    // `profiles.id references auth.users` is how Supabase extends a person, so a link there holds a person too.
    let people: BTreeSet<String> = tables
        .iter()
        .filter(|t| t.foreign.iter().any(|f| f.table == USERS && f.columns.len() == 1 && f.columns == primary(t)))
        .filter_map(|t| names.get(&t.name).cloned())
        .chain([USERS.into()])
        .collect();
    rules_of(&tables, &mut schema, &mapped, notes, review);
    let left = schema.problems();
    ensure!(
        left.is_empty(),
        "this schema cannot be written: {}",
        left.iter().map(|p| format!("{}: {}", p.at, p.problem)).collect::<Vec<_>>().join(", ")
    );
    Ok((schema, mapped, people))
}

/// What a rule may ask of a column: only of values the copy keeps as they are. `None` for the others.
fn kept(c: &Column, kind: Kind, field: &str, users: bool) -> Option<crate::policy::Column> {
    use crate::policy::Holds;
    // The copy takes these from `auth.users`, fills them itself, or does not take them at all.
    let replaced = users && ["email", "verified", "role"].contains(&field);
    let filled = field != "id" && SYSTEM_FIELDS.contains(&field);
    let base = c.kind.split('(').next().unwrap_or("").trim();
    let link = kind == Kind::Link;
    // Here nothing fills a column that has a default not kept, and `users` has a row for an account without one there.
    let empty = !link && !users && !c.required && c.default.is_none();
    // An id that is not a uuid becomes a new one here. A null of JSON is not a null of SQL there, and here it is.
    // What the database computes, people write here.
    let changed = (link || field == "id") && base != "uuid" || ["json", "jsonb"].contains(&base);
    if replaced || filled || c.made || changed {
        return None;
    }
    let digits = c.kind.split(['(', ',', ')']).nth(1).and_then(|n| n.parse::<u32>().ok()).unwrap_or(u32::MAX);
    let holds = match base {
        _ if c.array => Holds::Other,
        _ if !c.choices.is_empty() => Holds::Text,
        "uuid" => Holds::Id,
        "text" | "character varying" => Holds::Text,
        "boolean" => Holds::Bool,
        "smallint" | "integer" | "bigint" | "double precision" => Holds::Number,
        // Longer numbers are compared rounded here, and two that differ may meet.
        "numeric" if matches!(kind, Kind::Int | Kind::Decimal) && digits <= 15 => Holds::Number,
        _ => Holds::Other,
    };
    Some(crate::policy::Column { field: field.into(), kind: base.into(), holds, empty })
}

/// Sign-up writes `users`, and a person reads their own row whatever the rules of the table say. So what came from
/// another database is not set at sign-up, and its person reads it only where they could there.
fn close_what_came_into_users(t: &Source, m: &Mapped, table: &mut Table, notes: &mut Vec<String>) {
    let read = if t.own_record || !t.secured && t.granted.iter().any(|g| g.0 == Action::Read) {
        None
    } else {
        match table.rules.read.as_deref().filter(|_| t.secured) {
            Some("true") => None,
            rule => Some(rule.unwrap_or("false").to_string()),
        }
    };
    let own = ["email", "verified", "role"];
    let mut closed = Vec::new();
    for name in m.fields.values().filter(|n| !SYSTEM_FIELDS.contains(&n.as_str()) && !own.contains(&n.as_str())) {
        let Some(f) = table.fields.get_mut(name) else { continue };
        if !f.made_here() && f.write.is_none() {
            f.write = Some("record.id == auth.id".into());
        }
        if f.read.is_none() {
            f.read.clone_from(&read);
        }
        closed.push(name.as_str());
    }
    if !closed.is_empty() {
        let seen = match read.as_deref() {
            None => "",
            Some("false") => ", and no person reads them",
            Some(_) => ", and they are read as the policies let them be",
        };
        notes.push(format!("nobody sets users.{} at sign-up{seen}: see their rules", closed.join(", users.")));
    }
}

fn rule_of(rules: &mut Rules, a: Action) -> &mut Option<String> {
    match a {
        Action::Read => &mut rules.read,
        Action::Create => &mut rules.create,
        Action::Update => &mut rules.update,
        Action::Delete => &mut rules.delete,
    }
}

/// Writes the policies that can be rules into the schema and keeps the others for a person.
fn rules_of(
    tables: &[Source],
    schema: &mut Schema,
    mapped: &BTreeMap<String, Mapped>,
    notes: &mut Vec<String>,
    review: &mut Vec<String>,
) {
    let mut waiting = 0;
    for t in tables {
        let Some(m) = mapped.get(&t.name) else { continue };
        if !t.secured && (!t.policies.is_empty() || t.granted.iter().any(|g| g.0 == Action::Read)) {
            notes.push(format!("row level security of {} is off there, here the table is closed", t.name));
        }
        let column = |name: &str| {
            let c = t.columns.iter().find(|c| c.name == name)?;
            let field = m.fields.get(name)?;
            kept(c, schema.tables[&m.to].field(field)?.kind, field, m.to == USERS)
        };
        let granted = |a: Action| {
            let has = |r: &str| t.granted.contains(&(a, if r == "anon" { "anon" } else { "authenticated" }));
            Who { anon: has("anon"), authenticated: has("authenticated") }
        };
        let (mut rules, left) = match t.secured {
            true => crate::policy::rules(&t.policies, granted, &column),
            // Policies do nothing while row level security is off.
            false => {
                let off = (0..t.policies.len()).map(|k| (k, "row level security is off".into()));
                (Rules::default(), off.collect())
            }
        };
        // A trigger is not kept, and what it refused or filled would pass here as written.
        for a in &t.triggered {
            if let Some(rule) = rule_of(&mut rules, *a).take() {
                let why = "a trigger there has a say in it and is not kept, without it the rule would be";
                review.push(format!("-- {}.{}: {why}: {rule}", m.to, a.name()));
                waiting += 1;
            }
        }
        // Without row level security the table keeps what velesdb gives it: nothing, or one's own record for `users`.
        let table = schema.tables.get_mut(&m.to).expect("built above");
        // What the copy brings from `auth.users` was never for the readers of `public.users`, whoever writes their
        // rule. Supabase grants its roles the tables of `public`, which tells it from other sources.
        if m.to == USERS && (t.secured || !t.granted.is_empty()) {
            for name in ["email", "verified"] {
                table.fields[name].read = Some("record.id == auth.id".into());
            }
        }
        if t.secured {
            table.rules = rules;
        }
        // A rule this schema cannot hold is taken back.
        for problem in crate::sql::rule_problems(schema) {
            let Some(rest) = problem.at.strip_prefix(&format!("{}.", m.to)) else { continue };
            let rules = &mut schema.tables.get_mut(&m.to).expect("built above").rules;
            let gone: &[Action] = match rest {
                "rules.read" => &[Action::Read],
                "rules.create" => &[Action::Create],
                "rules.update" => &[Action::Update],
                "rules.delete" => &[Action::Delete],
                _ => &[Action::Create, Action::Update],
            };
            for a in gone {
                if let Some(rule) = rule_of(rules, *a).take() {
                    review.push(format!("-- {}.{}: {} is not a rule here: {rule}", m.to, a.name(), problem.problem));
                    waiting += 1;
                }
            }
        }
        let table = schema.tables.get_mut(&m.to).expect("built above");
        for name in t.columns.iter().filter(|c| c.sealed).filter_map(|c| m.fields.get(&c.name)) {
            if let Some(f) = table.fields.get_mut(name).filter(|f| !f.made_here()) {
                f.write = Some("false".into());
            }
        }
        if m.to == USERS {
            close_what_came_into_users(t, m, table, notes);
        }
        for (k, why) in left {
            let p = &t.policies[k];
            review.push(format!("\n-- {}: {why}\n{}", t.name, p.sql(&t.name)));
            waiting += 1;
        }
    }
    if waiting > 0 && tables.iter().any(|t| !t.policies.is_empty()) {
        notes.push(format!("{waiting} policies wait for a person in the review file, what they opened is closed here"));
    }
}
