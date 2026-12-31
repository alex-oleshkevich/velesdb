use crate::expr;
use crate::schema::{Action, Field, Kind, OnDelete, Schema, Table, USERS};
use crate::sql::{AuthSrc, Base, Compiler, Dialect, Env, Params, columns, ident, quote, ty};
use crate::value::{Val, encode};

type Res<T> = anyhow::Result<T>;

pub fn column_type(f: &Field, d: Dialect) -> String {
    match (d, f.kind) {
        (Dialect::Sqlite, Kind::Int | Kind::Decimal | Kind::Bool) => "integer".into(),
        (Dialect::Sqlite, Kind::Float | Kind::Point) => "real".into(),
        (Dialect::Sqlite, _) => "text".into(),
        (Dialect::Postgres, Kind::Int) => "bigint".into(),
        (Dialect::Postgres, Kind::Float | Kind::Point) => "float8".into(),
        (Dialect::Postgres, Kind::Decimal) => format!("numeric(18, {})", f.scale()),
        (Dialect::Postgres, Kind::Bool) => "boolean".into(),
        (Dialect::Postgres, Kind::Datetime) => "timestamptz(3)".into(),
        (Dialect::Postgres, Kind::Date) => "date".into(),
        (Dialect::Postgres, Kind::Json | Kind::Choices | Kind::Files) => "jsonb".into(),
        (Dialect::Postgres, Kind::Vector) => format!("extensions.vector({})", f.dimensions.unwrap_or_default()),
        (Dialect::Postgres, _) => "text collate \"C\"".into(),
    }
}

/// A literal for `default`, checked together with the schema.
pub fn literal(schema: &Schema, f: &Field, d: Dialect) -> Option<String> {
    let v = encode(f, f.default.as_ref()?).ok()?;
    if v.len() != 1 || v[0] == Val::Null {
        return None;
    }
    let mut c = Compiler {
        schema,
        dialect: d,
        auth: AuthSrc::Session,
        params: Params::Inline,
        bypass: true,
        veil: false,
        can: None,
    };
    Some(c.bind(v.into_iter().next()?, ty(f)))
}

fn reference(f: &Field) -> Option<String> {
    let to = f.to.as_ref().filter(|_| f.kind == Kind::Link)?;
    let act = match f.on_delete {
        OnDelete::Block => "restrict",
        OnDelete::Clear => "set null",
        OnDelete::Cascade => "cascade",
    };
    Some(format!(" references {} (\"id\") on delete {act}", ident(to)))
}

/// Links of a Postgres table as name and text: they are added after all tables exist.
pub fn foreign_keys(s: &Schema) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for (tn, t) in &s.tables {
        for (n, f) in &t.fields {
            if let Some(r) = reference(f) {
                let name = short(&format!("{tn}_{n}_fk"));
                let sql = format!(
                    "alter table {} add constraint {} foreign key ({}){r};\n",
                    ident(tn),
                    ident(&name),
                    ident(n)
                );
                out.push((tn.clone(), name, sql));
            }
        }
    }
    out
}

fn column_defs(schema: &Schema, table: &str, name: &str, f: &Field, d: Dialect) -> Vec<String> {
    if f.computed.is_some() {
        let sql = crate::sql::kept(schema, table, name, f, d).expect("the schema was checked");
        return vec![format!("{} {} generated always as ({sql}) stored", ident(name), column_type(f, d))];
    }
    let mut out = Vec::new();
    for c in columns(name, f) {
        let mut s = format!("{} {}", ident(&c), column_type(f, d));
        if name == "id" {
            s += " primary key";
        }
        if f.required {
            s += " not null";
        }
        if let Some(v) = literal(schema, f, d) {
            s += &format!(" default ({v})");
        }
        if d == Dialect::Sqlite
            && let Some(r) = reference(f)
        {
            s += &r;
        }
        out.push(s);
    }
    out
}

pub fn create_table(s: &Schema, name: &str, t: &Table, d: Dialect) -> String {
    let cols: Vec<String> = t.all_fields().flat_map(|(n, f)| column_defs(s, name, &n, &f, d)).collect();
    let strict = if d == Dialect::Sqlite { " strict" } else { "" };
    format!("create table {} (\n  {}\n){strict};\n", ident(name), cols.join(",\n  "))
}

pub fn add_field(s: &Schema, table: &str, name: &str, f: &Field, d: Dialect) -> Vec<String> {
    column_defs(s, table, name, f, d)
        .into_iter()
        .map(|c| format!("alter table {} add column {c};\n", ident(table)))
        .collect()
}

fn index_name(table: &str, cols: &[String], unique: bool) -> String {
    // A dot cannot be in a name, so `a.b_c` and `a_b.c` stay apart.
    short(&format!("{table}.{}.{}", cols.join("."), if unique { "key" } else { "idx" }))
}

fn short(full: &str) -> String {
    if full.len() <= 60 { full.into() } else { format!("{}_{}", &full[..46], &crate::crypto::sha(full)[..12]) }
}

/// Name and text of every index of a table.
pub fn indexes(name: &str, t: &Table) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut add = |cols: Vec<String>, unique: bool| {
        let n = index_name(name, &cols, unique);
        let list: Vec<String> = cols.iter().map(|c| ident(c)).collect();
        let sql = format!(
            "create {}index {} on {} ({});\n",
            if unique { "unique " } else { "" },
            ident(&n),
            ident(name),
            list.join(", ")
        );
        if !out.iter().any(|(o, _)| *o == n) {
            out.push((n, sql));
        }
    };
    // The order of a list when nobody asks for another.
    add(vec!["created_at".into(), "id".into()], false);
    for (n, f) in &t.fields {
        if f.unique {
            add(vec![n.clone()], true);
        } else if matches!(f.kind, Kind::Link | Kind::Point) {
            let mut c = columns(n, f);
            c.reverse();
            add(c, false);
        }
    }
    for ix in &t.indexes {
        let cols = ix.fields.iter().flat_map(|n| t.field(n).map(|f| columns(n, &f)).unwrap_or_default()).collect();
        add(cols, ix.unique);
    }
    out
}

fn find_name(table: &str) -> String {
    format!("_find_{table}")
}

/// The words of a row on Postgres. The cap keeps a long text below the limit of `tsvector`.
fn words(t: &Table) -> String {
    let all: Vec<String> = t.options.search.iter().map(|n| format!("coalesce({}, '')", ident(n))).collect();
    format!(
        "to_tsvector('simple'::regconfig, regexp_replace(lower(left({}, 200000) collate \"und-x-icu\"), '[^[:alnum:]]+', ' ', 'g'))",
        all.join(" || ' ' || ")
    )
}

/// What `search` looks into, as name, text and the way to drop it.
pub fn finds(s: &Schema, d: Dialect) -> Vec<(String, String, String)> {
    let with = s.tables.iter().filter(|(_, t)| !t.options.search.is_empty());
    with.map(|(tn, t)| {
        let n = ident(&find_name(tn));
        let cols: Vec<String> = t.options.search.iter().map(|c| ident(c)).collect();
        match d {
            Dialect::Postgres => (
                tn.clone(),
                format!("create index {n} on {} using gin ({});\n", ident(tn), words(t)),
                format!("drop index if exists {n};\n"),
            ),
            Dialect::Sqlite => (
                tn.clone(),
                format!(
                    "create virtual table {n} using fts5({}, content={}, tokenize='unicode61 remove_diacritics 0', prefix='2 3');
insert into {n} ({n}) values ('rebuild');\n",
                    cols.join(", "),
                    quote(tn)
                ),
                format!("drop table if exists {n};\n"),
            ),
        }
    })
    .collect()
}

/// A search in words of the caller, every one of them the beginning of a word in the row.
pub fn find(table: &str, words: &[String], d: Dialect) -> (String, String) {
    let n = find_name(table);
    match d {
        // The rows are found first and the rules look at them after: under rules Postgres would not use the index.
        // An array and not `in (select)`: the planner cannot see how many rows a function gives.
        Dialect::Postgres => (
            format!("t.\"id\" = any(array(select f from velesdb.{}($) f))", ident(&n)),
            words.iter().map(|w| format!("'{w}':*")).collect::<Vec<_>>().join(" & "),
        ),
        Dialect::Sqlite => (
            format!("t.rowid in (select rowid from {0} where {0} match $)", ident(&n)),
            words.iter().map(|w| format!("\"{w}\"*")).collect::<Vec<_>>().join(" "),
        ),
    }
}

fn rule_sql(s: &Schema, table: &str, e: &expr::Expr, record: &str, next: Option<&str>) -> Res<String> {
    rule_of(s, table, e, record, next, AuthSrc::Session)
}

fn rule_of(
    s: &Schema,
    table: &str,
    e: &expr::Expr,
    record: &str,
    next: Option<&str>,
    auth: AuthSrc<'_>,
) -> Res<String> {
    let mut c = Compiler {
        schema: s,
        dialect: Dialect::Postgres,
        auth,
        params: Params::Inline,
        bypass: false,
        veil: false,
        can: None,
    };
    let env = Env {
        table: table.into(),
        record: Some(Base::Alias(record.into())),
        next: next.map(|n| Base::Alias(n.into())),
        filter: false,
    };
    c.condition(e, &env).map_err(|e| anyhow::anyhow!("{table}: {e}"))
}

/// Linked columns that rules read. They get a function, because a rule sees them whatever the caller may read.
fn linked_columns(s: &Schema) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for (tn, t) in &s.tables {
        let rules = Action::ALL.iter().filter_map(|a| t.rules.get(*a)).map(|r| (r, false));
        let write = t.fields.values().filter_map(|f| f.write.as_deref()).map(|r| (r, false));
        // A field rule also guards the field when a filter reaches it through a link, then `record` is a linked row.
        let read = t.fields.values().filter_map(|f| f.read.as_deref()).map(|r| (r, true));
        for (src, linked) in rules.chain(write).chain(read) {
            let Ok(e) = expr::parse(src) else { continue };
            e.walk(&mut |e| {
                let expr::Expr::Path(p) = e else { return };
                if p[0] != "record" && p[0] != "next" {
                    return;
                }
                let mut table = tn.clone();
                for (k, name) in p[1..].iter().enumerate() {
                    let Some(f) = s.tables.get(&table).and_then(|t| t.field(name)) else { return };
                    if k > 0 || linked {
                        for c in columns(name, &f) {
                            let kind = column_type(&f, Dialect::Postgres).replace(" collate \"C\"", "");
                            let item = (table.clone(), c, kind);
                            if !out.contains(&item) {
                                out.push(item);
                            }
                        }
                    }
                    match f.to {
                        Some(to) => table = to,
                        None => return,
                    }
                }
            });
        }
    }
    out
}

/// Policies made here. Others belong to the project and stay.
const OURS: &str = "'reader', 'read', 'create', 'update', 'delete'";

pub const OWN_POLICIES: &str =
    "select format('create policy %I on %I as %s for %s to %s%s%s', policyname, tablename, permissive, cmd,
    array_to_string(roles, ', '), ' using (' || qual || ')', ' with check (' || with_check || ')')
  from pg_policies where schemaname = 'public' and policyname not in ('reader', 'read', 'create', 'update', 'delete')
  order by tablename, policyname";

/// What logins of people and roles see: the rows and the fields the read rules open to them.
fn views(s: &Schema, app_role: &str) -> Res<String> {
    let direct = ident(&crate::db::direct_of(app_role));
    let closed: Vec<String> = s.roles.iter().filter(|(_, r)| r.mfa).map(|(n, _)| quote(n)).collect();
    let mut out = format!(
        "drop schema if exists velesdb_data cascade; create schema velesdb_data;
grant usage on schema velesdb, velesdb_data to {direct};
create or replace function velesdb.login(what text) returns text language sql stable security definer set search_path = pg_catalog, pg_temp as $f$
  select case what when 'id' then p.id when 'role' then p.role end from (
    select u.id, coalesce(u.role, l.role) as role from public._logins l
    left join public.users u on u.id = l.user_id left join public._accounts a on a.user_id = l.user_id
    where l.login = session_user::text
      and coalesce(a.banned_until, 0) <= (extract(epoch from clock_timestamp()) * 1000)::bigint) p
  where p.role <> all (array[{}]::text[])
$f$;
revoke all on function velesdb.login(text) from public; grant execute on function velesdb.login(text) to {direct};\n",
        closed.join(", ")
    );
    for (tn, t) in &s.tables {
        let Some(rule) = t.rules.read.as_deref() else { continue };
        let sql = |rule: &str| -> Res<String> {
            let e = expr::parse(rule).map_err(|e| anyhow::anyhow!("{tn}: {e}"))?;
            rule_of(s, tn, &e, "t", None, AuthSrc::Login)
        };
        let mut cols = Vec::new();
        for (n, f) in t.all_fields().filter(|(_, f)| !f.hidden) {
            for c in columns(&n, &f) {
                let c = ident(&c);
                cols.push(match &f.read {
                    Some(r) => format!("case when {} then t.{c} end as {c}", sql(r)?),
                    None => format!("t.{c}"),
                });
            }
        }
        out += &format!(
            "create view velesdb_data.{0} with (security_barrier) as select {1} from public.{0} t where {2};\n",
            ident(tn),
            cols.join(", "),
            sql(rule)?
        );
    }
    // The owner of a view is above policies, so a table with a policy of the project has no view.
    out += &format!(
        "grant select on all tables in schema velesdb_data to {direct};
do $$ declare p record; begin
  for p in select distinct tablename from pg_policies where schemaname = 'public' and policyname not in ({OURS}) loop
    execute format('drop view if exists velesdb_data.%I cascade', p.tablename);
  end loop;
end $$;\n"
    );
    Ok(out)
}

/// Everything that depends on the rules. Dropped and made again after every change of the schema.
pub fn policies(s: &Schema, app_role: &str) -> Res<String> {
    let role = ident(app_role);
    let mut out = views(&Schema::default(), app_role)?;
    out += &"do $$ declare p record; begin
  for p in select policyname, tablename from pg_policies where schemaname = 'public' and policyname in (OURS) loop
    execute format('drop policy %I on public.%I', p.policyname, p.tablename);
  end loop;
  for p in select tgname, relname from pg_trigger t join pg_class c on c.oid = t.tgrelid
    join pg_namespace n on n.oid = c.relnamespace where n.nspname = 'public' and tgname like 'velesdb\\_%' loop
    execute format('drop trigger %I on public.%I', p.tgname, p.relname);
  end loop;
  for p in select f.oid::regprocedure::text as name from pg_proc f join pg_namespace n on n.oid = f.pronamespace
    where n.nspname = 'velesdb' and (proname like '%.%' or proname like 'check:%' or proname like '\\_find\\_%') loop
    execute 'drop function ' || p.name;
  end loop;
end $$;
"
    .replace("OURS", OURS);
    for (table, col, kind) in linked_columns(s) {
        let f = format!("velesdb.{}", ident(&format!("{table}.{col}")));
        out += &format!(
            "create function {f}(id text) returns {kind} language sql stable security definer set search_path = pg_catalog, pg_temp \
             as $f$ select t.{} from public.{} t where t.\"id\" = $1 $f$;\n\
             revoke all on function {f}(text) from public; grant execute on function {f}(text) to {role};\n",
            ident(&col),
            ident(&table)
        );
    }
    let trusted: Vec<String> = s.trusted_user_fields();
    let reader = ident(&crate::db::reader_of(app_role));
    out += &format!(
        "revoke all on all tables in schema public from {reader}; grant select on {} to {reader};\n",
        crate::db::OPEN.join(", ")
    );
    for (tn, t) in &s.tables {
        let tq = ident(tn);
        out += &format!(
            "alter table {tq} enable row level security;\n\
             create policy \"reader\" on {tq} for select to {reader} using (true); grant select on {tq} to {reader};\n\
             revoke all on {tq} from public, {role};\n\
             create trigger velesdb_event after insert or update or delete on {tq} for each row execute function velesdb.event();\n"
        );
        if let Some(acts) = kept(t) {
            out += &format!(
                "create trigger velesdb_keep after {} on {tq} for each row execute function velesdb.keep();\n",
                acts.join(" or ")
            );
        }
        if !t.options.search.is_empty() {
            let f = format!("velesdb.{}", ident(&find_name(tn)));
            out += &format!(
                "create function {f}(q text) returns setof text language sql stable security definer set search_path = pg_catalog, pg_temp set enable_seqscan = off \
                 as $f$ select \"id\" from public.{tq} where {} @@ to_tsquery('simple'::regconfig, q) $f$;\n\
                 revoke all on function {f}(text) from public; grant execute on function {f}(text) to {role};\n",
                words(t)
            );
        }
        let rule = |a: Action| t.rules.get(a).map(expr::parse).transpose().map_err(|e| anyhow::anyhow!("{tn}: {e}"));
        if let Some(e) = rule(Action::Read)? {
            out += &format!("grant select on {tq} to {role};\n");
            out += &format!(
                "create policy \"read\" on {tq} for select to {role} using ({});\n",
                rule_sql(s, tn, &e, &tq, None)?
            );
        }
        let write: Vec<String> = t
            .fields
            .iter()
            .filter(|(n, _)| !(tn == USERS && trusted.contains(n)))
            .flat_map(|(n, f)| columns(n, f))
            .map(|c| ident(&c))
            .collect();
        if let Some(e) = rule(Action::Create)?
            && tn != USERS
        {
            let cols =
                [vec!["\"id\"".into(), "\"created_at\"".into(), "\"updated_at\"".into()], write.clone()].concat();
            out += &format!("grant insert ({}) on {tq} to {role};\n", cols.join(", "));
            out += &format!(
                "create policy \"create\" on {tq} for insert to {role} with check ({});\n",
                rule_sql(s, tn, &e, &tq, None)?
            );
        }
        if let Some(e) = rule(Action::Update)? {
            let cols = [vec!["\"updated_at\"".into()], write].concat();
            out += &format!("grant update ({}) on {tq} to {role};\n", cols.join(", "));
            let before = rule_sql(s, tn, &e.without("next"), &tq, None)?;
            let after = if e.mentions("next") {
                let check = rule_sql(s, tn, &e, "old", Some("new"))?;
                let f = format!("velesdb.{}", ident(&format!("check:{tn}")));
                out += &format!(
                    "create function {f}() returns trigger language plpgsql set search_path = public as $f$ begin
  if session_user = {} and ({check}) is not true then
    raise exception 'the update rule of {tn} does not allow this' using errcode = '42501';
  end if;
  return new;
end $f$;
create trigger velesdb_check before update on {tq} for each row execute function {f}();\n",
                    quote(app_role)
                );
                "true".to_string()
            } else {
                before.clone()
            };
            out += &format!(
                "create policy \"update\" on {tq} for update to {role} using ({before}) with check ({after});\n"
            );
        }
        if let Some(e) = rule(Action::Delete)?
            && tn != USERS
        {
            out += &format!("grant delete on {tq} to {role};\n");
            out += &format!(
                "create policy \"delete\" on {tq} for delete to {role} using ({});\n",
                rule_sql(s, tn, &e, &tq, None)?
            );
        }
    }
    Ok(out + &views(s, app_role)?)
}

/// Changes of a table that leave the row as it was in `_history`.
fn kept(t: &Table) -> Option<&'static [&'static str]> {
    match (t.options.history, t.options.trash) {
        (Some(_), _) => Some(&["insert", "update", "delete"]),
        (None, Some(_)) => Some(&["delete"]),
        _ => None,
    }
}

/// Triggers of SQLite that write the journal of changes.
pub fn sqlite_events(s: &Schema) -> String {
    let mut out = String::new();
    for (tn, t) in &s.tables {
        for (act, alias) in [("insert", "new"), ("update", "new"), ("delete", "old")] {
            let whole = |alias: &str| {
                let pairs: Vec<String> = t
                    .all_fields()
                    .flat_map(|(n, f)| columns(&n, &f))
                    .map(|c| format!("{}, {alias}.{}", quote(&c), ident(&c)))
                    .collect();
                // A function takes at most 1000 arguments, and `json_patch` would lose the nulls.
                let parts: Vec<String> = pairs.chunks(450).map(|c| format!("json_object({})", c.join(", "))).collect();
                if let [one] = parts.as_slice() {
                    return one.clone();
                }
                let inner: Vec<String> = parts.iter().map(|p| format!("substr({p}, 2, length({p}) - 2)")).collect();
                format!("'{{' || {} || '}}'", inner.join(" || ',' || "))
            };
            let body = whole(alias);
            let before = if act == "update" { whole("old") } else { "null".into() };
            let trigger = ident(&format!("velesdb_{tn}_{act}"));
            let keep = if kept(t).is_some_and(|l| l.contains(&act)) {
                let was = if act == "delete" { &body } else { &before };
                format!(
                    "  insert into _history (at, table_name, record_id, action, who, body) values (cast(unixepoch('subsec') * 1000 as integer), {}, {alias}.id, '{act}', velesdb_who(), {was});\n",
                    quote(tn)
                )
            } else {
                String::new()
            };
            let find = find_name(tn);
            let find = ident(&find);
            let list =
                |alias: &str| -> String { t.options.search.iter().map(|c| format!(", {alias}{}", ident(c))).collect() };
            let (names, old, new) = (list(""), list("old."), list("new."));
            let gone = format!("  insert into {find} ({find}, rowid{names}) values ('delete', old.rowid{old});\n");
            let here = format!("  insert into {find} (rowid{names}) values (new.rowid{new});\n");
            let index = match act {
                _ if names.is_empty() => String::new(),
                "insert" => here,
                "delete" => gone,
                _ => gone + &here,
            };
            out += &format!(
                "drop trigger if exists {trigger};
create trigger {trigger} after {act} on {} begin
  insert into _events (table_name, record_id, action, body, before, at) values ({}, {alias}.id, '{act}', {body}, {before}, cast(unixepoch('subsec') * 1000 as integer));
{keep}{index}end;\n",
                ident(tn),
                quote(tn)
            );
        }
    }
    out
}

/// Tables of the server itself. Written once for both databases, `KEY` and `JSON` differ.
const SYSTEM: &str = "
create table if not exists _state (key text primary key, value text not null);
create table if not exists _accounts (
  user_id text primary key references users (id) on delete cascade, password text, totp text, totp_step bigint not null default 0,
  recovery text not null default '[]', banned_until bigint, created_at bigint not null, last_seen bigint);
create table if not exists _identities (
  provider text not null, subject text not null, user_id text not null references users (id) on delete cascade,
  email text, created_at bigint not null, primary key (provider, subject));
create table if not exists _passkeys (
  id text primary key, user_id text not null references users (id) on delete cascade, name text not null,
  public_key text not null, counter bigint not null, created_at bigint not null, used_at bigint);
create table if not exists _sessions (
  id text primary key, hash text not null unique, user_id text not null references users (id) on delete cascade,
  created_at bigint not null, seen_at bigint not null, expires_at bigint not null, sudo_at bigint not null,
  mfa bigint not null, method text not null, ip text not null, agent text not null, admin bigint not null default 0,
  via text);
create index if not exists _sessions_user on _sessions (user_id);
create table if not exists _codes (
  hash text primary key, kind text not null, user_id text, email text, data text not null, tries bigint not null default 0,
  created_at bigint not null, expires_at bigint not null);
create table if not exists _keys (
  id text primary key, name text not null, hash text not null unique, hint text not null, can text not null,
  created_at bigint not null, used_at bigint, expires_at bigint, revoked_at bigint, nets text not null default '[]');
create table if not exists _logins (
  login text primary key, name text not null, user_id text references users (id) on delete cascade, role text,
  created_at bigint not null);
create table if not exists _admins (
  user_id text primary key references users (id) on delete cascade, role text not null, created_at bigint not null,
  personal bigint not null default 0);
create table if not exists _audit (
  id KEY, at bigint not null, actor text not null, action text not null, target text not null, detail text not null);
create table if not exists _files (
  id text primary key, bucket text not null, name text not null, mime text not null, size bigint not null,
  sha256 text not null, owner text, table_name text, record_id text, field text, created_at bigint not null,
  personal bigint not null default 0);
create index if not exists _files_sha on _files (sha256);
create index if not exists _files_owner on _files (owner);
create index if not exists _files_record on _files (table_name, record_id);
create table if not exists _uploads (
  id text primary key, creator text not null, meta text not null, length bigint not null,
  done bigint not null default 0, created_at bigint not null);
create table if not exists _inbox (
  id KEY, channel text not null, recipient text not null, subject text not null, body text not null, html text not null,
  template text, status text not null, error text, tries bigint not null default 0, at bigint not null, sent_at bigint);
create table if not exists _suppressed (recipient text primary key, reason text not null, at bigint not null);
create table if not exists _templates (
  name text primary key, subject text not null, body text not null, html text not null, updated_at bigint not null);
create table if not exists _jobs (
  id KEY, kind text not null, payload text not null, run_at bigint not null, tries bigint not null default 0,
  max_tries bigint not null default 8, locked_until bigint, status text not null, error text, unique_key text unique,
  created_at bigint not null, done_at bigint);
create index if not exists _jobs_next on _jobs (status, run_at);
create table if not exists _schedules (
  name text primary key, cron text not null, kind text not null, payload text not null, enabled bigint not null, next_at bigint not null);
create table if not exists _webhooks (
  id text primary key, url text not null, events text not null, secret text not null, enabled bigint not null, created_at bigint not null);
create table if not exists _migrations (
  name text primary key, hash text not null, body text not null, schema text not null, at bigint not null, took_ms bigint not null);
create table if not exists _changes (
  name text primary key, title text not null, base text not null, schema text not null, renames text not null default '{}', author text not null,
  status text not null, created_at bigint not null, updated_at bigint not null);
create table if not exists _functions (
  name text primary key, wasm text not null, config text not null, updated_at bigint not null, version bigint not null);
create table if not exists _flags (name text primary key, rule text not null, note text not null, enabled bigint not null);
create table if not exists _queries (
  name text primary key, sql text not null, params text not null, who text not null, note text not null, updated_at bigint not null,
  cache bigint not null default 0);
create table if not exists _sql_history (
  id KEY, at bigint not null, user_id text not null references users (id) on delete cascade, sql text not null, wrote bigint not null);
create index if not exists _sql_history_user on _sql_history (user_id, id);
create table if not exists _boards (name text primary key, body text not null, updated_at bigint not null);
create table if not exists _history (
  id KEY, at bigint not null, table_name text not null, record_id text not null, action text not null, who text not null, body text);
create index if not exists _history_record on _history (table_name, record_id, id);
create table if not exists _track (
  id KEY, at bigint not null, name text not null, person text, session text, path text, referrer text, props text not null);
create index if not exists _track_at on _track (name, at);
create table if not exists _logs (
  id KEY, at bigint not null, method text not null, path text not null, status bigint not null, ms double precision not null,
  user_id text, detail text not null);
create index if not exists _logs_at on _logs (at);
create table if not exists _idempotency (
  key text primary key, request text not null, status bigint not null, body text not null, at bigint not null);
";

pub fn system(d: Dialect, app_role: &str) -> String {
    match d {
        Dialect::Sqlite => {
            SYSTEM.replace(" KEY,", " integer primary key autoincrement,").replace("double precision", "real")
                + "create table if not exists _events (
  seq integer primary key autoincrement, table_name text not null, record_id text not null, action text not null,
  body text not null, before text, at integer not null);\n"
        }
        Dialect::Postgres => {
            SYSTEM.replace(" KEY,", " bigint generated always as identity primary key,")
                + "create table if not exists _events (
  seq bigint generated always as identity primary key, xid xid8 not null default pg_current_xact_id(),
  table_name text not null, record_id text not null, action text not null, body jsonb not null, before jsonb, at bigint not null);
create index if not exists _events_xid on _events (xid, seq);
create or replace function velesdb.event() returns trigger language plpgsql security definer set search_path = pg_catalog, pg_temp as $f$
declare r record; begin
  if tg_op = 'DELETE' then r := old; else r := new; end if;
  insert into public._events (table_name, record_id, action, body, before, at)
    values (tg_table_name, r.id, lower(tg_op), to_jsonb(r), case when tg_op = 'UPDATE' then to_jsonb(old) end, (extract(epoch from clock_timestamp()) * 1000)::bigint);
  perform pg_notify('velesdb', '');
  return null;
end $f$;
revoke all on function velesdb.event() from public;
create or replace function velesdb.keep() returns trigger language plpgsql security definer set search_path = pg_catalog, pg_temp as $f$
declare r record; begin
  if tg_op = 'DELETE' then r := old; else r := new; end if;
  insert into public._history (at, table_name, record_id, action, who, body)
    values ((extract(epoch from clock_timestamp()) * 1000)::bigint, tg_table_name, r.id, lower(tg_op),
      coalesce(current_setting('velesdb.who', true), ''), case when tg_op <> 'INSERT' then to_jsonb(old)::text end);
  return null;
end $f$;
revoke all on function velesdb.keep() from public;
drop function if exists velesdb.claim_files(text, text, text, text, boolean);
drop function if exists velesdb.claim_files(text, text, text, text, boolean, boolean);
create or replace function velesdb.claim_files(tab text, rec text, fld text, ids text, previous text, everything boolean, closed boolean) returns boolean
language plpgsql security definer set search_path = pg_catalog, pg_temp as $f$
declare list text[] := array(select jsonb_array_elements_text(ids::jsonb)); n int; begin
  if session_user = '{role}' then everything := false; end if;
  select count(*) into n from public._files f where f.id = any (list)
    and ((f.table_name = tab and f.record_id = rec and f.field = fld and jsonb_exists(previous::jsonb, f.id))
      or (f.record_id is null and f.created_at > 0 and (closed or f.personal = 0) and (everything or f.owner = velesdb.auth('id'))));
  if n <> cardinality(list) then return false; end if;
  update public._files f set table_name = null, record_id = null, field = null
    where f.table_name = tab and f.record_id = rec and f.field = fld and jsonb_exists(previous::jsonb, f.id) and not (f.id = any (list));
  update public._files f set table_name = tab, record_id = rec, field = fld, personal = case when closed then 1 else f.personal end
    where f.id = any (list);
  return true;
end $f$;
revoke all on function velesdb.claim_files(text, text, text, text, text, boolean, boolean) from public;
create or replace function velesdb.whole(v numeric) returns int8 language sql immutable strict parallel safe
  as $f$ select greatest(least(v, 9223372036854775807), -9223372036854775808)::int8 $f$;
create or replace function velesdb.money(v numeric, most numeric) returns numeric language sql immutable strict parallel safe
  as $f$ select greatest(least(v, most), -most) $f$;
create or replace function velesdb.plus(a float8, b float8) returns float8 language sql immutable strict parallel safe
  as $f$ select case when abs(a) < 1e290 or abs(b) < 1e290 then a + b
    when abs(a / 2 + b / 2) > 8.988465674311579e307 then sign(a) * 1.7976931348623157e308 else a + b end $f$;
create or replace function velesdb.times(a float8, b float8) returns float8 language sql immutable strict parallel safe
  as $f$ select case when a = 0 or b = 0 then 0
    when abs(a) >= 1 and abs(b) >= 1 then case when (abs(a) * 7.458340731200207e-155) * (abs(b) * 7.458340731200207e-155) >= 1
      then sign(a) * sign(b) * 1.7976931348623157e308 else a * b end
    when abs(a) >= 1 or abs(b) >= 1 then a * b
    when abs(a) < 1e-162 and abs(b) < 1e-162 then 0
    when (abs(a) * 1.3407807929942597e154) * (abs(b) * 1.3407807929942597e154) <= 4.440892098500626e-16 then 0 else a * b end $f$;
create or replace function velesdb.over(a float8, b float8) returns float8 language sql immutable strict parallel safe
  as $f$ select case when a = 0 then 0
    when abs(b) >= 1 then case when abs(a) >= 1 then a / b
      when (abs(a) * 1.3407807929942597e154) / (abs(b) * 7.458340731200207e-155) <= 4.440892098500626e-16 then 0 else a / b end
    when abs(a) < 4.440892098500626e-16 then a / b
    when abs(a) * 7.458340731200207e-155 >= abs(b) * 1.3407807929942597e154 * 4 then sign(a) * sign(b) * 1.7976931348623157e308
    when (abs(a) * 7.458340731200207e-155) / (abs(b) * 1.3407807929942597e154) >= 1 then sign(a) * sign(b) * 1.7976931348623157e308
    else a / b end $f$;
create or replace function velesdb.auth(name text) returns text language plpgsql stable set search_path = pg_catalog, pg_temp as $f$
declare claims text := current_setting('velesdb.auth', true); begin
  if claims is null or claims = '' then return null; end if;
  return claims::jsonb ->> name;
end $f$;\n"
                    .replace("{role}", app_role)
                    .as_str()
                + crate::geo::POSTGRES
                + &format!(
                    "grant execute on function velesdb.auth(text), \
                     velesdb.claim_files(text, text, text, text, text, boolean, boolean), velesdb.distance(float8, float8, float8, float8), \
                     velesdb.in_polygon(float8, float8, jsonb) to {};\n",
                    ident(app_role)
                )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_goes_to_a_trigger_and_never_to_a_policy() {
        let s = Schema::from_toml(
            r#"
[tables.visits.rules]
read = "record.owner == auth.id"
update = "record.owner == auth.id && next.owner == record.owner"
[tables.visits.fields]
owner = { type = "link", to = "users" }
"#,
        )
        .unwrap();
        let p = policies(&s, "app").unwrap();
        assert!(p.contains(r#"create policy "update" on "visits" for update to "app" using"#), "{p}");
        assert!(p.contains("with check (true)"));
        assert!(p.contains(r#"(new."owner" = old."owner")"#), "{p}");
        assert!(!p.contains("grant insert") && !p.contains("grant delete"));
    }

    #[test]
    fn long_index_names_stay_unique() {
        let a = index_name(
            "a_table_with_a_long_name",
            &["some_quite_long_column".into(), "another_long_one".into()],
            false,
        );
        let b = index_name(
            "a_table_with_a_long_name",
            &["some_quite_long_column".into(), "another_long_two".into()],
            false,
        );
        assert!(a != b && a.len() <= 63);
    }
}
