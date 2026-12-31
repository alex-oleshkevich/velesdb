//! Reads the schema of a database somebody else made and writes what velesdb would call it. Nothing is changed there.

use crate::schema::{Auto, Field, Index, Kind, OnDelete, SYSTEM_FIELDS, Schema, Table, USER_FIELDS, USERS, valid_name};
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
}

/// The schema of the database at `from`, and what of it did not come over.
pub async fn read(from: &str) -> Result<(Schema, Vec<String>)> {
    let mut notes = Vec::new();
    let tables = if from.starts_with("postgres://") || from.starts_with("postgresql://") {
        postgres(from, &mut notes).await?
    } else {
        sqlite(from, &mut notes)?
    };
    ensure!(!tables.is_empty(), "this database has no tables");
    Ok((build(tables, &mut notes)?, notes))
}

fn action(word: &str) -> OnDelete {
    match word {
        "c" | "CASCADE" => OnDelete::Cascade,
        "n" | "SET NULL" => OnDelete::Clear,
        _ => OnDelete::Block,
    }
}

fn sqlite(path: &str, notes: &mut Vec<String>) -> Result<Vec<Source>> {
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
        .with_context(|| format!("{path} is not a SQLite database"))?;
    let mut out = Vec::new();
    for (name, kind) in names {
        if kind != "table" {
            if kind != "shadow" {
                notes.push(format!("{name} is a {kind} table or view, not read"));
            }
            continue;
        }
        let mut t = Source { name: name.clone(), ..Source::default() };
        let mut primary = BTreeMap::new();
        let sql = "select name, type, \"notnull\", dflt_value, pk, hidden from pragma_table_xinfo($1) order by cid";
        t.columns = all(&c, sql, &name, |r| {
            let column = Column {
                name: r.get(0)?,
                kind: r.get(1)?,
                required: r.get(2)?,
                default: r.get(3)?,
                made: r.get::<_, i64>(5)? > 1,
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
            let sql = "select name from pragma_index_xinfo($1) where key = 1 order by seqno";
            let columns = all(&c, sql, &index, |r| r.get::<_, Option<String>>(0))?;
            match columns.into_iter().collect::<Option<Vec<_>>>() {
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
    Ok(out)
}

async fn postgres(url: &str, notes: &mut Vec<String>) -> Result<Vec<Source>> {
    // The error of a bad address may repeat its password.
    let cfg: tokio_postgres::Config =
        url.parse().map_err(|_| anyhow::anyhow!("the address of Postgres is not valid"))?;
    let pool = crate::db::pool_of(cfg)?;
    let mut client = pool.get().await.context("cannot connect to Postgres")?;
    let tx = client.build_transaction().read_only(true).start().await?;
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

    // A domain is read as the type under it.
    let sql = "select c.relname::text, a.attname::text,
          format_type(coalesce(e.oid, b.oid), case when t.typtype = 'd' then t.typtypmod else a.atttypmod end),
          e.oid is not null, a.attnotnull or t.typnotnull,
          coalesce(pg_get_expr(d.adbin, d.adrelid), t.typdefault),
          a.attgenerated <> '' or a.attidentity <> '',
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
            choices: r.get(7),
        });
    }

    let sql = "select c.relname::text, i.indisunique, i.indisprimary, i.indpred is not null or i.indexprs is not null,
          array(select a.attname::text from unnest(i.indkey::int2[]) with ordinality k(n, at)
                join pg_attribute a on a.attrelid = c.oid and a.attnum = k.n where k.at <= i.indnkeyatts order by k.at),
          x.relname::text
        from pg_index i
        join pg_class c on c.oid = i.indrelid
        join pg_class x on x.oid = i.indexrelid
        join pg_namespace n on n.oid = c.relnamespace
        where n.nspname = 'public' order by c.relname, x.relname";
    for r in tx.query(sql, &[]).await? {
        let Some(t) = out.get_mut(r.get::<_, &str>(0)) else { continue };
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
        where k.contype = 'f' and n.nspname = 'public' order by c.relname, k.conname";
    for r in tx.query(sql, &[]).await? {
        let Some(t) = out.get_mut(r.get::<_, &str>(0)) else { continue };
        let (table, space): (String, String) = (r.get(1), r.get(2));
        let table = match space.as_str() {
            "public" => table,
            "auth" if table == USERS => table,
            _ => format!("{space}.{table}"),
        };
        t.foreign.push(Foreign { table, on_delete: action(r.get(3)), columns: r.get(4), refs: r.get(5) });
    }
    Ok(out.into_values().collect())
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
            Some(scale) if scale <= 9 => Field { scale: Some(scale), ..Field::of(Kind::Decimal) },
            None if args.len() == 1 => Field::of(Kind::Int),
            _ => {
                note = Some(format!("{whole} is float here, a decimal has at most 9 digits after the point"));
                Field::of(Kind::Float)
            }
        },
        "money" => Field { scale: Some(2), ..Field::of(Kind::Decimal) },
        "bool" | "boolean" => Field::of(Kind::Bool),
        "" | "text" | "varchar" | "char" | "bpchar" | "character" | "character varying" | "nvarchar" | "nchar"
        | "clob" | "citext" | "name" => Field::of(Kind::Text),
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

/// The default of a column as a value or as `auto`. `false` when the field cannot keep it.
fn take_default(f: &mut Field, sql: &str) -> bool {
    let mut s = sql.trim();
    // `'new'::status`, `(0)::numeric`, `((1))`
    loop {
        let cut = if s.starts_with('\'') { s.rfind("'::").map(|k| k + 1) } else { s.rfind("::") };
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
    let text = s.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')).map(|x| x.replace("''", "'"));
    let word = text.clone().unwrap_or_else(|| low.clone());
    let value: Option<Json> = match f.kind {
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
    let fits = value.filter(|v| crate::value::check(f, v).is_ok());
    let kept = fits.is_some();
    f.default = fits;
    kept
}

fn build(tables: Vec<Source>, notes: &mut Vec<String>) -> Result<Schema> {
    let mut schema = Schema::base();
    // Old names of tables to the new ones.
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    for t in &tables {
        // PocketBase, Prisma and velesdb keep their own here.
        if t.name.starts_with('_') {
            notes.push(format!("the table {} is a service table, not read", t.name));
            continue;
        }
        match called(&t.name) {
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
            let Some(n) = called(&c.name) else {
                notes.push(format!("{at} is skipped, its name has no latin letters"));
                continue;
            };
            let low = c.name.to_ascii_lowercase();
            if low.contains("password") || tn == USERS && ["token_key", "tokenkey", "salt"].contains(&low.as_str()) {
                notes.push(format!("{at} is skipped: passwords and their parts are not fields"));
                continue;
            }
            if SYSTEM_FIELDS.contains(&n.as_str()) {
                let kind = field_of(c).map(|(f, _)| f.kind);
                if n == "id" && primary(t) != [c.name.clone()] {
                    notes.push(format!("{at} is skipped: every row here has an `id` of its own"));
                    continue;
                }
                if n == "id" && !matches!(kind, Ok(Kind::Uuid | Kind::Text)) {
                    numbered.push(t.name.clone());
                }
                if n != "id" && !matches!(kind, Ok(Kind::Datetime)) {
                    notes.push(format!("{at} is skipped: {n} is a time the server fills here"));
                    continue;
                }
                fields.insert(&c.name, n);
                continue;
            }
            if tn == USERS && USER_FIELDS.contains(&n.as_str()) {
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
            let filled = match &c.default {
                _ if c.made => false,
                Some(d) => take_default(&mut f, d),
                None => true,
            };
            if !filled {
                notes.push(format!("{at}: the database filled it itself, here the caller does"));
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
            let field = match (&link.columns[..], to, on_key) {
                ([c], Some(to), true) => fields.get(c.as_str()).and_then(|n| table.fields.get_mut(n)).map(|f| (f, to)),
                _ => None,
            };
            let Some((f, to)) = field else {
                notes.push(format!("{at} points at {}, here it is not a link", link.table));
                continue;
            };
            let required = f.required && link.on_delete != OnDelete::Clear;
            *f = Field {
                required,
                unique: f.unique,
                to: Some(to.into()),
                on_delete: link.on_delete,
                ..Field::of(Kind::Link)
            };
        }

        for key in &t.keys {
            let here: Option<Vec<String>> = key.columns.iter().map(|c| fields.get(c.as_str()).cloned()).collect();
            let Some(here) = here.filter(|h| !h.is_empty()) else { continue };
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
        schema.tables.insert(tn.clone(), table);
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
        let Some((t, f)) = at.split_once('.') else { continue };
        if schema.tables.get_mut(t).is_some_and(|t| t.fields.shift_remove(f).is_some()) {
            notes.push(format!("{at} is skipped: {problem}"));
        }
    }
    let left = schema.problems();
    ensure!(
        left.is_empty(),
        "this schema cannot be written: {}",
        left.iter().map(|p| format!("{}: {}", p.at, p.problem)).collect::<Vec<_>>().join(", ")
    );
    Ok(schema)
}
