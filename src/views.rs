//! The SQL of a view. It is checked, and every table it names is pointed at what the reader may see.
use crate::schema::{Field, Kind, Schema};
use crate::sql::Dialect;
use sqlparser::ast::{
    BinaryOperator, DataType, Expr, Ident, JoinOperator, ObjectName, ObjectNamePart, Query, Select, SetExpr, Statement,
    TableAlias, TableFactor, TableWithJoins, VisitMut, VisitorMut,
};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Token, Tokenizer, Whitespace};
use std::collections::BTreeSet;
use std::ops::ControlFlow;

/// The name a table gets inside a view: a query with the rows and fields of the caller.
pub const SHADOW: &str = "velesdbshadow_";

/// Everything else reaches the catalog, the settings or other tables of the database.
const FUNCTIONS: [&str; 24] = [
    "count",
    "sum",
    "avg",
    "min",
    "max",
    "coalesce",
    "nullif",
    "abs",
    "round",
    "lower",
    "upper",
    "length",
    "trim",
    "ltrim",
    "rtrim",
    "replace",
    "substr",
    "date",
    "row_number",
    "rank",
    "dense_rank",
    "lag",
    "lead",
    "first_value",
];

/// What a cast may name. Another type can be a table or a part of the catalog, and SQLite turns a cast
/// to a date, a uuid, json or a boolean into a number.
const TYPES: [&str; 14] = [
    "text",
    "varchar",
    "character varying",
    "char",
    "character",
    "int",
    "integer",
    "bigint",
    "smallint",
    "numeric",
    "decimal",
    "real",
    "float",
    "double precision",
];

/// Postgres reads `row.name` as `name(row)` when the row has no such column. These are all its plain
/// functions that take a row, so none of them may follow a dot, however the row got its name.
pub const ROW_FUNCTIONS: [&str; 27] = [
    "any_out",
    "anycompatible_out",
    "anycompatiblenonarray_out",
    "anyelement_out",
    "anynonarray_out",
    "concat",
    "hash_record",
    "json_build_array",
    "json_build_object",
    "jsonb_build_array",
    "jsonb_build_object",
    "num_nonnulls",
    "num_nulls",
    "pg_collation_for",
    "pg_column_compression",
    "pg_column_size",
    "pg_column_toast_chunk_id",
    "pg_restore_attribute_stats",
    "pg_restore_relation_stats",
    "pg_typeof",
    "quote_literal",
    "quote_nullable",
    "record_out",
    "record_send",
    "row_to_json",
    "to_json",
    "to_jsonb",
];

/// Words that Postgres answers about the session even without brackets.
const SESSION: [&str; 7] =
    ["current_catalog", "current_role", "current_schema", "current_user", "session_user", "system_user", "user"];

/// The server's name for the query of a view. It starts like a shadow, so nobody can write it.
pub const OUTER: &str = "velesdbshadow__view";

#[derive(Debug)]
pub struct Parsed {
    /// The query as the parser read it, so that no database reads it another way.
    pub sql: String,
    pub tables: BTreeSet<String>,
}

/// What the deepest tree of `MAX_LEN` bytes needs. The parser recurses for each join and guards none of it.
const STACK: usize = 64 << 20;

pub fn parse(s: &Schema, src: &str, d: Dialect) -> Result<Parsed, String> {
    // A thread that runs out of stack ends the whole server, so the depth is bounded and has room.
    if src.len() > crate::expr::MAX_LEN {
        return Err(format!("longer than {} bytes", crate::expr::MAX_LEN));
    }
    stacker::grow(STACK, || parse_deep(s, src, d))
}

/// Everything that walks the tree, its drop too, stays in here.
fn parse_deep(s: &Schema, src: &str, d: Dialect) -> Result<Parsed, String> {
    let dialect = PostgreSqlDialect {};
    let mut dot = false;
    for t in Tokenizer::new(&dialect, src).tokenize().map_err(|e| e.to_string())? {
        plain(&t)?;
        if let (true, Token::Word(w)) = (dot, &t) {
            let name = if w.quote_style.is_none() { w.value.to_ascii_lowercase() } else { w.value.clone() };
            if ROW_FUNCTIONS.contains(&name.as_str()) {
                return Err(format!("{name} after a dot is a function of Postgres, name the column otherwise"));
            }
        }
        if !matches!(t, Token::Whitespace(_)) {
            dot = t == Token::Period;
        }
    }
    let mut list = Parser::parse_sql(&dialect, src).map_err(|e| e.to_string())?;
    let [statement @ Statement::Query(_)] = list.as_mut_slice() else {
        return Err("write one select".into());
    };
    let mut rewrite = Rewrite { schema: s, dialect: d, tables: BTreeSet::new() };
    if let ControlFlow::Break(why) = statement.visit(&mut rewrite) {
        return Err(why);
    }
    let sql = statement.to_string();
    // SQLite ends a comment at the first `*/` and the parser counts them, so what runs has no comment at all.
    let printed = Tokenizer::new(&dialect, &sql).tokenize().map_err(|e| e.to_string())?;
    let comment = |t: &Token| {
        use Whitespace::{MultiLineComment, SingleLineComment};
        matches!(t, Token::Whitespace(SingleLineComment { .. } | MultiLineComment(_)))
    };
    if printed.iter().any(comment) {
        return Err("write no hints in comments".into());
    }
    Ok(Parsed { sql, tables: rewrite.tables })
}

/// Only what every database and the parser read the same way.
fn plain(t: &Token) -> Result<(), String> {
    let name = |w: &str| !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    match t {
        Token::Word(w) if !matches!(w.quote_style, None | Some('"')) || !name(&w.value) => {
            Err(format!("{} is not a name of letters, digits and _", w.value))
        }
        Token::Word(w) if w.value.to_ascii_lowercase().starts_with(SHADOW) => Err(format!("{} is taken", w.value)),
        Token::SingleQuotedString(s) if s.contains(['\'', '\\']) => {
            Err("a text in a view has no quote or backslash in it".into())
        }
        Token::DoubleQuotedString(_)
        | Token::TripleSingleQuotedString(_)
        | Token::TripleDoubleQuotedString(_)
        | Token::DollarQuotedString(_)
        | Token::SingleQuotedByteStringLiteral(_)
        | Token::DoubleQuotedByteStringLiteral(_)
        | Token::TripleSingleQuotedByteStringLiteral(_)
        | Token::TripleDoubleQuotedByteStringLiteral(_)
        | Token::SingleQuotedRawStringLiteral(_)
        | Token::DoubleQuotedRawStringLiteral(_)
        | Token::TripleSingleQuotedRawStringLiteral(_)
        | Token::TripleDoubleQuotedRawStringLiteral(_)
        | Token::NationalStringLiteral(_)
        | Token::QuoteDelimitedStringLiteral(_)
        | Token::NationalQuoteDelimitedStringLiteral(_)
        | Token::EscapedStringLiteral(_)
        | Token::UnicodeStringLiteral(_)
        | Token::HexStringLiteral(_) => Err("only plain text in single quotes".into()),
        Token::Placeholder(p) => Err(format!("a view has no parameters, {p}")),
        Token::Char(c) => Err(format!("{c} has no place in a view")),
        Token::Backslash | Token::CustomBinaryOperator(_) => Err("this operator has no place in a view".into()),
        _ => Ok(()),
    }
}

fn single(n: &ObjectName) -> Option<&Ident> {
    match n.0.as_slice() {
        [ObjectNamePart::Identifier(i)] => Some(i),
        _ => None,
    }
}

/// Reads of other kinds than `select`, `union` and `values`.
fn body_ok(e: &SetExpr) -> bool {
    match e {
        SetExpr::Select(_) | SetExpr::Query(_) | SetExpr::Values(_) => true,
        SetExpr::SetOperation { left, right, .. } => body_ok(left) && body_ok(right),
        _ => false,
    }
}

/// Another kind of join is a word that Postgres may read as the name of what stands before it.
fn joins(t: &TableWithJoins) -> ControlFlow<String> {
    use JoinOperator::{CrossJoin, FullOuter, Inner, Join, Left, LeftOuter, Right, RightOuter};
    let plain = t.joins.iter().all(|j| {
        let kind = &j.join_operator;
        !j.global
            && matches!(
                kind,
                Join(_) | Inner(_) | Left(_) | LeftOuter(_) | Right(_) | RightOuter(_) | FullOuter(_) | CrossJoin(_)
            )
    });
    if plain { ControlFlow::Continue(()) } else { stop("a view has inner, left, right, full and cross joins") }
}

struct Rewrite<'a> {
    schema: &'a Schema,
    dialect: Dialect,
    tables: BTreeSet<String>,
}

/// Postgres turns a name without quotes into small letters.
fn name_of(i: &Ident) -> String {
    if i.quote_style.is_none() { i.value.to_ascii_lowercase() } else { i.value.clone() }
}

fn stop<T>(why: impl Into<String>) -> ControlFlow<String, T> {
    ControlFlow::Break(why.into())
}

impl VisitorMut for Rewrite<'_> {
    type Break = String;

    fn pre_visit_query(&mut self, q: &mut Query) -> ControlFlow<String> {
        // A name of `with` could stand for a table in one database and not in the other.
        if q.with.is_some() {
            return stop("a view has no `with`, write a subquery");
        }
        if !q.locks.is_empty()
            || !q.pipe_operators.is_empty()
            || q.for_clause.is_some()
            || q.settings.is_some()
            || q.format_clause.is_some()
            || !body_ok(&q.body)
        {
            return stop("a view is a select that only reads");
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_select(&mut self, s: &mut Select) -> ControlFlow<String> {
        // The parser keeps `/*+ ... */` and writes it back as it was.
        s.optimizer_hints.clear();
        if s.into.is_some()
            || !s.lateral_views.is_empty()
            || !s.connect_by.is_empty()
            || s.qualify.is_some()
            || s.prewhere.is_some()
        {
            return stop("a view is a select that only reads");
        }
        s.from.iter().try_for_each(joins)
    }

    fn pre_visit_table_factor(&mut self, f: &mut TableFactor) -> ControlFlow<String> {
        match f {
            TableFactor::Table {
                name,
                alias,
                args: None,
                with_hints,
                version: None,
                with_ordinality: false,
                partitions,
                json_path: None,
                sample: None,
                index_directives,
                inheritance: None,
            } if with_hints.is_empty() && partitions.is_empty() && index_directives.is_empty() => {
                let written = name.to_string();
                let found = single(name).and_then(|i| {
                    let n = name_of(i);
                    self.schema.tables.contains_key(&n).then_some(n)
                });
                let Some(table) = found else {
                    return stop(format!("no table {written}"));
                };
                *name = ObjectName::from(vec![Ident::with_quote('"', format!("{SHADOW}{table}"))]);
                if alias.is_none() {
                    *alias = Some(TableAlias {
                        explicit: true,
                        name: Ident::with_quote('"', table.clone()),
                        columns: Vec::new(),
                        at: None,
                    });
                }
                self.tables.insert(table);
                ControlFlow::Continue(())
            }
            TableFactor::Derived { lateral: false, sample: None, .. } => ControlFlow::Continue(()),
            TableFactor::NestedJoin { table_with_joins, .. } => joins(table_with_joins),
            other => stop(format!("{other} is not a table of the schema")),
        }
    }

    /// Any table the parser knows of and `pre_visit_table_factor` did not rename.
    fn pre_visit_relation(&mut self, n: &mut ObjectName) -> ControlFlow<String> {
        if single(n).is_some_and(|i| i.value.starts_with(SHADOW)) {
            ControlFlow::Continue(())
        } else {
            stop(format!("{n} cannot be read by a view"))
        }
    }

    /// Only the forms listed here: another one may reach the catalog or call a function by another way.
    fn pre_visit_expr(&mut self, e: &mut Expr) -> ControlFlow<String> {
        match e {
            Expr::Identifier(i) => {
                if i.quote_style.is_none() && SESSION.contains(&name_of(i).as_str()) {
                    return stop(format!("{i} is not for views"));
                }
                // SQLite reads "x" as a text when there is no column x, and `x` never.
                if self.dialect == Dialect::Sqlite && i.quote_style.is_some() {
                    i.quote_style = Some('`');
                }
            }
            Expr::CompoundIdentifier(p) if p.len() != 2 => return stop("write a column as table.column"),
            Expr::CompoundIdentifier(_) => {}
            Expr::Function(f) => {
                let known = single(&f.name).is_some_and(|i| {
                    i.quote_style.is_none() && FUNCTIONS.contains(&i.value.to_ascii_lowercase().as_str())
                });
                if !known || f.uses_odbc_syntax {
                    return stop(format!("the function {} is not for views: {}", f.name, FUNCTIONS.join(", ")));
                }
            }
            Expr::Cast { data_type, format: None, .. } => return plain_type(data_type),
            Expr::TypedString(t) => return plain_type(&t.data_type),
            Expr::BinaryOp { op: BinaryOperator::Custom(_) | BinaryOperator::PGCustomBinaryOperator(_), .. } => {
                return stop("this operator has no place in a view");
            }
            Expr::BinaryOp { .. }
            | Expr::UnaryOp { .. }
            | Expr::Nested(_)
            | Expr::Value(_)
            | Expr::Case { .. }
            | Expr::Exists { .. }
            | Expr::Subquery(_)
            | Expr::Tuple(_)
            | Expr::In { .. }
            | Expr::Between { .. }
            | Expr::Like { .. }
            | Expr::ILike { .. }
            | Expr::IsNull(_)
            | Expr::IsNotNull(_)
            | Expr::IsTrue(_)
            | Expr::IsNotTrue(_)
            | Expr::IsFalse(_)
            | Expr::IsNotFalse(_)
            | Expr::IsUnknown(_)
            | Expr::IsNotUnknown(_)
            | Expr::IsDistinctFrom(..)
            | Expr::IsNotDistinctFrom(..)
            | Expr::Extract { .. }
            | Expr::Ceil { .. }
            | Expr::Floor { .. }
            | Expr::Position { .. }
            | Expr::Substring { .. }
            | Expr::Trim { .. }
            | Expr::Collate { .. }
            | Expr::Interval(_)
            | Expr::AtTimeZone { .. } => {}
            other => return stop(format!("{other} is not for views")),
        }
        ControlFlow::Continue(())
    }
}

fn plain_type(t: &DataType) -> ControlFlow<String> {
    let written = t.to_string().to_ascii_lowercase();
    // `numeric(10,2)` and `varchar(20)` are the types before the bracket.
    let (name, rest) = written.split_once('(').unwrap_or((written.as_str(), ""));
    if TYPES.contains(&name.trim()) && !rest.contains('[') {
        ControlFlow::Continue(())
    } else {
        stop(format!("{t} is not a type for views"))
    }
}

/// The types a field of a view may have.
pub fn fits(k: Kind) -> bool {
    !matches!(k, Kind::Point | Kind::Files | Kind::Vector | Kind::Link | Kind::Choice | Kind::Choices)
}

/// A column of a table as a view sees it. SQLite keeps a decimal as a whole number of its smallest part.
pub fn readable(col: String, f: &Field, d: Dialect) -> String {
    match (d, f.kind) {
        (Dialect::Sqlite, Kind::Decimal) => format!("({col} / {:.1})", 10f64.powi(f.scale() as i32)),
        _ => col,
    }
}

/// A column of a view as the field says, in the form a table of this database keeps it.
pub fn typed(col: &str, f: &Field, d: Dialect) -> String {
    let whole = |x: &str| {
        format!("case typeof({col}) when 'real' then cast(round({x}) as integer) else cast({x} as integer) end")
    };
    match (d, f.kind) {
        (Dialect::Sqlite, Kind::Int) => whole(col),
        (Dialect::Sqlite, Kind::Decimal) => {
            format!("cast(round({col} * {:.1}) as integer)", 10f64.powi(f.scale() as i32))
        }
        (Dialect::Sqlite, Kind::Bool) => format!("cast({col} as integer)"),
        (Dialect::Sqlite, Kind::Float) => format!("cast({col} as real)"),
        (Dialect::Sqlite, _) => format!("cast({col} as text)"),
        (Dialect::Postgres, _) => {
            let kind = crate::ddl::column_type(f, d);
            match kind.strip_suffix(" collate \"C\"") {
                Some(k) => format!("cast({col} as {k}) collate \"C\""),
                None => format!("cast({col} as {kind})"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema() -> Schema {
        Schema::from_toml("[tables.visits.fields]\ntitle = { type = \"text\" }\nprice = { type = \"decimal\" }")
            .unwrap()
    }

    #[test]
    fn every_table_becomes_its_shadow() {
        let p = parse(
            &schema(),
            "select v.id, count(*) as n from visits v join Users on users.id = v.id
             where v.id in (select id from \"visits\") and v.title <> '' /* a note */
             group by v.id union select id, 1 from users",
            Dialect::Postgres,
        )
        .unwrap();
        assert_eq!(p.tables, BTreeSet::from(["users".to_string(), "visits".to_string()]));
        assert_eq!(
            p.sql,
            "SELECT v.id, count(*) AS n FROM \"velesdbshadow_visits\" v \
             JOIN \"velesdbshadow_users\" AS \"users\" ON users.id = v.id \
             WHERE v.id IN (SELECT id FROM \"velesdbshadow_visits\" AS \"visits\") AND v.title <> '' \
             GROUP BY v.id UNION SELECT id, 1 FROM \"velesdbshadow_users\" AS \"users\""
        );
    }

    #[test]
    fn nothing_but_tables_of_the_schema_is_read() {
        let s = schema();
        for sql in [
            "select * from _sessions",
            "select * from sqlite_master",
            "select * from pg_stats",
            "select * from main.visits",
            "select * from public.visits",
            "select * from \"public\".\"visits\"",
            "select public.visits.title from visits",
            "select * from [visits]",
            "select * from `visits`",
            "select * from U&\"visits\"",
            "select * from velesdbshadow_visits",
            "select * from visits, pragma_table_info('_keys')",
            "select * from json_each('[1]')",
            "select * from lateral (select 1) x",
            "select 1 where 1 in visits",
            "select (select password from _accounts) as p",
            "select * from visits where exists (select 1 from _keys)",
            "with x as (select * from visits) select * from x",
            "table visits",
            "select * from visits union table _keys",
            "select * into y from visits",
            "select * from visits for update",
            "select query_to_xml('select 1', true, true, '')",
            "select set_config('velesdb.auth', '{}', true)",
            "select pg_catalog.lower(title) from visits",
            "select \"lower\"(title) from visits",
            "select velesdb_who()",
            "select load_extension('x')",
            "select current_user",
            "select $1",
            "select ?",
            "select E'a'",
            "select $$a$$",
            "select 'a\\'' from _keys --'",
            "select 'it''s' from visits",
            "select title from visits; delete from visits",
            "delete from visits",
            "update visits set title = 'x'",
            "insert into visits select * from visits returning *",
            "",
            "select cast('_accounts' as regclass)",
            "select cast(10 as regrole)",
            "select cast(null as _accounts)",
            "select '_accounts'::regclass::text",
            "select cast('{1}' as regrole[])",
            "select regclass '_accounts'",
            "select system_user",
            "select current_schema",
            "select (v).title from visits v",
            "select 1 operator(pg_catalog.+) 1",
            // Postgres would call these on the row, under any name the row has.
            "select v.to_json from visits v",
            "select v.pg_typeof from visits v",
            "select v . /* a note */ \"to_json\" from visits v",
            "select v.to_json, 1 as to_json from visits v",
            "select x.to_json from visits join visits w using (id) as x where exists (select 1 from (select 1 as to_json) x)",
            "select global.to_json from (select 1 as a) global join users u on true",
            "select qualify.to_json from users u, (select 1 as a) qualify (b)",
            // Postgres would read these words as the name of what stands before them.
            "select 1 from visits anti join visits w on true",
            "select 1 from (select 1 as a) global join visits v on true",
            "select 1 from (visits v anti join visits w on true)",
            "select id from visits qualify id is not null",
            "select id from visits prewhere id is not null",
            "select cast(price as date) from visits",
            "select cast(title as uuid) from visits",
            "select cast(title as json) from visits",
            "select cast(title as boolean) from visits",
            "select date '2026-01-01'",
            "select x.to_json from (visits join visits w using (id) as x) where exists (select 1 from (select 1 as to_json) x)",
        ] {
            let r = parse(&s, sql, Dialect::Postgres);
            assert!(r.is_err(), "{sql} became {}", r.unwrap().sql);
        }
    }

    #[test]
    fn nothing_written_in_a_comment_runs() {
        let sql = "select /*+ /* */ title from users -- */ title from visits";
        let p = parse(&schema(), sql, Dialect::Sqlite).unwrap();
        assert!(!p.sql.contains("/*") && !p.sql.contains("users"), "{}", p.sql);
    }

    #[test]
    fn a_quoted_column_is_never_a_text_on_sqlite() {
        let p = parse(&schema(), "select \"title\" from visits where \"price\" > 1", Dialect::Sqlite).unwrap();
        assert!(p.sql.starts_with("SELECT `title` FROM"), "{}", p.sql);
        assert!(p.sql.ends_with("WHERE `price` > 1"), "{}", p.sql);
    }

    #[test]
    fn no_table_takes_the_name_of_a_shadow() {
        let s = Schema::from_toml("[tables.velesdbshadow_x.fields]\ntitle = { type = \"text\" }");
        assert!(s.map_or(true, |s| !s.problems().is_empty()));
    }

    #[test]
    fn what_reads_go_through() {
        let s = schema();
        for sql in [
            "select id, substr(title, 1, 2) as t, coalesce(trim(title), '') as u from visits order by 1 limit 3",
            "select id, sum(price) filter (where price > 1) as total from visits group by id having count(*) > 0",
            "select id, row_number() over (partition by title order by id) as n from visits",
            "select id, case when title = 'a' then 1 else cast(price as integer) end as x from (select * from visits) q",
            "select v.id from (visits v join visits w on v.id = w.id)",
            "select q.n, q.id from (select id, count(*) as n from visits group by id) q",
            "select cast(price as numeric(10, 2)), title::varchar(5), date(created_at) from visits",
            "select q.n, q.price from (select count(*) as n, price from visits group by price union select 1, 2) q",
            "select users.id from users where exists (select 1 from visits where visits.id = users.id)",
            "select visits.id from visits join visits w using (id) left join users u on u.id = visits.id cross join users z",
        ] {
            let p = parse(&s, sql, Dialect::Postgres).unwrap_or_else(|e| panic!("{sql}: {e}"));
            assert!(!p.sql.contains("FROM visits"), "{}", p.sql);
        }
    }
}
