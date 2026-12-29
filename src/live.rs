use crate::app::App;
use crate::crypto;
use crate::db::Who;
use crate::error::{Error, Result};
use crate::events::{Event, Listener, Said, after, last_mark};
use crate::http::{Body2, Caller, St};
use crate::schema::USERS;
use crate::sql::{Auth, Dialect, alone};
use crate::value::now_ms;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{self, KeepAlive, Sse};
use serde::Deserialize;
use serde_json::{Value, json};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sub {
    table: String,
    id: Option<String>,
    filter: Option<String>,
}

#[derive(Deserialize)]
pub struct Ask {
    /// A list like `[{"table":"visits","filter":"status == \"open\""}]`.
    sub: Option<String>,
    channels: Option<String>,
}

/// "room:42" has the rules of the channel `room`.
async fn may(app: &App, name: &str, who: Option<&Auth>, say: bool) -> Result<bool> {
    let Some(who) = who else { return Ok(true) };
    let schema = app.schema();
    let Some(c) = schema.channels.get(name.split(':').next().unwrap_or(name)) else { return Ok(false) };
    let Some(rule) = (if say { &c.say } else { &c.listen }) else { return Ok(false) };
    let mut params = Vec::new();
    let d = app.db.dialect();
    let sql = alone(&schema, d, who, rule, &mut params).map_err(Error::internal)?;
    let sql = format!("select ({sql}){}", if d == Dialect::Postgres { "::bool" } else { "" });
    Ok(app.db.read(Who::Person(who)).await?.query(&sql, &params).await?[0][0].truthy())
}

struct Seat {
    app: Arc<App>,
    channels: Vec<String>,
    id: String,
}

impl Seat {
    fn take(app: &Arc<App>, channels: Vec<String>, user: Option<String>) -> Seat {
        let id = crate::crypto::hex(&crate::crypto::random::<8>());
        let mut p = app.present.lock().expect("not poisoned");
        for c in &channels {
            p.entry(c.clone()).or_default().insert(id.clone(), json!({ "user": user }));
        }
        drop(p);
        let s = Seat { app: app.clone(), channels, id };
        s.tell();
        s
    }
    fn tell(&self) {
        let p = self.app.present.lock().expect("not poisoned");
        for c in &self.channels {
            let here: Vec<&Value> = p.get(c).map(|m| m.values().collect()).unwrap_or_default();
            let said = Said { channel: c.clone(), from: None, body: json!({ "here": here }) };
            let _ = self.app.channels.send(Arc::new(said));
        }
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        let mut p = self.app.present.lock().expect("not poisoned");
        for c in &self.channels {
            if let Some(m) = p.get_mut(c) {
                m.remove(&self.id);
                if m.is_empty() {
                    p.remove(c);
                }
            }
        }
        drop(p);
        self.tell();
    }
}

/// Sealed: plain numbers would tell how much everybody else writes.
fn mark_text(app: &App, m: (i64, i64)) -> String {
    crypto::b64(&crypto::seal(&crypto::derive(&app.secret, "marks"), format!("{}-{}", m.0, m.1).as_bytes()))
}

fn mark_of(app: &App, text: &str) -> Option<(i64, i64)> {
    let plain = crypto::open(&crypto::derive(&app.secret, "marks"), &crypto::unb64(text)?)?;
    let (a, b) = std::str::from_utf8(&plain).ok()?.split_once('-')?;
    Some((a.parse().ok()?, b.parse().ok()?))
}

pub async fn events(
    State(app): St,
    c: Caller,
    h: HeaderMap,
    Query(q): Query<Ask>,
) -> Result<Sse<impl futures_util::Stream<Item = std::result::Result<sse::Event, Infallible>>>> {
    let subs: Vec<Sub> = match &q.sub {
        Some(s) => serde_json::from_str(s).map_err(|e| Error::bad(format!("sub: {e}")))?,
        None => vec![],
    };
    let channels: Vec<String> =
        q.channels.iter().flat_map(|c| c.split(',')).map(str::to_string).filter(|c| !c.is_empty()).collect();
    if subs.len() + channels.len() > 50 || subs.is_empty() && channels.is_empty() {
        return Err(Error::bad("listen to 1 to 50 tables and channels"));
    }
    let schema = app.schema();
    let mut list = Vec::new();
    for s in subs {
        c.allows(&s.table, "read")?;
        let l = Listener {
            table: s.table,
            id: s.id,
            filter: s.filter,
            person: c.person().cloned(),
            veil: c.veiled(),
            can: c.can().cloned(),
        };
        l.check(&schema)?;
        list.push(l);
    }
    if !channels.is_empty() {
        c.allows("channels", "read")?;
    }
    for ch in &channels {
        if !may(&app, ch, c.person(), false).await? {
            return Err(Error::forbidden(format!("the channel {ch} is not open to you")));
        }
    }
    let mark = h.get("last-event-id").and_then(|v| v.to_str().ok()).and_then(|v| mark_of(&app, v));
    let (tx, rx) = mpsc::channel(256);
    let from = match &c {
        Caller::Key { id, .. } => Opened::Key(id.clone()),
        Caller::Admin { session, .. } => Opened::Admin(session.id.clone()),
        Caller::Person { session, .. } => Opened::Person(session.id.clone()),
        Caller::As { auth, session } => Opened::As { session: session.id.clone(), person: auth.id.clone() },
        Caller::Visitor(_) => Opened::Visitor,
    };
    let user = c.person().and_then(|p| p.id.clone());
    // Listening starts before the mark is read, so nothing falls between them.
    let (feed, said) = (app.feed.subscribe(), app.channels.subscribe());
    let start = match mark {
        Some(m) => m,
        None => last_mark(&app.db).await?,
    };
    let line = Line { app: app.clone(), list, channels, from, user, mark: start, tx };
    tokio::spawn(line.run(feed, said, mark.is_some()));
    let stream = tokio_stream::wrappers::ReceiverStream::new(rx);
    Ok(Sse::new(futures_util::StreamExt::map(stream, Ok))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(20))))
}

/// Who opened the line, to ask again later whether they still may.
enum Opened {
    Visitor,
    Key(String),
    Person(String),
    Admin(String),
    As { session: String, person: Option<String> },
}

struct Line {
    app: Arc<App>,
    list: Vec<Listener>,
    channels: Vec<String>,
    from: Opened,
    user: Option<String>,
    mark: (i64, i64),
    tx: mpsc::Sender<sse::Event>,
}

type Feed<T> = tokio::sync::broadcast::Receiver<Arc<T>>;

impl Line {
    async fn run(mut self, mut feed: Feed<Event>, mut said: Feed<Said>, resume: bool) {
        let present = if matches!(self.from, Opened::As { .. }) { vec![] } else { self.channels.clone() };
        let _seat = Seat::take(&self.app, present, self.user.clone());
        let mut rights = self.app.rights.subscribe();
        let hello = sse::Event::default().event("ready").id(mark_text(&self.app, self.mark)).data("{}");
        if self.tx.send(hello).await.is_err() || (resume && self.catch_up().await.is_err()) {
            return;
        }
        let mut tick = tokio::time::interval(Duration::from_secs(30));
        loop {
            let ok = tokio::select! {
                e = feed.recv() => match e {
                    // The role of the person may have changed with their row.
                    Ok(e) if e.table == USERS && self.user.as_ref() == Some(&e.id) => {
                        match self.still_welcome().await {
                            Ok(()) => self.give(&e).await,
                            no => no,
                        }
                    }
                    Ok(e) => self.give(&e).await,
                    Err(RecvError::Lagged(_)) => self.catch_up().await,
                    Err(RecvError::Closed) => return,
                },
                s = said.recv() => match s {
                    Ok(s) if self.channels.contains(&s.channel) => {
                        let e = sse::Event::default().event("channel").data(json!(*s).to_string());
                        self.tx.send(e).await.map_err(|_| Error::not_found())
                    }
                    Err(RecvError::Closed) => return,
                    _ => Ok(()),
                },
                _ = tick.tick() => self.still_welcome().await,
                _ = rights.changed() => self.still_welcome().await,
                () = self.tx.closed() => return,
            };
            if ok.is_err() {
                return;
            }
        }
    }

    async fn give(&mut self, e: &Event) -> Result<()> {
        if e.at <= self.mark {
            return Ok(());
        }
        self.mark = e.at;
        for l in &self.list {
            if let Some(v) = l.see(&self.app, e).await? {
                let out = sse::Event::default().event("change").id(mark_text(&self.app, e.at)).data(v.to_string());
                self.tx.send(out).await.map_err(|_| Error::not_found())?;
            }
        }
        Ok(())
    }

    /// Reads what was missed from the journal. If the journal is already shorter, the client starts over.
    async fn catch_up(&mut self) -> Result<()> {
        let first = self.app.db.admin_read("select seq from _events order by seq limit 1", &[]).await?;
        if first.first().is_some_and(|r| r[0].int() > self.mark.1.saturating_add(1)) {
            let e = sse::Event::default().event("reset").data("{}");
            self.tx.send(e).await.map_err(|_| Error::not_found())?;
        }
        loop {
            let page = after(&mut self.app.db.read(Who::Admin).await?, self.mark).await?;
            if page.is_empty() {
                return Ok(());
            }
            for e in page {
                self.give(&e).await?;
            }
        }
    }

    /// Ends the line when the session ended, and takes a changed role into account.
    async fn still_welcome(&mut self) -> Result<()> {
        let id = match &self.from {
            Opened::Visitor => return Ok(()),
            Opened::Key(id) => {
                let sql = "select 1 from _keys where id = $1 and revoked_at is null and (expires_at is null or expires_at > $2)";
                let r = self.app.db.admin_read(sql, &[id.into(), now_ms().into()]).await?;
                return if r.is_empty() { Err(Error::sign_in()) } else { Ok(()) };
            }
            Opened::Person(id) | Opened::Admin(id) | Opened::As { session: id, .. } => id,
        };
        let sql = "select s.user_id, s.sudo_at, a.role, a.personal from _sessions s left join _admins a on a.user_id = s.user_id where s.id = $1 and s.expires_at > $2";
        let r = self.app.db.admin_read(sql, &[id.into(), now_ms().into()]).await?.pop().ok_or_else(Error::sign_in)?;
        if matches!(self.from, Opened::Admin(_) | Opened::As { .. }) {
            let veil = r[2].text() != "owner" && r[3].int() == 0;
            self.list.iter_mut().for_each(|l| l.veil = veil);
        }
        if matches!(self.from, Opened::Admin(_)) {
            return if r[2].opt().is_some() { Ok(()) } else { Err(Error::sign_in()) };
        }
        let me = match &self.from {
            Opened::As { .. } if r[2].opt().is_none() => return Err(Error::sign_in()),
            Opened::As { person: None, .. } => return Ok(()),
            Opened::As { person: Some(p), .. } => self.app.auth_of(p, 0).await?,
            _ => self.app.auth_of(&r[0].text(), r[1].int()).await?,
        };
        let me = me.ok_or_else(Error::sign_in)?;
        for l in self.list.iter_mut().filter(|l| l.person.is_some()) {
            l.person = Some(me.clone());
        }
        for c in &self.channels {
            if !may(&self.app, c, Some(&me), false).await? {
                return Err(Error::not_found());
            }
        }
        Ok(())
    }
}

pub async fn say(State(app): St, c: Caller, Path(name): Path<String>, Body2(body): Body2<Value>) -> Result<StatusCode> {
    c.allows("channels", "write")?;
    if !may(&app, &name, c.person(), true).await? {
        return Err(Error::forbidden("you cannot write to this channel"));
    }
    if body.to_string().len() > 32 * 1024 {
        return Err(Error::bad("a message is at most 32 KB"));
    }
    let from = c.person().and_then(|p| p.id.clone());
    let _ = app.channels.send(Arc::new(Said { channel: name, from, body }));
    Ok(StatusCode::ACCEPTED)
}
