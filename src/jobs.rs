use crate::app::App;
use crate::db::{Tx, Who};
use crate::error::Result;
use crate::value::now_ms;
use serde_json::{Value as Json, json};
use std::sync::Arc;
use std::time::Duration;

const LOCK_MS: i64 = 10 * 60_000;
const BACKUP_MS: i64 = 6 * 60 * 60_000;
const WORKERS: usize = 4;

pub async fn add(app: &App, kind: &str, payload: &Json, delay_ms: i64, unique: Option<&str>) -> Result<()> {
    let mut tx = app.db.write(Who::Admin).await?;
    add_in(&mut tx, kind, payload, delay_ms, unique).await?;
    tx.commit().await?;
    app.job_ready.notify_one();
    Ok(())
}

/// Call `job_ready.notify_one()` after the commit.
pub async fn add_in(tx: &mut Tx, kind: &str, payload: &Json, delay_ms: i64, unique: Option<&str>) -> Result<()> {
    let now = now_ms();
    tx.query(
        "insert into _jobs (kind, payload, run_at, status, unique_key, created_at) values ($1, $2, $3, 'ready', $4, $5)
             on conflict (unique_key) do nothing",
        &[
            kind.into(),
            payload.to_string().into(),
            (now + delay_ms).into(),
            unique.map(str::to_string).into(),
            now.into(),
        ],
    )
    .await?;
    Ok(())
}

pub fn start(app: &Arc<App>) {
    for _ in 0..WORKERS {
        let app = app.clone();
        tokio::spawn(async move {
            loop {
                match one(&app).await {
                    Ok(true) => {}
                    Ok(false) => {
                        let _ = tokio::time::timeout(Duration::from_secs(2), app.job_ready.notified()).await;
                    }
                    Err(e) => {
                        tracing::error!("jobs: {e}");
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                }
            }
        });
    }
    let app = app.clone();
    tokio::spawn(async move {
        loop {
            if let Err(e) = crate::jobs::tick(&app).await {
                tracing::error!("schedule: {e}");
            }
            tokio::time::sleep(Duration::from_secs(20)).await;
        }
    });
}

/// Takes one job and does it. `false` means there is nothing to do now.
pub async fn one(app: &Arc<App>) -> Result<bool> {
    let now = now_ms();
    let skip = if matches!(app.db, crate::db::Db::Postgres(_)) { " for update skip locked" } else { "" };
    let r = app
        .db
        .admin(
            &format!(
                "update _jobs set locked_until = $1, tries = tries + 1, status = 'running' where id = (
                   select id from _jobs where (status = 'ready' and run_at <= $2) or (status = 'running' and locked_until < $2)
                   order by run_at limit 1{skip}) returning id, kind, payload, tries, max_tries"
            ),
            &[(now + LOCK_MS).into(), now.into()],
        )
        .await?
        .pop();
    let Some(r) = r else { return Ok(false) };
    let (id, kind, tries) = (r[0].clone(), r[1].text(), r[3].int());
    let payload: Json = serde_json::from_str(&r[2].text()).unwrap_or(Json::Null);
    let limit = if kind == "backup" { BACKUP_MS } else { LOCK_MS };
    if limit != LOCK_MS {
        app.db.admin("update _jobs set locked_until = $1 where id = $2", &[(now + limit).into(), id.clone()]).await?;
    }
    let run = {
        let (app, kind) = (app.clone(), kind.clone());
        async move { perform(&app, &kind, &payload).await }
    };
    // In its own task, so a panic is a failed job and not a dead worker.
    let done = match tokio::spawn(tokio::time::timeout(Duration::from_millis(limit as u64 - 30_000), run)).await {
        Ok(Ok(r)) => r,
        Ok(Err(_)) => Err(anyhow::anyhow!("took too long")),
        Err(e) => Err(anyhow::anyhow!("broke: {e}")),
    };
    let now = now_ms();
    match done {
        Ok(()) => {
            let sql = "update _jobs set status = 'done', done_at = $1, error = null where id = $2";
            app.db.admin(sql, &[now.into(), id]).await?;
        }
        Err(e) => {
            let last = tries >= r[4].int();
            let wait = 5_000 * 4i64.pow(tries.clamp(1, 7) as u32 - 1) + i64::from(crate::crypto::random::<1>()[0]) * 10;
            let status = if last { "failed" } else { "ready" };
            app.db
                .admin(
                    "update _jobs set status = $1, run_at = $2, error = $3 where id = $4",
                    &[status.into(), (now + wait).into(), format!("{e:#}").into(), id],
                )
                .await?;
            if last {
                tracing::error!("job {kind} failed: {e:#}");
            }
        }
    }
    Ok(true)
}

async fn perform(app: &Arc<App>, kind: &str, p: &Json) -> anyhow::Result<()> {
    match kind {
        "send" => crate::mail::deliver(app, p["id"].as_i64().unwrap_or(0)).await,
        "webhook" => crate::hooks::deliver(app, p).await,
        "backup" => crate::backup::scheduled(app).await,
        "sweep" => sweep(app).await,
        "forget" => {
            let mut tx = app.db.write(Who::Admin).await?;
            crate::privacy::forget_events(&mut tx, p).await?;
            Ok(tx.commit().await?)
        }
        "dismiss" => crate::panel::dismiss_job(app, p).await,
        "function" => crate::functions::run_job(app, p).await,
        _ => anyhow::bail!("unknown job {kind}"),
    }
}

/// Puts due schedules into the queue.
async fn tick(app: &Arc<App>) -> Result<()> {
    let now = now_ms();
    let hour = now / 3_600_000;
    add(app, "sweep", &json!({}), 0, Some(&format!("sweep {hour}"))).await?;
    if let Some(h) = app.settings().backup_hour
        && hour % 24 == h
    {
        add(app, "backup", &json!({}), 0, Some(&format!("backup {hour}"))).await?;
    }
    let sql = "select name, cron, kind, payload, next_at from _schedules where enabled = 1 and next_at <= $1";
    for r in app.db.admin_read(sql, &[now.into()]).await? {
        let payload: Json = serde_json::from_str(&r[3].text()).unwrap_or(Json::Null);
        let key = format!("schedule {} {}", r[0].text(), r[4].int());
        add(app, &r[2].text(), &payload, 0, Some(&key)).await?;
        let next = next_run(&r[1].text(), now).unwrap_or(i64::MAX);
        app.db.admin("update _schedules set next_at = $1 where name = $2", &[next.into(), r[0].clone()]).await?;
    }
    Ok(())
}

async fn sweep(app: &App) -> anyhow::Result<()> {
    let (now, s) = (now_ms(), app.settings());
    let day = 86_400_000;
    for (sql, before) in [
        ("delete from _sessions where expires_at < $1", now),
        ("delete from _codes where expires_at < $1", now),
        ("delete from _idempotency where at < $1", now - day),
        ("delete from _jobs where status = 'done' and done_at < $1", now - 7 * day),
        ("delete from _jobs where status = 'failed' and created_at < $1", now - 30 * day),
        ("delete from _inbox where at < $1", now - 90 * day),
        ("delete from _sql_history where at < $1", now - 90 * day),
        ("delete from _logs where at < $1", now - s.log_days * day),
        ("delete from _events where at < $1", now - s.event_days * day),
        ("delete from _track where at < $1", now - s.track_days * day),
        ("delete from _audit where at < $1", now - 730 * day),
        ("delete from _suppressed where at < $1", now - 730 * day),
    ] {
        app.db.admin(sql, &[before.into()]).await?;
    }
    crate::history::expire(app).await?;
    crate::history::sweep(app).await?;
    crate::files::sweep(app).await?;
    crate::tus::sweep(app).await?;
    crate::logins::tidy(app).await?;
    Ok(())
}

/// The next time of a five-part cron line, in UTC.
pub fn next_run(cron: &str, after: i64) -> Option<i64> {
    let parts: Vec<&str> = cron.split_whitespace().collect();
    let [minute, hour, day, month, week] = parts.as_slice() else { return None };
    let set = |s: &str, lo: i64, hi: i64| -> Option<Vec<i64>> {
        let mut out = Vec::new();
        for p in s.split(',') {
            let (range, step) = p.split_once('/').map_or((p, 1), |(r, n)| (r, n.parse().unwrap_or(0)));
            let (a, b) = match range.split_once('-') {
                _ if range == "*" => (lo, hi),
                Some((a, b)) => (a.parse().ok()?, b.parse().ok()?),
                None => {
                    let a = range.parse().ok()?;
                    (a, if step > 1 { hi } else { a })
                }
            };
            if step < 1 || a < lo || b > hi || a > b {
                return None;
            }
            out.extend((a..=b).step_by(step as usize));
        }
        Some(out)
    };
    let (mi, ho, da, mo) = (set(minute, 0, 59)?, set(hour, 0, 23)?, set(day, 1, 31)?, set(month, 1, 12)?);
    let we: Vec<i64> = set(week, 0, 7)?.into_iter().map(|d| d % 7).collect();
    let start = jiff::Timestamp::from_millisecond(after).ok()?.to_zoned_datetime(jiff::tz::TimeZone::UTC).date();
    for d in 0..1500 {
        let date = start.checked_add(jiff::Span::new().days(d)).ok()?;
        let w = i64::from(date.weekday().to_sunday_zero_offset());
        // As in cron: when both day fields are set, one of them is enough.
        let day_ok = match (*day == "*", *week == "*") {
            (true, _) => we.contains(&w),
            (_, true) => da.contains(&i64::from(date.day())),
            _ => we.contains(&w) || da.contains(&i64::from(date.day())),
        };
        if !day_ok || !mo.contains(&i64::from(date.month())) {
            continue;
        }
        let midnight = date.to_zoned_datetime(jiff::tz::TimeZone::UTC).ok()?.timestamp().as_millisecond();
        for h in &ho {
            for m in &mi {
                let t = midnight + (h * 60 + m) * 60_000;
                if t > after {
                    return Some(t);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cron_lines() {
        let at = |s: &str| s.parse::<jiff::Timestamp>().unwrap().as_millisecond();
        let next = |c: &str| next_run(c, at("2026-12-28T16:30:00Z"));
        assert_eq!(next("*/15 * * * *"), Some(at("2026-12-28T16:45:00Z")));
        assert_eq!(next("0 3 * * *"), Some(at("2026-12-29T03:00:00Z")));
        assert_eq!(next("0 9 * * 1-5"), Some(at("2026-12-29T09:00:00Z")));
        assert_eq!(next("0 9 * * 7"), Some(at("2027-01-03T09:00:00Z")));
        assert_eq!(next("0 0 29 2 *"), Some(at("2028-02-29T00:00:00Z")));
        assert_eq!(next("0 0 13 * 5"), Some(at("2027-01-01T00:00:00Z")));
        for bad in ["* * * *", "60 * * * *", "a * * * *", "*/0 * * * *", "5-1 * * * *"] {
            assert_eq!(next(bad), None, "{bad}");
        }
    }
}
