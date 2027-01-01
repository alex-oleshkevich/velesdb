//! Row level policies of Supabase as rules. Only what means the same here is translated, the rest waits for a person.
//! A rule may open less than the policies did, never more. So it asks only about values the copy keeps as they are.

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
    pub holds: Holds,
    /// A copy leaves a link empty when its row does not come over, so its emptiness says nothing.
    pub link: bool,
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
    /// Path in the rule, what it holds, and whether it is a link.
    Field(String, Holds, bool),
    Text(String),
    Num(String),
    Bool(bool),
    /// An expression in brackets.
    Cond(Cond),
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
        Value::Bool(b) => Some(if b { Cond::default() } else { Cond::atom("false") }),
        Value::Field(p, Holds::Bool, _) => Some(Cond::atom(format!("{p} == true"))),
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
            Value::Cond(Cond::atom(format!("!({})", cond(self.not()?)?.text())))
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
                Value::Field(p, _, false) => p,
                _ => return None,
            };
            let op = if not { "!=" } else { "==" };
            return Some(Value::Cond(Cond::atom(format!("{path} {op} null"))));
        }
        let Some(op) = ["=", "<>", "<=", ">=", "<", ">"].into_iter().find(|s| self.sym(s)) else { return Some(a) };
        if op == "=" && self.word("any") {
            let (Value::Field(p, holds, _), list) = (a, self.array()?) else { return None };
            let list: Option<Vec<String>> = list.into_iter().map(|v| literal(v, holds)).collect();
            return Some(Value::Cond(Cond::atom(format!("{p} in [{}]", list?.join(", ")))));
        }
        let b = self.value()?;
        pair(a, op, b).map(|s| Value::Cond(Cond::atom(s)))
    }

    /// `(ARRAY[...])`, possibly with brackets and a type of its own.
    fn array(&mut self) -> Option<Vec<Value>> {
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
        self.casts()?;
        self.need(")")?;
        Some(out)
    }

    fn value(&mut self) -> Option<Value> {
        let v = self.primary()?;
        let casts = self.casts()?;
        // A cast of a column may round or cut it. Only reading a text or a uuid as text keeps it.
        let kept = match &v {
            // Postgres prints a literal with the type of what it meets.
            Value::Text(_) | Value::Num(_) | Value::Bool(_) => true,
            Value::Uid | Value::Role => casts.iter().all(|c| c == "text"),
            Value::Field(_, holds, _) => {
                casts.is_empty() || matches!(holds, Holds::Text | Holds::Id) && casts.iter().all(|c| c == "text")
            }
            Value::Cond(_) => casts.is_empty(),
        };
        kept.then_some(v)
    }

    /// The types of `::` after a value: `character varying`, `timestamp with time zone`, `public.status`, `text[]`.
    fn casts(&mut self) -> Option<Vec<String>> {
        let mut out = Vec::new();
        while self.sym("::") {
            let mut words: Vec<&str> = Vec::new();
            while let Some(Tok::Word(w) | Tok::Name(w)) = self.toks.get(self.at) {
                if ["and", "or", "is", "not"].iter().any(|k| w.eq_ignore_ascii_case(k)) {
                    break;
                }
                self.at += 1;
                words.push(w);
                self.sym(".");
            }
            // Letter case does not count there, and here it does.
            if words.is_empty() || words.iter().any(|w| w.eq_ignore_ascii_case("citext")) {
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
            Tok::Text(s) => Some(Value::Text(s.clone())),
            Tok::Num(n) => Some(Value::Num(n.clone())),
            Tok::Word(w) if w.eq_ignore_ascii_case("true") => Some(Value::Bool(true)),
            Tok::Word(w) if w.eq_ignore_ascii_case("false") => Some(Value::Bool(false)),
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
                Some(Value::Field(format!("{}.{}", self.record, column.field), column.holds, column.link))
            }
            Tok::Sym(_) => None,
        }
    }
}

/// A value as a rule writes it, when it is of what the field holds.
fn literal(v: Value, holds: Holds) -> Option<String> {
    let number = |n: &str| n.parse::<f64>().ok().filter(|x| x.is_finite()).map(|_| n.to_string());
    match (v, holds) {
        // No uuid is compared with a written one: ids of people may change in a copy.
        (Value::Text(s), Holds::Text) => {
            (!s.contains(['"', '\\']) && !s.contains(char::is_control)).then(|| format!("\"{s}\""))
        }
        // Postgres writes a negative number as `'-1'::integer`.
        (Value::Text(n) | Value::Num(n), Holds::Number) => number(&n),
        (Value::Bool(b), Holds::Bool) => Some(b.to_string()),
        _ => None,
    }
}

fn pair(a: Value, op: &str, b: Value) -> Option<String> {
    use Value::{Field, Role, Text, Uid};
    let same = match op {
        "=" => Some("=="),
        "<>" => Some("!="),
        _ => None,
    };
    match (a, b) {
        (Uid, Field(p, Holds::Id | Holds::Text, _)) | (Field(p, Holds::Id | Holds::Text, _), Uid) => {
            Some(format!("{p} {} auth.id", same?))
        }
        (Role, Text(r)) | (Text(r), Role) => {
            let signed = match r.as_str() {
                "authenticated" => true,
                "anon" => false,
                _ => return None,
            };
            let equal = same? == "==";
            Some(format!("auth.id {} null", if signed == equal { "!=" } else { "==" }))
        }
        // One of two ids may follow a person who has an account here already: equal then means less, never more.
        (Field(x, h, _), Field(y, i, _)) if h == i && h != Holds::Other && (h != Holds::Id || op == "=") => {
            let op = same.or((h == Holds::Number).then_some(op))?;
            Some(format!("{x} {op} {y}"))
        }
        // Order of texts depends on the collation, so only numbers are compared for order.
        (Field(p, h, _), v) => {
            let op = same.or((h == Holds::Number).then_some(op))?;
            Some(format!("{p} {op} {}", literal(v, h)?))
        }
        (v, Field(p, h, _)) => {
            let turned = match op {
                "<" => ">",
                ">" => "<",
                "<=" => ">=",
                ">=" => "<=",
                other => other,
            };
            let op = same.or((h == Holds::Number).then_some(turned))?;
            Some(format!("{p} {op} {}", literal(v, h)?))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(c: &str) -> Option<Column> {
        let (field, holds, link) = match c {
            "id" => ("id", Holds::Id, false),
            "owner" | "Owner" => ("owner", Holds::Id, true),
            "state" => ("state", Holds::Text, false),
            "shown" => ("shown", Holds::Bool, false),
            "rank" => ("rank", Holds::Number, false),
            "meta" => ("meta", Holds::Other, false),
            _ => return None,
        };
        Some(Column { field: field.into(), holds, link })
    }

    fn one(e: &str) -> Option<String> {
        translate(e, "record", &column).map(|c| c.text())
    }

    #[test]
    fn simple_expressions() {
        for (e, rule) in [
            ("(auth.uid() = owner)", "record.owner == auth.id"),
            ("(( SELECT auth.uid() AS uid) = \"Owner\")", "record.owner == auth.id"),
            ("(id <> auth.uid())", "record.id != auth.id"),
            ("true", "true"),
            ("(auth.role() = 'authenticated'::text)", "auth.id != null"),
            ("(( SELECT auth.role() AS role) = 'anon'::text)", "auth.id == null"),
            ("(auth.uid() IS NOT NULL)", "auth.id != null"),
            ("((state)::text = 'open'::text)", "record.state == \"open\""),
            ("(state = 'done'::public.task_state)", "record.state == \"done\""),
            ("(state = ANY (ARRAY['open'::text, 'done'::text]))", "record.state in [\"open\", \"done\"]"),
            ("((state)::text = ANY ((ARRAY['open'::character varying])::text[]))", "record.state in [\"open\"]"),
            ("(shown AND (rank > '-1'::integer))", "record.shown == true && record.rank > -1"),
            ("(NOT shown)", "!(record.shown == true)"),
            ("(5 >= rank)", "record.rank <= 5"),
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
            "(owner IS NULL)",
            "(owner <> id)",
            "(id <> '7'::text)",
            "(owner = '00000000-0000-4000-8000-00000000000a'::uuid)",
            "((rank)::integer <> 5)",
            "((meta)::text = 'x'::text)",
            "(auth.uid() = gone)",
            "(state > 'a'::text)",
            "(state = 'say \"hi\"'::text)",
            "(meta = '{}'::jsonb)",
            "is_admin()",
            "(owner = ( SELECT t.owner FROM t))",
            "(shown) shown",
            "(state <> 'Open'::citext)",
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
        let (r, _) = made(&[policy("SELECT", "public", "(rank > 0)"), narrow], BOTH);
        assert_eq!(r.read.as_deref(), Some("record.rank > 0 && (auth.id != null || record.shown == true)"));
        // Privileges bind too.
        let signed = Who { anon: false, authenticated: true };
        assert_eq!(made(&[policy("SELECT", "public", "true")], signed).0.read.as_deref(), Some("auth.id != null"));
        let none = Who { anon: false, authenticated: false };
        assert_eq!(made(&[policy("UPDATE", "public", "true")], none), (Rules::default(), vec![0]));
    }
}
