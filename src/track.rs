use crate::app::App;
use crate::auth::Client;
use crate::error::{Error, Result};
use crate::http::{Body2, Caller, St};
use crate::sql::Dialect;
use crate::value::{Val, now_ms};
use axum::extract::State;
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hit {
    name: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    referrer: Option<String>,
    #[serde(default)]
    props: serde_json::Map<String, Value>,
}

/// A visitor without cookies: a hash of the address and the browser that changes every day and cannot be turned back.
fn visitor(app: &App, c: &Client) -> String {
    let day = now_ms() / 86_400_000;
    let salt = crate::crypto::derive(&app.secret, &format!("visitor {day}"));
    crate::crypto::hex(&crate::crypto::hmac(&salt, format!("{} {}", c.ip, c.agent).as_bytes())[..12])
}

pub async fn take(State(app): St, caller: Caller, c: Client, Body2(hits): Body2<Vec<Hit>>) -> Result<StatusCode> {
    if !app.settings().analytics {
        return Err(Error::not_found());
    }
    app.limit(format!("track {}", c.net()), 200.0, 60_000.0)?;
    if hits.len() > 50 {
        return Err(Error::bad("at most 50 events at once"));
    }
    if ["bot", "crawl", "spider", "headless"].iter().any(|b| c.agent.to_lowercase().contains(b)) {
        return Ok(StatusCode::ACCEPTED);
    }
    let seen = visitor(&app, &c);
    let person = caller.person().and_then(|p| p.id.clone());
    let mut tx = app.db.write(crate::db::Who::Admin).await?;
    for h in hits {
        let props = Value::Object(h.props).to_string();
        if h.name.is_empty() || h.name.len() > 100 || props.len() > 4096 {
            return Err(Error::bad("an event needs a name up to 100 letters and props up to 4 KB"));
        }
        // Only the path and the site it came from: queries often carry names and tokens.
        let path = h.path.map(|p| p.split(['?', '#']).next().unwrap_or("").chars().take(300).collect::<String>());
        let from = h
            .referrer
            .and_then(|r| r.split("://").nth(1).map(|r| r.split(['/', '?']).next().unwrap_or("").to_string()));
        tx.query(
            "insert into _track (at, name, person, session, path, referrer, props) values ($1, $2, $3, $4, $5, $6, $7)",
            &[
                now_ms().into(),
                h.name.into(),
                person.clone().into(),
                seen.clone().into(),
                path.into(),
                from.into(),
                props.into(),
            ],
        )
        .await?;
    }
    tx.commit().await?;
    Ok(StatusCode::ACCEPTED)
}

fn day(d: Dialect) -> &'static str {
    match d {
        Dialect::Sqlite => "date(at / 1000, 'unixepoch')",
        Dialect::Postgres => "to_char(to_timestamp(at / 1000) at time zone 'UTC', 'YYYY-MM-DD')",
    }
}

fn pairs(rows: Vec<Vec<Val>>) -> Vec<Value> {
    rows.into_iter().map(|r| json!({ "key": r[0].text(), "visitors": r[1].int(), "events": r[2].int() })).collect()
}

pub async fn overview(app: &App, days: i64) -> Result<Value> {
    let from = Val::Int(now_ms() - days.clamp(1, 400) * 86_400_000);
    let part = |by: &str, cond: &str, order: &str| {
        format!(
            "select {by}, count(distinct coalesce(person, session)), count(*) from _track where at > $1 and {cond} group by {by} order by {order} limit 100"
        )
    };
    let p = [from];
    let q = |sql: String| async move { app.db.admin_read(&sql, &p.clone()).await.map(pairs) };
    let page = "name = 'page'";
    let by_day = part(day(app.db.dialect()), "1 = 1", "1");
    let paths = part("path", &format!("{page} and path is not null"), "2 desc");
    let from_sites = part("referrer", &format!("{page} and referrer is not null and referrer <> ''"), "2 desc");
    let names = part("name", "1 = 1", "3 desc");
    Ok(json!({
        "days": q.clone()(by_day).await?, "paths": q.clone()(paths).await?,
        "referrers": q.clone()(from_sites).await?, "events": q(names).await?,
    }))
}

#[derive(Deserialize)]
pub struct Funnel {
    steps: Vec<String>,
    days: i64,
    /// Hours a person has between the first step and the last.
    within: i64,
}

/// How many people went through the steps in order.
pub async fn funnel(app: &App, f: &Funnel) -> Result<Value> {
    if !(2..=8).contains(&f.steps.len()) {
        return Err(Error::field("steps", "are from 2 to 8"));
    }
    let mut params: Vec<Val> =
        vec![(now_ms() - f.days.clamp(1, 400) * 86_400_000).into(), (f.within.clamp(1, 8760) * 3_600_000).into()];
    let mut with = Vec::new();
    for (k, s) in f.steps.iter().enumerate() {
        params.push(s.into());
        let n = params.len();
        with.push(if k == 0 {
            format!("s0 as (select coalesce(person, session) as who, min(at) as at, min(at) as first from _track where name = ${n} and at > $1 group by 1)")
        } else {
            format!(
                "s{k} as (select p.who, min(t.at) as at, p.first from s{} p join _track t on coalesce(t.person, t.session) = p.who
                 and t.name = ${n} and t.at >= p.at and t.at <= p.first + $2 group by p.who, p.first)",
                k - 1
            )
        });
    }
    let counts: Vec<String> = (0..f.steps.len()).map(|k| format!("(select count(*) from s{k})")).collect();
    let r = app.db.admin_read(&format!("with {} select {}", with.join(", "), counts.join(", ")), &params).await?;
    let out: Vec<Value> = f.steps.iter().zip(&r[0]).map(|(s, n)| json!({ "step": s, "people": n.int() })).collect();
    Ok(json!({ "data": out }))
}

/// People who came in a week and came again in the weeks after it. Only signed-in ones: visitors change every day.
pub async fn retention(app: &App, weeks: i64) -> Result<Value> {
    let week = 7 * 86_400_000i64;
    let from = (now_ms() / week - weeks.clamp(1, 26)) * week;
    let r = app
        .db
        .admin_read(
            "with seen as (select distinct person, at / $1 as w from _track where person is not null and at >= $2),
             born as (select person, min(w) as w from seen group by person)
             select b.w, s.w - b.w, count(*) from born b join seen s on s.person = b.person group by 1, 2 order by 1, 2",
            &[week.into(), from.into()],
        )
        .await?;
    let out: Vec<Value> = r
        .iter()
        .map(|r| json!({ "week": crate::value::iso(r[0].int() * week)[..10], "after": r[1].int(), "people": r[2].int() }))
        .collect();
    Ok(json!({ "data": out }))
}
