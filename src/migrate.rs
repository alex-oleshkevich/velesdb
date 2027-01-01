use crate::db::{Db, Tx, Who};
use crate::ddl;
use crate::records::Scope;
use crate::schema::{Channel, Field, Index, Kind, Options, Role, Rules, Schema, Table};
use crate::sql::{Dialect, columns, ident, quote};
use crate::value::{Val, decode, encode, now_ms};
use anyhow::{Context, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::path::Path;

/// One step of a project from schema to schema. The parts always run in the order of the fields here.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Migration {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub role: Vec<SetRole>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub drop_role: Vec<Name>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub channel: Vec<SetChannel>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub drop_channel: Vec<Name>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rename_table: Vec<Rename>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rename_field: Vec<RenameField>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub add_table: Vec<AddTable>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub add_field: Vec<SetField>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub raw: Vec<Raw>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub change_field: Vec<SetField>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub drop_field: Vec<DropField>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub drop_table: Vec<Name>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub indexes: Vec<SetIndexes>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<SetRules>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<SetOptions>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub describe: Vec<Describe>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub set_view: Vec<SetView>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub drop_view: Vec<Name>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Name {
    pub name: String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetRole {
    pub name: String,
    #[serde(default)]
    pub can: Vec<String>,
    #[serde(default)]
    pub mfa: bool,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetChannel {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub say: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rename {
    pub from: String,
    pub to: String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenameField {
    pub table: String,
    pub from: String,
    pub to: String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddTable {
    pub name: String,
    pub table: Table,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetField {
    pub table: String,
    pub name: String,
    /// The values of the field are given up. Without it a field that holds values cannot become computed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replace: bool,
    pub field: Field,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DropField {
    pub table: String,
    pub name: String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Raw {
    pub why: String,
    #[serde(default)]
    pub sqlite: String,
    #[serde(default)]
    pub postgres: String,
}
impl Raw {
    fn sql(&self, d: Dialect) -> Option<String> {
        let sql = if d == Dialect::Sqlite { &self.sqlite } else { &self.postgres };
        let sql = sql.trim().trim_end_matches(';');
        (!sql.is_empty()).then(|| format!("{sql};\n"))
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetIndexes {
    pub table: String,
    pub indexes: Vec<Index>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetRules {
    pub table: String,
    pub rules: Rules,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetOptions {
    pub table: String,
    #[serde(default)]
    pub options: Options,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Describe {
    pub table: String,
    pub note: String,
}

/// A new view, or one with another query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetView {
    pub name: String,
    pub view: Table,
}

type Res<T> = anyhow::Result<T>;

/// Names of files sort by time, on the server as in a folder.
pub fn stamped(name: &str) -> String {
    format!("{}-{name}", crate::value::iso(now_ms())[..23].replace(['-', ':', '.'], "").replace('T', "-"))
}

impl Migration {
    pub fn from_toml(s: &str) -> Res<Migration> {
        Ok(toml::from_str(s)?)
    }
    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).expect("a migration is always valid TOML")
    }
    pub fn is_empty(&self) -> bool {
        Migration { note: String::new(), ..self.clone() } == Migration::default()
    }
    /// It may lose data or open data to more people.
    pub fn is_risky(&self) -> bool {
        !(self.drop_field.is_empty() && self.drop_table.is_empty() && self.raw.is_empty() && self.rules.is_empty())
            || self.add_table.iter().any(|t| !t.table.rules.is_empty())
            || self.channel.iter().any(|c| c.listen.is_some() || c.say.is_some())
            || self.change_field.iter().any(|f| f.replace)
            || !self.options.is_empty()
    }

    /// Values may be gone after it, so a copy is made before.
    pub fn loses(&self, old: &Schema) -> bool {
        !(self.drop_field.is_empty() && self.drop_table.is_empty() && self.raw.is_empty())
            || self.renamed(old).is_ok_and(|s| {
                self.change_field.iter().any(|f| {
                    let was = s.tables.get(&f.table).and_then(|t| t.field(&f.name));
                    f.replace || was.is_some_and(|w| w.kind != f.field.kind || w.scale != f.field.scale)
                })
            })
    }

    pub fn renamed(&self, old: &Schema) -> Res<Schema> {
        let mut s = old.clone();
        for r in &self.rename_table {
            ensure!(r.from != crate::schema::USERS, "the table users cannot be renamed");
            let t = s.tables.remove(&r.from).with_context(|| format!("no table {}", r.from))?;
            ensure!(!s.tables.contains_key(&r.to), "table {} already exists", r.to);
            s.tables.insert(r.to.clone(), t);
            for f in s.tables.values_mut().flat_map(|t| t.fields.values_mut()) {
                if f.to.as_ref() == Some(&r.from) {
                    f.to = Some(r.to.clone());
                }
            }
        }
        for r in &self.rename_field {
            let t = s.tables.get_mut(&r.table).with_context(|| format!("no table {}", r.table))?;
            let k = t.fields.get_index_of(&r.from).with_context(|| format!("no field {}.{}", r.table, r.from))?;
            ensure!(!t.fields.contains_key(&r.to), "field {}.{} already exists", r.table, r.to);
            let (_, f) = t.fields.shift_remove_index(k).expect("found above");
            t.fields.shift_insert(k, r.to.clone(), f);
            let named = t.indexes.iter_mut().flat_map(|i| &mut i.fields).chain(&mut t.options.search);
            for n in named.filter(|n| **n == r.from) {
                n.clone_from(&r.to);
            }
        }
        Ok(s)
    }

    pub fn apply_to(&self, old: &Schema) -> Res<Schema> {
        let mut s = self.renamed(old)?;
        for r in &self.role {
            s.roles.insert(r.name.clone(), Role { can: r.can.clone(), mfa: r.mfa });
        }
        for r in &self.drop_role {
            s.roles.remove(&r.name).with_context(|| format!("no role {}", r.name))?;
        }
        for c in &self.channel {
            s.channels.insert(c.name.clone(), Channel { listen: c.listen.clone(), say: c.say.clone() });
        }
        for c in &self.drop_channel {
            s.channels.remove(&c.name).with_context(|| format!("no channel {}", c.name))?;
        }
        for t in &self.add_table {
            ensure!(!s.tables.contains_key(&t.name), "table {} already exists", t.name);
            s.tables.insert(t.name.clone(), t.table.clone());
        }
        for f in &self.add_field {
            let t = s.tables.get_mut(&f.table).with_context(|| format!("no table {}", f.table))?;
            ensure!(!t.fields.contains_key(&f.name), "field {}.{} already exists", f.table, f.name);
            t.fields.insert(f.name.clone(), f.field.clone());
        }
        for f in &self.change_field {
            let t = s.tables.get_mut(&f.table).with_context(|| format!("no table {}", f.table))?;
            let was = t.fields.get_mut(&f.name).with_context(|| format!("no field {}.{}", f.table, f.name))?;
            ensure!(
                f.field.computed.is_none() || was.computed.is_some() || f.replace,
                "{}.{} holds values, so it cannot become computed, add a new field",
                f.table,
                f.name
            );
            *was = f.field.clone();
        }
        for f in &self.drop_field {
            let t = s.tables.get_mut(&f.table).with_context(|| format!("no table {}", f.table))?;
            t.fields.shift_remove(&f.name).with_context(|| format!("no field {}.{}", f.table, f.name))?;
        }
        for t in &self.drop_table {
            s.tables.remove(&t.name).with_context(|| format!("no table {}", t.name))?;
        }
        for i in &self.indexes {
            s.tables.get_mut(&i.table).with_context(|| format!("no table {}", i.table))?.indexes.clone_from(&i.indexes);
        }
        for r in &self.rules {
            s.tables.get_mut(&r.table).with_context(|| format!("no table {}", r.table))?.rules.clone_from(&r.rules);
        }
        for o in &self.options {
            s.tables.get_mut(&o.table).with_context(|| format!("no table {}", o.table))?.options.clone_from(&o.options);
        }
        for d in &self.describe {
            s.tables.get_mut(&d.table).with_context(|| format!("no table {}", d.table))?.note.clone_from(&d.note);
        }
        for v in &self.set_view {
            s.views.insert(v.name.clone(), v.view.clone());
        }
        for v in &self.drop_view {
            s.views.remove(&v.name).with_context(|| format!("no view {}", v.name))?;
        }
        Ok(s)
    }

    /// The migration that leads from `old` to `new`. A rename cannot be seen in schemas, so it is given.
    pub fn diff(old: &Schema, new: &Schema, tables: Vec<Rename>, fields: Vec<RenameField>) -> Res<Migration> {
        let mut m = Migration { rename_table: tables, rename_field: fields, ..Migration::default() };
        let old = m.renamed(old)?;
        for (n, r) in &new.roles {
            if old.roles.get(n) != Some(r) {
                m.role.push(SetRole { name: n.clone(), can: r.can.clone(), mfa: r.mfa });
            }
        }
        for n in old.roles.keys().filter(|n| !new.roles.contains_key(*n)) {
            m.drop_role.push(Name { name: n.clone() });
        }
        for (n, c) in new.channels.iter().filter(|(n, c)| old.channels.get(*n) != Some(c)) {
            m.channel.push(SetChannel { name: n.clone(), listen: c.listen.clone(), say: c.say.clone() });
        }
        for n in old.channels.keys().filter(|n| !new.channels.contains_key(*n)) {
            m.drop_channel.push(Name { name: n.clone() });
        }
        for (tn, t) in &new.tables {
            let Some(o) = old.tables.get(tn) else {
                m.add_table.push(AddTable { name: tn.clone(), table: t.clone() });
                continue;
            };
            for (n, f) in &t.fields {
                let set = SetField { table: tn.clone(), name: n.clone(), field: f.clone(), replace: false };
                match o.fields.get(n) {
                    None => m.add_field.push(set),
                    Some(was) if was != f => m.change_field.push(set),
                    _ => {}
                }
            }
            for n in o.fields.keys().filter(|n| !t.fields.contains_key(*n)) {
                m.drop_field.push(DropField { table: tn.clone(), name: n.clone() });
            }
            if o.indexes != t.indexes {
                m.indexes.push(SetIndexes { table: tn.clone(), indexes: t.indexes.clone() });
            }
            if o.rules != t.rules {
                m.rules.push(SetRules { table: tn.clone(), rules: t.rules.clone() });
            }
            if o.options != t.options {
                m.options.push(SetOptions { table: tn.clone(), options: t.options.clone() });
            }
            if o.note != t.note {
                m.describe.push(Describe { table: tn.clone(), note: t.note.clone() });
            }
        }
        for n in old.tables.keys().filter(|n| !new.tables.contains_key(*n)) {
            m.drop_table.push(Name { name: n.clone() });
        }
        for (n, v) in new.views.iter().filter(|(n, v)| old.views.get(*n) != Some(v)) {
            m.set_view.push(SetView { name: n.clone(), view: v.clone() });
        }
        for n in old.views.keys().filter(|n| !new.views.contains_key(*n)) {
            m.drop_view.push(Name { name: n.clone() });
        }
        Ok(m)
    }

    /// Leads back from the schema after this migration to the one before it. Dropped data does not return.
    pub fn undo(&self, before: &Schema, after: &Schema) -> Res<Migration> {
        let fields = self
            .rename_field
            .iter()
            .rev()
            .map(|r| {
                let table = self.rename_table.iter().find(|t| t.to == r.table).map_or(&r.table, |t| &t.from);
                RenameField { table: table.clone(), from: r.to.clone(), to: r.from.clone() }
            })
            .collect();
        let tables =
            self.rename_table.iter().rev().map(|r| Rename { from: r.to.clone(), to: r.from.clone() }).collect();
        let mut back = Migration::diff(after, before, tables, fields)?;
        // The rows of today have nothing for a field that was dropped.
        for f in back.add_field.iter_mut().filter(|f| f.field.default.is_none()) {
            f.field.required = false;
        }
        let named = back.renamed(after)?;
        for f in back.change_field.iter_mut().filter(|f| f.field.computed.is_some()) {
            let now = named.tables.get(&f.table).and_then(|t| t.fields.get(&f.name));
            f.replace = now.is_some_and(|f| f.computed.is_none());
        }
        Ok(back)
    }
}

/// What a column of the final table is filled from when the kind of the field changes on Postgres.
fn cast(from: &Field, to: &Field, col: &str) -> Res<String> {
    let c = ident(col);
    let text = match from.kind {
        Kind::Datetime => format!("to_char({c} at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"')"),
        Kind::Json | Kind::Choices | Kind::Files => format!("({c} #>> '{{}}')"),
        _ => format!("{c}::text"),
    };
    Ok(match to.kind {
        Kind::Int if from.kind == Kind::Float || from.kind == Kind::Decimal => {
            // The broken number holds the column: Postgres works out a constant one before it looks at any row.
            format!("(case when {c} = trunc({c}) then {c} else ({c}::text || ' is not whole')::numeric end)::bigint")
        }
        Kind::Int => format!("({text})::bigint"),
        Kind::Float => format!("({text})::float8"),
        Kind::Decimal => {
            let s = to.scale();
            format!(
                "(case when ({text})::numeric = round(({text})::numeric, {s}) then ({text})::numeric else ({text} || ' has more digits')::numeric end)"
            )
        }
        Kind::Bool => format!("({text})::boolean"),
        Kind::Datetime => format!("({text})::timestamptz"),
        Kind::Date => format!("left({text}, 10)::date"),
        Kind::Json if from.kind == Kind::Vector => format!("({text})::jsonb"),
        Kind::Json => format!("to_jsonb({c})"),
        Kind::Choices => format!("jsonb_build_array({text})"),
        Kind::Text | Kind::Email | Kind::Url | Kind::Choice | Kind::Link | Kind::Time | Kind::Uuid | Kind::Markdown => {
            text
        }
        Kind::Vector => format!("({text})::{}", ddl::column_type(to, Dialect::Postgres)),
        Kind::Point | Kind::Files => bail!("a field cannot become a {:?}, add a new one", to.kind),
    })
}

/// The same for one value on SQLite, which would turn "abc" into 0 without a word.
pub fn convert(from: &Field, to: &Field, v: &Val) -> Result<Val, String> {
    turn(to, &decode(from, std::slice::from_ref(v))).map(|mut v| v.swap_remove(0))
}

/// A value of the API as another kind of field stores it.
pub fn turn(to: &Field, old: &Json) -> Result<Vec<Val>, String> {
    if old.is_null() {
        return encode(&to.loose(), old);
    }
    let text = || match old {
        Json::String(s) => s.clone(),
        // As Postgres writes it: 2 and not 2.0.
        Json::Number(n) if n.is_f64() => n.as_f64().unwrap_or_default().to_string(),
        other => other.to_string(),
    };
    let bad = |_| format!("cannot turn {} into {:?}", text(), to.kind).to_lowercase();
    let new = match to.kind {
        Kind::Int => {
            let t = text();
            let whole = t.split_once('.').filter(|(_, p)| p.bytes().all(|c| c == b'0')).map_or(t.as_str(), |p| p.0);
            whole.parse::<i64>().map_err(|_| bad(()))?.into()
        }
        Kind::Float => text().parse::<f64>().map_err(|_| bad(()))?.into(),
        Kind::Bool => match text().as_str() {
            "true" | "1" => true.into(),
            "false" | "0" => false.into(),
            _ => return Err(bad(())),
        },
        Kind::Date => text().chars().take(10).collect::<String>().into(),
        Kind::Json => old.clone(),
        Kind::Choices => Json::Array(vec![text().into()]),
        Kind::Vector => serde_json::from_str(&text()).map_err(|_| bad(()))?,
        Kind::Point | Kind::Files => return Err(bad(())),
        _ => text().into(),
    };
    encode(&to.loose(), &new).map_err(|e| format!("{} {e}", text()))
}

/// SQL of a migration, part by part.
pub fn plan(old: &Schema, m: &Migration, new: &Schema, d: Dialect) -> Res<Vec<String>> {
    let mid = m.renamed(old)?;
    let mut out: Vec<String> = Vec::new();
    let index_list =
        |s: &Schema| -> Vec<(String, String)> { s.tables.iter().flat_map(|(n, t)| ddl::indexes(n, t)).collect() };
    let (was, will) = (index_list(old), index_list(new));
    for (n, _) in was.iter().filter(|i| !will.contains(i)) {
        out.push(format!("drop index if exists {};\n", ident(n)));
    }
    let copied: Vec<&String> = if d == Dialect::Sqlite { rebuilt(m) } else { vec![] };
    let (found, finds) = (ddl::finds(old, d), ddl::finds(new, d));
    // A copy of a table numbers its rows anew, so what points at them is made again.
    let stays = |f: &(String, String, String)| found.contains(f) && !copied.contains(&&f.0);
    out.extend(found.iter().filter(|f| !(finds.contains(f) && stays(f))).map(|f| f.2.clone()));
    let (had, has) =
        if d == Dialect::Postgres { (ddl::foreign_keys(old), ddl::foreign_keys(new)) } else { (vec![], vec![]) };
    for (t, n, _) in had.iter().filter(|k| !has.contains(k)) {
        out.push(format!("alter table {} drop constraint if exists {};\n", ident(t), ident(n)));
    }
    for r in &m.rename_table {
        out.push(format!("alter table {} rename to {};\n", ident(&r.from), ident(&r.to)));
    }
    for r in &m.rename_field {
        let f = mid.tables[&r.table].field(&r.to).context("renamed above")?;
        for (a, b) in columns(&r.from, &f).iter().zip(columns(&r.to, &f)) {
            out.push(format!("alter table {} rename column {} to {};\n", ident(&r.table), ident(a), ident(&b)));
        }
    }
    for t in &m.add_table {
        out.push(ddl::create_table(new, &t.name, &new.tables[&t.name], d));
    }
    for f in m.add_field.iter().filter(|f| f.field.computed.is_none()) {
        // Not required yet: `raw` may fill it first. SQLite cannot add a link with a default, the rebuild does.
        let loose = Field { required: false, to: None, ..f.field.clone() };
        out.extend(ddl::add_field(new, &f.table, &f.name, &loose, d));
    }
    out.extend(m.raw.iter().filter_map(|r| r.sql(d)));
    match d {
        Dialect::Postgres => reshape_postgres(&mid, m, new, &mut out)?,
        Dialect::Sqlite => rebuild_sqlite(&mid, m, new, &mut out),
    }
    for t in &m.drop_table {
        out.push(format!("drop table {};\n", ident(&t.name)));
    }
    out.extend(has.iter().filter(|k| !had.contains(k)).map(|k| k.2.clone()));
    out.extend(will.iter().map(|(_, sql)| sql.replacen("index ", "index if not exists ", 1)));
    out.extend(finds.iter().filter(|f| !stays(f)).map(|f| f.1.clone()));
    Ok(out)
}

fn reshape_postgres(mid: &Schema, m: &Migration, new: &Schema, out: &mut Vec<String>) -> Res<()> {
    let d = Dialect::Postgres;
    // A computed column holds the types of the columns it reads, so it goes first and comes back last.
    let touched = rebuilt(m);
    for (tn, t) in mid.tables.iter().filter(|(tn, _)| touched.contains(tn)) {
        for (n, _) in t.fields.iter().filter(|(_, f)| f.computed.is_some()) {
            let stays = new.tables.get(tn).and_then(|t| t.fields.get(n)).is_some_and(|f| f.computed.is_none());
            let act = if stays { "alter" } else { "drop" };
            let end = if stays { " drop expression" } else { "" };
            out.push(format!("alter table {} {act} column {}{end};\n", ident(tn), ident(n)));
        }
    }
    for f in &m.add_field {
        if f.field.required {
            for c in columns(&f.name, &f.field) {
                out.push(format!("alter table {} alter column {} set not null;\n", ident(&f.table), ident(&c)));
            }
        }
    }
    for f in &m.change_field {
        let was = mid.tables[&f.table].field(&f.name).context("checked by apply_to")?;
        if f.field.computed.is_some() {
            if was.computed.is_none() {
                let drop = |c: String| format!("alter table {} drop column {};\n", ident(&f.table), ident(&c));
                out.extend(columns(&f.name, &was).into_iter().map(drop));
            }
            continue;
        }
        let (a, b) = (columns(&f.name, &was), columns(&f.name, &f.field));
        ensure!(a.len() == b.len(), "{}.{} cannot become a {:?}, add a new field", f.table, f.name, f.field.kind);
        for c in &b {
            let head = format!("alter table {} alter column {}", ident(&f.table), ident(c));
            let kind = ddl::column_type(&f.field, d);
            if ddl::column_type(&was, d) != kind {
                out.push(format!("{head} drop default;\n"));
                out.push(format!("{head} type {kind} using {};\n", cast(&was, &f.field, c)?));
            }
            out.push(match ddl::literal(new, &f.field, d) {
                Some(v) => format!("{head} set default {v};\n"),
                None => format!("{head} drop default;\n"),
            });
            let word = if f.field.required { "set" } else { "drop" };
            out.push(format!("{head} {word} not null;\n"));
        }
    }
    for f in &m.drop_field {
        let was = mid.tables[&f.table].field(&f.name).context("checked by apply_to")?;
        if was.computed.is_some() {
            continue;
        }
        for c in columns(&f.name, &was) {
            out.push(format!("alter table {} drop column {};\n", ident(&f.table), ident(&c)));
        }
    }
    for (tn, t) in new.tables.iter().filter(|(tn, _)| touched.contains(tn)) {
        for (n, f) in t.fields.iter().filter(|(_, f)| f.computed.is_some()) {
            out.extend(ddl::add_field(new, tn, n, f, d));
        }
    }
    Ok(())
}

fn rebuilt(m: &Migration) -> Vec<&String> {
    let mut names: Vec<&String> = m.change_field.iter().map(|f| &f.table).collect();
    names.extend(m.drop_field.iter().map(|f| &f.table));
    names.extend(
        m.add_field
            .iter()
            .filter(|f| f.field.required || f.field.to.is_some() || f.field.computed.is_some())
            .map(|f| &f.table),
    );
    names.sort();
    names.dedup();
    names
}

/// SQLite changes a table by copying it, so all changes of one table are one copy.
fn rebuild_sqlite(mid: &Schema, m: &Migration, new: &Schema, out: &mut Vec<String>) {
    for tn in rebuilt(m) {
        let (Some(t), Some(was)) = (new.tables.get(tn), mid.tables.get(tn)) else { continue };
        let copy = format!("_new_{tn}");
        let (mut into, mut from) = (Vec::new(), Vec::new());
        for (n, f) in t.all_fields().filter(|(_, f)| f.computed.is_none()) {
            for c in columns(&n, &f) {
                into.push(ident(&c));
                from.push(match was.field(&n) {
                    Some(o) if o.kind != f.kind || o.scale != f.scale || o.dimensions != f.dimensions => {
                        let spec = |f: &Field| quote(&serde_json::to_string(f).expect("a field is plain data"));
                        format!("velesdb_convert({}, {}, {})", ident(&c), spec(&o), spec(&f))
                    }
                    _ => ident(&c),
                });
            }
        }
        let head = format!("create table {} (", ident(tn));
        out.push(ddl::create_table(new, tn, t, Dialect::Sqlite).replacen(
            &head,
            &format!("create table {} (", ident(&copy)),
            1,
        ));
        out.push(format!(
            "insert into {} ({}) select {} from {};\n",
            ident(&copy),
            into.join(", "),
            from.join(", "),
            ident(tn)
        ));
        out.push(format!("drop table {};\n", ident(tn)));
        out.push(format!("alter table {} rename to {};\n", ident(&copy), ident(tn)));
    }
}

pub const SCHEMA_KEY: &str = "schema";

pub async fn stored_schema(db: &Db) -> Res<Option<Schema>> {
    let known = match db {
        Db::Sqlite(_) => db.admin_read("select 1 from sqlite_master where name = '_state'", &[]).await?,
        Db::Postgres(_) => {
            db.admin_read("select 1::int8 from pg_tables where schemaname = 'public' and tablename = '_state'", &[])
                .await?
        }
    };
    if known.is_empty() {
        return Ok(None);
    }
    let rows = db.admin_read("select value from _state where key = $1", &[SCHEMA_KEY.into()]).await?;
    rows.first().map(|r| Schema::from_toml(&r[0].text())).transpose()
}

/// Makes an empty database ready and gives the schema it holds.
pub async fn prepare(db: &Db) -> Res<Schema> {
    if let Some(s) = stored_schema(db).await? {
        let mut tx = db.write(Who::Admin).await?;
        tx.batch(&ddl::system(db.dialect(), app_role(db))).await?;
        // Projects made before these columns. SQLite has no `add column if not exists`.
        for (t, c, kind) in [
            ("_admins", "personal", "bigint not null default 0"),
            ("_files", "personal", "bigint not null default 0"),
            ("_keys", "nets", "text not null default '[]'"),
            ("_queries", "cache", "bigint not null default 0"),
        ] {
            let has = match db.dialect() {
                Dialect::Sqlite => format!("select 1 from pragma_table_info('{t}') where name = '{c}'"),
                Dialect::Postgres => {
                    format!("select 1::int8 from pg_attribute where attrelid = '{t}'::regclass and attname = '{c}'")
                }
            };
            if tx.query(&has, &[]).await?.is_empty() {
                tx.batch(&format!("alter table {t} add column {c} {kind}")).await?;
                if t == "_files" {
                    // Nobody knows where a free file was before. `mark` opens the ones in open fields again.
                    tx.batch("update _files set personal = 1").await?;
                }
            }
        }
        // A table changed by hand keeps what was done to it: making an index again would hide the change.
        let hand: Vec<String> =
            crate::drift::now(&mut tx, db.dialect()).await?.into_iter().map(|c| c.item.table).collect();
        tx.commit().await?;
        if let Err(e) = renew(db, &s, &hand).await {
            // What was made by hand may be in the way. The server starts, so that it can be recorded or reverted, and
            // the rules of the last migration stay.
            if hand.is_empty() {
                return Err(e);
            }
            tracing::error!("rules and indexes were not renewed: {e:#}");
        }
        return Ok(s);
    }
    let s = Schema::base();
    let mut tx = db.write(Who::Admin).await?;
    for sql in plan(&Schema::default(), &Migration::diff(&Schema::default(), &s, vec![], vec![])?, &s, db.dialect())? {
        tx.batch(&sql).await.with_context(|| sql)?;
    }
    tx.batch(&ddl::system(db.dialect(), app_role(db))).await?;
    after_tables(&mut tx, db, &s).await?;
    save_schema(&mut tx, &s).await?;
    crate::drift::accept(&mut tx, db.dialect()).await?;
    tx.commit().await?;
    Ok(s)
}

/// Makes the indexes, triggers and rules of the schema again, as a new version may bring others.
async fn renew(db: &Db, s: &Schema, hand: &[String]) -> Res<()> {
    let mut tx = db.write(Who::Admin).await?;
    let before = crate::drift::read(&mut tx, db.dialect()).await?;
    for (_, sql) in s.tables.iter().filter(|(n, _)| !hand.contains(n)).flat_map(|(n, t)| ddl::indexes(n, t)) {
        tx.batch(&sql.replacen("index ", "index if not exists ", 1)).await?;
    }
    crate::files::mark(&mut tx, s).await?;
    after_tables(&mut tx, db, s).await?;
    crate::drift::keep(&mut tx, db.dialect(), &before).await?;
    Ok(tx.commit().await?)
}

fn app_role(db: &Db) -> &str {
    if let Db::Postgres(p) = db { &p.app_role } else { "" }
}

async fn save_schema(tx: &mut Tx, s: &Schema) -> Res<()> {
    tx.query(
        "insert into _state (key, value) values ($1, $2) on conflict (key) do update set value = excluded.value",
        &[SCHEMA_KEY.into(), s.to_toml().into()],
    )
    .await?;
    Ok(())
}

async fn after_tables(tx: &mut Tx, db: &Db, s: &Schema) -> Res<()> {
    if let Db::Postgres(_) = db {
        crate::logins::hang_up(tx).await?;
    }
    let sql = match db {
        Db::Sqlite(_) => ddl::sqlite_events(s),
        Db::Postgres(p) => ddl::policies(s, &p.app_role)?,
    };
    Ok(tx.batch(&sql).await?)
}

/// Postgres keeps these as plain text, so nothing but this looks at the old values and gives them their usual form.
async fn check_text(tx: &mut Tx, old: &Schema, m: &Migration) -> Res<()> {
    let mid = m.renamed(old)?;
    let strict = |f: &&SetField| matches!(f.field.kind, Kind::Email | Kind::Url | Kind::Time | Kind::Uuid);
    for f in m.change_field.iter().filter(strict) {
        let was = mid.tables[&f.table].field(&f.name).context("checked by apply_to")?;
        if was.kind == f.field.kind {
            continue;
        }
        let c = ident(&f.name);
        // ponytail: all different values at once; page them when a column has millions.
        for r in tx.query(&format!("select distinct {c} from {} where {c} is not null", ident(&f.table)), &[]).await? {
            let new = convert(&Field::of(Kind::Text), &f.field, &r[0])
                .map_err(|e| anyhow::anyhow!("{}.{}: {e}", f.table, f.name))?;
            if new != r[0] {
                tx.query(&format!("update {} set {c} = $1 where {c} = $2", ident(&f.table)), &[new, r[0].clone()])
                    .await?;
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct Outcome {
    pub took_ms: i64,
    pub sql: Vec<String>,
    #[serde(skip)]
    pub schema: Schema,
}

/// Ours on SQLite. They come back with `ddl::sqlite_events`.
pub async fn drop_triggers(tx: &mut Tx) -> Res<()> {
    let sql = "select name from sqlite_master where type = 'trigger' and name like 'velesdb\\_%' escape '\\'";
    for r in tx.query(sql, &[]).await? {
        tx.batch(&format!("drop trigger {}", ident(&r[0].text()))).await?;
    }
    Ok(())
}

/// In a schema of its own: in `public` its type would take the name `vector` from the tables.
pub const PGVECTOR: &str = "create schema if not exists extensions; grant usage on schema extensions to public; create extension vector schema extensions";

/// Only a schema with vectors asks for the extension.
async fn need_pgvector(tx: &mut Tx) -> Res<()> {
    let sql = "select n.nspname::text, has_schema_privilege('public', n.oid, 'usage')::int::int8 from pg_extension e join pg_namespace n on n.oid = e.extnamespace where e.extname = 'vector'";
    if let Some(r) = tx.query(sql, &[]).await?.first() {
        let at = r[0].text();
        ensure!(
            at == "extensions",
            "pgvector is in the schema {at} of this database, let an administrator move it: create schema if not exists extensions; grant usage on schema extensions to public; alter extension vector set schema extensions. SQL of your own that says ::vector or <-> then needs ::extensions.vector and operator(extensions.<->)"
        );
        ensure!(
            r[1].int() == 1,
            "let an administrator run this in the database: grant usage on schema extensions to public"
        );
        return Ok(());
    }
    let sql = "select 1::int8 from pg_available_extensions where name = 'vector'";
    ensure!(
        !tx.query(sql, &[]).await?.is_empty(),
        "a vector field needs the extension pgvector, and this Postgres server does not have it: install pgvector on the server"
    );
    tx.batch(PGVECTOR).await.with_context(|| {
        format!(
            "a vector field needs the extension pgvector, let an administrator run this in the database: {PGVECTOR}"
        )
    })
}

fn views_only(m: &Migration) -> bool {
    !(m.set_view.is_empty() && m.drop_view.is_empty())
        && Migration { set_view: vec![], drop_view: vec![], ..m.clone() }.is_empty()
}

/// The database takes each view the migration may have broken, tried on no rows.
async fn try_views(tx: &mut Tx, db: &Db, old: &Schema, s: &Schema, m: &Migration) -> Res<()> {
    let scope = Scope { schema: s, db, person: None, staff: false, me: None, veil: false, can: None };
    for (name, view) in &s.views {
        let src = view.sql.as_deref().unwrap_or_default();
        let reads = crate::views::parse(s, src, db.dialect()).map_err(|e| anyhow::anyhow!("view {name}: {e}"))?.tables;
        let touched = m.set_view.iter().any(|v| v.name == *name)
            || !m.raw.is_empty()
            || reads.iter().any(|t| old.tables.get(t) != s.tables.get(t));
        if !touched {
            continue;
        }
        let mut params = Vec::new();
        let from = scope.source(name, &mut params).map_err(|e| anyhow::anyhow!("view {name}: {e}"))?;
        tx.query(&format!("select * from {from} t limit 0"), &params).await.map_err(|e| {
            // The database names a missing column by the server's own alias of the view's query.
            let e = e.to_string();
            let v = crate::views::OUTER;
            let gone = s.views[name].all_fields().map(|(f, _)| f).find(|f| {
                e == format!("no such column: {v}.{f}") || e.starts_with(&format!("column {v}.{f} does not exist"))
            });
            let why = gone.map_or(e, |f| format!("the query gives no column {f}"));
            anyhow::anyhow!("view {name}: {why}")
        })?;
    }
    Ok(())
}

/// Makes way for changes to the tables. `guard` puts back what is taken away here.
pub async fn unguard(tx: &mut Tx, db: &Db) -> Res<()> {
    tx.without_links().await?;
    if db.dialect() == Dialect::Postgres {
        // A migration waits for its locks a little and gives up, instead of stopping everybody behind it.
        tx.batch("set local lock_timeout = '10s'; set local statement_timeout = 0").await?;
        crate::logins::hang_up(tx).await?;
        // Policies hold on to columns, so they go first and come back in `guard`.
        tx.batch(&ddl::policies(&Schema::default(), app_role(db))?).await?;
    } else {
        drop_triggers(tx).await?;
    }
    Ok(())
}

pub async fn guard(tx: &mut Tx, db: &Db, s: &Schema) -> Res<()> {
    if db.dialect() == Dialect::Sqlite {
        let broken = tx.query("select \"table\", count(*) from pragma_foreign_key_check group by 1", &[]).await?;
        if let Some(r) = broken.first() {
            bail!("{} rows of {} link to rows that do not exist", r[1].int(), r[0].text());
        }
    }
    after_tables(tx, db, s).await
}

pub async fn run(db: &Db, old: &Schema, name: &str, m: &Migration) -> Res<Outcome> {
    step(db, old, name, m, None).await
}

/// A migration for what the database already has: only `sql` runs, and the database is taken as it then is. `seen` is
/// the mark of the changes by hand that it says.
pub async fn record(db: &Db, old: &Schema, name: &str, m: &Migration, sql: Vec<String>, seen: String) -> Res<Outcome> {
    step(db, old, name, m, Some((sql, seen))).await
}

async fn step(db: &Db, old: &Schema, name: &str, m: &Migration, given: Option<(Vec<String>, String)>) -> Res<Outcome> {
    let new = m.apply_to(old)?;
    let problems = new.problems();
    if !problems.is_empty() {
        let list: Vec<String> = problems.iter().map(|p| format!("{}: {}", p.at, p.problem)).collect();
        bail!("{}", list.join("\n"));
    }
    let (mut sql, seen) = match given {
        Some((sql, seen)) => (sql, Some(seen)),
        None => (plan(old, m, &new, db.dialect())?, None),
    };
    // Views are no objects of the database, so a change of views alone leaves it be. That is also the way out when a
    // table was changed by hand under a view, as its indexes and policies could not be made again until it is recorded.
    // Asked of the migration, not of the schemas: a column dropped and made again ends at the same schema.
    let views_only = seen.is_none() && views_only(m);
    if views_only {
        sql.clear();
    }
    let start = now_ms();
    let mut tx = db.write(Who::Admin).await?;
    let before = crate::drift::read(&mut tx, db.dialect()).await?;
    let hand = crate::drift::now(&mut tx, db.dialect()).await?;
    match &seen {
        Some(seen) => {
            ensure!(crate::drift::mark(&hand) == *seen, "the database changed since you looked at it")
        }
        None => leave_removed(&mut sql, &hand),
    }
    if !views_only {
        unguard(&mut tx, db).await?;
    }
    change(&mut tx, old, &new, m, &sql, &hand).await?;
    if !views_only {
        guard(&mut tx, db, &new).await.map_err(|e| by_hand(&hand, e))?;
    }
    try_views(&mut tx, db, old, &new, m).await.map_err(|e| match seen {
        Some(_) => anyhow::anyhow!("{e}; delete the view first, then record"),
        None => by_hand(&hand, e),
    })?;
    save_schema(&mut tx, &new).await?;
    if seen.is_some() {
        crate::drift::check_record(&mut tx, db.dialect(), old, &new).await?;
        crate::drift::accept(&mut tx, db.dialect()).await?;
    } else {
        crate::drift::keep(&mut tx, db.dialect(), &before).await?;
    }
    let took_ms = now_ms() - start;
    let body = m.to_toml();
    tx.query(
        "insert into _migrations (name, hash, body, schema, at, took_ms) values ($1, $2, $3, $4, $5, $6)",
        &[
            name.into(),
            crate::crypto::sha(&body).into(),
            body.into(),
            old.to_toml().into(),
            now_ms().into(),
            took_ms.into(),
        ],
    )
    .await?;
    tx.commit().await?;
    Ok(Outcome { took_ms, sql, schema: new })
}

/// An index removed by hand stays removed: making it again would undo that for a migration about something else.
fn leave_removed(sql: &mut Vec<String>, hand: &[crate::drift::Change]) {
    let removed: Vec<String> = hand
        .iter()
        .filter(|c| c.item.kind == "index" && c.now.is_none())
        .map(|c| format!("index if not exists {} on ", ident(&c.item.name)))
        .collect();
    sql.retain(|s| !removed.iter().any(|r| s.contains(r)));
}

/// What a migration does to the data. A trial on a copy runs the same, so it takes as long.
async fn change(
    tx: &mut Tx,
    old: &Schema,
    new: &Schema,
    m: &Migration,
    sql: &[String],
    hand: &[crate::drift::Change],
) -> Res<()> {
    if tx.dialect() == Dialect::Postgres && new.has_vectors() {
        need_pgvector(tx).await?;
    }
    let raw: Vec<String> = m.raw.iter().filter_map(|r| r.sql(tx.dialect())).collect();
    for s in sql {
        let done = if raw.contains(s) { tx.raw(s).await } else { tx.batch(s).await };
        done.with_context(|| s.trim().to_string()).map_err(|e| by_hand(hand, e))?;
    }
    for r in &m.rename_table {
        tx.query(
            "update _files set table_name = $1 where table_name = $2",
            &[r.to.clone().into(), r.from.clone().into()],
        )
        .await?;
    }
    for r in &m.rename_field {
        let sql = "update _files set field = $1 where table_name = $2 and field = $3";
        tx.query(sql, &[r.to.clone().into(), r.table.clone().into(), r.from.clone().into()]).await?;
    }
    for (t, d) in &m.renamed(old)?.tables {
        let now = new.tables.get(t);
        for (f, _) in d.fields.iter().filter(|(_, f)| f.kind == Kind::Files) {
            if now.and_then(|n| n.fields.get(f)).is_some_and(|f| f.kind == Kind::Files) {
                continue;
            }
            // Another field with the same name later must not open them. The sweep removes the content.
            let sql = "update _files set table_name = null, record_id = null, field = null, created_at = 0 where table_name = $1 and field = $2";
            tx.query(sql, &[t.clone().into(), f.clone().into()]).await?;
        }
    }
    crate::history::follow(tx, m, &m.renamed(old)?).await?;
    crate::files::mark(tx, new).await?;
    if tx.dialect() == Dialect::Postgres {
        check_text(tx, old, m).await?;
    }
    Ok(())
}

/// What was changed by hand may be what stands in the way.
fn by_hand(hand: &[crate::drift::Change], e: anyhow::Error) -> anyhow::Error {
    if hand.is_empty() {
        return e;
    }
    let what: Vec<String> = hand.iter().map(crate::drift::Change::text).collect();
    anyhow::anyhow!(
        "{}. Changed by hand: {}; record or revert it first, in the studio under Changes",
        e.root_cause(),
        what.join(", ")
    )
}

/// The SQL of a migration and how long writes would wait for it, or why that cannot be said.
type Measured = (Vec<String>, Result<i64, String>);

/// Runs the migration on a copy of the data, so the database in use stays as it is.
pub async fn measure(db: &Db, old: &Schema, m: &Migration, data: &Path) -> Res<Measured> {
    // Writes do not wait for views, and a view is tried by reading: no copy is needed.
    if views_only(m) {
        let mut tx = db.read(Who::Admin).await?;
        if let Err(e) = try_views(&mut tx, db, old, &m.apply_to(old)?, m).await {
            drop(tx);
            // SQLite looks for changes by hand only where it may write.
            let hand = crate::drift::now(&mut db.write(Who::Admin).await?, db.dialect()).await?;
            return Err(by_hand(&hand, e));
        }
        return Ok((vec![], Ok(0)));
    }
    let Db::Sqlite(lite) = db else { return measure_postgres(db, old, m).await };
    // Readable data, so it goes with the folder, also after a crash.
    let tmp = crate::backup::Tmp::new(data)?;
    // A full disk would stop the writes of the database in use as well.
    let disk = rustix::fs::statvfs(data)?;
    let (free, need) = (disk.f_bavail * disk.f_frsize, 3 * lite.size()?);
    ensure!(free > need, "a check needs {} MB of free disk for a copy of the database", need >> 20);
    let path = tmp.0.join("check.db");
    let path = path.to_str().context("the path is not text")?;
    lite.copy_to(path.as_ref())?;
    let copy = Db::open(path, &[]).await?;
    let start = now_ms();
    let done = run(&copy, old, "check", m).await?;
    Ok((done.sql, Ok(now_ms() - start)))
}

/// The login of a project may not make databases, so the tables are copied into a schema of a transaction that is
/// never committed: nobody else sees it, and writes go on. Rules and triggers are not made on the copy.
async fn measure_postgres(db: &Db, old: &Schema, m: &Migration) -> Res<Measured> {
    let new = m.apply_to(old)?;
    let mut sql = plan(old, m, &new, Dialect::Postgres)?;
    // The copy is in the database in use, so SQL of your own could reach past it and hold the real tables.
    if m.raw.iter().any(|r| r.sql(Dialect::Postgres).is_some()) {
        return Ok((sql, Err("SQL of your own is not tried on Postgres".into())));
    }
    let mut tx = db.write(Who::Admin).await?;
    // All tables as of one moment: else the copy can hold a row and miss the one it links to.
    tx.batch(
        "set transaction isolation level repeatable read; set local statement_timeout = 0; set local lock_timeout = '10s'",
    )
    .await?;
    let hand = crate::drift::now(&mut tx, Dialect::Postgres).await?;
    leave_removed(&mut sql, &hand);
    // A copy that cannot be made says nothing about the migration.
    if let Err(e) = copy_tables(&mut tx, old).await {
        return Ok((sql, Err(format!("the copy could not be made: {}", e.root_cause()))));
    }
    let start = now_ms();
    change(&mut tx, old, &new, m, &sql, &hand).await?;
    try_views(&mut tx, db, old, &new, m).await.map_err(|e| by_hand(&hand, e))?;
    Ok((sql, Ok(now_ms() - start)))
}

/// Copies the tables a migration writes, those of the schema and two of the service, and puts them first on the path.
/// What was made by hand beside them stays out. Constraints come after the rows, so that `not valid` stays so.
async fn copy_tables(tx: &mut Tx, old: &Schema) -> Res<()> {
    let names: Vec<&str> = old.tables.keys().map(String::as_str).chain(["_files", "_history"]).collect();
    let ours = names.iter().map(|n| quote(n)).collect::<Vec<_>>().join(", ");
    let mine = |c: &str| format!("{c}.relnamespace = 'public'::regnamespace and {c}.relname in ({ours})");
    // Read while `public` is on the path, so that the definitions name no schema.
    let tables = format!(
        "select c.oid::regclass::text, string_agg(quote_ident(a.attname), ', ' order by a.attnum), c.relname::text
         from pg_class c join pg_attribute a
           on a.attrelid = c.oid and a.attnum > 0 and not a.attisdropped and a.attgenerated = ''
         where c.relkind = 'r' and {} group by c.oid order by c.oid",
        mine("c")
    );
    let tables = tx.query(&tables, &[]).await?;
    let gone: Vec<&str> = names.into_iter().filter(|n| !tables.iter().any(|r| r[2].text() == *n)).collect();
    ensure!(gone.is_empty(), "{} was changed by hand", gone.join(", "));
    // A unique index that a failed build left invalid holds nothing: it is copied under its name, not unique.
    let indexes = format!(
        "select case when i.indisvalid then pg_get_indexdef(i.indexrelid)
           else replace(pg_get_indexdef(i.indexrelid), 'CREATE UNIQUE INDEX', 'CREATE INDEX') end
         from pg_index i join pg_class c on c.oid = i.indrelid where {}",
        mine("c")
    );
    let indexes = tx.query(&indexes, &[]).await?;
    let constraints = format!(
        "select k.conrelid::regclass::text, quote_ident(k.conname), pg_get_constraintdef(k.oid)
         from pg_constraint k join pg_class a on a.oid = k.conrelid left join pg_class b on b.oid = k.confrelid
         where {} and (k.contype = 'c' or k.contype = 'f' and {})",
        mine("a"),
        mine("b")
    );
    let constraints = tx.query(&constraints, &[]).await?;
    tx.batch("create schema _velesdb_copy; set local search_path = _velesdb_copy, public").await?;
    // ponytail: every table of the schema is copied, with as much disk and log as its rows take; copy what the
    // migration touches when a large database makes a check too slow.
    for r in &tables {
        let (t, columns) = (r[0].text(), r[1].text());
        let fill = format!(
            "create table {t} (like public.{t} including all excluding indexes excluding constraints);
             insert into {t} ({columns}) overriding system value select {columns} from only public.{t}"
        );
        tx.batch(&fill).await.map_err(|e| anyhow::anyhow!("{t}: {e}"))?;
    }
    for r in &indexes {
        tx.batch(&r[0].text().replacen(" ON public.", " ON ", 1)).await?;
    }
    for r in &constraints {
        let (t, add) = (r[0].text(), format!("add constraint {} {}", r[1].text(), r[2].text()));
        tx.batch(&format!("alter table {t} {add}")).await.map_err(|e| anyhow::anyhow!("{t}: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema(extra: &str) -> Schema {
        Schema::from_toml(&format!("[tables.visits.fields]\ntitle = {{ type = \"text\" }}\n{extra}")).unwrap()
    }

    #[test]
    fn a_diff_leads_to_the_new_schema_and_back() {
        let old = schema("price = { type = \"float\" }\nold = { type = \"text\" }");
        let mut new = schema("price = { type = \"decimal\" }\nnote = { type = \"text\" }");
        new.tables.get_mut("visits").unwrap().rules.read = Some("true".into());
        let r = RenameField { table: "visits".into(), from: "old".into(), to: "note".into() };
        let m = Migration::diff(&old, &new, vec![], vec![r]).unwrap();
        assert!(m.drop_field.is_empty() && m.add_field.is_empty() && m.change_field.len() == 1);
        assert_eq!(Migration::from_toml(&m.to_toml()).unwrap(), m);
        assert_eq!(m.apply_to(&old).unwrap(), new);
        let back = m.undo(&old, &new).unwrap();
        assert_eq!(back.apply_to(&new).unwrap(), old);
    }

    #[test]
    fn a_value_that_does_not_fit_is_an_error() {
        let (text, int, dec) = (Field::of(Kind::Text), Field::of(Kind::Int), Field::of(Kind::Decimal));
        assert_eq!(convert(&text, &int, &"42".into()), Ok(Val::Int(42)));
        assert!(convert(&text, &int, &"abc".into()).is_err());
        assert_eq!(convert(&text, &dec, &"1.5".into()), Ok(Val::Text("1.50".into())));
        assert!(convert(&text, &dec, &"1.005".into()).is_err());
        assert_eq!(convert(&dec, &text, &Val::Int(150)), Ok("1.50".into()));
        assert_eq!(convert(&dec, &int, &Val::Int(200)), Ok(Val::Int(2)));
    }
}
