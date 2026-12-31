use crate::db::{Tx, Who};
use crate::error::{Error, Result};
use crate::expr::{self, Expr, Op};
use crate::records::{ListQuery, Scope};
use crate::schema::{Action, Field, Schema, USERS};
use crate::sql::{Auth, AuthSrc, Base, Compiler, Dialect, Env, Params};
use crate::value::Row;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Never,
    Some,
    Always,
}

/// What a rule gives to a role without looking at rows. `None` is a visitor.
pub fn verdict(s: &Schema, rule: Option<&str>, role: Option<&str>) -> Verdict {
    match rule.map(expr::parse) {
        Some(Ok(e)) => judge(s, &e, role),
        _ => Verdict::Never,
    }
}

fn judge(s: &Schema, e: &Expr, role: Option<&str>) -> Verdict {
    use Verdict::{Always, Never, Some as Maybe};
    let sure = |b: bool| if b { Always } else { Never };
    let is_auth = |e: &Expr, n: &str| matches!(e, Expr::Path(p) if p.len() == 2 && p[0] == "auth" && p[1] == n);
    let unknown = |e: &Expr| role.is_none() && matches!(e, Expr::Path(p) if p[0] == "auth");
    match e {
        Expr::Bool(b) => sure(*b),
        Expr::Not(e) => match &**e {
            Expr::Not(e) => judge(s, e, role),
            Expr::Bin(Op::And, a, b) => {
                judge(s, &Expr::Not(a.clone()), role).max(judge(s, &Expr::Not(b.clone()), role))
            }
            Expr::Bin(Op::Or, a, b) => judge(s, &Expr::Not(a.clone()), role).min(judge(s, &Expr::Not(b.clone()), role)),
            // A visitor has no role, so neither the question nor its opposite is true.
            Expr::Call(n, a) if n == "auth.can" && role.is_none() => {
                let known = |r: &crate::schema::Role| matches!(a.first(), Some(Expr::Text(t)) if r.can.contains(t));
                sure(!s.roles.values().any(known))
            }
            _ => match judge(s, e, role) {
                // `!(null == x)` is unknown too, not true.
                Never
                    if touches_auth(e)
                        && role.is_none()
                        && !matches!(**e, Expr::Bin(_, _, ref b) if **b == Expr::Null) =>
                {
                    Never
                }
                Never => Always,
                Always => Never,
                Maybe => Maybe,
            },
        },
        Expr::Bin(Op::And, a, b) => judge(s, a, role).min(judge(s, b, role)),
        Expr::Bin(Op::Or, a, b) => judge(s, a, role).max(judge(s, b, role)),
        Expr::Bin(op @ (Op::Eq | Op::Ne), a, b) => {
            let (a, b) = if matches!(**a, Expr::Path(_)) { (a, b) } else { (b, a) };
            match &**b {
                Expr::Null if is_auth(a, "id") || is_auth(a, "role") => sure(role.is_none() == (*op == Op::Eq)),
                Expr::Text(t) if is_auth(a, "role") => sure(role.is_some_and(|r| (r == t) == (*op == Op::Eq))),
                _ if unknown(a) && **b != Expr::Null || unknown(b) => Never,
                _ => Maybe,
            }
        }
        Expr::Bin(Op::In, a, b) if is_auth(a, "role") => match &**b {
            Expr::List(l) => sure(role.is_some_and(|r| l.contains(&Expr::Text(r.into())))),
            _ => Maybe,
        },
        Expr::Bin(_, a, b) if unknown(a) || unknown(b) => Never,
        Expr::Call(n, a) if n == "auth.can" => {
            let can = role.and_then(|r| s.roles.get(r));
            sure(matches!((can, a.first()), (Some(r), Some(Expr::Text(t))) if r.can.contains(t)))
        }
        Expr::Call(n, _) if n == "auth.sudo" && role.is_none() => Never,
        _ => Maybe,
    }
}

fn touches_auth(e: &Expr) -> bool {
    e.mentions("auth")
}

/// Who may do what: every table and channel, action and role.
pub fn matrix(s: &Schema) -> Json {
    let roles: Vec<Option<&str>> = std::iter::once(None).chain(s.roles.keys().map(|r| Some(r.as_str()))).collect();
    let tables: Vec<Json> = s
        .tables
        .iter()
        .map(|(tn, t)| {
            let cells: Vec<Json> = roles
                .iter()
                .map(|r| {
                    let of = |a| verdict(s, t.rules.get(a), *r);
                    json!({ "role": r, "read": of(Action::Read), "create": of(Action::Create),
                            "update": of(Action::Update), "delete": of(Action::Delete) })
                })
                .collect();
            json!({ "table": tn, "roles": cells })
        })
        .collect();
    let channels: Vec<Json> = s
        .channels
        .iter()
        .map(|(n, c)| {
            let of = |rule: &Option<String>, r| verdict(s, rule.as_deref(), r);
            let cells: Vec<Json> = roles
                .iter()
                .map(|r| json!({ "role": r, "listen": of(&c.listen, *r), "say": of(&c.say, *r) }))
                .collect();
            json!({ "channel": n, "roles": cells })
        })
        .collect();
    json!({ "tables": tables, "channels": channels })
}

/// Every rule by its place and action. A channel is `channels.room`, no table has a dot in its name.
pub fn places(s: &Schema) -> Vec<((String, &'static str), Option<&str>)> {
    let tables = s.tables.iter().flat_map(|(n, t)| Action::ALL.map(|a| ((n.clone(), a.name()), t.rules.get(a))));
    let channels = s.channels.iter().flat_map(|(n, c)| {
        [("listen", &c.listen), ("say", &c.say)].map(|(a, r)| ((format!("channels.{n}"), a), r.as_deref()))
    });
    tables.chain(channels).collect()
}

/// Places where a role gets more than before. `open` marks what a visitor gets.
pub fn wider(old: &Schema, new: &Schema) -> Vec<Json> {
    let mut out = Vec::new();
    let before: BTreeMap<_, _> = places(old).into_iter().collect();
    for ((at, action), now) in places(new) {
        let was = before.get(&(at.clone(), action)).copied().flatten();
        if was == now && old.roles == new.roles {
            continue;
        }
        let roles = std::iter::once(None).chain(new.roles.keys().map(|r| Some(r.as_str())));
        for r in roles {
            let (x, y) = (verdict(old, was, r), verdict(new, now, r));
            // A changed condition may let other rows through, so it counts as wider too.
            if y > x || (y == Verdict::Some && x == y && was != now) {
                out.push(json!({ "table": at, "action": action, "role": r, "was": x, "now": y, "open": r.is_none() }));
            }
        }
    }
    out
}

/// Places where a role is left with less than before.
pub fn narrower(old: &Schema, new: &Schema) -> Vec<Json> {
    let mut out = wider(new, old);
    out.retain_mut(|w| {
        let (now, was) = (w["was"].take(), w["now"].take());
        let less = was != now;
        w["was"] = was;
        w["now"] = now;
        less
    });
    out
}

/// What a visitor can really do now, tried on the first rows and rolled back. `null`: the tries said nothing.
pub async fn probe(scope: &Scope<'_>) -> Result<Vec<Json>> {
    let nobody = Auth::default();
    let (whole, visitor) = (Scope { person: None, ..*scope }, Scope { person: Some(&nobody), ..*scope });
    let said = |r: Result<()>| match r {
        Ok(()) => Some(true),
        // Unique fields are looked at after the rules.
        Err(e) if e.code == "taken" => Some(true),
        Err(e) if [StatusCode::FORBIDDEN, StatusCode::NOT_FOUND].contains(&e.status) => Some(false),
        Err(_) => None,
    };
    let list = |v: &Json| -> Vec<Row> { serde_json::from_value(v["data"].clone()).unwrap_or_default() };
    let few = ListQuery { limit: Some(3), ..ListQuery::default() };
    let mut out = Vec::new();
    for (tn, t) in &scope.schema.tables {
        let open = |n: &str| {
            t.fields.get(n).is_some_and(|f| {
                !f.hidden && !f.made_here() && f.write.is_none() && f.kind != crate::schema::Kind::Files
            })
        };
        let filled = |r: &Row| -> Row {
            r.iter().filter(|(n, v)| open(n) && !v.is_null()).map(|(n, v)| (n.clone(), v.clone())).collect()
        };
        let mut read = Json::Null;
        let mut seen = Vec::new();
        match visitor.list(tn, &ListQuery { count: Some("about".into()), ..few.clone() }).await {
            Ok(v) => (read, seen) = (v["count"].clone(), list(&v)),
            Err(e) if e.status == StatusCode::FORBIDDEN => read = 0.into(),
            Err(_) => {}
        }
        let mut create = None;
        for r in list(&whole.list(tn, &few).await?).iter().chain([&Row::new()]) {
            let mut row = filled(r);
            // A field may be closed while the rest is open: then it is tried once more without that one.
            for _ in 0..2 {
                let mut tx = scope.db.write(visitor.who()).await?;
                match visitor.create_in(&mut tx, tn, &row).await.map(drop) {
                    Err(e) if e.status == StatusCode::FORBIDDEN && !e.fields.is_empty() => {
                        row.retain(|n, _| !e.fields.contains_key(n));
                    }
                    r => {
                        create = create.max(said(r));
                        break;
                    }
                }
            }
        }
        let shut = seen.is_empty().then_some(false);
        let (mut update, mut delete) = (shut, shut);
        for r in &seen {
            let id = r["id"].as_str().unwrap_or_default();
            for one in filled(r) {
                let mut tx = scope.db.write(visitor.who()).await?;
                let r = visitor.update_in(&mut tx, tn, id, &Row::from_iter([one]), None).await.map(drop);
                let of_field = r.as_ref().is_err_and(|e| !e.fields.is_empty());
                update = update.max(said(r));
                if !of_field || update == Some(true) {
                    break;
                }
            }
            let mut tx = scope.db.write(visitor.who()).await?;
            // A link that holds the row is met after the rules, and only here.
            let r = visitor.delete_in(&mut tx, tn, id, None).await;
            delete = delete.max(if r.as_ref().is_err_and(|e| e.code == "link") { Some(true) } else { said(r) });
        }
        out.push(json!({ "table": tn, "read": read, "create": create, "update": update, "delete": delete }));
    }
    Ok(out)
}

/// The place where a change opens personal data, or could. Only those who see it already may do that.
pub fn unveils(old: &Schema, new: &Schema) -> Option<String> {
    let plain = |f: &Field| Field { note: String::new(), ..f.clone() };
    for (tn, t) in &old.tables {
        let Some(now) = new.tables.get(tn) else { continue };
        for (n, f) in t.fields.iter().filter(|(_, f)| f.personal) {
            // Errors of the database about a new kind or index quote the values.
            let indexed = now.indexes.iter().any(|i| i.fields.contains(n) && !t.indexes.contains(i));
            if indexed || now.fields.get(n).is_some_and(|x| plain(x) != plain(f)) {
                return Some(format!("{tn}.{n}"));
            }
        }
    }
    // Whoever writes a row learns from a check of one field about another. A computed one answers in a trial:
    // the database stops at the first pair of equal values and quotes it.
    let asks = |s: &Schema, tn: &str, n: &str, what: &str| {
        let f = s.tables.get(tn)?.fields.get(n)?;
        let src = if what == "check" { f.check.clone()? } else { f.computed.clone()? };
        let personal =
            |s: &Schema, x: &String| s.tables.get(tn).and_then(|t| t.fields.get(x)).is_some_and(|f| f.personal);
        let mut reads = expr::parse(&src).ok()?.reads();
        reads.retain(|x| personal(old, x) || personal(new, x));
        (!reads.is_empty()).then_some((src, reads))
    };
    for (tn, t) in &new.tables {
        for (n, what) in t.fields.keys().flat_map(|n| [(n, "check"), (n, "computed")]) {
            let now = asks(new, tn, n, what);
            if now.is_some() && now != asks(old, tn, n, what) {
                return Some(format!("{tn}.{n}.{what}"));
            }
        }
    }
    // What goes and what stays would tell about the values.
    if let Some((tn, _)) = new.tables.iter().find(|(tn, t)| {
        let was = old.tables.get(*tn).and_then(|o| o.options.expire.as_ref());
        let now = t.options.expire.as_ref().filter(|f| Some(*f) != was);
        now.is_some_and(|f| old.is_personal(tn) || crate::sql::expiry(new, tn, f, true).is_err())
    }) {
        return Some(format!("{tn}.options.expire"));
    }
    // Every new person starts with these values, and rules trust them.
    let usual = |s: &Schema, n: &str| s.tables[USERS].fields.get(n).and_then(|f| f.default.clone());
    for n in old.trusted_user_fields().into_iter().chain(new.trusted_user_fields()) {
        if usual(old, &n) != usual(new, &n) {
            return Some(format!("{USERS}.{n}"));
        }
    }
    wider(old, new).iter().filter(|w| w["action"] == "read").find_map(|w| {
        let t = w["table"].as_str().filter(|t| old.is_personal(t))?;
        Some(format!("{t}.read"))
    })
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Suite {
    #[serde(default)]
    given: Vec<Given>,
    test: Vec<Test>,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Given {
    table: String,
    row: Row,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Test {
    name: String,
    /// Fields of the person: id, role and own ones. Without it a visitor asks.
    #[serde(rename = "as", default)]
    who: Row,
    #[serde(rename = "do")]
    what: Action,
    table: String,
    record: Row,
    next: Option<Row>,
    allow: bool,
}

pub fn person(row: &Row) -> Auth {
    let text = |k: &str| row.get(k).and_then(Json::as_str).map(str::to_string);
    Auth {
        id: text("id"),
        role: text("role").unwrap_or_else(|| "user".into()),
        user: row.clone(),
        sudo_at: if row.get("sudo") == Some(&true.into()) { crate::value::now_ms() } else { 0 },
    }
}

fn compile<'a>(
    scope: &Scope<'a>,
    table: &str,
    e: &Expr,
    who: &'a Auth,
    old: &'a Row,
    next: Option<&'a Row>,
) -> std::result::Result<(String, Vec<crate::value::Val>), String> {
    let mut params = Vec::new();
    let mut c = Compiler {
        schema: scope.schema,
        dialect: scope.db.dialect(),
        auth: AuthSrc::Values(who),
        params: Params::Bound(&mut params),
        bypass: false,
        veil: false,
        can: None,
    };
    let env = Env { table: table.into(), record: Some(Base::Row(old)), next: next.map(Base::Row), filter: false };
    let sql = c.condition(e, &env)?;
    let cast = if scope.db.dialect() == Dialect::Postgres { "::bool" } else { "" };
    Ok((format!("select ({sql}){cast}"), params))
}

/// The value of a rule and of every part of it, so the part that refuses is visible.
pub async fn explain(
    scope: &Scope<'_>,
    tx: &mut Tx,
    table: &str,
    e: &Expr,
    who: &Auth,
    old: &Row,
    next: Option<&Row>,
) -> Result<Json> {
    let (sql, params) = compile(scope, table, e, who, old, next).map_err(Error::bad)?;
    let v = tx.query(&sql, &params).await?.remove(0).remove(0);
    let value = if v == crate::value::Val::Null { Json::Null } else { v.truthy().into() };
    let mut parts = Vec::new();
    match e {
        Expr::Bin(Op::And | Op::Or, a, b) => {
            for p in [a, b] {
                parts.push(Box::pin(explain(scope, tx, table, p, who, old, next)).await?);
            }
        }
        Expr::Not(p) => parts.push(Box::pin(explain(scope, tx, table, p, who, old, next)).await?),
        _ => {}
    }
    Ok(json!({ "rule": e.to_string(), "value": value, "parts": parts }))
}

/// Runs tests of rules inside a transaction that leaves nothing behind.
pub async fn run_tests(scope: &Scope<'_>, suite: &Suite) -> Result<Vec<Json>> {
    let mut tx = scope.db.write(Who::Admin).await?;
    let admin = Scope { person: None, ..*scope };
    for g in &suite.given {
        admin.create_in(&mut tx, &g.table, &g.row).await.map_err(|e| Error::bad(format!("given {}: {e}", g.table)))?;
    }
    let mut out = Vec::new();
    for t in &suite.test {
        let table = scope.table(&t.table)?;
        let who = person(&t.who);
        let allowed = match table.rules.get(t.what) {
            None => false,
            Some(rule) => {
                let e = expr::parse(rule).map_err(|e| Error::bad(e.to_string()))?;
                let merged: Option<Row> =
                    t.next.as_ref().map(|n| t.record.clone().into_iter().chain(n.clone()).collect());
                let both = e.mentions("next") || merged.is_none();
                let mut ok = true;
                let rounds: Vec<(&Row, Option<&Row>)> = match &merged {
                    Some(n) if both => vec![(&t.record, Some(n))],
                    Some(n) => vec![(&t.record, None), (n, None)],
                    None => vec![(&t.record, (t.what == Action::Update).then_some(&t.record))],
                };
                for (old, next) in rounds {
                    let (sql, params) = compile(scope, &t.table, &e, &who, old, next)
                        .map_err(|e| Error::bad(format!("{}: {e}", t.name)))?;
                    ok &= tx.query(&sql, &params).await?[0][0].truthy();
                }
                ok
            }
        };
        out.push(json!({ "name": t.name, "ok": allowed == t.allow, "allowed": allowed }));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::Channel;

    #[test]
    fn verdicts() {
        let mut s = Schema::base();
        s.roles.get_mut("admin").unwrap().can = vec!["x".into()];
        let v = |r: &str| {
            (verdict(&s, Some(r), None), verdict(&s, Some(r), Some("user")), verdict(&s, Some(r), Some("admin")))
        };
        use Verdict::{Always, Never, Some as Maybe};
        assert_eq!(v("true"), (Always, Always, Always));
        assert_eq!(v("record.owner == auth.id"), (Never, Maybe, Maybe));
        assert_eq!(v("auth.id != null"), (Never, Always, Always));
        assert_eq!(v("auth.role == \"admin\" || record.owner == auth.id"), (Never, Maybe, Always));
        assert_eq!(v("auth.can(\"x\")"), (Never, Never, Always));
        assert_eq!(v("record.public == true"), (Maybe, Maybe, Maybe));
        assert_eq!(v("auth.id == null"), (Always, Never, Never));
    }

    #[test]
    fn opening_is_noticed() {
        let old = Schema::base();
        let mut new = old.clone();
        new.tables.get_mut("users").unwrap().rules.read = Some("true".into());
        let w = wider(&old, &new);
        assert!(w.iter().any(|w| w["open"] == true && w["now"] == "always"));
        assert!(wider(&new, &old).iter().all(|w| w["now"] != "always"));

        let mut new = old.clone();
        new.channels.insert("room".into(), Channel { listen: Some("true".into()), say: None });
        let w = wider(&old, &new);
        assert!(w.iter().any(|w| w["table"] == "channels.room" && w["action"] == "listen" && w["open"] == true));
        assert!(w.iter().all(|w| w["action"] != "say"), "a channel without a rule is closed");
    }
}
