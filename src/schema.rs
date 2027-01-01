use crate::expr::{self, Expr};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const SYSTEM_FIELDS: [&str; 3] = ["id", "created_at", "updated_at"];
pub const USERS: &str = "users";
pub const USER_FIELDS: [&str; 4] = ["email", "name", "role", "verified"];

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schema {
    #[serde(default)]
    pub roles: BTreeMap<String, Role>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub channels: BTreeMap<String, Channel>,
    #[serde(default)]
    pub tables: BTreeMap<String, Table>,
    /// Queries that are read like tables. A view has `sql` and `fields`, and nobody writes to it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub views: BTreeMap<String, Table>,
}

/// Live messages without a table. The rules see only `auth`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub say: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Role {
    #[serde(default)]
    pub can: Vec<String>,
    #[serde(default)]
    pub mfa: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Table {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    /// Only a view has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sql: Option<String>,
    #[serde(default, skip_serializing_if = "Rules::is_empty")]
    pub rules: Rules,
    #[serde(default)]
    pub fields: IndexMap<String, Field>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub indexes: Vec<Index>,
    #[serde(default, skip_serializing_if = "Options::is_empty")]
    pub options: Options,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Options {
    /// Fields `search` looks into by words. Without them it looks for a part of a text in every field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub search: Vec<String>,
    /// Days a deleted row can be brought back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash: Option<i64>,
    /// Days old versions of a row are kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<i64>,
    /// A filter. Rows it finds are deleted every hour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expire: Option<String>,
}

impl Options {
    pub fn is_empty(&self) -> bool {
        *self == Options::default()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete: Option<String>,
}

impl Rules {
    pub fn is_empty(&self) -> bool {
        *self == Rules::default()
    }
    pub fn get(&self, a: Action) -> Option<&str> {
        match a {
            Action::Read => &self.read,
            Action::Create => &self.create,
            Action::Update => &self.update,
            Action::Delete => &self.delete,
        }
        .as_deref()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Read,
    Create,
    Update,
    Delete,
}

impl Action {
    pub const ALL: [Action; 4] = [Action::Read, Action::Create, Action::Update, Action::Delete];
    pub fn name(self) -> &'static str {
        match self {
            Action::Read => "read",
            Action::Create => "create",
            Action::Update => "update",
            Action::Delete => "delete",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Index {
    pub fields: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub unique: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Text,
    Email,
    Url,
    Int,
    Float,
    Decimal,
    Bool,
    Datetime,
    Date,
    Json,
    Choice,
    Choices,
    Link,
    Point,
    Files,
    Time,
    Uuid,
    Markdown,
    Vector,
}

/// When the server fills a field itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Auto {
    Create,
    Update,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum OnDelete {
    #[default]
    Block,
    Clear,
    Cascade,
}

fn is_false(b: &bool) -> bool {
    !*b
}
fn is_block(o: &OnDelete) -> bool {
    *o == OnDelete::Block
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    #[serde(rename = "type")]
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub required: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub unique: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<u32>,
    /// How many numbers a vector holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    /// A regular expression that fits the whole text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// A condition on the row, checked by the server on every write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    /// An expression on the row that the database keeps up to date.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computed: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto: Option<Auto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(default, skip_serializing_if = "is_block")]
    pub on_delete: OnDelete,
    #[serde(default, skip_serializing_if = "is_false")]
    pub hidden: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub personal: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write: Option<String>,
}

impl Field {
    pub fn of(kind: Kind) -> Field {
        Field { kind, ..Field::default() }
    }
    pub fn scale(&self) -> u32 {
        self.scale.unwrap_or(2)
    }
    /// The server or the database gives the value, never the caller.
    pub fn made_here(&self) -> bool {
        self.computed.is_some() || self.auto.is_some()
    }
    /// The type alone, for values that were checked before or are not checked at all.
    pub fn loose(&self) -> Field {
        Field { required: false, min: None, max: None, choices: vec![], pattern: None, ..self.clone() }
    }
    /// The same for what a database holds already: it may be older than the type of its field.
    pub fn stored(&self) -> Field {
        let text = matches!(self.kind, Kind::Email | Kind::Url | Kind::Time | Kind::Uuid);
        Field { kind: if text { Kind::Text } else { self.kind }, ..self.loose() }
    }
    pub fn is_text(&self) -> bool {
        matches!(self.kind, Kind::Text | Kind::Email | Kind::Url | Kind::Markdown)
    }
}

pub fn system_field(name: &str) -> Option<Field> {
    match name {
        "id" => Some(Field { required: true, ..Field::of(Kind::Text) }),
        "created_at" | "updated_at" => Some(Field { required: true, ..Field::of(Kind::Datetime) }),
        _ => None,
    }
}

impl Table {
    pub fn field(&self, name: &str) -> Option<Field> {
        system_field(name).filter(|_| self.has_system(name)).or_else(|| self.fields.get(name).cloned())
    }
    /// A view has only the `id` of them, the others it declares when its query gives them.
    fn has_system(&self, name: &str) -> bool {
        self.sql.is_none() || name == "id"
    }
    /// The fields that decide an expression on the row: a computed one stands for those it is made of.
    pub fn sources(&self, src: &str) -> BTreeSet<String> {
        let reads = expr::parse(src).map(|e| e.reads()).unwrap_or_default();
        reads.iter().flat_map(|n| self.field_sources(n)).collect()
    }
    pub fn field_sources(&self, name: &str) -> BTreeSet<String> {
        match self.fields.get(name).and_then(|f| f.computed.as_deref()) {
            Some(src) => expr::parse(src).map(|e| e.reads()).unwrap_or_default(),
            None => [name.to_string()].into(),
        }
    }
    pub fn unique_keys(&self) -> impl Iterator<Item = Vec<&String>> {
        let single = self.fields.iter().filter(|(_, f)| f.unique).map(|(n, _)| vec![n]);
        single.chain(self.indexes.iter().filter(|i| i.unique).map(|i| i.fields.iter().collect()))
    }
    pub fn key_sources(&self, key: &[&String]) -> BTreeSet<String> {
        key.iter().flat_map(|n| self.field_sources(n)).collect()
    }
    pub fn unique_sources(&self) -> impl Iterator<Item = BTreeSet<String>> {
        self.unique_keys().map(|k| self.key_sources(&k))
    }
    pub fn all_fields(&self) -> impl Iterator<Item = (String, Field)> + '_ {
        SYSTEM_FIELDS
            .iter()
            .filter(|n| self.has_system(n))
            .map(|n| (n.to_string(), system_field(n).expect("system field")))
            .chain(self.fields.iter().map(|(n, f)| (n.clone(), f.clone())))
    }
}

// Postgres cuts names at 63 bytes, and "table.column" must fit.
pub const MAX_NAME: usize = 28;
/// What a column of pgvector can hold.
const MAX_DIMENSIONS: u32 = 16_000;

pub fn valid_name(n: &str) -> bool {
    n.len() <= MAX_NAME
        && n.starts_with(|c: char| c.is_ascii_lowercase())
        && n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Problem {
    pub at: String,
    pub problem: String,
}

impl Schema {
    /// A table or a view: what can be read by its name.
    pub fn shape(&self, name: &str) -> Option<&Table> {
        self.tables.get(name).or_else(|| self.views.get(name))
    }
    pub fn is_personal(&self, table: &str) -> bool {
        self.tables.get(table).is_some_and(|t| t.fields.values().any(|f| f.personal))
    }
    pub fn has_vectors(&self) -> bool {
        self.tables.values().any(|t| t.fields.values().any(|f| f.kind == Kind::Vector))
    }
    /// A schema with the `users` table every project has.
    pub fn base() -> Schema {
        let mut s = Schema::default();
        s.add_users();
        for r in ["admin", "user"] {
            s.roles.insert(r.into(), Role::default());
        }
        s
    }

    fn add_users(&mut self) {
        let t = self.tables.entry(USERS.into()).or_insert_with(|| Table {
            rules: Rules { read: Some("record.id == auth.id".into()), ..Rules::default() },
            ..Table::default()
        });
        let own = [
            ("email", Field { unique: true, personal: true, ..Field::of(Kind::Email) }),
            ("name", Field { personal: true, ..Field::of(Kind::Text) }),
            ("role", Field { required: true, default: Some("user".into()), ..Field::of(Kind::Text) }),
            ("verified", Field { required: true, default: Some(false.into()), ..Field::of(Kind::Bool) }),
        ];
        for (k, (n, f)) in own.into_iter().enumerate() {
            if !t.fields.contains_key(n) {
                t.fields.shift_insert(k.min(t.fields.len()), n.into(), f);
            }
        }
    }

    pub fn from_toml(src: &str) -> anyhow::Result<Schema> {
        let mut s: Schema = toml::from_str(src)?;
        s.add_users();
        Ok(s)
    }

    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).expect("a schema is always valid TOML")
    }

    /// User fields that rules read through `auth.*`; a person may not change them on their own row.
    pub fn trusted_user_fields(&self) -> Vec<String> {
        let mut out: Vec<String> = vec!["role".into(), "verified".into(), "email".into()];
        let mut scan = |src: &str| {
            if let Ok(e) = expr::parse(src) {
                e.walk(&mut |e| {
                    if let Expr::Path(p) = e
                        && p[0] == "auth"
                        && p.len() > 1
                        && !out.contains(&p[1])
                    {
                        out.push(p[1].clone());
                    }
                });
            }
        };
        for t in self.tables.values() {
            Action::ALL.iter().filter_map(|a| t.rules.get(*a)).for_each(&mut scan);
            t.fields.values().flat_map(|f| [&f.read, &f.write]).flatten().for_each(|r| scan(r));
        }
        self.channels.values().flat_map(|c| [&c.listen, &c.say]).flatten().for_each(|r| scan(r));
        // Whoever writes the source of a computed field writes the field.
        let users = self.tables.get(USERS);
        let from = |n: &String| users?.fields.get(n)?.computed.as_ref().and_then(|c| expr::parse(c).ok());
        let sources: Vec<String> = out.iter().filter_map(from).flat_map(|e| e.reads()).collect();
        out.extend(sources);
        out
    }

    pub fn problems(&self) -> Vec<Problem> {
        let mut out = Vec::new();
        let mut bad = |at: String, p: &str| out.push(Problem { at, problem: p.into() });
        for (r, role) in &self.roles {
            if !valid_name(r) {
                bad(format!("roles.{r}"), "names are up to 28 lowercase letters, digits and _");
            }
            let odd = |c: char| !(c.is_ascii_alphanumeric() || "_-.:*".contains(c));
            if role.can.iter().any(|c| c.is_empty() || c.contains(odd)) {
                bad(format!("roles.{r}.can"), "is a list like visits:assign");
            }
        }
        for c in self.channels.keys() {
            if !valid_name(c) {
                bad(format!("channels.{c}"), "names are up to 28 lowercase letters, digits and _");
            }
        }
        // Rules can be read without good names here, but not without good tables.
        let around = out.len();
        let mut bad = |at: String, p: &str| out.push(Problem { at, problem: p.into() });
        for (tn, t) in &self.tables {
            if !valid_name(tn) {
                bad(tn.clone(), "names are up to 28 lowercase letters, digits and _");
            }
            // Inside a view this name would stand for the reader's part of another table.
            if tn.starts_with(crate::views::SHADOW) {
                bad(tn.clone(), "names that begin with velesdbshadow_ are taken");
            }
            for (n, f) in &t.fields {
                let at = format!("{tn}.{n}");
                if !valid_name(n) {
                    bad(at.clone(), "names are up to 28 lowercase letters, digits and _");
                }
                if SYSTEM_FIELDS.contains(&n.as_str()) {
                    bad(at.clone(), "this field always exists, do not define it");
                }
                if f.kind == Kind::Point && ["_lon", "_lat"].iter().any(|s| t.fields.contains_key(&format!("{n}{s}"))) {
                    bad(at.clone(), "a point keeps its columns in _lon and _lat, those names are taken");
                }
                match (f.kind, &f.to) {
                    (Kind::Link, None) => bad(at.clone(), "a link needs `to`"),
                    (Kind::Link, Some(to)) if !self.tables.contains_key(to) => {
                        bad(at.clone(), &format!("no table {to}"));
                    }
                    (k, Some(_)) if k != Kind::Link => bad(at.clone(), "only a link has `to`"),
                    _ => {}
                }
                if f.hidden && f.required && f.default.is_none() && t.rules.create.is_some() {
                    bad(at.clone(), "people cannot fill a hidden field, so it needs a default or must not be required");
                }
                if f.kind == Kind::Link && f.required && f.on_delete == OnDelete::Clear {
                    bad(at.clone(), "a required link cannot be cleared on delete");
                }
                if matches!(f.kind, Kind::Choice) && f.choices.is_empty() {
                    bad(at.clone(), "a choice needs `choices`");
                }
                if f.scale.is_some() && f.kind != Kind::Decimal {
                    bad(at.clone(), "only a decimal has `scale`");
                }
                match (f.kind, f.dimensions) {
                    (Kind::Vector, Some(1..=MAX_DIMENSIONS)) => {}
                    (Kind::Vector, _) => bad(at.clone(), "a vector needs `dimensions` from 1 to 16000"),
                    (_, Some(_)) => bad(at.clone(), "only a vector has `dimensions`"),
                    _ => {}
                }
                if f.scale() > 9 {
                    bad(at.clone(), "scale is at most 9");
                }
                if f.pattern.is_some() && !f.is_text() {
                    bad(at.clone(), "only text has a `pattern`");
                }
                if let Some(Err(e)) = f.pattern.as_deref().map(crate::value::pattern) {
                    bad(format!("{at}.pattern"), &e);
                }
                match (f.auto, f.kind) {
                    (None, _) | (Some(_), Kind::Datetime) | (Some(Auto::Create), Kind::Uuid) => {}
                    _ => bad(at.clone(), "`auto` is for a datetime, and `create` also for a uuid"),
                }
                if f.made_here()
                    && (f.default.is_some() || f.write.is_some() || f.computed.is_some() == f.auto.is_some())
                    || f.computed.is_some() && (f.required || f.check.is_some() || f.pattern.is_some())
                {
                    bad(at.clone(), "nobody writes this field, so it takes no default, check or write rule");
                }
                let plain = matches!(f.kind, Kind::Text | Kind::Int | Kind::Float | Kind::Decimal | Kind::Bool);
                if f.computed.is_some() && !plain {
                    bad(at.clone(), "a computed field is text, int, float, decimal or bool");
                }
                if f.unique && matches!(f.kind, Kind::Json | Kind::Choices | Kind::Point | Kind::Files | Kind::Vector) {
                    bad(at.clone(), "this type cannot be unique");
                }
                if let Some(d) = &f.default
                    && let Err(e) = crate::value::check(f, d)
                {
                    bad(format!("{at}.default"), &e.to_string());
                }
            }
            for ix in &t.indexes {
                for n in &ix.fields {
                    match t.field(n) {
                        None => bad(tn.clone(), &format!("index on an unknown field {n}")),
                        Some(f) if matches!(f.kind, Kind::Json | Kind::Choices | Kind::Files | Kind::Vector) => {
                            bad(tn.clone(), &format!("{n} cannot be indexed"));
                        }
                        _ => {}
                    }
                }
                if ix.fields.is_empty() {
                    bad(tn.clone(), "an index without fields");
                }
            }
            if !t.options.search.is_empty() && t.fields.contains_key("rowid") {
                bad(format!("{tn}.options.search"), "does not work next to a field named rowid");
            }
            for n in &t.options.search {
                let fine = |f: &Field| {
                    (f.is_text() || f.kind == Kind::Choice) && f.computed.is_none() && !f.hidden && f.read.is_none()
                };
                // SQLite keeps this name for itself.
                if n == "rank" || !t.fields.get(n).is_some_and(fine) {
                    bad(format!("{tn}.options.search"), &format!("{n} is not an open field with text"));
                }
            }
            for (n, d) in [("trash", t.options.trash), ("history", t.options.history)] {
                if d.is_some_and(|d| !(1..=3650).contains(&d)) {
                    bad(format!("{tn}.options.{n}"), "is from 1 to 3650 days");
                }
            }
            if tn == USERS && t.options.trash.is_some() {
                bad(format!("{tn}.options.trash"), "a deleted person is gone for good");
            }
            if t.sql.is_some() {
                bad(format!("{tn}.sql"), "only a view has `sql`");
            }
        }
        for (vn, v) in &self.views {
            let at = format!("views.{vn}");
            if !valid_name(vn) {
                bad(at.clone(), "names are up to 28 lowercase letters, digits and _");
            }
            if self.tables.contains_key(vn) {
                bad(at.clone(), "a table has this name");
            }
            if !v.rules.is_empty() || !v.indexes.is_empty() || !v.options.is_empty() {
                bad(at.clone(), "a view has `sql`, `fields` and `note`: the rules of its tables apply");
            }
            match v.sql.as_deref().map(|src| crate::views::parse(self, src, crate::sql::Dialect::Postgres)) {
                None => bad(at.clone(), "a view needs `sql`"),
                Some(Err(e)) => bad(format!("{at}.sql"), &e),
                Some(Ok(_)) => {}
            }
            for (n, f) in &v.fields {
                if !valid_name(n) || n == "id" {
                    bad(format!("{at}.{n}"), "is a name of small letters, and `id` always exists");
                }
                let only = Field { note: f.note.clone(), scale: f.scale, ..Field::of(f.kind) };
                if *f != only || !crate::views::fits(f.kind) {
                    bad(
                        format!("{at}.{n}"),
                        "a field of a view has a type, a scale and a note: text, markdown, email, url, uuid, int, float, decimal, bool, datetime, date, time or json",
                    );
                }
                if f.scale.is_some_and(|s| f.kind != Kind::Decimal || s > 9) {
                    bad(format!("{at}.{n}"), "only a decimal has `scale`, at most 9");
                }
            }
        }
        if let Some(u) = self.tables.get(USERS) {
            for n in USER_FIELDS {
                if !u.fields.contains_key(n) {
                    bad(format!("users.{n}"), "this field is needed for signing in");
                }
            }
        }
        if out.len() == around {
            out.extend(crate::sql::rule_problems(self));
        }
        out
    }
}
