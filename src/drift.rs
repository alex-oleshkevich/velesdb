//! What was changed in the database outside migrations. The server remembers the tables, columns, indexes and keys as
//! its last migration left them, so SQL of a migration is never taken for a change by hand.

use crate::db::{Db, Tx, Who};
use crate::ddl;
use crate::migrate::{self, DropField, Migration, Name, SetField, SetIndexes};
use crate::schema::{Field, Index, Kind, SYSTEM_FIELDS, Schema};
use crate::sql::{Dialect, columns, ident};
use crate::value::Val;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const KEY: &str = "shape";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Item {
    pub table: String,
    /// `table`, `column`, `index` or `key`.
    pub kind: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Def {
    Table,
    Column {
        kind: String,
        required: bool,
        default: Option<String>,
    },
    /// `plain` is a whole B-tree over columns, the only index a migration says.
    Index {
        unique: bool,
        plain: bool,
        columns: Vec<String>,
        sql: String,
    },
    Key(String),
}

pub type Shape = BTreeMap<Item, Def>;

#[derive(Debug, Clone, Serialize)]
pub struct Change {
    #[serde(flatten)]
    pub item: Item,
    /// `added`, `removed` or `changed`.
    pub change: &'static str,
    #[serde(skip)]
    pub was: Option<Def>,
    #[serde(skip)]
    pub now: Option<Def>,
}

impl Change {
    pub fn text(&self) -> String {
        let Item { table, kind, name } = &self.item;
        match kind.as_str() {
            "table" => format!("table {table} {}", self.change),
            "column" => format!("column {table}.{name} {}", self.change),
            _ => format!("{kind} {name} of {table} {}", self.change),
        }
    }
}

/// The tables of the project as the database has them now. Ours start with `_`, and views live elsewhere.
pub async fn read(tx: &mut Tx, d: Dialect) -> Result<Shape> {
    let mut out = Shape::new();
    let item = |table: String, kind: &str, name: String| Item { table, kind: kind.into(), name };
    let (columns, indexes, keys) = match d {
        Dialect::Sqlite => (
            "select t.name, p.name, lower(p.type), p.\"notnull\", p.dflt_value
             from pragma_table_list t, pragma_table_xinfo(t.name) p
             where t.schema = 'main' and t.type = 'table' and t.name not like '\\_%' escape '\\'
               and t.name not like 'sqlite\\_%' escape '\\'",
            "select m.tbl_name, m.name, l.\"unique\", c.name, m.sql, not l.partial
             from sqlite_master m, pragma_index_list(m.tbl_name) l, pragma_index_info(m.name) c
             where m.type = 'index' and m.sql is not null and l.name = m.name
               and m.tbl_name not like '\\_%' escape '\\' order by m.name, c.seqno",
            "select t.name, k.\"from\", k.\"table\" || ' on delete ' || k.on_delete
             from pragma_table_list t, pragma_foreign_key_list(t.name) k
             where t.schema = 'main' and t.type = 'table' and t.name not like '\\_%' escape '\\'",
        ),
        Dialect::Postgres => (
            "select c.relname::text, a.attname::text,
               format_type(a.atttypid, a.atttypmod) || coalesce((select ' collate \"' || o.collname || '\"'
                 from pg_collation o where o.oid = a.attcollation and a.attcollation <> y.typcollation), ''),
               a.attnotnull::int::int8, pg_get_expr(e.adbin, e.adrelid)
             from pg_attribute a join pg_class c on c.oid = a.attrelid join pg_type y on y.oid = a.atttypid
             left join pg_attrdef e on e.adrelid = a.attrelid and e.adnum = a.attnum
             where c.relnamespace = 'public'::regnamespace and c.relkind in ('r', 'p') and a.attnum > 0
               and not a.attisdropped and c.relname not like '\\_%'
               and not exists (select 1 from pg_depend g where g.objid = c.oid and g.deptype = 'e') and not c.relispartition",
            "select c.relname::text, x.relname::text, i.indisunique::int::int8, a.attname::text, pg_get_indexdef(x.oid),
               (i.indpred is null and i.indexprs is null and h.amname = 'btree')::int::int8
             from pg_index i join pg_class c on c.oid = i.indrelid join pg_class x on x.oid = i.indexrelid
             join pg_am h on h.oid = x.relam
             left join lateral unnest(i.indkey::int2[]) with ordinality k(n, at) on true
             left join pg_attribute a on a.attrelid = c.oid and a.attnum = k.n
             where c.relnamespace = 'public'::regnamespace and c.relname not like '\\_%'
               and not exists (select 1 from pg_constraint o where o.conindid = x.oid and o.contype in ('p', 'u', 'x'))
             order by x.relname, k.at",
            "select c.relname::text, k.conname::text, pg_get_constraintdef(k.oid)
             from pg_constraint k join pg_class c on c.oid = k.conrelid
             where c.relnamespace = 'public'::regnamespace and c.relname not like '\\_%'
               and k.contype in ('p', 'u', 'f', 'c', 'x')",
        ),
    };
    let text = |v: &Val| (*v != Val::Null).then(|| v.text());
    for r in tx.query(columns, &[]).await? {
        let table = r[0].text();
        out.insert(item(table.clone(), "table", String::new()), Def::Table);
        let def = Def::Column { kind: r[2].text(), required: r[3].truthy(), default: text(&r[4]) };
        out.insert(item(table, "column", r[1].text()), def);
    }
    for r in tx.query(indexes, &[]).await? {
        let at = item(r[0].text(), "index", r[1].text());
        let empty = Def::Index { unique: r[2].truthy(), plain: r[5].truthy(), columns: vec![], sql: r[4].text() };
        if let Def::Index { plain, columns, .. } = out.entry(at).or_insert(empty) {
            match text(&r[3]) {
                Some(c) => columns.push(c),
                // An expression in place of a column.
                None => *plain = false,
            }
        }
    }
    for r in tx.query(keys, &[]).await? {
        out.insert(item(r[0].text(), "key", r[1].text()), Def::Key(r[2].text()));
    }
    Ok(out)
}

/// What differs. A table that came or went is one change, not one for each of its parts.
pub fn compare(was: &Shape, now: &Shape) -> Vec<Change> {
    let all: BTreeSet<&Item> = was.keys().chain(now.keys()).collect();
    let whole: BTreeSet<&str> = all
        .iter()
        .filter(|i| i.kind == "table" && was.contains_key(i) != now.contains_key(i))
        .map(|i| i.table.as_str())
        .collect();
    all.into_iter()
        .filter(|i| i.kind == "table" || !whole.contains(i.table.as_str()))
        .filter_map(|i| {
            let (a, b) = (was.get(i), now.get(i));
            let change = match (a, b) {
                (None, _) => "added",
                (_, None) => "removed",
                _ if a != b => "changed",
                _ => return None,
            };
            Some(Change { item: i.clone(), change, was: a.cloned(), now: b.cloned() })
        })
        .collect()
}

async fn stored(tx: &mut Tx) -> Result<Option<Shape>> {
    let rows = tx.query("select value from _state where key = $1", &[KEY.into()]).await?;
    let Some(r) = rows.first() else { return Ok(None) };
    let list: Vec<(Item, Def)> = serde_json::from_str(&r[0].text()).context("the stored shape is broken")?;
    Ok(Some(list.into_iter().collect()))
}

async fn save(tx: &mut Tx, s: &Shape) -> Result<()> {
    let list: Vec<(&Item, &Def)> = s.iter().collect();
    let sql = "insert into _state (key, value) values ($1, $2) on conflict (key) do update set value = excluded.value";
    tx.query(sql, &[KEY.into(), serde_json::to_string(&list)?.into()]).await?;
    Ok(())
}

/// Remembers what we ourselves changed since `before`, and nothing else: what somebody changed by hand stays a change.
/// Without a memory yet, the database is taken as it is.
pub async fn keep(tx: &mut Tx, d: Dialect, before: &Shape) -> Result<()> {
    let after = read(tx, d).await?;
    let Some(mut known) = stored(tx).await? else { return save(tx, &after).await };
    for i in before.keys().chain(after.keys()) {
        match after.get(i) {
            _ if before.get(i) == after.get(i) => {}
            Some(def) => drop(known.insert(i.clone(), def.clone())),
            None => drop(known.remove(i)),
        }
    }
    save(tx, &known).await
}

/// What was changed by hand, and a mark of it, so that nobody records or reverts what they have not seen.
pub async fn find(db: &Db) -> Result<(Vec<Change>, String)> {
    // The writer, so that a migration cannot run between the two looks.
    let mut tx = db.write(Who::Admin).await?;
    let changes = match stored(&mut tx).await? {
        Some(known) => compare(&known, &read(&mut tx, db.dialect()).await?),
        None => vec![],
    };
    let mark = crate::crypto::sha(format!("{:?}", changes));
    Ok((changes, mark))
}

fn plain(kind: &str) -> String {
    let kind = kind.to_ascii_lowercase().replace(" collate \"c\"", "").replace(", ", ",");
    match kind.as_str() {
        "float8" => "double precision".into(),
        "timestamptz(3)" => "timestamp(3) with time zone".into(),
        "int" => "integer".into(),
        _ => kind,
    }
}

/// The field velesdb itself would make this column for, keeping `was` when the type still fits it.
/// `same` says that nobody touched the default, so the one of the schema stays.
fn field_for(
    d: Dialect,
    was: Option<&Field>,
    kind: &str,
    required: bool,
    default: Option<&str>,
    same: bool,
) -> Result<Field> {
    let fits = |f: &Field| plain(&ddl::column_type(f, d)) == plain(kind);
    let scale = kind.strip_prefix("numeric(18,").and_then(|s| s.trim_end_matches(')').parse().ok());
    let made = [Kind::Text, Kind::Int, Kind::Float, Kind::Bool, Kind::Datetime, Kind::Date, Kind::Json]
        .map(Field::of)
        .into_iter()
        .chain(scale.map(|s| Field { scale: Some(s), ..Field::of(Kind::Decimal) }));
    let mut f = match was.filter(|f| fits(f)) {
        Some(f) => f.clone(),
        None => made.into_iter().find(fits).with_context(|| format!("{kind} is not a type velesdb makes"))?,
    };
    f.required = false;
    if !same {
        f.default = None;
        // SQLite keeps a decimal as a whole number, so its default cannot be read back.
        ensure!(
            d != Dialect::Sqlite || f.kind != Kind::Decimal || default.is_none(),
            "set the default of a decimal in the schema"
        );
    }
    if let Some(sql) = default.filter(|_| !same) {
        ensure!(crate::introspect::take_default(&mut f, false, sql), "velesdb cannot keep the default {sql}");
    }
    f.required = required;
    Ok(f)
}

/// The migration that says what was done by hand. `Err` names what a migration cannot say.
pub fn migration(s: &Schema, d: Dialect, changes: &[Change]) -> Result<Migration> {
    let mut m = Migration { note: "Changed by hand, recorded".into(), ..Migration::default() };
    let mut indexes: BTreeMap<&str, Vec<Index>> = BTreeMap::new();
    let mut cannot = Vec::new();
    // SQLite names the key of a link after its column, Postgres writes the column in the definition.
    let gone = |table: &str, name: &str, def: &str| {
        changes.iter().any(|x| {
            let column = &x.item.name;
            x.item.kind == "column"
                && x.item.table == table
                && x.now.is_none()
                && (column == name || def.replace('"', "").contains(&format!("({column})")))
        })
    };
    for c in changes {
        let Item { table, kind, name } = &c.item;
        let Some(t) = s.tables.get(table) else {
            cannot.push(format!("{}: velesdb did not make this table", c.text()));
            continue;
        };
        let field = t.fields.get(name);
        match (kind.as_str(), &c.was, &c.now) {
            ("table", _, None) => m.drop_table.push(Name { name: table.clone() }),
            ("column", _, now) => {
                let part = field.is_none() && t.fields.iter().any(|(n, f)| columns(n, f).contains(name));
                if SYSTEM_FIELDS.contains(&name.as_str()) || part {
                    cannot.push(format!("{}: velesdb keeps this column for itself", c.text()));
                    continue;
                }
                let Some(Def::Column { kind, required, default }) = now else {
                    m.drop_field.push(DropField { table: table.clone(), name: name.clone() });
                    continue;
                };
                if field.is_none() && !crate::schema::valid_name(name) {
                    cannot.push(format!("{}: names are up to 28 lowercase letters, digits and _", c.text()));
                    continue;
                }
                let same = matches!(&c.was, Some(Def::Column { default: was, .. }) if was == default);
                match field_for(d, field, kind, *required, default.as_deref(), same) {
                    Ok(f) => {
                        let set = SetField { table: table.clone(), name: name.clone(), replace: false, field: f };
                        if field.is_some() { m.change_field.push(set) } else { m.add_field.push(set) }
                    }
                    Err(e) => cannot.push(format!("{}: {e}", c.text())),
                }
            }
            ("index", was, now) => {
                let list = indexes.entry(table).or_insert_with(|| t.indexes.clone());
                if let Some(Def::Index { unique, columns, .. }) = was {
                    let ix = Index { fields: columns.clone(), unique: *unique };
                    let alone = *unique && columns.len() == 1 && t.fields.get(&columns[0]).is_some_and(|f| f.unique);
                    if alone {
                        let f = Field { unique: false, ..t.fields[&columns[0]].clone() };
                        let set = SetField { table: table.clone(), name: columns[0].clone(), replace: false, field: f };
                        m.change_field.push(set);
                    }
                    list.retain(|x| *x != ix);
                }
                if let Some(Def::Index { unique, plain, columns, .. }) = now {
                    if *plain {
                        list.push(Index { fields: columns.clone(), unique: *unique });
                    } else {
                        cannot.push(format!("{}: it is partial, on an expression or not a B-tree", c.text()));
                    }
                }
            }
            // The key of a link goes away with its column.
            ("key", Some(Def::Key(def)), None) if gone(table, name, def) => {}
            _ => cannot.push(format!("{}: a migration cannot say this", c.text())),
        }
    }
    for (table, list) in indexes {
        if list != s.tables[table].indexes {
            m.indexes.push(SetIndexes { table: table.into(), indexes: list });
        }
    }
    ensure!(cannot.is_empty(), "{}", cannot.join("\n"));
    Ok(m)
}

/// Writes the change by hand into the history. The database already has it, so only the names of new indexes are made
/// ours, or the next migration would not find them.
pub async fn record(db: &Db, old: &Schema, name: &str, m: &Migration, changes: &[Change]) -> Result<migrate::Outcome> {
    let new = m.apply_to(old)?;
    let mut sql: Vec<String> = changes
        .iter()
        .filter(|c| c.item.kind == "index" && c.now.is_some())
        .map(|c| format!("drop index {};\n", ident(&c.item.name)))
        .collect();
    for (t, table) in &new.tables {
        sql.extend(ddl::indexes(t, table).iter().map(|(_, make)| make.replacen("index ", "index if not exists ", 1)));
    }
    migrate::record(db, old, name, m, sql).await
}

/// Takes the database as it is now for what the history says.
pub async fn accept(tx: &mut Tx, d: Dialect) -> Result<()> {
    let now = read(tx, d).await?;
    save(tx, &now).await
}

/// Makes the database what the last migration left. What was added by hand is dropped with its values, what was
/// removed comes back empty.
pub async fn revert(db: &Db, s: &Schema) -> Result<()> {
    let d = db.dialect();
    let mut tx = db.write(Who::Admin).await?;
    let known = stored(&mut tx).await?.context("nothing is known about this database yet")?;
    let changes = compare(&known, &read(&mut tx, d).await?);
    ensure!(!changes.is_empty(), "nothing was changed by hand");
    migrate::unguard(&mut tx, db).await?;
    match d {
        Dialect::Sqlite => revert_sqlite(&mut tx, s, &known, &changes).await?,
        Dialect::Postgres => revert_postgres(&mut tx, s, &known, &changes).await?,
    }
    migrate::guard(&mut tx, db, s).await?;
    let left = compare(&known, &read(&mut tx, d).await?);
    if !left.is_empty() {
        bail!("this cannot be reverted: {}", left.iter().map(Change::text).collect::<Vec<_>>().join(", "));
    }
    Ok(tx.commit().await?)
}

/// SQLite changes a table by copying it, from the schema, with the indexes as they were.
async fn revert_sqlite(tx: &mut Tx, s: &Schema, known: &Shape, changes: &[Change]) -> Result<()> {
    let d = Dialect::Sqlite;
    let now = read(tx, d).await?;
    let mut rebuild = BTreeSet::new();
    for c in changes {
        match (c.item.kind.as_str(), &c.was, &c.now) {
            ("table", None, _) => tx.batch(&format!("drop table {}", ident(&c.item.table))).await?,
            ("table", Some(_), _) | ("column" | "key", ..) => drop(rebuild.insert(c.item.table.clone())),
            (_, _, Some(_)) => tx.batch(&format!("drop index {}", ident(&c.item.name))).await?,
            _ => {}
        }
    }
    for table in &rebuild {
        let t = s.tables.get(table).with_context(|| format!("{table} was made by SQL, make it again by hand"))?;
        let here = |c: &str| now.contains_key(&Item { table: table.clone(), kind: "column".into(), name: c.into() });
        let cols: Vec<String> = t
            .all_fields()
            .filter(|(_, f)| f.computed.is_none())
            .flat_map(|(n, f)| columns(&n, &f))
            .filter(|c| here(c))
            .map(|c| ident(&c))
            .collect();
        let copy = format!("_new_{table}");
        let head = format!("create table {} (", ident(table));
        let make = ddl::create_table(s, table, t, d).replacen(&head, &format!("create table {} (", ident(&copy)), 1);
        tx.batch(&make).await?;
        if !cols.is_empty() {
            let list = cols.join(", ");
            tx.batch(&format!("insert into {} ({list}) select {list} from {}", ident(&copy), ident(table))).await?;
            tx.batch(&format!("drop table {}", ident(table))).await?;
        }
        tx.batch(&format!("alter table {} rename to {}", ident(&copy), ident(table))).await?;
    }
    let after = read(tx, d).await?;
    for (i, def) in known {
        if let Def::Index { sql, .. } = def
            && after.get(i) != Some(def)
        {
            tx.batch(sql).await?;
        }
    }
    for (table, make, unmake) in ddl::finds(s, d) {
        if rebuild.contains(&table) {
            tx.batch(&unmake).await?;
            tx.batch(&make).await?;
        }
    }
    Ok(())
}

async fn revert_postgres(tx: &mut Tx, s: &Schema, known: &Shape, changes: &[Change]) -> Result<()> {
    let d = Dialect::Postgres;
    let table = |c: &Change| ident(&c.item.table);
    let drops = |c: &&Change| c.now.is_some() && matches!(c.item.kind.as_str(), "index" | "key");
    for c in changes.iter().filter(drops) {
        let name = ident(&c.item.name);
        let sql = match c.item.kind.as_str() {
            "index" => format!("drop index {name}"),
            _ => format!("alter table {} drop constraint if exists {name}", table(c)),
        };
        tx.batch(&sql).await?;
    }
    for c in changes {
        let name = ident(&c.item.name);
        match (c.item.kind.as_str(), &c.was, &c.now) {
            ("table", None, _) => tx.batch(&format!("drop table {}", table(c))).await?,
            ("table", Some(_), _) => {
                let t = s.tables.get(&c.item.table);
                let t = t.with_context(|| format!("{} was made by SQL, make it again by hand", c.item.table))?;
                tx.batch(&ddl::create_table(s, &c.item.table, t, d)).await?;
                for (i, def) in known.iter().filter(|(i, _)| i.table == c.item.table) {
                    match def {
                        Def::Index { sql, .. } => tx.batch(sql).await?,
                        Def::Key(k) if !k.starts_with("PRIMARY KEY") => {
                            let add = format!("alter table {} add constraint {} {k}", table(c), ident(&i.name));
                            tx.batch(&add).await?;
                        }
                        _ => {}
                    }
                }
            }
            ("column", None, _) => tx.batch(&format!("alter table {} drop column {name}", table(c))).await?,
            ("column", Some(Def::Column { kind, required, default }), now) => {
                let head = format!("alter table {} alter column {name}", table(c));
                // A column of the schema comes back as velesdb makes it, computed ones included.
                let ours = s
                    .tables
                    .get(&c.item.table)
                    .and_then(|t| t.all_fields().find(|(n, f)| columns(n, f).contains(&c.item.name)));
                if now.is_none() && ours.as_ref().is_some_and(|(_, f)| f.computed.is_some()) {
                    let (n, f) = ours.expect("checked above");
                    for sql in ddl::add_field(s, &c.item.table, &n, &f, d) {
                        tx.batch(&sql).await?;
                    }
                    continue;
                }
                if now.is_none() {
                    tx.batch(&format!("alter table {} add column {name} {kind}", table(c))).await?;
                } else {
                    tx.batch(&format!("{head} drop default")).await?;
                    tx.batch(&format!("{head} type {kind} using {name}::{kind}")).await?;
                }
                if let Some(v) = default {
                    tx.batch(&format!("{head} set default {v}")).await?;
                }
                let word = if *required { "set" } else { "drop" };
                tx.batch(&format!("{head} {word} not null")).await?;
            }
            _ => {}
        }
    }
    let now = read(tx, d).await?;
    for (i, def) in known {
        if now.get(i) == Some(def) {
            continue;
        }
        match def {
            Def::Index { sql, .. } => tx.batch(sql).await?,
            Def::Key(k) => {
                let add = format!("alter table {} add constraint {} {k}", ident(&i.table), ident(&i.name));
                tx.batch(&add).await?;
            }
            _ => {}
        }
    }
    Ok(())
}
