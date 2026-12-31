use crate::app::App;
use crate::db::{Tx, Who};
use crate::error::{Error, Result};
use crate::schema::{Kind, Table};
use crate::sql::{Auth, Dialect};
use crate::value::{Row, Val, now_ms};
use axum::http::StatusCode;
use serde::Serialize;
use serde_json::Value as Json;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

#[derive(Debug, Serialize)]
pub struct File {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub size: i64,
    pub sha256: String,
    #[serde(skip)]
    pub owner: Option<String>,
    pub table: Option<String>,
    pub record: Option<String>,
    pub field: Option<String>,
    pub created_at: String,
    /// Is or was in a personal field. Such a file never moves to an open one.
    #[serde(skip)]
    pub personal: bool,
    /// Waits for the sweep.
    #[serde(skip)]
    pub dropped: bool,
}

const COLUMNS: &str = "id, name, mime, size, sha256, owner, table_name, record_id, field, created_at, personal";

fn file(r: &[Val]) -> File {
    File {
        id: r[0].text(),
        name: r[1].text(),
        mime: r[2].text(),
        size: r[3].int(),
        sha256: r[4].text(),
        owner: r[5].opt(),
        table: r[6].opt(),
        record: r[7].opt(),
        field: r[8].opt(),
        created_at: crate::value::iso(r[9].int()),
        personal: r[10].int() != 0,
        dropped: r[9].int() == 0 && r[7].opt().is_none(),
    }
}

/// The type by content. What a browser could run as a page of this site is never shown as one.
fn sniff(b: &[u8]) -> &'static str {
    let at = |n: usize, s: &[u8]| b.get(n..n + s.len()) == Some(s);
    match () {
        _ if at(0, b"\x89PNG\r\n\x1a\n") => "image/png",
        _ if at(0, b"\xff\xd8\xff") => "image/jpeg",
        _ if at(0, b"GIF8") => "image/gif",
        _ if at(0, b"RIFF") && at(8, b"WEBP") => "image/webp",
        _ if at(4, b"ftypavif") => "image/avif",
        _ if at(4, b"ftyp") => "video/mp4",
        _ if at(0, b"\x1aE\xdf\xa3") => "video/webm",
        _ if at(0, b"ID3") || at(0, b"\xff\xfb") => "audio/mpeg",
        _ if at(0, b"OggS") => "audio/ogg",
        _ if at(0, b"%PDF-") => "application/pdf",
        _ if at(0, b"PK\x03\x04") => "application/zip",
        _ if at(0, b"\x1f\x8b") => "application/gzip",
        _ if !b.contains(&0) && std::str::from_utf8(b).is_ok() => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

pub fn inline(mime: &str) -> bool {
    ["image/", "video/", "audio/", "application/pdf"].iter().any(|p| mime.starts_with(p))
}

/// Cuts the EXIF part out of a JPEG: it holds the place and the camera. The turn of the picture stays.
pub fn without_exif(b: Vec<u8>) -> Vec<u8> {
    if !b.starts_with(b"\xff\xd8") {
        return b;
    }
    let mut out = b[..2].to_vec();
    let mut at = 2;
    while let Some(&[0xff, kind, hi, lo]) = b.get(at..at + 4) {
        let end = at + 2 + usize::from(u16::from_be_bytes([hi, lo]));
        // The length counts its own two bytes, so less than two is a broken file.
        if kind == 0xda || end < at + 4 || end > b.len() {
            break;
        }
        let part = &b[at..end];
        if kind == 0xe1 && part[4..].starts_with(b"Exif\0\0") {
            if let Some(turn) = orientation(&part[10..]).filter(|t| (2..=8).contains(t)) {
                out.extend(
                    b"\xff\xe1\x00\x22Exif\0\0MM\x00\x2a\x00\x00\x00\x08\x00\x01\x01\x12\x00\x03\x00\x00\x00\x01\x00",
                );
                out.push(turn);
                out.extend([0; 6]);
            }
        } else if kind != 0xe1 && kind != 0xed {
            out.extend(part);
        }
        at = end;
    }
    out.extend(&b[at..]);
    out
}

fn orientation(tiff: &[u8]) -> Option<u8> {
    let big = tiff.starts_with(b"MM");
    let short = |at: usize| {
        let p = [*tiff.get(at)?, *tiff.get(at + 1)?];
        Some(if big { u16::from_be_bytes(p) } else { u16::from_le_bytes(p) })
    };
    let first = if big { short(6)? } else { short(4)? } as usize;
    (0..short(first)? as usize)
        .map(|k| first + 2 + k * 12)
        .find(|at| short(*at) == Some(0x0112))
        .and_then(|at| short(at + 8))
        .and_then(|t| u8::try_from(t).ok())
}

pub fn blob_key(sha: &str) -> String {
    format!("{}/{}/{sha}", &sha[..2], &sha[2..4])
}

/// The files of one form, kept on disk until all of them are accepted: a form can be far larger than memory.
pub struct Form {
    spool: tokio::fs::File,
    files: Vec<Staged>,
}

struct Staged {
    name: String,
    mime: &'static str,
    sha: String,
    size: usize,
}

impl Form {
    pub fn new(app: &App) -> Result<Form> {
        // Not the temp folder of the system, which may live in memory.
        let spool = tempfile::tempfile_in(&app.config.data).map_err(Error::internal)?;
        Ok(Form { spool: tokio::fs::File::from_std(spool), files: Vec::new() })
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub async fn add(&mut self, app: &App, name: &str, body: Vec<u8>) -> Result<()> {
        let limit = app.settings().file_limit_mb;
        if body.len() as u64 > limit * 1024 * 1024 {
            let problem = format!("a file is at most {limit} MB");
            return Err(Error::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large", problem));
        }
        let body = without_exif(body);
        let name: String = name.chars().filter(|c| !c.is_control() && !"/\\\"".contains(*c)).take(200).collect();
        self.spool.write_all(&body).await.map_err(Error::internal)?;
        let name = if name.is_empty() { "file".into() } else { name };
        self.files.push(Staged { name, mime: sniff(&body), sha: crate::crypto::sha(&body), size: body.len() });
        Ok(())
    }

    /// Saves every file, or none when the quota refuses the form.
    /// `person` is an owner whose files count against it: not the studio team, not a key.
    /// `upload` is the resumable upload that becomes the one file of this form and gives it its id.
    pub async fn save(
        mut self,
        app: &App,
        owner: Option<&str>,
        person: bool,
        upload: Option<&str>,
    ) -> Result<Vec<File>> {
        let _shared = app.files.read().await;
        let mut _turn = None;
        if let Some(me) = owner.filter(|_| person) {
            _turn = Some(app.quota.lock().await);
            fits(app, me, self.files.iter().map(|f| f.size as u64).sum(), upload).await?;
        }
        // A write of tokio fails late: without this a full disk goes unnoticed.
        self.spool.flush().await.map_err(Error::internal)?;
        self.spool.rewind().await.map_err(Error::internal)?;
        for f in &self.files {
            let mut body = vec![0; f.size];
            self.spool.read_exact(&mut body).await.map_err(Error::internal)?;
            app.blobs.put(&blob_key(&f.sha), body).await?;
        }
        // One transaction, so a form never stays in part.
        let mut tx = app.db.write(Who::Admin).await?;
        if let Some(id) = upload {
            let sql = "update _uploads set done = 1 where id = $1 and done = 0 returning id";
            if tx.query(sql, &[id.into()]).await?.is_empty() {
                // It went with its person or with its day, and so does what was just stored.
                // Every lock first: an upload holds `files` while it waits for `quota`.
                drop((tx, _turn, _shared));
                let _alone = app.files.write().await;
                for f in &self.files {
                    forget_unused(app, &f.sha).await?;
                }
                return Ok(vec![]);
            }
        }
        let mut saved = Vec::new();
        for f in self.files {
            let rows = tx
                .query(
                    &format!(
                        "insert into _files (id, bucket, name, mime, size, sha256, owner, created_at) values ($1, 'main', $2, $3, $4, $5, $6, $7) returning {COLUMNS}"
                    ),
                    &[
                        upload.map_or_else(|| uuid::Uuid::now_v7().to_string(), str::to_string).into(),
                        f.name.into(),
                        f.mime.into(),
                        (f.size as i64).into(),
                        f.sha.into(),
                        owner.map(str::to_string).into(),
                        now_ms().into(),
                    ],
                )
                .await?;
            saved.push(file(&rows[0]));
        }
        tx.commit().await?;
        Ok(saved)
    }
}

/// Refuses when the files of a person and their unfinished uploads, but `except`, leave no room for `size` bytes.
/// The caller holds `app.quota` until what it adds is written.
pub async fn fits(app: &App, me: &str, size: u64, except: Option<&str>) -> Result<()> {
    let most = app.settings().file_quota_mb;
    if most == 0 {
        return Ok(());
    }
    let sql = "select cast(coalesce((select sum(size) from _files where owner = $1 and created_at > 0), 0)
               + coalesce((select sum(length) from _uploads where creator = $1 and id <> $2 and done = 0), 0) as bigint)";
    let used = app.db.admin_read(sql, &[me.into(), except.unwrap_or_default().into()]).await?[0][0].int() as u64;
    if used + size > most * 1024 * 1024 {
        let problem = format!("your files are at most {most} MB together, delete some first");
        return Err(Error::new(StatusCode::PAYLOAD_TOO_LARGE, "quota", problem));
    }
    Ok(())
}

/// Ties files to the row that names them. Only the one who uploaded a file can give it to a row.
pub async fn claim(
    tx: &mut Tx,
    t: &Table,
    table: &str,
    id: &str,
    row: &Row,
    old: Option<&Row>,
    person: Option<&Auth>,
) -> Result<()> {
    for (n, f) in t.fields.iter().filter(|(n, f)| f.kind == Kind::Files && row.contains_key(*n)) {
        let ids = |v: Option<&Json>| v.filter(|v| v.is_array()).map_or_else(|| "[]".to_string(), Json::to_string);
        let before = ids(old.and_then(|r| r.get(n)));
        let mut p: Vec<Val> = vec![
            table.into(),
            id.into(),
            n.into(),
            ids(row.get(n)).into(),
            before.into(),
            person.is_none().into(),
            f.personal.into(),
        ];
        let ok = if tx.dialect() == Dialect::Postgres {
            tx.query("select velesdb.claim_files($1, $2, $3, $4, $5, $6, $7)", &p).await?[0][0].truthy()
        } else {
            p.push(person.and_then(|a| a.id.clone()).into());
            let list = "(select value from json_each($4))";
            let previous = "(select value from json_each($5))";
            let found = tx
                .query(
                    &format!(
                        "select (select count(*) from _files where id in {list} and ((table_name = $1 and record_id = $2 and field = $3 and id in {previous})
                         or (record_id is null and created_at > 0 and ($7 or personal = 0) and ($6 or owner = $8)))) = json_array_length($4)"
                    ),
                    &p,
                )
                .await?[0][0]
                .truthy();
            if found {
                let free = "update _files set table_name = null, record_id = null, field = null";
                tx.query(
                    &format!("{free} where table_name = $1 and record_id = $2 and field = $3 and id in {previous} and id not in {list}"),
                    &p[..5],
                )
                .await?;
                tx.query(
                    &format!("update _files set table_name = $1, record_id = $2, field = $3, personal = max(personal, $5) where id in {list}"),
                    &[&p[..4], &p[6..7]].concat(),
                )
                .await?;
            }
            found
        };
        if !ok {
            return Err(Error::field(n, "names a file you did not upload, another row uses or a personal field held"));
        }
    }
    Ok(())
}

pub async fn find(app: &App, id: &str) -> Result<File> {
    let rows = app.db.admin_read(&format!("select {COLUMNS} from _files where id = $1"), &[id.into()]).await?;
    rows.first().map(|r| file(r)).ok_or_else(Error::not_found)
}

/// Marks the files of personal fields as the schema says now.
pub async fn mark(tx: &mut Tx, schema: &crate::schema::Schema) -> std::result::Result<(), crate::db::DbError> {
    for (t, d) in &schema.tables {
        for (n, f) in d.fields.iter().filter(|(_, f)| f.kind == Kind::Files) {
            let sql = "update _files set personal = $1 where table_name = $2 and field = $3 and personal <> $1";
            tx.query(sql, &[i64::from(f.personal).into(), t.into(), n.into()]).await?;
        }
    }
    Ok(())
}

/// A file is open to whoever can read the field that names it, and before that to its owner.
pub async fn readable(app: &App, id: &str, person: Option<&Auth>, veiled: Option<&str>) -> Result<File> {
    let f = find(app, id).await?;
    if let Some(me) = veiled
        && (f.personal || f.record.is_none() && f.owner.as_deref() != Some(me))
    {
        return Err(Error::forbidden(format!("this file {}", crate::records::CLOSED)));
    }
    if f.dropped {
        return Err(Error::not_found());
    }
    let Some(me) = person else { return Ok(f) };
    if f.record.is_some() {
        return if named(app, &f, person).await? { Ok(f) } else { Err(Error::not_found()) };
    }
    if me.id.is_some() && f.owner == me.id { Ok(f) } else { Err(Error::not_found()) }
}

pub async fn named(app: &App, f: &File, person: Option<&Auth>) -> Result<bool> {
    let (Some(t), Some(r), Some(n)) = (&f.table, &f.record, &f.field) else { return Ok(false) };
    let schema = app.schema();
    let scope = app.scope(&schema, person);
    let mut tx = app.db.read(scope.who()).await?;
    let Ok(Some(row)) = scope.get_in(&mut tx, t, r, Some(n)).await else { return Ok(false) };
    Ok(row.get(n).and_then(Json::as_array).is_some_and(|l| l.iter().any(|v| v == f.id.as_str())))
}

pub fn sign(app: &App, id: &str, until: i64) -> String {
    crate::crypto::b64(&crate::crypto::hmac(
        &crate::crypto::derive(&app.secret, "file-links"),
        format!("{id}.{until}").as_bytes(),
    ))
}

/// Forgets files no row has named for a day, and then blobs no file needs.
pub async fn sweep(app: &App) -> Result<usize> {
    let _alone = app.files.write().await;
    let old = now_ms() - 86_400_000;
    let gone = app
        .db
        .admin("delete from _files where record_id is null and created_at < $1 returning sha256", &[old.into()])
        .await?;
    let mut n = 0;
    for r in gone {
        n += usize::from(forget_unused(app, &r[0].text()).await?);
    }
    Ok(n)
}

/// Removes a content that no file has. The caller holds `app.files` alone.
async fn forget_unused(app: &App, sha: &str) -> Result<bool> {
    let used = app.db.admin_read("select id from _files where sha256 = $1 limit 1", &[sha.into()]).await?;
    if used.is_empty() {
        app.blobs.delete(&blob_key(sha)).await?;
    }
    Ok(used.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_in_disguise_is_not_shown_as_a_page() {
        assert_eq!(sniff(b"<html><script>alert(1)</script>"), "text/plain; charset=utf-8");
        assert!(!inline(sniff(b"<svg onload=alert(1)>")));
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\n...."), "image/png");
    }

    #[test]
    fn a_broken_picture_stays_as_it_is() {
        for b in [&b"\xff\xd8\xff\xe1\x00\x00"[..], b"\xff\xd8\xff\xe1\x00\x01xx", b"\xff\xd8\xff"] {
            assert_eq!(without_exif(b.to_vec()), b);
        }
    }

    #[test]
    fn exif_goes_and_the_turn_stays() {
        let mut tiff = b"MM\x00\x2a\x00\x00\x00\x08\x00\x02".to_vec();
        tiff.extend(b"\x01\x12\x00\x03\x00\x00\x00\x01\x00\x06\x00\x00");
        tiff.extend(b"\x88\x25\x00\x04\x00\x00\x00\x01SECRETGPS");
        let mut jpg = b"\xff\xd8\xff\xe1".to_vec();
        jpg.extend(((tiff.len() + 8) as u16).to_be_bytes());
        jpg.extend(b"Exif\0\0");
        jpg.extend(&tiff);
        jpg.extend(b"\xff\xda\x00\x02pixels");
        let out = without_exif(jpg);
        assert!(!out.windows(6).any(|w| w == b"SECRET"));
        assert!(out.ends_with(b"pixels"));
        let at = out.windows(6).position(|w| w == b"Exif\0\0").unwrap();
        assert_eq!(orientation(&out[at + 6..]), Some(6));
        let len = u16::from_be_bytes([out[4], out[5]]) as usize;
        assert_eq!(&out[4 + len..4 + len + 2], b"\xff\xda");
    }
}
