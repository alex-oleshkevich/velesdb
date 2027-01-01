//! Row level policies of Supabase as rules. Only what means the same here is translated, the rest waits for a person.
//! A rule may open less than the policies did, never more. So it only asks whether values are equal, and whether one
//! is there: with `and` and `or` alone, a value that came out different, or was left empty here, can close a row and
//! cannot open one. No `<>`, no order, no `not` of anything but a yes or no, and "is empty" only where nothing there
//! fills the column.

use crate::schema::{Action, Rules};

pub struct Policy {
    pub name: String,
    pub permissive: bool,
    /// As the policy names them.
    pub roles: Vec<String>,
    /// Whom of the app it reaches, through membership in those roles too.
    pub who: Who,
    /// `SELECT`, `INSERT`, `UPDATE`, `DELETE` or `ALL`.
    pub cmd: String,
    pub using: Option<String>,
    pub check: Option<String>,
}

impl Policy {
    /// The statement that makes it, as the review file keeps it.
    pub fn sql(&self, table: &str) -> String {
        let quoted = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
        let mut out = format!(
            "create policy {} on public.{} as {} for {} to {}",
            quoted(&self.name),
            quoted(table),
            if self.permissive { "permissive" } else { "restrictive" },
            self.cmd.to_ascii_lowercase(),
            self.roles.join(", ")
        );
        for (word, e) in [("using", &self.using), ("with check", &self.check)] {
            if let Some(e) = e {
                out += &format!(" {word} ({e})");
            }
        }
        out + ";"
    }
}

/// Which of visitors and signed in people something is for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Who {
    pub anon: bool,
    pub authenticated: bool,
}

impl Who {
    fn nobody(self) -> bool {
        !self.anon && !self.authenticated
    }
    fn rule(self) -> Option<Cond> {
        match (self.anon, self.authenticated) {
            (true, false) => Some(Cond::atom("auth.id == null")),
            (false, true) => Some(Cond::atom("auth.id != null")),
            _ => None,
        }
    }
}

/// Parts of a rule that all have to hold, each with whether it is an `||`. No part is `true`.
#[derive(Clone, Default)]
struct Cond(Vec<(String, bool)>);

impl Cond {
    fn atom(s: impl Into<String>) -> Cond {
        let s = s.into();
        Cond(if s == "true" { vec![] } else { vec![(s, false)] })
    }
    fn text(&self) -> String {
        match &self.0[..] {
            [] => "true".into(),
            [(one, _)] => one.clone(),
            many => {
                let part = |(s, or): &(String, bool)| if *or { format!("({s})") } else { s.clone() };
                many.iter().map(part).collect::<Vec<_>>().join(" && ")
            }
        }
    }
    fn and(parts: impl IntoIterator<Item = Cond>) -> Cond {
        let mut out = Cond::default();
        for part in parts.into_iter().flat_map(|c| c.0) {
            if !out.0.contains(&part) {
                out.0.push(part);
            }
        }
        out
    }
    fn or(mut parts: Vec<Cond>) -> Cond {
        if parts.iter().any(|c| c.0.is_empty()) {
            return Cond::default();
        }
        match parts.len() {
            1 => parts.remove(0),
            _ => Cond(vec![(parts.iter().map(Cond::text).collect::<Vec<_>>().join(" || "), true)]),
        }
    }
}

/// What the values of a column are, as far as a rule may ask about them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Holds {
    /// A uuid, which may be the id of a person.
    Id,
    Text,
    Number,
    Bool,
    /// Only whether there is a value.
    Other,
}

/// The field a column of the table became.
#[derive(Clone)]
pub struct Column {
    pub field: String,
    /// The type it had, without what is in brackets.
    pub kind: String,
    pub holds: Holds,
    /// Empty here means what it meant there: nothing there fills the column or requires it, and no copy empties it.
    pub empty: bool,
}

/// The columns a rule may ask about, by their old names.
type Columns<'a> = dyn Fn(&str) -> Option<Column> + 'a;

/// The rules that the policies of one table make, and which of the policies did not go into them.
/// `granted` says who may do an action at all: a policy gives nothing without the privilege on the whole table.
pub fn rules(policies: &[Policy], granted: impl Fn(Action) -> Who, on: &Columns) -> (Rules, Vec<(usize, String)>) {
    let mut out = Rules::default();
    let mut left: Vec<(usize, String)> = Vec::new();
    let mut leave = |k: usize, why: String| {
        if !left.iter().any(|x| x.0 == k) {
            left.push((k, why));
        }
    };
    for (k, p) in policies.iter().enumerate() {
        if p.who.nobody() {
            leave(k, "it is for a role that people of the app do not have".into());
        }
    }
    for action in Action::ALL {
        let cmd = match action {
            Action::Read => "SELECT",
            Action::Create => "INSERT",
            Action::Update => "UPDATE",
            Action::Delete => "DELETE",
        };
        let mine: Vec<(usize, &Policy)> =
            policies.iter().enumerate().filter(|(_, p)| (p.cmd == cmd || p.cmd == "ALL") && !p.who.nobody()).collect();
        if mine.is_empty() {
            continue;
        }
        let who = granted(action);
        if who.nobody() {
            for (k, _) in mine {
                let why = format!("no role has {cmd} on the whole table, check the grants on its columns");
                leave(k, why);
            }
            continue;
        }
        // What an update may touch and what it may leave behind are asked separately, as Postgres does.
        let sides: &[(&str, bool)] = match action {
            Action::Create => &[("record", true)],
            Action::Update => &[("record", false), ("next", true)],
            _ => &[("record", false)],
        };
        let mut any: Vec<Vec<Cond>> = vec![vec![]; sides.len()];
        let mut all: Vec<Vec<Cond>> = vec![vec![]; sides.len()];
        let mut closed = false;
        for (k, p) in mine {
            let parts: Option<Vec<Cond>> = sides
                .iter()
                .map(|(name, check)| {
                    let e = if *check { p.check.as_ref().or(p.using.as_ref()) } else { p.using.as_ref() };
                    translate(e?, name, on)
                })
                .collect();
            let Some(parts) = parts else {
                closed |= !p.permissive;
                let why = if p.permissive {
                    "it is not one of the simple ones".to_string()
                } else {
                    format!("it is not one of the simple ones, so the table has no {} rule", action.name())
                };
                leave(k, why);
                continue;
            };
            let roles = p.who;
            for (i, c) in parts.into_iter().enumerate() {
                if p.permissive {
                    any[i].push(Cond::and(roles.rule().into_iter().chain([c])));
                } else {
                    // It binds only its roles.
                    let other = Who { anon: !roles.anon, authenticated: !roles.authenticated };
                    all[i].push(match other.rule() {
                        Some(other) => Cond::or(vec![other, c]),
                        None => c,
                    });
                }
            }
        }
        if closed || any[0].is_empty() {
            continue;
        }
        let sides = any.into_iter().zip(all).flat_map(|(any, all)| std::iter::once(Cond::or(any)).chain(all));
        let rule = Some(Cond::and(who.rule().into_iter().chain(sides)).text());
        match action {
            Action::Read => out.read = rule,
            Action::Create => out.create = rule,
            Action::Update => out.update = rule,
            Action::Delete => out.delete = rule,
        }
    }
    (out, left)
}

#[derive(Debug, PartialEq)]
enum Tok {
    /// A bare name or keyword.
    Word(String),
    /// A name in double quotes, never a keyword.
    Name(String),
    Text(String),
    Num(String),
    Sym(&'static str),
}

fn lex(src: &str) -> Option<Vec<Tok>> {
    let mut out = Vec::new();
    let mut s = src;
    'next: loop {
        s = s.trim_start();
        let Some(c) = s.chars().next() else { return Some(out) };
        if c == '\'' || c == '"' {
            let mut text = String::new();
            let mut rest = &s[1..];
            loop {
                let end = rest.find(c)?;
                text += &rest[..end];
                rest = &rest[end + 1..];
                // A quote inside is doubled.
                match rest.strip_prefix(c) {
                    Some(r) => (text.push(c), rest = r),
                    None => break,
                };
            }
            out.push(if c == '\'' { Tok::Text(text) } else { Tok::Name(text) });
            s = rest;
            continue;
        }
        if c.is_ascii_alphanumeric() || c == '_' {
            let digits = c.is_ascii_digit();
            let end = s.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$' || digits && c == '.'));
            let (word, rest) = s.split_at(end.unwrap_or(s.len()));
            out.push(if digits { Tok::Num(word.into()) } else { Tok::Word(word.into()) });
            s = rest;
            continue;
        }
        for sym in ["::", "<>", "<=", ">=", "=", "<", ">", "(", ")", "[", "]", ",", "."] {
            if let Some(rest) = s.strip_prefix(sym) {
                out.push(Tok::Sym(sym));
                s = rest;
                continue 'next;
            }
        }
        return None;
    }
}

#[derive(Clone)]
enum Value {
    Uid,
    Role,
    /// Path in the rule and what is there.
    Field(String, Column),
    /// A written value and the types it is cast to.
    Literal(Literal, Vec<String>),
    /// An expression in brackets.
    Cond(Cond),
}

#[derive(Clone)]
enum Literal {
    Text(String),
    Num(String),
    Bool(bool),
}

struct Parser<'a> {
    toks: &'a [Tok],
    at: usize,
    record: &'a str,
    on: &'a Columns<'a>,
    depth: u8,
}

/// A value as a condition, when it is one.
fn cond(v: Value) -> Option<Cond> {
    match v {
        Value::Cond(c) => Some(c),
        Value::Literal(Literal::Bool(b), casts) if casts.is_empty() => {
            Some(if b { Cond::default() } else { Cond::atom("false") })
        }
        Value::Field(p, c) if c.holds == Holds::Bool => Some(Cond::atom(format!("{p} == true"))),
        _ => None,
    }
}

/// `expr` as Postgres prints it, about the row `record` or `next`. `None` when it says more than is understood.
fn translate(expr: &str, record: &str, on: &Columns) -> Option<Cond> {
    let toks = lex(expr)?;
    let mut p = Parser { toks: &toks, at: 0, record, on, depth: 0 };
    let out = cond(p.or()?)?;
    (p.at == toks.len()).then_some(out)
}

impl Parser<'_> {
    fn word(&mut self, w: &str) -> bool {
        let is = matches!(self.toks.get(self.at), Some(Tok::Word(x)) if x.eq_ignore_ascii_case(w));
        self.at += is as usize;
        is
    }
    fn sym(&mut self, s: &str) -> bool {
        let is = matches!(self.toks.get(self.at), Some(Tok::Sym(x)) if *x == s);
        self.at += is as usize;
        is
    }
    fn need(&mut self, s: &str) -> Option<()> {
        self.sym(s).then_some(())
    }

    fn or(&mut self) -> Option<Value> {
        let first = self.and()?;
        if !self.word("or") {
            return Some(first);
        }
        let mut parts = vec![cond(first)?];
        loop {
            parts.push(cond(self.and()?)?);
            if !self.word("or") {
                return Some(Value::Cond(Cond::or(parts)));
            }
        }
    }

    fn and(&mut self) -> Option<Value> {
        let first = self.not()?;
        if !self.word("and") {
            return Some(first);
        }
        let mut parts = vec![cond(first)?];
        loop {
            parts.push(cond(self.not()?)?);
            if !self.word("and") {
                return Some(Value::Cond(Cond::and(parts)));
            }
        }
    }

    // Every way back into itself goes through here.
    fn not(&mut self) -> Option<Value> {
        self.depth = self.depth.checked_add(1).filter(|d| *d < 64)?;
        let out = if self.word("not") {
            let Value::Field(p, c) = self.not()? else { return None };
            (c.holds == Holds::Bool).then(|| Value::Cond(Cond::atom(format!("{p} == false"))))?
        } else {
            self.compare()?
        };
        self.depth -= 1;
        Some(out)
    }

    fn compare(&mut self) -> Option<Value> {
        let a = self.value()?;
        if self.word("is") {
            let not = self.word("not");
            if !self.word("null") {
                return None;
            }
            let path = match a {
                Value::Uid => "auth.id".into(),
                Value::Field(p, c) if not || c.empty => p,
                _ => return None,
            };
            let op = if not { "!=" } else { "==" };
            return Some(Value::Cond(Cond::atom(format!("{path} {op} null"))));
        }
        // Any other operator stays unread, and so the whole is not understood.
        if !self.sym("=") {
            return Some(a);
        }
        if self.word("any") {
            let Value::Field(p, c) = a else { return None };
            let list: Option<Vec<String>> = self.array(c.holds)?.into_iter().map(|v| literal(v, &c)).collect();
            return Some(Value::Cond(Cond::atom(format!("{p} in [{}]", list?.join(", ")))));
        }
        let b = self.value()?;
        pair(a, b).map(|s| Value::Cond(Cond::atom(s)))
    }

    /// `(ARRAY[...])`, possibly with brackets and, for texts, a type of its own.
    fn array(&mut self, holds: Holds) -> Option<Vec<Value>> {
        self.need("(")?;
        let inner = self.sym("(");
        if !self.word("array") {
            return None;
        }
        self.need("[")?;
        let mut out = vec![self.value()?];
        while self.sym(",") {
            out.push(self.value()?);
        }
        self.need("]")?;
        if inner {
            self.need(")")?;
        }
        let casts = self.casts()?;
        let texts = |t: &String| holds == Holds::Text && (t == "text[]" || t == "character varying[]");
        if !casts.iter().all(texts) {
            return None;
        }
        self.need(")")?;
        Some(out)
    }

    fn value(&mut self) -> Option<Value> {
        let v = self.primary()?;
        let casts = self.casts()?;
        let text = casts.iter().all(|c| c == "text");
        match v {
            _ if casts.is_empty() => Some(v),
            // Which of these keep the value depends on what it is compared with.
            Value::Literal(l, mut had) => {
                had.extend(casts);
                Some(Value::Literal(l, had))
            }
            // Only reading a text or a uuid as text keeps it. Any other cast may round or cut.
            Value::Uid | Value::Role if text => Some(v),
            Value::Field(_, ref c) if text && matches!(c.holds, Holds::Text | Holds::Id) => Some(v),
            _ => None,
        }
    }

    /// The types of `::` after a value: `character varying`, `timestamp with time zone`, `public.status`, `text[]`.
    fn casts(&mut self) -> Option<Vec<String>> {
        let mut out = Vec::new();
        while self.sym("::") {
            let mut words: Vec<&str> = Vec::new();
            // `collate` is taken as a part of the name, which then is a type nothing is cast to.
            while let Some(Tok::Word(w) | Tok::Name(w)) = self.toks.get(self.at) {
                if ["and", "or", "is", "not"].iter().any(|k| w.eq_ignore_ascii_case(k)) {
                    break;
                }
                self.at += 1;
                words.push(w);
                if self.sym(".") {
                    words.clear();
                }
            }
            if words.is_empty() {
                return None;
            }
            let mut kind = words.join(" ");
            if self.sym("[") {
                self.need("]")?;
                kind += "[]";
            }
            out.push(kind);
        }
        Some(out)
    }

    fn primary(&mut self) -> Option<Value> {
        if self.sym("(") {
            // `( SELECT auth.uid() AS uid)`, the way Supabase advises to write it.
            let v = if self.word("select") {
                let v = self.primary()?;
                if !matches!(v, Value::Uid | Value::Role) || !self.word("as") {
                    return None;
                }
                self.at += 1;
                v
            } else {
                self.or()?
            };
            self.need(")")?;
            return Some(v);
        }
        let t = self.toks.get(self.at)?;
        self.at += 1;
        match t {
            Tok::Text(s) => Some(Value::Literal(Literal::Text(s.clone()), vec![])),
            Tok::Num(n) => Some(Value::Literal(Literal::Num(n.clone()), vec![])),
            Tok::Word(w) if w.eq_ignore_ascii_case("true") => Some(Value::Literal(Literal::Bool(true), vec![])),
            Tok::Word(w) if w.eq_ignore_ascii_case("false") => Some(Value::Literal(Literal::Bool(false), vec![])),
            Tok::Word(w) if w == "auth" && self.sym(".") => {
                let v = match self.toks.get(self.at)? {
                    Tok::Word(f) if f == "uid" => Value::Uid,
                    Tok::Word(f) if f == "role" => Value::Role,
                    _ => return None,
                };
                self.at += 1;
                self.need("(")?;
                self.need(")")?;
                Some(v)
            }
            Tok::Word(c) | Tok::Name(c) => {
                // A function or a column of another table.
                if matches!(self.toks.get(self.at), Some(Tok::Sym("(" | "."))) {
                    return None;
                }
                let column = (self.on)(c)?;
                Some(Value::Field(format!("{}.{}", self.record, column.field), column))
            }
            Tok::Sym(_) => None,
        }
    }
}

/// A written value as a rule writes it, when it is of what the column holds.
fn literal(v: Value, column: &Column) -> Option<String> {
    let Value::Literal(v, casts) = v else { return None };
    let texts = ["text", "character varying"];
    let whole = ["smallint", "integer", "bigint"];
    // A value of another type is converted first, and then may not be what was written.
    let kept = |t: &String| match column.holds {
        Holds::Text => texts.contains(&t.as_str()) || *t == column.kind,
        Holds::Number => *t == column.kind || whole.contains(&column.kind.as_str()) && whole.contains(&t.as_str()),
        _ => false,
    };
    if !casts.iter().all(kept) {
        return None;
    }
    let number = |n: &str| n.parse::<f64>().ok().filter(|x| x.is_finite()).map(|_| n.to_string());
    match (v, column.holds) {
        // No uuid is compared with a written one: ids of people may change in a copy.
        (Literal::Text(s), Holds::Text) => {
            (!s.contains(['"', '\\']) && !s.contains(char::is_control)).then(|| format!("\"{s}\""))
        }
        // Postgres writes a negative number as `'-1'::integer`.
        (Literal::Text(n) | Literal::Num(n), Holds::Number) => number(&n),
        (Literal::Bool(b), Holds::Bool) => Some(b.to_string()),
        _ => None,
    }
}

/// `a = b`, the only comparison there is.
fn pair(a: Value, b: Value) -> Option<String> {
    use Value::{Field, Literal as Written, Role, Uid};
    match (a, b) {
        (Uid, Field(p, c)) | (Field(p, c), Uid) if matches!(c.holds, Holds::Id | Holds::Text) => {
            Some(format!("{p} == auth.id"))
        }
        (Role, Written(Literal::Text(r), casts)) | (Written(Literal::Text(r), casts), Role) => {
            let op = match r.as_str() {
                "authenticated" => "!=",
                "anon" => "==",
                _ => return None,
            };
            casts.iter().all(|c| c == "text").then(|| format!("auth.id {op} null"))
        }
        (Field(x, c), Field(y, d)) if c.holds == d.holds && c.holds != Holds::Other => Some(format!("{x} == {y}")),
        (Field(p, c), v @ Written(..)) | (v @ Written(..), Field(p, c)) => Some(format!("{p} == {}", literal(v, &c)?)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(c: &str) -> Option<Column> {
        let (field, kind, holds, empty) = match c {
            "id" => ("id", "uuid", Holds::Id, false),
            "owner" | "Owner" => ("owner", "uuid", Holds::Id, false),
            "state" => ("state", "text", Holds::Text, false),
            "mood" => ("mood", "mood", Holds::Text, true),
            "shown" => ("shown", "boolean", Holds::Bool, true),
            "rank" => ("rank", "integer", Holds::Number, true),
            "score" => ("score", "double precision", Holds::Number, true),
            "meta" => ("meta", "point", Holds::Other, true),
            _ => return None,
        };
        Some(Column { field: field.into(), kind: kind.into(), holds, empty })
    }

    fn one(e: &str) -> Option<String> {
        translate(e, "record", &column).map(|c| c.text())
    }

    #[test]
    fn simple_expressions() {
        for (e, rule) in [
            ("(auth.uid() = owner)", "record.owner == auth.id"),
            ("(( SELECT auth.uid() AS uid) = \"Owner\")", "record.owner == auth.id"),
            ("((auth.uid())::text = state)", "record.state == auth.id"),
            ("true", "true"),
            ("(auth.role() = 'authenticated'::text)", "auth.id != null"),
            ("(( SELECT auth.role() AS role) = 'anon'::text)", "auth.id == null"),
            ("(auth.uid() IS NOT NULL)", "auth.id != null"),
            ("(owner IS NOT NULL)", "record.owner != null"),
            ("((state)::text = 'open'::text)", "record.state == \"open\""),
            ("(mood = 'calm'::public.mood)", "record.mood == \"calm\""),
            ("(state = ANY (ARRAY['open'::text, 'done'::text]))", "record.state in [\"open\", \"done\"]"),
            ("((state)::text = ANY ((ARRAY['open'::character varying])::text[]))", "record.state in [\"open\"]"),
            ("(rank = ANY (ARRAY[1, 2]))", "record.rank in [1, 2]"),
            ("(shown AND (rank = '-1'::integer))", "record.shown == true && record.rank == -1"),
            ("(NOT shown)", "record.shown == false"),
            ("(5 = rank)", "record.rank == 5"),
            ("(score = (1.5)::double precision)", "record.score == 1.5"),
            (
                "((shown = true) OR ((auth.uid() = owner) AND (meta IS NULL)))",
                "record.shown == true || record.owner == auth.id && record.meta == null",
            ),
        ] {
            assert_eq!(one(e).as_deref(), Some(rule), "{e}");
        }
    }

    #[test]
    fn what_is_not_understood_is_not_translated() {
        for e in [
            "(EXISTS ( SELECT 1 FROM members m WHERE (m.user_id = auth.uid())))",
            "((auth.jwt() ->> 'email'::text) = state)",
            "(auth.role() = 'admin'::text)",
            "(auth.uid() = rank)",
            "(auth.uid() = gone)",
            "(owner IS NULL)",
            // A changed value would open these.
            "(id <> auth.uid())",
            "(state <> 'open'::text)",
            "(rank > 1)",
            "(NOT (auth.uid() = owner))",
            "(NOT (state = 'open'::text))",
            "(NOT (NOT shown))",
            // A cast or a collation changes what is compared.
            "(score = (1.6)::integer)",
            "((rank)::numeric = 1.6)",
            "(state = ('open'::text COLLATE nocase))",
            "(state = 'Open'::citext)",
            "(rank = ANY ((ARRAY[1.6])::integer[]))",
            "((meta)::text = 'x'::text)",
            "(owner = '00000000-0000-4000-8000-00000000000a'::uuid)",
            "(state = 'say \"hi\"'::text)",
            "is_admin()",
            "(owner = ( SELECT t.owner FROM t))",
            "(shown) shown",
            &"(NOT ".repeat(200),
        ] {
            assert_eq!(one(e), None, "{e}");
        }
    }

    fn policy(cmd: &str, roles: &str, using: &str) -> Policy {
        Policy {
            name: cmd.into(),
            permissive: true,
            roles: roles.split(',').map(String::from).collect(),
            who: {
                let has = |n: &str| roles.split(',').any(|r| r == n || r == "public");
                Who { anon: has("anon"), authenticated: has("authenticated") }
            },
            cmd: cmd.into(),
            using: Some(using.into()),
            check: None,
        }
    }

    const BOTH: Who = Who { anon: true, authenticated: true };

    fn made(policies: &[Policy], who: Who) -> (Rules, Vec<usize>) {
        let (r, left) = rules(policies, |_| who, &column);
        (r, left.into_iter().map(|x| x.0).collect())
    }

    #[test]
    fn policies_join_as_postgres_joins_them() {
        let (r, left) = made(
            &[
                policy("SELECT", "public", "shown"),
                policy("SELECT", "authenticated", "(auth.uid() = owner)"),
                policy("UPDATE", "authenticated", "(auth.uid() = owner)"),
                Policy { check: Some("true".into()), ..policy("DELETE", "anon", "shown") },
                policy("ALL", "service_role", "true"),
            ],
            BOTH,
        );
        assert_eq!(r.read.as_deref(), Some("record.shown == true || auth.id != null && record.owner == auth.id"));
        assert_eq!(r.update.as_deref(), Some("auth.id != null && record.owner == auth.id && next.owner == auth.id"));
        assert_eq!(r.delete.as_deref(), Some("auth.id == null && record.shown == true"));
        assert_eq!(r.create, None);
        assert_eq!(left, [4]);
    }

    #[test]
    fn a_rule_never_opens_more_than_the_policies() {
        // A narrowing policy that is not understood closes the action.
        let narrow = Policy { permissive: false, ..policy("SELECT", "public", "is_admin()") };
        let (r, left) = made(&[policy("SELECT", "public", "true"), narrow], BOTH);
        assert_eq!((r.read, left), (None, vec![1]));
        // A widening one is only left out.
        let (r, left) = made(&[policy("SELECT", "public", "shown"), policy("SELECT", "public", "is_admin()")], BOTH);
        assert_eq!((r.read.as_deref(), left), (Some("record.shown == true"), vec![1]));
        // A narrowing policy binds only its roles.
        let narrow = Policy { permissive: false, ..policy("SELECT", "anon", "shown") };
        let (r, _) = made(&[policy("SELECT", "public", "(rank = 0)"), narrow], BOTH);
        assert_eq!(r.read.as_deref(), Some("record.rank == 0 && (auth.id != null || record.shown == true)"));
        // Privileges bind too.
        let signed = Who { anon: false, authenticated: true };
        assert_eq!(made(&[policy("SELECT", "public", "true")], signed).0.read.as_deref(), Some("auth.id != null"));
        let none = Who { anon: false, authenticated: false };
        assert_eq!(made(&[policy("UPDATE", "public", "true")], none), (Rules::default(), vec![0]));
    }
}
