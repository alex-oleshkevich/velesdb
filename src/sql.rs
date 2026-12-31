use crate::expr::{self, Expr, Op};
use crate::schema::{Action, Field, Kind, Problem, Schema, Table, USERS};
use crate::value::{self, Row, Val, scaled, unscaled};
use serde_json::Value as Json;
use std::collections::BTreeSet;

/// The largest decimal a field holds, without its point.
const MOST: i64 = 999_999_999_999_999_999;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Sqlite,
    Postgres,
}

/// Who asks. `None` as `id` is a visitor who did not sign in.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Auth {
    pub id: Option<String>,
    pub role: String,
    /// The row of the person in `users`.
    pub user: Row,
    /// When the person last proved who they are, in milliseconds.
    pub sudo_at: i64,
}

#[derive(Clone, Copy)]
pub enum AuthSrc<'a> {
    Values(&'a Auth),
    /// Read from the settings of the Postgres transaction.
    Session,
    /// The person behind a login of Postgres, inside a view: its owner reads the tables.
    Login,
}

/// Where the columns of a record come from.
#[derive(Clone)]
pub enum Base<'a> {
    Alias(String),
    Row(&'a Row),
    Linked { table: String, id: String },
}

pub enum Params<'p> {
    Bound(&'p mut Vec<Val>),
    /// Policies and triggers cannot have parameters, so literals are written into the text.
    Inline,
}

#[derive(Clone)]
pub struct Env<'a> {
    pub table: String,
    pub record: Option<Base<'a>>,
    pub next: Option<Base<'a>>,
    /// A filter written by a caller: plain names are fields, and only what the caller may read is seen.
    pub filter: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ty {
    Null,
    Bool,
    Text,
    Int,
    Float,
    Dec(u32),
    Time,
    Date,
    Clock,
    Json,
    List,
    Point,
    Vector,
}

pub struct Compiler<'a, 'p> {
    pub schema: &'a Schema,
    pub dialect: Dialect,
    pub auth: AuthSrc<'a>,
    pub params: Params<'p>,
    /// The caller is an administrator: read rules are not added to links in filters.
    pub bypass: bool,
    /// Personal fields may not be asked about.
    pub veil: bool,
    /// Permissions of a server key or a function: a link must not lead to a table they do not name.
    pub can: Option<&'a crate::functions::Can>,
}

type Res<T> = Result<T, String>;

pub fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}
pub fn ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

pub fn ty(f: &Field) -> Ty {
    match f.kind {
        Kind::Text | Kind::Email | Kind::Url | Kind::Choice | Kind::Link | Kind::Uuid | Kind::Markdown => Ty::Text,
        Kind::Time => Ty::Clock,
        Kind::Int => Ty::Int,
        Kind::Float => Ty::Float,
        Kind::Decimal => Ty::Dec(f.scale()),
        Kind::Bool => Ty::Bool,
        Kind::Datetime => Ty::Time,
        Kind::Date => Ty::Date,
        Kind::Json => Ty::Json,
        Kind::Choices | Kind::Files => Ty::List,
        Kind::Point => Ty::Point,
        Kind::Vector => Ty::Vector,
    }
}

/// Physical columns of a field.
pub fn columns(name: &str, f: &Field) -> Vec<String> {
    if f.kind == Kind::Point { vec![format!("{name}_lon"), format!("{name}_lat")] } else { vec![name.into()] }
}

fn cast(t: Ty) -> &'static str {
    match t {
        Ty::Bool => "::bool",
        Ty::Int => "::int8",
        Ty::Float | Ty::Point => "::float8",
        Ty::Dec(_) => "::text::numeric",
        Ty::Time => "::text::timestamptz",
        Ty::Date => "::text::date",
        Ty::Json | Ty::List => "::text::jsonb",
        Ty::Vector => "::text::extensions.vector",
        Ty::Text | Ty::Clock | Ty::Null => "::text",
    }
}

pub fn seconds(s: &str) -> Res<i64> {
    let bad = || format!("\"{s}\" is not a duration like 10m, 2h or 7d");
    let unit = s.chars().last().ok_or_else(bad)?;
    let n: i64 = s[..s.len() - unit.len_utf8()].parse().map_err(|_| bad())?;
    let k = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        'd' => 86_400,
        'w' => 604_800,
        _ => return Err(bad()),
    };
    n.checked_mul(k).filter(|v| (0..=3_155_760_000).contains(v)).ok_or_else(bad)
}

impl<'a> Compiler<'a, '_> {
    fn pg(&self) -> bool {
        self.dialect == Dialect::Postgres
    }

    pub fn bind(&mut self, v: Val, t: Ty) -> String {
        let v = match (t, v) {
            (Ty::Dec(s), Val::Text(n)) if !self.pg() => scaled(&n, s).map_or(Val::Null, Val::Int),
            (_, v) => v,
        };
        match &mut self.params {
            Params::Bound(p) => {
                p.push(v);
                format!("${}{}", p.len(), if self.dialect == Dialect::Postgres { cast(t) } else { "" })
            }
            Params::Inline => {
                let raw = match v {
                    Val::Null => "null".into(),
                    Val::Bool(b) if self.dialect == Dialect::Sqlite => i64::from(b).to_string(),
                    Val::Bool(b) => b.to_string(),
                    Val::Int(n) => n.to_string(),
                    Val::Float(n) => format!("{n:?}"),
                    Val::Text(s) => quote(&s),
                };
                if self.dialect == Dialect::Postgres { format!("({raw}){}", cast(t)) } else { raw }
            }
        }
    }

    pub fn condition(&mut self, e: &Expr, env: &Env<'a>) -> Res<String> {
        match self.expr(e, env, None)? {
            (sql, Ty::Bool) => Ok(sql),
            _ => Err("must be a condition, true or false".into()),
        }
    }

    pub fn parse_condition(&mut self, src: &str, env: &Env<'a>) -> Res<String> {
        let e = expr::parse(src).map_err(|e| e.to_string())?;
        self.condition(&e, env)
    }

    fn expr(&mut self, e: &Expr, env: &Env<'a>, hint: Option<Ty>) -> Res<(String, Ty)> {
        match e {
            Expr::Null => Ok(("null".into(), Ty::Null)),
            Expr::Bool(b) => Ok((if *b { "(1=1)" } else { "(1=0)" }.into(), Ty::Bool)),
            Expr::Num(n) => self.number(n, hint),
            Expr::Text(s) => match hint {
                Some(Ty::Time) => Ok((self.bind(value::norm_time(s)?.into(), Ty::Time), Ty::Time)),
                Some(Ty::Date) => Ok((self.bind(value::norm_date(s)?.into(), Ty::Date), Ty::Date)),
                Some(Ty::Clock) => Ok((self.bind(value::norm_clock(s)?.into(), Ty::Clock), Ty::Clock)),
                Some(Ty::Dec(k)) => {
                    let n = unscaled(scaled(s, k)?, k);
                    Ok((self.bind(n.into(), Ty::Dec(k)), Ty::Dec(k)))
                }
                _ => Ok((self.bind(s.into(), Ty::Text), Ty::Text)),
            },
            Expr::List(_) => Err("a list can only stand after `in`".into()),
            Expr::Path(p) => self.path(p, env, hint),
            Expr::Not(e) => Ok((format!("(not {})", self.condition(e, env)?), Ty::Bool)),
            Expr::Call(n, a) => self.call(n, a, env, hint),
            Expr::Bin(op, a, b) => self.binary(*op, a, b, env),
        }
    }

    fn number(&mut self, n: &str, hint: Option<Ty>) -> Res<(String, Ty)> {
        match hint {
            Some(Ty::Dec(k)) => {
                let n = unscaled(scaled(n, k)?, k);
                Ok((self.bind(n.into(), Ty::Dec(k)), Ty::Dec(k)))
            }
            Some(Ty::Float) => self.float(n),
            _ if n.contains('.') => self.float(n),
            _ => {
                let v: i64 = n.parse().map_err(|_| "the number is too large")?;
                Ok((self.bind(v.into(), Ty::Int), Ty::Int))
            }
        }
    }

    fn float(&mut self, n: &str) -> Res<(String, Ty)> {
        let v: f64 = n.parse().map_err(|_| "not a number")?;
        Ok((self.bind(Val::Float(v), Ty::Float), Ty::Float))
    }

    fn as_float(&self, sql: &str, t: Ty) -> Res<String> {
        Ok(match (t, self.dialect) {
            (Ty::Float, _) => sql.into(),
            (Ty::Int, Dialect::Sqlite) => format!("({sql} * 1.0)"),
            (Ty::Dec(k), Dialect::Sqlite) => format!("({sql} / {:.1})", 10f64.powi(k as i32)),
            (Ty::Int | Ty::Dec(_), Dialect::Postgres) => format!("({sql})::float8"),
            _ => return Err("must be a number".into()),
        })
    }

    fn binary(&mut self, op: Op, a: &Expr, b: &Expr, env: &Env<'a>) -> Res<(String, Ty)> {
        if matches!(op, Op::And | Op::Or) {
            let word = if op == Op::And { "and" } else { "or" };
            return Ok((format!("({} {word} {})", self.condition(a, env)?, self.condition(b, env)?), Ty::Bool));
        }
        if op == Op::Has {
            return self.binary(Op::In, b, a, env);
        }
        if op == Op::In {
            return self.contains(a, b, env);
        }
        let literal = |e: &Expr| matches!(e, Expr::Num(_) | Expr::Text(_) | Expr::Call(..));
        let ((sa, ta), (sb, tb)) = if literal(a) && !literal(b) {
            let right = self.expr(b, env, None)?;
            (self.expr(a, env, Some(right.1))?, right)
        } else {
            let left = self.expr(a, env, hint_of(b))?;
            let right = self.expr(b, env, Some(left.1))?;
            (left, right)
        };
        if ta == Ty::Null || tb == Ty::Null {
            let sql = if ta == Ty::Null { sb } else { sa };
            return match op {
                Op::Eq => Ok((format!("({sql} is null)"), Ty::Bool)),
                Op::Ne => Ok((format!("({sql} is not null)"), Ty::Bool)),
                _ => Err(format!("null cannot be used with {op}")),
            };
        }
        if op == Op::Add && ta == Ty::Text && tb == Ty::Text {
            return Ok((format!("({sa} || {sb})"), Ty::Text));
        }
        if matches!(op, Op::Add | Op::Sub | Op::Mul | Op::Div) {
            let whole = ta == Ty::Int && tb == Ty::Int && op != Op::Div;
            let money = matches!((ta, tb), (Ty::Dec(x), Ty::Dec(y)) if x == y) && matches!(op, Op::Add | Op::Sub);
            // What does not fit becomes the last number that does. An error would close a whole list because of one row,
            // and tell about numbers the caller may not see.
            if whole || money {
                let most = unscaled(MOST, if let Ty::Dec(k) = ta { k } else { 0 });
                let sql = match (self.dialect, whole) {
                    (Dialect::Sqlite, true) => format!("cast({sa} {op} {sb} as integer)"),
                    (Dialect::Sqlite, false) => format!("max(min({sa} {op} {sb}, {MOST}), -{MOST})"),
                    (Dialect::Postgres, true) => format!("velesdb.whole({sa}::numeric {op} {sb}::numeric)"),
                    (Dialect::Postgres, false) => format!("velesdb.money({sa} {op} {sb}, {most})"),
                };
                return Ok((sql, ta));
            }
            let (x, y) = (self.as_float(&sa, ta)?, self.as_float(&sb, tb)?);
            let y = if op == Op::Div { format!("nullif({y}, 0)") } else { y };
            let sql = match (self.dialect, op) {
                (Dialect::Sqlite, _) => format!("max(min({x} {op} {y}, {max:e}), -{max:e})", max = f64::MAX),
                (_, Op::Add) => format!("velesdb.plus({x}, {y})"),
                (_, Op::Sub) => format!("velesdb.plus({x}, -({y}))"),
                (_, Op::Mul) => format!("velesdb.times({x}, {y})"),
                _ => format!("velesdb.over({x}, {y})"),
            };
            return Ok((sql, Ty::Float));
        }
        let sign = match op {
            Op::Eq => "=",
            Op::Ne => "<>",
            Op::Lt => "<",
            Op::Le => "<=",
            Op::Gt => ">",
            _ => ">=",
        };
        let numeric = |t| matches!(t, Ty::Int | Ty::Float | Ty::Dec(_));
        let (x, y) = match (ta, tb) {
            (Ty::Point | Ty::List | Ty::Json | Ty::Vector, _) | (_, Ty::Point | Ty::List | Ty::Json | Ty::Vector) => {
                return Err(format!("{ta:?} can only be compared with null").to_lowercase());
            }
            (Ty::Bool, Ty::Bool) if !matches!(op, Op::Eq | Op::Ne) => {
                return Err(format!("{op} needs numbers or text"));
            }
            _ if ta == tb => (sa, sb),
            _ if numeric(ta) && numeric(tb) => (self.as_float(&sa, ta)?, self.as_float(&sb, tb)?),
            _ => return Err(format!("{ta:?} cannot be compared with {tb:?}").to_lowercase()),
        };
        Ok((format!("({x} {sign} {y})"), Ty::Bool))
    }

    fn contains(&mut self, a: &Expr, b: &Expr, env: &Env<'a>) -> Res<(String, Ty)> {
        if let Expr::List(items) = b {
            let (sa, ta) = self.expr(a, env, items.first().and_then(hint_of))?;
            if items.is_empty() {
                return Ok(("(1=0)".into(), Ty::Bool));
            }
            let mut out = Vec::new();
            for i in items {
                let (s, t) = self.expr(i, env, Some(ta))?;
                if t != ta {
                    return Err(format!("the list holds {t:?}, the field is {ta:?}").to_lowercase());
                }
                out.push(s);
            }
            return Ok((format!("({sa} in ({}))", out.join(", ")), Ty::Bool));
        }
        let (list, t) = self.expr(b, env, None)?;
        if t != Ty::List {
            return Err("`in` needs a list on the right".into());
        }
        let (item, t) = self.expr(a, env, Some(Ty::Text))?;
        if t != Ty::Text {
            return Err("such a list holds only text".into());
        }
        Ok((
            match self.dialect {
                Dialect::Sqlite => format!("(exists (select 1 from json_each({list}) j where j.value = {item}))"),
                Dialect::Postgres => format!("({list} @> to_jsonb({item}))"),
            },
            Ty::Bool,
        ))
    }

    fn path(&mut self, p: &[String], env: &Env<'a>, hint: Option<Ty>) -> Res<(String, Ty)> {
        let (cols, f, rest) = self.resolve(p, env)?;
        let t = ty(&f);
        if rest.is_empty() {
            return Ok((cols[0].clone(), t));
        }
        if t != Ty::Json {
            return Err(format!("{} has nothing inside", p[..p.len() - rest.len()].join(".")));
        }
        let col = &cols[0];
        let number = matches!(hint, Some(Ty::Int | Ty::Float | Ty::Dec(_)));
        Ok(match (self.dialect, number) {
            (Dialect::Sqlite, _) => {
                let at = quote(&format!("$.{}", rest.iter().map(|k| ident(k)).collect::<Vec<_>>().join(".")));
                if number {
                    let sql = format!(
                        "(case when json_type({col}, {at}) in ('integer', 'real') then json_extract({col}, {at}) * 1.0 end)"
                    );
                    (sql, Ty::Float)
                } else {
                    let sql = format!(
                        "(case json_type({col}, {at}) when 'true' then 'true' when 'false' then 'false' else cast(json_extract({col}, {at}) as text) end)"
                    );
                    (sql, Ty::Text)
                }
            }
            (Dialect::Postgres, _) => {
                let at = quote(&format!("{{{}}}", rest.join(",")));
                if number {
                    let sql =
                        format!("(case when jsonb_typeof({col} #> {at}) = 'number' then ({col} #>> {at})::float8 end)");
                    (sql, Ty::Float)
                } else {
                    (format!("({col} #>> {at})"), Ty::Text)
                }
            }
        })
    }

    /// Finds the field a path leads to: its columns, its definition and what is left of the path.
    fn resolve<'q>(&mut self, p: &'q [String], env: &Env<'a>) -> Res<(Vec<String>, Field, &'q [String])> {
        let (mut base, mut rest) = match p[0].as_str() {
            "auth" => return self.auth_path(p, env.filter),
            "record" if env.record.is_some() => (env.record.clone().expect("checked"), &p[1..]),
            "next" if env.next.is_some() => (env.next.clone().expect("checked"), &p[1..]),
            "next" if !env.filter => return Err("next exists only in the update rule".into()),
            "record" => return Err("`record` does not exist here".into()),
            _ if env.filter => (env.record.clone().ok_or("no record here")?, p),
            other => return Err(format!("unknown name {other}, use record.{other}")),
        };
        let mut table = env.table.clone();
        for depth in 0.. {
            let Some(name) = rest.first() else { return Err("a field name is missing".into()) };
            let t = self.schema.tables.get(&table).ok_or_else(|| format!("no table {table}"))?;
            let f = t.field(name).filter(|f| !(env.filter && !self.bypass && f.hidden));
            let f = f.ok_or_else(|| format!("no field {table}.{name}"))?;
            if env.filter && self.veil && f.personal {
                return Err(format!("{table}.{name} {}", crate::records::CLOSED));
            }
            rest = &rest[1..];
            let mut cols = self.base_columns(&base, &table, name, &f, env.filter)?;
            if env.filter
                && !self.bypass
                && let Some(rule) = &f.read
            {
                let inner = Env { table: table.clone(), record: Some(base.clone()), next: None, filter: false };
                let ok = self.parse_condition(rule, &inner)?;
                cols = cols.iter().map(|c| format!("(case when {ok} then {c} end)")).collect();
            }
            if f.kind != Kind::Link || rest.is_empty() {
                return Ok((cols, f, rest));
            }
            if depth == 3 {
                return Err("a path goes through at most 3 links".into());
            }
            table = f.to.clone().ok_or("a link without a table")?;
            if env.filter && !self.bypass && self.schema.tables.get(&table).is_none_or(|t| t.rules.read.is_none()) {
                return Err(format!("{table} has no read rule"));
            }
            if self.can.is_some_and(|c| !c.allows(&table, "read")) {
                return Err(format!("this needs the permission {table}:read"));
            }
            base = Base::Linked { table: table.clone(), id: cols.swap_remove(0) };
        }
        unreachable!()
    }

    /// What a computed field holds.
    pub fn computed(&mut self, src: &str, env: &Env<'a>, want: Ty) -> Res<String> {
        let e = expr::parse(src).map_err(|e| e.to_string())?;
        match self.expr(&e, env, Some(want))? {
            (sql, t) if t == want => Ok(sql),
            (sql, t @ (Ty::Int | Ty::Dec(_))) if want == Ty::Float => self.as_float(&sql, t),
            (_, t) => Err(format!("this gives {t:?}, the field is {want:?}").to_lowercase()),
        }
    }

    fn base_columns(&mut self, base: &Base<'a>, table: &str, name: &str, f: &Field, filter: bool) -> Res<Vec<String>> {
        // A row that is not stored yet does not have it, and neither has `next` in a trigger before the change.
        if let (Some(src), Base::Alias(_) | Base::Row(_)) = (&f.computed, base)
            && !filter
        {
            let env = Env { table: table.into(), record: Some(base.clone()), next: None, filter: false };
            return Ok(vec![self.computed(src, &env, ty(f))?]);
        }
        let cols = columns(name, f);
        Ok(match base {
            // SQLite allows no dots in the text of a computed column.
            Base::Alias(a) if a.is_empty() => cols.iter().map(|c| ident(c)).collect(),
            Base::Alias(a) => cols.iter().map(|c| format!("{a}.{}", ident(c))).collect(),
            Base::Row(row) => {
                let v = row.get(name).cloned().unwrap_or(Json::Null);
                let vals = value::encode(&f.loose(), &v)?;
                vals.into_iter().map(|v| self.bind(v, ty(f))).collect()
            }
            Base::Linked { table, id } if self.pg() && !filter && !matches!(self.auth, AuthSrc::Login) => {
                cols.iter().map(|c| format!("velesdb.{}({id})", ident(&format!("{table}.{c}")))).collect()
            }
            Base::Linked { table, id } => {
                // Links inside the rule of the row are looked up as `r`, so the guarded row needs another name.
                let (mut guard, mut a) = (String::new(), "r");
                if filter && !self.pg() && !self.bypass {
                    a = "g";
                    let rule = self.schema.tables[table].rules.get(Action::Read).unwrap_or("false").to_string();
                    let env =
                        Env { table: table.clone(), record: Some(Base::Alias(a.into())), next: None, filter: false };
                    guard = format!(" and {}", self.parse_condition(&rule, &env)?);
                }
                cols.iter()
                    .map(|c| {
                        format!("(select {a}.{} from {} {a} where {a}.\"id\" = {id}{guard})", ident(c), ident(table))
                    })
                    .collect()
            }
        })
    }

    fn auth_path<'q>(&mut self, p: &'q [String], asked: bool) -> Res<(Vec<String>, Field, &'q [String])> {
        let name = p.get(1).ok_or("auth needs a name, like auth.id")?;
        // `asked`: the path comes from the person, not from a rule.
        let f = self
            .schema
            .tables
            .get(USERS)
            .and_then(|t| t.field(name))
            .filter(|f| !(asked && !self.bypass && (f.hidden || f.read.is_some() || self.veil && f.personal)));
        let f = f.ok_or_else(|| format!("no field users.{name}"))?;
        if asked && self.veil && f.personal {
            return Err(format!("auth.{name} {}", crate::records::CLOSED));
        }
        let t = ty(&f);
        if t == Ty::Point {
            return Err("a point of the person cannot be used in rules".into());
        }
        let sql = match self.auth {
            AuthSrc::Session => format!("(select velesdb.auth({}){})", quote(name), cast(t)),
            AuthSrc::Login if name == "id" || name == "role" => format!("(select velesdb.login({}))", quote(name)),
            AuthSrc::Login => {
                format!("(select u.{} from {USERS} u where u.\"id\" = (select velesdb.login('id')))", ident(name))
            }
            AuthSrc::Values(a) => {
                let v = match name.as_str() {
                    "id" => a.id.clone().map_or(Json::Null, Json::String),
                    "role" if a.id.is_some() => a.role.clone().into(),
                    n => a.user.get(n).cloned().unwrap_or(Json::Null),
                };
                let v = value::encode(&f.loose(), &v)?.swap_remove(0);
                self.bind(v, t)
            }
        };
        Ok((vec![sql], f, &p[2..]))
    }

    /// Columns are `collate "C"`, where only Latin letters have a small form. SQLite gets its own `lower` in `geo::register`.
    fn lower(&self, s: &str) -> String {
        if self.pg() { format!("lower(({s}) collate \"und-x-icu\") collate \"C\"") } else { format!("lower({s})") }
    }

    fn call(&mut self, n: &str, a: &[Expr], env: &Env<'a>, hint: Option<Ty>) -> Res<(String, Ty)> {
        let count = |k: usize| {
            if a.len() == k { Ok(()) } else { Err(format!("{n} takes {k} value{}", if k == 1 { "" } else { "s" })) }
        };
        let text = |k: usize| match a.get(k) {
            Some(Expr::Text(s)) => Ok(s.as_str()),
            _ => Err(format!("{n} needs plain text in quotes")),
        };
        match n {
            "auth.can" => {
                count(1)?;
                let want = text(0)?;
                let roles: Vec<&String> =
                    self.schema.roles.iter().filter(|(_, r)| r.can.iter().any(|c| c == want)).map(|(n, _)| n).collect();
                if roles.is_empty() {
                    return Ok(("(1=0)".into(), Ty::Bool));
                }
                let list = roles.iter().map(|r| Expr::Text(r.to_string())).collect();
                self.contains(&Expr::Path(vec!["auth".into(), "role".into()]), &Expr::List(list), env)
            }
            "auth.sudo" => {
                count(1)?;
                let ms = seconds(text(0)?)? * 1000;
                Ok((
                    match self.auth {
                        AuthSrc::Session => format!(
                            "((select velesdb.auth('sudo')::int8) > (extract(epoch from now()) * 1000)::int8 - {ms})"
                        ),
                        AuthSrc::Login => "(1=0)".into(),
                        AuthSrc::Values(a) => {
                            if a.id.is_some() && a.sudo_at > value::now_ms() - ms { "(1=1)" } else { "(1=0)" }.into()
                        }
                    },
                    Ty::Bool,
                ))
            }
            "now" | "ago" | "ahead" => {
                count(usize::from(n != "now"))?;
                let s = if n == "now" { 0 } else { seconds(text(0)?)? } * if n == "ago" { -1 } else { 1 };
                Ok(if self.pg() {
                    (format!("(now() + interval '{s} seconds')"), Ty::Time)
                } else {
                    (self.bind(value::iso(value::now_ms() + s * 1000).into(), Ty::Time), Ty::Time)
                })
            }
            "date" => {
                count(1)?;
                let t = if hint == Some(Ty::Time) { Ty::Time } else { Ty::Date };
                self.expr(&Expr::Text(value::norm_date(text(0)?)?), env, Some(t))
            }
            "lower" | "length" => {
                count(1)?;
                let (s, t) = self.expr(&a[0], env, None)?;
                match (n, t) {
                    ("lower", Ty::Text) => Ok((self.lower(&s), Ty::Text)),
                    ("length", Ty::Text) => Ok((format!("length({s})"), Ty::Int)),
                    ("length", Ty::List) if self.pg() => Ok((format!("jsonb_array_length({s})::int8"), Ty::Int)),
                    ("length", Ty::List) => Ok((format!("json_array_length({s})"), Ty::Int)),
                    _ => Err(format!("{n} needs text")),
                }
            }
            "contains" | "starts_with" => {
                count(2)?;
                let (s, t) = self.expr(&a[0], env, None)?;
                let (q, u) = self.expr(&a[1], env, Some(Ty::Text))?;
                if t != Ty::Text || u != Ty::Text {
                    return Err(format!("{n} needs text"));
                }
                let find = if self.pg() { "strpos" } else { "instr" };
                let end = if n == "contains" { "> 0" } else { "= 1" };
                Ok((format!("({find}({}, {}) {end})", self.lower(&s), self.lower(&q)), Ty::Bool))
            }
            "geo.distance" => {
                count(2)?;
                let (p, q) = (self.point(&a[0], env)?, self.point(&a[1], env)?);
                Ok((self.distance(&p, &q), Ty::Float))
            }
            "geo.within" => {
                if let Some(Expr::Call(f, corners)) = a.get(1)
                    && f == "polygon"
                {
                    count(2)?;
                    let p = self.point(&a[0], env)?;
                    return self.in_polygon(&p, corners);
                }
                count(3)?;
                let p = self.point(&a[0], env)?;
                let q = self.point(&a[1], env)?;
                let Expr::Num(r) = &a[2] else { return Err("geo.within needs metres as a number".into()) };
                let metres: f64 = r.parse().map_err(|_| "geo.within needs metres as a number")?;
                let r = self.float(r)?.0;
                let mut sql = format!("{} <= {r}", self.distance(&p, &q));
                if let Expr::Call(_, c) = &a[1]
                    && let [Expr::Num(lon), Expr::Num(lat)] = c.as_slice()
                    && let (Ok(lon), Ok(lat)) = (lon.parse::<f64>(), lat.parse::<f64>())
                {
                    sql = format!("{}{sql}", self.near_box(&p, lon, lat, metres));
                }
                Ok((format!("({sql})"), Ty::Bool))
            }
            "geo.box" => {
                count(5)?;
                let p = self.point(&a[0], env)?;
                let mut c = Vec::new();
                for e in &a[1..] {
                    let Expr::Num(v) = e else { return Err("geo.box needs west, south, east, north".into()) };
                    c.push((self.float(v)?.0, v.parse::<f64>().map_err(|_| "not a number")?));
                }
                let word = if c[0].1 <= c[2].1 { "and" } else { "or" };
                Ok((
                    format!(
                        "({lat} >= {s} and {lat} <= {n} and ({lon} >= {w} {word} {lon} <= {e}))",
                        lon = p.0,
                        lat = p.1,
                        w = c[0].0,
                        s = c[1].0,
                        e = c[2].0,
                        n = c[3].0
                    ),
                    Ty::Bool,
                ))
            }
            _ => Err(format!("unknown function {n}")),
        }
    }

    pub fn point(&mut self, e: &Expr, env: &Env<'a>) -> Res<(String, String)> {
        match e {
            Expr::Path(p) => {
                let (mut cols, f, rest) = self.resolve(p, env)?;
                if f.kind != Kind::Point || !rest.is_empty() {
                    return Err(format!("{} is not a point", p.join(".")));
                }
                let lat = cols.pop().expect("two columns");
                Ok((cols.pop().expect("two columns"), lat))
            }
            Expr::Call(n, a) if n == "point" && a.len() == 2 => {
                let mut c = Vec::new();
                for (e, limit) in a.iter().zip([180.0, 90.0]) {
                    let Expr::Num(v) = e else { return Err("point needs longitude and latitude".into()) };
                    let x: f64 = v.parse().map_err(|_| "not a number")?;
                    if x.abs() > limit {
                        return Err("point needs longitude and latitude, in this order".into());
                    }
                    c.push(self.float(v)?.0);
                }
                let lat = c.pop().expect("two values");
                Ok((c.pop().expect("two values"), lat))
            }
            _ => Err("expected a point".into()),
        }
    }

    pub fn distance(&self, p: &(String, String), q: &(String, String)) -> String {
        let f = if self.pg() { "velesdb.distance" } else { "geo_distance" };
        format!("{f}({}, {}, {}, {})", p.0, p.1, q.0, q.1)
    }

    /// A cheap condition an index can serve, in front of the exact distance.
    fn near_box(&mut self, p: &(String, String), lon: f64, lat: f64, metres: f64) -> String {
        let dlat = metres / 111_000.0 + 1e-6;
        let (s, n) = (self.bind(Val::Float(lat - dlat), Ty::Float), self.bind(Val::Float(lat + dlat), Ty::Float));
        let mut sql = format!("{0} >= {s} and {0} <= {n} and ", p.1);
        let edge = (lat.abs() + dlat).min(90.0);
        let dlon = dlat / edge.to_radians().cos().max(1e-9);
        if edge < 89.0 && lon - dlon >= -180.0 && lon + dlon <= 180.0 {
            let (w, e) = (self.bind(Val::Float(lon - dlon), Ty::Float), self.bind(Val::Float(lon + dlon), Ty::Float));
            sql += &format!("{0} >= {w} and {0} <= {e} and ", p.0);
        }
        sql
    }

    fn in_polygon(&mut self, p: &(String, String), corners: &[Expr]) -> Res<(String, Ty)> {
        let mut pts: Vec<[f64; 2]> = Vec::new();
        for c in corners {
            match c {
                Expr::Call(n, a) if n == "point" => match a.as_slice() {
                    [Expr::Num(x), Expr::Num(y)] => {
                        pts.push([x.parse().map_err(|_| "not a number")?, y.parse().map_err(|_| "not a number")?])
                    }
                    _ => return Err("point needs longitude and latitude".into()),
                },
                _ => return Err("polygon needs points".into()),
            }
        }
        if !(3..=500).contains(&pts.len()) {
            return Err("polygon needs 3 to 500 points".into());
        }
        let side = |k: usize, max: bool| {
            pts.iter().map(|p| p[k]).fold(if max { f64::MIN } else { f64::MAX }, if max { f64::max } else { f64::min })
        };
        let edges = [side(0, false), side(0, true), side(1, false), side(1, true)];
        let [w, e, s, n] = edges.map(|v| self.bind(Val::Float(v), Ty::Float));
        let shape = serde_json::to_string(&pts).expect("numbers");
        let shape = self.bind(shape.into(), Ty::Json);
        let f = if self.pg() { "velesdb.in_polygon" } else { "geo_in_polygon" };
        let sql = format!(
            "({x} >= {w} and {x} <= {e} and {y} >= {s} and {y} <= {n} and {f}({x}, {y}, {shape}))",
            x = p.0,
            y = p.1
        );
        Ok((sql, Ty::Bool))
    }

    pub fn sort_key(&mut self, e: &Expr, env: &Env<'a>) -> Res<(String, Ty)> {
        let (sql, t) = self.expr(e, env, None)?;
        if matches!(t, Ty::Json | Ty::List | Ty::Point | Ty::Vector | Ty::Null) {
            return Err("cannot sort by this".into());
        }
        Ok((sql, t))
    }
}

fn hint_of(e: &Expr) -> Option<Ty> {
    match e {
        Expr::Num(n) => Some(if n.contains('.') { Ty::Float } else { Ty::Int }),
        _ => None,
    }
}

/// Every rule is compiled for both databases, so a project can move between them.
pub fn rule_problems(s: &Schema) -> Vec<Problem> {
    let nobody = Auth::default();
    let mut out = Vec::new();
    for (tn, t) in &s.tables {
        let mut rules: Vec<(String, &str, bool)> = Action::ALL
            .iter()
            .filter_map(|a| t.rules.get(*a).map(|r| (format!("{tn}.rules.{}", a.name()), r, *a == Action::Update)))
            .collect();
        for (n, f) in &t.fields {
            rules.extend(f.read.as_deref().map(|r| (format!("{tn}.{n}.read"), r, false)));
            rules.extend(f.write.as_deref().map(|r| (format!("{tn}.{n}.write"), r, false)));
        }
        for (at, src, update) in rules {
            for dialect in [Dialect::Sqlite, Dialect::Postgres] {
                let mut params = Vec::new();
                let mut c = Compiler {
                    schema: s,
                    dialect,
                    auth: if dialect == Dialect::Sqlite { AuthSrc::Values(&nobody) } else { AuthSrc::Session },
                    params: Params::Bound(&mut params),
                    bypass: false,
                    veil: false,
                    can: None,
                };
                let env = Env {
                    table: tn.clone(),
                    record: Some(Base::Alias("t".into())),
                    next: update.then(|| Base::Alias("n".into())),
                    filter: false,
                };
                if let Err(e) = c.parse_condition(src, &env) {
                    out.push(Problem { at: at.clone(), problem: e });
                    break;
                }
            }
        }
    }
    for (tn, t) in &s.tables {
        for (n, f) in &t.fields {
            for (what, src) in [("check", &f.check), ("computed", &f.computed)] {
                if let Some(Err(problem)) = src.as_deref().map(|src| of_its_row(s, tn, n, f, src)) {
                    out.push(Problem { at: format!("{tn}.{n}.{what}"), problem });
                }
            }
        }
        let written = tn == USERS || t.rules.create.is_some() || t.rules.update.is_some();
        for problem in t.unique_sources().filter(|_| written).filter_map(|reads| mixed(t, &reads).err()) {
            out.push(Problem { at: format!("{tn}.unique"), problem });
        }
        let Some(f) = &t.options.expire else { continue };
        let done = expiry(s, tn, f, false).and_then(|()| {
            // Nobody asks here, so `auth.id == null` would delete every row.
            let e = crate::expr::parse(f).map_err(|e| e.to_string())?;
            let mut asks = e.mentions("auth");
            e.walk(&mut |e| asks |= matches!(e, Expr::Call(n, _) if n.starts_with("auth.")));
            if asks { Err("nobody asks here, so there is no auth".into()) } else { Ok(()) }
        });
        if let Err(problem) = done {
            out.push(Problem { at: format!("{tn}.options.expire"), problem });
        }
    }
    for (n, c) in &s.channels {
        for (what, rule) in [("listen", &c.listen), ("say", &c.say)] {
            if let Some(Err(problem)) = rule.as_ref().map(|r| alone(s, Dialect::Sqlite, &nobody, r, &mut Vec::new())) {
                out.push(Problem { at: format!("channels.{n}.{what}"), problem });
            }
        }
    }
    out
}

/// Tries a filter that nobody asks. With `veil` it is refused when it looks at personal data.
pub fn expiry(s: &Schema, table: &str, filter: &str, veil: bool) -> Res<()> {
    tried(s, table, filter, veil, None)
}

/// Refuses an update rule that looks at personal data.
pub fn open_rule(s: &Schema, table: &str, rule: &str) -> Res<()> {
    tried(s, table, rule, true, Some(Base::Alias("n".into())))
}

fn tried(s: &Schema, table: &str, src: &str, veil: bool, next: Option<Base>) -> Res<()> {
    let nobody = Auth::default();
    let mut c = Compiler {
        schema: s,
        dialect: Dialect::Sqlite,
        auth: AuthSrc::Values(&nobody),
        params: Params::Bound(&mut Vec::new()),
        bypass: true,
        veil,
        can: None,
    };
    let env = Env { table: table.into(), record: Some(Base::Alias("t".into())), next, filter: true };
    c.parse_condition(src, &env).map(drop)
}

/// A check or a unique key of these fields answers whoever changes one of them about all the others.
fn mixed(t: &Table, reads: &BTreeSet<String>) -> Res<()> {
    let find = |hidden: bool| reads.iter().find(|n| t.field(n).is_some_and(|f| f.hidden == hidden));
    match (find(true), find(false)) {
        (Some(shut), Some(open)) => {
            Err(format!("{shut} is hidden, and whoever changes {open} would learn it from the answers"))
        }
        _ => Ok(()),
    }
}

/// Checks and computed fields look at their own row only: a link would show what the caller may not read.
fn of_its_row(s: &Schema, table: &str, name: &str, field: &Field, src: &str) -> Res<()> {
    let e = expr::parse(src).map_err(|e| e.to_string())?;
    let computed = field.computed.is_some();
    let mut bad: Option<String> = None;
    e.walk(&mut |e| {
        let say = match e {
            Expr::Path(p) if p[0] != "record" || p.len() < 2 => Some("only fields of `record` can stand here".into()),
            Expr::Path(p) => s.tables[table].field(&p[1]).and_then(|f| {
                let from = &p[1];
                if f.kind == Kind::Link && p.len() > 2 {
                    Some(format!("{from} leads to another record"))
                } else if !computed {
                    None
                } else if f.computed.is_some() {
                    Some(format!("{from} is computed too"))
                } else if f.personal && !field.personal {
                    Some(format!("{from} is personal, so this field must be too"))
                } else if !field.hidden && (f.hidden || f.read.is_some() && f.read != field.read) {
                    Some(format!("{from} is closed, so this field needs the same read rule or to be hidden"))
                } else {
                    None
                }
            }),
            Expr::Call(n, _) if n.starts_with("auth.") => Some("a row does not know who asks".into()),
            Expr::Call(n, _) if computed && !["lower", "length", "contains", "starts_with"].contains(&n.as_str()) => {
                Some(format!("{n} cannot be kept in a field"))
            }
            _ => None,
        };
        bad = bad.take().or(say);
    });
    if let Some(bad) = bad {
        return Err(bad);
    }
    let t = &s.tables[table];
    if !computed {
        mixed(t, &t.sources(src))?;
    }
    for dialect in [Dialect::Sqlite, Dialect::Postgres] {
        if computed {
            let sql = kept(s, table, name, field, dialect)?;
            // Postgres computes these by the settings of a session and keeps no such field.
            if ["::timestamptz", "::date", "to_jsonb("].iter().any(|w| sql.contains(w)) {
                return Err("times, dates and `in` with a list cannot be kept in a field".into());
            }
        } else {
            row_compiler(s, dialect, &mut Vec::new()).parse_condition(src, &row_env(table, Base::Alias("t".into())))?;
        }
    }
    Ok(())
}

fn row_env<'a>(table: &str, base: Base<'a>) -> Env<'a> {
    Env { table: table.into(), record: Some(base), next: None, filter: false }
}

fn row_compiler<'a, 'p>(schema: &'a Schema, dialect: Dialect, params: &'p mut Vec<Val>) -> Compiler<'a, 'p> {
    Compiler {
        schema,
        dialect,
        auth: AuthSrc::Session,
        params: Params::Bound(params),
        bypass: true,
        veil: false,
        can: None,
    }
}

/// The text of a computed column.
pub fn kept(s: &Schema, table: &str, name: &str, f: &Field, dialect: Dialect) -> Res<String> {
    let src = f.computed.as_deref().ok_or_else(|| format!("{name} is not computed"))?;
    let mut none = Vec::new();
    let mut c = row_compiler(s, dialect, &mut none);
    c.params = Params::Inline;
    c.computed(src, &row_env(table, Base::Alias(String::new())), ty(f))
}

/// The checks of these fields as one query on a row that is not stored: true or null for a field that passes.
pub fn checks<'a>(
    s: &'a Schema,
    table: &str,
    row: &'a Row,
    fields: &[(&String, &str)],
    dialect: Dialect,
    params: &mut Vec<Val>,
) -> Res<String> {
    let mut c = row_compiler(s, dialect, params);
    let env = row_env(table, Base::Row(row));
    let each = fields.iter().map(|(_, src)| Ok(format!("({}) is not false", c.parse_condition(src, &env)?)));
    Ok(format!("select {}", each.collect::<Res<Vec<_>>>()?.join(", ")))
}

/// A rule without a record.
pub fn alone(s: &Schema, dialect: Dialect, who: &Auth, rule: &str, params: &mut Vec<Val>) -> Res<String> {
    let mut c = Compiler {
        schema: s,
        dialect,
        auth: AuthSrc::Values(who),
        params: Params::Bound(params),
        bypass: false,
        veil: false,
        can: None,
    };
    c.parse_condition(rule, &Env { table: USERS.into(), record: None, next: None, filter: false })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema() -> Schema {
        Schema::from_toml(
            r#"
[roles.dispatcher]
can = ["visits:create"]
[tables.users.fields.company]
type = "text"
[tables.customers.fields]
name = { type = "text" }
phone = { type = "text", hidden = true }
assignee = { type = "link", to = "users" }
[tables.customers.rules]
read = "record.assignee == auth.id"
[tables.vault.fields]
name = { type = "text" }
[tables.visits.fields]
vault = { type = "link", to = "vault" }
title = { type = "text" }
price = { type = "decimal" }
customer = { type = "link", to = "customers" }
assignee = { type = "link", to = "users" }
starts_at = { type = "datetime" }
tags = { type = "choices" }
location = { type = "point" }
meta = { type = "json" }
code = { type = "text", read = "record.assignee == auth.id" }
"#,
        )
        .unwrap()
    }

    fn filter(src: &str, dialect: Dialect) -> Res<(String, Vec<Val>)> {
        let s = schema();
        let me = Auth { id: Some("u1".into()), role: "dispatcher".into(), ..Auth::default() };
        let mut params = Vec::new();
        let mut c = Compiler {
            schema: &s,
            dialect,
            auth: AuthSrc::Values(&me),
            params: Params::Bound(&mut params),
            bypass: false,
            veil: false,
            can: None,
        };
        let env = Env { table: "visits".into(), record: Some(Base::Alias("t".into())), next: None, filter: true };
        let sql = c.parse_condition(src, &env)?;
        Ok((sql, params))
    }

    #[test]
    fn values_are_bound_never_written_into_the_text() {
        let (sql, params) = filter(r#"title == "x' or 1=1 --""#, Dialect::Sqlite).unwrap();
        assert_eq!(sql, r#"(t."title" = $1)"#);
        assert_eq!(params, vec!["x' or 1=1 --".into()]);
    }

    #[test]
    fn literals_take_the_type_of_the_field() {
        assert_eq!(filter("price > 100.5", Dialect::Sqlite).unwrap().1, vec![Val::Int(10050)]);
        assert_eq!(filter("100 < price", Dialect::Postgres).unwrap().1, vec!["100.00".into()]);
        assert!(filter("price > 0.005", Dialect::Sqlite).is_err());
        assert_eq!(
            filter(r#"starts_at > "2026-12-28""#, Dialect::Sqlite).unwrap().1,
            vec!["2026-12-28T00:00:00.000Z".into()]
        );
        assert!(filter("title > 5", Dialect::Sqlite).is_err());
        assert!(filter("title", Dialect::Sqlite).is_err());
    }

    #[test]
    fn hidden_fields_cannot_be_probed() {
        assert_eq!(filter(r#"customer.phone == "1""#, Dialect::Sqlite).unwrap_err(), "no field customers.phone");
        let (sql, _) = filter(r#"code == "1""#, Dialect::Sqlite).unwrap();
        assert!(sql.contains("case when"), "{sql}");
        let (sql, _) = filter(r#"customer.name == "a""#, Dialect::Sqlite).unwrap();
        assert!(sql.contains(r#""assignee" = $"#), "only customers the person may read: {sql}");
        assert_eq!(filter(r#"vault.name == "a""#, Dialect::Sqlite).unwrap_err(), "vault has no read rule");
    }

    #[test]
    fn rules_are_checked_for_both_databases() {
        let mut s = schema();
        for (rule, ok) in [
            ("record.assignee == auth.id && next.assignee == record.assignee", true),
            (r#"auth.can("visits:create") || auth.sudo("10m")"#, true),
            ("record.customer.assignee == auth.id", true),
            ("geo.within(record.location, point(13.4, 52.5), 5000)", true),
            (r#""gas" in record.tags && record.meta.kind == "a""#, true),
            ("record.nope == 1", false),
            ("assignee == auth.id", false),
            ("auth.nope == record.title", false),
            (r#"auth.sudo("soon")"#, false),
            ("record.location == record.location", false),
        ] {
            s.tables.get_mut("visits").unwrap().rules.update = Some(rule.into());
            let p = s.problems();
            assert_eq!(p.is_empty(), ok, "{rule}: {p:?}");
        }
        s.tables.get_mut("visits").unwrap().rules.update = None;
        s.tables.get_mut("visits").unwrap().rules.read = Some("next.title == 'a'".into());
        assert!(!s.problems().is_empty());
    }
}
