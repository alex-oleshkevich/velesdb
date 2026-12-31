//! Uploads that go on after a broken connection: TUS 1.0.0 with creation and termination.

use crate::app::{App, private_dir};
use crate::error::{Error, Result};
use crate::http::{Caller, St};
use crate::value::now_ms;
use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Request};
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
        .route("/files/tus/{id}", head(progress).patch(append).delete(cancel))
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
    name: String,
    length: u64,
}

async fn find(app: &App, id: &str, by: &By) -> Result<Option<Upload>> {
    let sql = "select name, length from _uploads where id = $1 and creator = $2";
    let rows = app.db.admin_read(sql, &[id.into(), by.creator.as_str().into()]).await?;
    Ok(rows.first().map(|r| Upload { name: r[0].text(), length: r[1].int() as u64 }))
}

/// The size of the file a finished upload became. Its answer may have been lost on the way.
async fn finished(app: &App, id: &str, by: &By) -> Result<u64> {
    let f = crate::files::find(app, id).await?;
    if f.dropped || f.owner != by.owner {
        return Err(Error::not_found());
    }
    Ok(f.size as u64)
}

async fn received(app: &App, id: &str) -> u64 {
    tokio::fs::metadata(folder(app).join(id)).await.map_or(0, |m| m.len())
}

fn number(h: &HeaderMap, name: &str) -> Result<u64> {
    let v = h.get(name).and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok());
    v.ok_or_else(|| Error::bad(format!("the header {name} needs a number")))
}

/// `filename <base64>` among the pairs of `upload-metadata`.
fn filename(h: &HeaderMap) -> String {
    let pairs = h.get("upload-metadata").and_then(|v| v.to_str().ok()).unwrap_or_default();
    let named = pairs.split(',').find_map(|p| p.trim().strip_prefix("filename "));
    let bytes = named.and_then(|v| base64::engine::general_purpose::STANDARD.decode(v).ok());
    bytes.map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()
}

async fn create(axum::extract::State(app): St, c: Caller, h: HeaderMap) -> Result<Response> {
    let by = by(&c)?;
    let length = number(&h, "upload-length")?;
    let limit = app.settings().file_limit_mb;
    if length > limit * 1024 * 1024 {
        return Err(Error::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large", format!("a file is at most {limit} MB")));
    }
    let id = uuid::Uuid::now_v7().to_string();
    let name: String = filename(&h).chars().take(200).collect();
    {
        let _turn = app.quota.lock().await;
        if let Some(me) = by.owner.as_deref().filter(|_| by.limited) {
            crate::files::fits(&app, me, length, None).await?;
        }
        app.db
            .admin(
                "insert into _uploads (id, creator, name, length, created_at) values ($1, $2, $3, $4, $5)",
                &[id.as_str().into(), by.creator.as_str().into(), name.into(), (length as i64).into(), now_ms().into()],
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

async fn progress(axum::extract::State(app): St, c: Caller, Path(id): Path<String>) -> Result<Response> {
    let by = by(&c)?;
    let (offset, length) = match find(&app, &id, &by).await? {
        Some(u) => (received(&app, &id).await, u.length),
        None => {
            let size = finished(&app, &id, &by).await?;
            (size, size)
        }
    };
    let mut res = StatusCode::OK.into_response();
    set(&mut res, "upload-offset", offset);
    set(&mut res, "upload-length", length);
    Ok(res)
}

async fn append(
    axum::extract::State(app): St,
    c: Caller,
    Path(id): Path<String>,
    h: HeaderMap,
    body: Body,
) -> Result<Response> {
    let by = by(&c)?;
    if h.get(header::CONTENT_TYPE).is_none_or(|v| v != "application/offset+octet-stream") {
        let problem = "send application/offset+octet-stream";
        return Err(Error::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "type", problem));
    }
    let offset = number(&h, "upload-offset")?;
    let Some(u) = find(&app, &id, &by).await? else {
        finished(&app, &id, &by).await?;
        return Err(Error::conflict("complete", "this upload is complete"));
    };
    // Written at its place, not appended: a request that outlived its connection writes the same bytes again.
    let mut file =
        tokio::fs::OpenOptions::new().write(true).open(folder(&app).join(&id)).await.map_err(Error::internal)?;
    if offset != file.metadata().await.map_err(Error::internal)?.len() {
        return Err(Error::conflict("offset", "ask for the offset with HEAD and go on from there"));
    }
    file.seek(std::io::SeekFrom::Start(offset)).await.map_err(Error::internal)?;
    let mut at = offset;
    let mut parts = body.into_data_stream();
    let mut broke = None;
    while let Some(part) = parts.next().await {
        let part = match part {
            Ok(p) if at + p.len() as u64 <= u.length => p,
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
    if at == u.length {
        finish(&app, &id, &by).await?;
    }
    let mut res = StatusCode::NO_CONTENT.into_response();
    set(&mut res, "upload-offset", at);
    Ok(res)
}

/// Turns a whole upload into a file with the same id. After a refusal it stays, to be tried or cancelled.
async fn finish(app: &App, id: &str, by: &By) -> Result<()> {
    let Some(u) = find(app, id, by).await? else { return Ok(()) };
    let path = folder(app).join(id);
    let body = tokio::fs::read(&path).await.map_err(Error::internal)?;
    let mut form = crate::files::Form::new(app)?;
    form.add(app, &u.name, body).await?;
    form.save(app, by.owner.as_deref(), by.limited, Some(id)).await?;
    // The sweep takes what stays behind.
    let _ = tokio::fs::remove_file(path).await;
    Ok(())
}

async fn cancel(axum::extract::State(app): St, c: Caller, Path(id): Path<String>) -> Result<StatusCode> {
    let by = by(&c)?;
    let sql = "delete from _uploads where id = $1 and creator = $2 returning id";
    if app.db.admin(sql, &[id.as_str().into(), by.creator.as_str().into()]).await?.is_empty() {
        return Err(Error::not_found());
    }
    let _ = tokio::fs::remove_file(folder(&app).join(&id)).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Forgets uploads a day old, and every part without an upload.
pub async fn sweep(app: &App) -> Result<()> {
    let old = now_ms() - 86_400_000;
    app.db.admin("delete from _uploads where created_at < $1", &[old.into()]).await?;
    // The folder first: an upload has its row before its part.
    let Ok(mut entries) = tokio::fs::read_dir(folder(app)).await else { return Ok(()) };
    let mut parts = Vec::new();
    while let Some(e) = entries.next_entry().await.map_err(Error::internal)? {
        parts.push(e);
    }
    let rows = app.db.admin_read("select id from _uploads", &[]).await?;
    let kept: std::collections::HashSet<String> = rows.iter().map(|r| r[0].text()).collect();
    for e in parts {
        if !e.file_name().to_str().is_some_and(|n| kept.contains(n)) {
            tokio::fs::remove_file(e.path()).await.map_err(Error::internal)?;
        }
    }
    Ok(())
}
