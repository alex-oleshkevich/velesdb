//! Uploads that go on after a broken connection: TUS 1.0.0 with creation and termination.

use crate::app::{App, private_dir};
use crate::error::{Error, Result};
use crate::http::{Caller, St};
use crate::value::now_ms;
use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{head, post};
use base64::Engine;
use futures_util::StreamExt;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

const VERSION: &str = "1.0.0";

pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/files/tus", post(create))
        .route("/files/tus/{id}", head(progress).patch(append).delete(cancel).post(overridden))
        .route_layer(middleware::from_fn(versioned))
}

fn set(res: &mut Response, name: &'static str, value: impl std::fmt::Display) {
    if let Ok(v) = HeaderValue::from_str(&value.to_string()) {
        res.headers_mut().insert(HeaderName::from_static(name), v);
    }
}

/// What the server can do, for `OPTIONS`.
pub fn describe(app: &App, res: &mut Response) {
    set(res, "tus-resumable", VERSION);
    set(res, "tus-version", VERSION);
    set(res, "tus-extension", "creation,termination");
    set(res, "tus-max-size", app.settings().file_limit_mb * 1024 * 1024);
}

async fn versioned(req: Request, next: Next) -> Response {
    let mut res = if req.headers().get("tus-resumable").is_some_and(|v| v == VERSION) {
        next.run(req).await
    } else {
        let problem = "send the header tus-resumable: 1.0.0";
        let mut res = Error::new(StatusCode::PRECONDITION_FAILED, "version", problem).into_response();
        set(&mut res, "tus-version", VERSION);
        res
    };
    set(&mut res, "tus-resumable", VERSION);
    res
}

/// Who may go on with an upload: the person or the key that began it.
#[derive(Clone)]
struct By {
    creator: String,
    owner: Option<String>,
    limited: bool,
}

fn by(c: &Caller) -> Result<By> {
    let owner = c.uploader()?;
    let creator = match c {
        Caller::Key { id, .. } => format!("key:{id}"),
        _ => owner.clone().unwrap_or_default(),
    };
    Ok(By { creator, owner, limited: matches!(c, Caller::Person { .. }) })
}

fn folder(app: &App) -> PathBuf {
    app.config.data.join("uploads")
}

struct Upload {
    meta: String,
    length: u64,
    /// Its file is made. The row stays for a day to tell so to who missed the answer.
    done: bool,
}

async fn find(app: &App, id: &str, by: &By) -> Result<Upload> {
    let sql = "select meta, length, done from _uploads where id = $1 and creator = $2";
    let rows = app.db.admin_read(sql, &[id.into(), by.creator.as_str().into()]).await?;
    let r = rows.first().ok_or_else(Error::not_found)?;
    Ok(Upload { meta: r[0].text(), length: r[1].int() as u64, done: r[2].int() != 0 })
}

/// One at a time makes the file of an upload or cancels it.
async fn turn<'a>(app: &'a App, id: &str) -> tokio::sync::MutexGuard<'a, ()> {
    app.finishing[id.bytes().map(usize::from).sum::<usize>() % app.finishing.len()].lock().await
}

async fn received(app: &App, id: &str) -> u64 {
    tokio::fs::metadata(folder(app).join(id)).await.map_or(0, |m| m.len())
}

fn number(h: &HeaderMap, name: &str) -> Result<u64> {
    let v = h.get(name).and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok());
    v.ok_or_else(|| Error::bad(format!("the header {name} needs a number")))
}

/// `filename <base64>` among the pairs of `upload-metadata`.
fn filename(meta: &str) -> String {
    let named = meta.split(',').find_map(|p| p.trim().strip_prefix("filename "));
    let bytes = named.and_then(|v| base64::engine::general_purpose::STANDARD.decode(v).ok());
    bytes.map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()
}

async fn create(State(app): St, c: Caller, h: HeaderMap) -> Result<Response> {
    let by = by(&c)?;
    let length = number(&h, "upload-length")?;
    let limit = app.settings().file_limit_mb;
    if length > limit * 1024 * 1024 {
        return Err(Error::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large", format!("a file is at most {limit} MB")));
    }
    let meta = h.get("upload-metadata").and_then(|v| v.to_str().ok()).unwrap_or_default();
    if meta.len() > 4096 {
        return Err(Error::bad("upload-metadata is at most 4096 bytes"));
    }
    let id = uuid::Uuid::now_v7().to_string();
    {
        let _turn = app.quota.lock().await;
        if let Some(me) = by.owner.as_deref().filter(|_| by.limited) {
            crate::files::fits(&app, me, length, None).await?;
        }
        app.db
            .admin(
                "insert into _uploads (id, creator, meta, length, created_at) values ($1, $2, $3, $4, $5)",
                &[id.as_str().into(), by.creator.as_str().into(), meta.into(), (length as i64).into(), now_ms().into()],
            )
            .await?;
    }
    private_dir(&folder(&app)).map_err(Error::internal)?;
    let mut open = tokio::fs::OpenOptions::new();
    open.write(true).create_new(true).mode(0o600).open(folder(&app).join(&id)).await.map_err(Error::internal)?;
    if length == 0 {
        finish(&app, &id, &by).await?;
    }
    let at = format!("{}/files/tus/{id}", app.config.public_url);
    Ok((StatusCode::CREATED, [(header::LOCATION, at)]).into_response())
}

async fn progress(State(app): St, c: Caller, Path(id): Path<String>) -> Result<Response> {
    let by = by(&c)?;
    // The size before the row: a part goes only after its row says done.
    let arrived = received(&app, &id).await;
    let u = find(&app, &id, &by).await?;
    let offset = if u.done {
        if crate::files::find(&app, &id).await?.dropped {
            return Err(Error::not_found());
        }
        u.length
    } else {
        // All bytes are here but the file is not: it was interrupted or refused. Never say complete without one.
        if arrived >= u.length {
            if app.settings().read_only {
                return Err(Error::new(StatusCode::SERVICE_UNAVAILABLE, "read_only", "only reading works now"));
            }
            finish(&app, &id, &by).await?;
        }
        arrived
    };
    let mut res = StatusCode::OK.into_response();
    set(&mut res, "upload-offset", offset);
    set(&mut res, "upload-length", u.length);
    if !u.meta.is_empty() {
        set(&mut res, "upload-metadata", u.meta);
    }
    Ok(res)
}

async fn append(State(app): St, c: Caller, Path(id): Path<String>, h: HeaderMap, body: Body) -> Result<Response> {
    let by = by(&c)?;
    if h.get(header::CONTENT_TYPE).is_none_or(|v| v != "application/offset+octet-stream") {
        let problem = "send application/offset+octet-stream";
        return Err(Error::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "type", problem));
    }
    let offset = number(&h, "upload-offset")?;
    let u = find(&app, &id, &by).await?;
    let at = if u.done {
        if offset != u.length {
            return Err(Error::conflict("complete", "this upload is complete"));
        }
        u.length
    } else {
        let at = write(&app, &id, offset, u.length, body).await?;
        if at == u.length {
            finish(&app, &id, &by).await?;
        }
        at
    };
    let mut res = StatusCode::NO_CONTENT.into_response();
    set(&mut res, "upload-offset", at);
    Ok(res)
}

/// Puts the body after the `offset` bytes that are there, and gives how many there are then.
async fn write(app: &App, id: &str, offset: u64, length: u64, body: Body) -> Result<u64> {
    // Written at its place, not appended: a request that outlived its connection writes the same bytes again.
    let mut file =
        tokio::fs::OpenOptions::new().write(true).open(folder(app).join(id)).await.map_err(Error::internal)?;
    if offset != file.metadata().await.map_err(Error::internal)?.len() {
        return Err(Error::conflict("offset", "ask for the offset with HEAD and go on from there"));
    }
    file.seek(std::io::SeekFrom::Start(offset)).await.map_err(Error::internal)?;
    let mut at = offset;
    let mut parts = body.into_data_stream();
    let mut broke = None;
    while let Some(part) = parts.next().await {
        let part = match part {
            Ok(p) if at + p.len() as u64 <= length => p,
            Ok(_) => {
                broke = Some(Error::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large", "more than upload-length"));
                break;
            }
            Err(e) => {
                broke = Some(Error::bad(e.to_string()));
                break;
            }
        };
        file.write_all(&part).await.map_err(Error::internal)?;
        at += part.len() as u64;
    }
    file.flush().await.map_err(Error::internal)?;
    if let Some(e) = broke {
        // More than was announced means the request is not the file: none of it stays.
        if e.status == StatusCode::PAYLOAD_TOO_LARGE {
            file.set_len(offset).await.map_err(Error::internal)?;
        }
        return Err(e);
    }
    Ok(at)
}

/// Turns a whole upload into a file with the same id. After a refusal it stays, to be tried or cancelled.
/// In its own task: a connection that closes must not stop it halfway.
async fn finish(app: &Arc<App>, id: &str, by: &By) -> Result<()> {
    let (app, id, by) = (app.clone(), id.to_string(), by.clone());
    tokio::spawn(async move {
        let _one = turn(&app, &id).await;
        let u = find(&app, &id, &by).await?;
        if u.done {
            return Ok(());
        }
        let path = folder(&app).join(&id);
        let body = tokio::fs::read(&path).await.map_err(Error::internal)?;
        // Another request of the same upload may have cut it since it was seen whole.
        if (body.len() as u64) < u.length {
            return Err(Error::conflict("offset", "ask for the offset with HEAD and go on from there"));
        }
        let mut form = crate::files::Form::new(&app)?;
        form.add(&app, &filename(&u.meta), body).await?;
        if form.save(&app, by.owner.as_deref(), by.limited, Some(&id)).await?.is_empty() {
            return Err(Error::not_found());
        }
        // The sweep takes what stays behind.
        let _ = tokio::fs::remove_file(path).await;
        Ok(())
    })
    .await
    .map_err(Error::internal)?
}

async fn cancel(State(app): St, c: Caller, Path(id): Path<String>) -> Result<StatusCode> {
    let by = by(&c)?;
    let _one = turn(&app, &id).await;
    if find(&app, &id, &by).await?.done {
        return Err(Error::conflict("complete", "this upload is a file now, delete it at /files/{id}"));
    }
    app.db.admin("delete from _uploads where id = $1", &[id.as_str().into()]).await?;
    let _ = tokio::fs::remove_file(folder(&app).join(&id)).await;
    Ok(StatusCode::NO_CONTENT)
}

/// For clients that cannot send `PATCH` or `DELETE`, as the protocol asks.
async fn overridden(app: St, c: Caller, id: Path<String>, h: HeaderMap, body: Body) -> Result<Response> {
    match h.get("x-http-method-override").and_then(|v| v.to_str().ok()) {
        Some("PATCH") => append(app, c, id, h, body).await,
        Some("DELETE") => Ok(cancel(app, c, id).await?.into_response()),
        _ => Err(Error::new(StatusCode::METHOD_NOT_ALLOWED, "method", "send PATCH or DELETE")),
    }
}

/// Forgets uploads a day old, and every part that no unfinished upload has.
pub async fn sweep(app: &App) -> Result<()> {
    let old = now_ms() - 86_400_000;
    app.db.admin("delete from _uploads where created_at < $1", &[old.into()]).await?;
    // The folder first: an upload has its row before its part.
    let Ok(mut entries) = tokio::fs::read_dir(folder(app)).await else { return Ok(()) };
    let mut parts = Vec::new();
    while let Some(e) = entries.next_entry().await.map_err(Error::internal)? {
        parts.push(e);
    }
    let rows = app.db.admin_read("select id from _uploads where done = 0", &[]).await?;
    let kept: std::collections::HashSet<String> = rows.iter().map(|r| r[0].text()).collect();
    for e in parts {
        if !e.file_name().to_str().is_some_and(|n| kept.contains(n)) {
            // A part that is finished or cancelled right now is gone already.
            match tokio::fs::remove_file(e.path()).await {
                Err(x) if x.kind() != std::io::ErrorKind::NotFound => return Err(Error::internal(x)),
                _ => {}
            }
        }
    }
    Ok(())
}
