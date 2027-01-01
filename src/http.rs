use crate::app::App;
use crate::auth::{self, Client, Entry, Proof, Session};
use crate::db::Who;
use crate::error::{Error, Result};
use crate::functions::Can;
use crate::records::{ListQuery, Scope};
use crate::schema::USERS;
use crate::sql::Auth;
use crate::value::{Row, now_ms};
use axum::body::Body;
use axum::extract::{ConnectInfo, DefaultBodyLimit, FromRequestParts, Path, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

pub type St = State<Arc<App>>;
const COOKIE: &str = "velesdb_session";

/// Who sent a request, worked out once.
#[derive(Clone)]
pub enum Caller {
    Visitor(Auth),
    /// An administrator who looks as somebody else, by the header `x-velesdb-as`.
    As {
        auth: Auth,
        session: Session,
    },
    Person {
        auth: Auth,
        session: Session,
    },
    Key {
        id: String,
        can: Can,
    },
    /// An administrator who asked to skip the rules by the header `x-velesdb-admin`.
    Admin {
        auth: Auth,
        session: Session,
    },
}

impl Caller {
    pub fn person(&self) -> Option<&Auth> {
        match self {
            Caller::Visitor(a) | Caller::Person { auth: a, .. } | Caller::As { auth: a, .. } => Some(a),
            Caller::Key { .. } | Caller::Admin { .. } => None,
        }
    }
    pub fn signed_in(&self) -> Result<(&Auth, &Session)> {
        match self {
            Caller::Person { auth, session } | Caller::Admin { auth, session } => Ok((auth, session)),
            _ => Err(Error::sign_in()),
        }
    }
    /// Who a file uploaded now belongs to. The file of a key has no owner.
    pub fn uploader(&self) -> Result<Option<String>> {
        match self {
            Caller::Visitor(_) => Err(Error::sign_in()),
            Caller::Key { can, .. } => {
                can.need("files", "write")?;
                Ok(None)
            }
            _ => Ok(Some(self.signed_in()?.1.user.clone())),
        }
    }
    /// Only an owner changes accounts of the studio team.
    pub fn scope<'a>(&'a self, app: &'a App, schema: &'a crate::schema::Schema) -> Scope<'a> {
        let admin = if let Caller::Admin { session, .. } = self { Some(session) } else { None };
        let staff = admin.is_some_and(|s| s.admin.as_deref() == Some("owner"));
        let me = admin.map(|s| s.user.as_str());
        Scope { staff, me, veil: self.veiled(), can: self.can(), ..app.scope(schema, self.person()) }
    }
    /// Someone of the studio who may not see personal data. Looking as another person does not lift it.
    pub fn veiled(&self) -> bool {
        self.behind_veil().is_some()
    }
    /// The id of that member.
    pub fn behind_veil(&self) -> Option<&str> {
        match self {
            Caller::Admin { session, .. } | Caller::As { session, .. } if !session.personal => Some(&session.user),
            _ => None,
        }
    }
    pub fn can(&self) -> Option<&Can> {
        match self {
            Caller::Key { can, .. } => Some(can),
            _ => None,
        }
    }
    /// Whoever sets the address of an account can reset its password, so it is as careful as deleting one.
    pub fn may_touch(&self, table: &str, row: Option<&Row>, delete: bool) -> Result<()> {
        match self {
            Caller::Admin { session, .. } if takes_account(table, row, delete) => auth::need_sudo(session),
            _ => Ok(()),
        }
    }
    pub fn name(&self) -> String {
        match self {
            Caller::Visitor(_) => "visitor".into(),
            Caller::Key { id, .. } => format!("key:{id}"),
            Caller::As { auth, session } => format!("{} as {}", session.user, auth.id.as_deref().unwrap_or("visitor")),
            Caller::Person { session, .. } | Caller::Admin { session, .. } => match &session.via {
                Some(v) => format!("{v} as {}", session.user),
                None => session.user.clone(),
            },
        }
    }
    pub fn allows_read(&self, schema: &crate::schema::Schema, name: &str) -> Result<()> {
        match self {
            Caller::Key { can, .. } => can.need_read(schema, name),
            _ => Ok(()),
        }
    }
    /// A server key works only on the tables it was given.
    pub fn allows(&self, table: &str, action: &str) -> Result<()> {
        match self {
            Caller::Key { can, .. } => can.need(table, action),
            _ => Ok(()),
        }
    }
}

fn takes_account(table: &str, row: Option<&Row>, delete: bool) -> bool {
    table == USERS && (delete || row.is_some_and(|r| r.contains_key("email")))
}

/// Browsers share cookies between ports, so servers on one machine need different names.
fn cookie_name(app: &App) -> String {
    format!("{COOKIE}_{}", &crate::crypto::derive_hex(&app.secret, "cookie")[..8])
}

/// What even a viewer does: their own account, opening instances, and questions too long for an address.
fn own(path: &str) -> bool {
    path.starts_with("/auth/")
        || (path.starts_with("/panel/") && path.ends_with("/open"))
        || ["/admin/rules/explain", "/admin/analytics/funnel"].contains(&path)
}

fn cookie<'a>(app: &App, h: &'a HeaderMap) -> Option<&'a str> {
    let name = cookie_name(app);
    h.get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|p| p.trim().strip_prefix(name.as_str())?.strip_prefix('='))
}

/// A page of another site can make the browser send the cookie, but cannot hide where it comes from.
fn same_site(app: &App, h: &HeaderMap) -> bool {
    let own = |o: &str| o == app.config.public_url || app.settings().origins.iter().any(|a| a == o);
    match (h.get(header::ORIGIN).and_then(|o| o.to_str().ok()), h.get("sec-fetch-site").and_then(|s| s.to_str().ok())) {
        (Some(o), _) => own(o),
        (None, Some(s)) => s == "same-origin" || s == "none",
        (None, None) => false,
    }
}

async fn who(app: &App, h: &HeaderMap, method: &Method, path: &str, ip: &str) -> Result<Caller> {
    let bearer = h.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
    let token = match (bearer, cookie(app, h)) {
        (Some(t), _) => t,
        (None, Some(c)) => {
            if !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) && !same_site(app, h) {
                return Err(Error::forbidden("this request comes from another site"));
            }
            c
        }
        _ => return Ok(Caller::Visitor(Auth::default())),
    };
    if token.starts_with("vk_") {
        let sql = "select id, can, expires_at, revoked_at, used_at, nets from _keys where hash = $1";
        let r = app.db.admin_read(sql, &[crate::crypto::sha(token).into()]).await?.pop();
        let now = now_ms();
        let r = r.filter(|r| r[3].opt().is_none() && r[2].opt().is_none_or(|_| r[2].int() > now));
        let bad = || Error::new(StatusCode::UNAUTHORIZED, "key", "this key does not work");
        let r = r.ok_or_else(bad)?;
        let nets: Vec<String> = serde_json::from_str(&r[5].text()).map_err(Error::internal)?;
        if !nets.is_empty() && !nets.iter().any(|n| n.parse::<auth::Net>().is_ok_and(|n| n.holds(ip))) {
            tracing::warn!("key {} was used from {ip}, which it does not allow", r[0].text());
            return Err(bad());
        }
        if r[4].int() < now - 60_000 {
            app.db.admin("update _keys set used_at = $1 where id = $2", &[now.into(), r[0].clone()]).await?;
        }
        return Ok(Caller::Key { id: r[0].text(), can: serde_json::from_str(&r[1].text()).unwrap_or_default() });
    }
    let Some(session) = auth::session(app, token).await? else {
        // A stale cookie must not lock a visitor out of what is open to everyone.
        let studio = h.contains_key("x-velesdb-admin") && !path.starts_with("/auth/") && path != "/admin/setup";
        return if bearer.is_some() || studio { Err(Error::sign_in()) } else { Ok(Caller::Visitor(Auth::default())) };
    };
    let me = app.auth_of(&session.user, session.sudo_at).await?.ok_or_else(Error::sign_in)?;
    let flag = |n: &str| h.get(n).and_then(|v| v.to_str().ok()).map(str::to_string);
    let other = flag("x-velesdb-as");
    // Panel entries were proven in the panel, and somebody else's session has no factors of its own.
    let need = app.schema().roles.get(&me.role).is_some_and(|r| r.mfa);
    // Whoever signed in must still be able to add that factor, to sign out and to sign in as somebody else.
    let account = ["/auth/", "/studio", "/health", "/admin/setup"].iter().any(|p| path.starts_with(p));
    if need && !session.mfa && session.via.is_none() && !session.by_panel && (!account || other.is_some()) {
        return Err(Error::new(
            StatusCode::FORBIDDEN,
            "mfa",
            "this role needs a second factor, add one to your account",
        ));
    }
    if let Some(who) = other {
        if session.admin.is_none() {
            return Err(Error::forbidden("only an administrator can look as somebody else"));
        }
        if *method != Method::GET {
            return Err(Error::forbidden("looking as somebody else is only for reading"));
        }
        let auth = if who == "visitor" {
            Auth::default()
        } else {
            app.auth_of(&who, 0).await?.ok_or_else(Error::not_found)?
        };
        return Ok(Caller::As { auth, session });
    }
    if flag("x-velesdb-admin").is_some() && !(account && session.admin.is_none()) {
        if session.admin.is_none() {
            return Err(Error::forbidden("you are not an administrator here"));
        }
        if session.admin.as_deref() == Some("viewer") && *method != Method::GET && !own(path) {
            return Err(Error::forbidden("your role in the studio can only read"));
        }
        return Ok(Caller::Admin { auth: me, session });
    }
    Ok(Caller::Person { auth: me, session })
}

impl FromRequestParts<Arc<App>> for Caller {
    type Rejection = Error;
    async fn from_request_parts(p: &mut Parts, app: &Arc<App>) -> Result<Caller> {
        if let Some(c) = p.extensions.get::<Caller>() {
            return Ok(c.clone());
        }
        who(app, &p.headers, &p.method, p.uri.path(), &client(app, &p.headers, &p.extensions).ip).await
    }
}

impl FromRequestParts<Arc<App>> for Client {
    type Rejection = Error;
    async fn from_request_parts(p: &mut Parts, app: &Arc<App>) -> Result<Client> {
        Ok(client(app, &p.headers, &p.extensions))
    }
}

/// The last address is the one our own proxy wrote, earlier ones are whatever the client sent, bytes of any kind too.
pub fn forwarded(h: &HeaderMap) -> Option<String> {
    let last = h.get_all("x-forwarded-for").iter().next_back()?.as_bytes().rsplit(|b| *b == b',').next()?;
    Some(String::from_utf8_lossy(last).trim().to_string())
}

fn client(app: &App, h: &HeaderMap, e: &axum::http::Extensions) -> Client {
    let text = |n: &str| h.get(n).and_then(|v| v.to_str().ok());
    let direct = e.get::<ConnectInfo<SocketAddr>>().map(|c| c.0.ip().to_string());
    Client {
        ip: forwarded(h).filter(|_| app.config.trust_proxy).or(direct).unwrap_or_default(),
        agent: text("user-agent").unwrap_or("").into(),
    }
}

/// JSON of a request with errors in the form of this API.
pub struct Body2<T>(pub T);

impl<S: Send + Sync, T: serde::de::DeserializeOwned> axum::extract::FromRequest<S> for Body2<T> {
    type Rejection = Error;
    async fn from_request(r: Request, s: &S) -> Result<Self> {
        let kind =
            r.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).and_then(|v| v.split(';').next());
        // A form of another site cannot send this type, so it cannot sign a visitor into a stranger's account.
        if !kind.is_some_and(|k| k.trim().eq_ignore_ascii_case("application/json")) {
            return Err(Error::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "body", "send application/json"));
        }
        let b =
            axum::body::Bytes::from_request(r, s).await.map_err(|e| Error::new(e.status(), "body", e.body_text()))?;
        serde_json::from_slice(&b).map(Body2).map_err(|e| Error::bad(format!("the body: {e}")))
    }
}

pub fn router(app: Arc<App>) -> Router {
    let api = Router::new()
        .route("/api/batch", post(batch))
        .route("/api/{table}", get(list).post(create).patch(update_many).delete(delete_many))
        .route("/api/{table}/group", get(group))
        .route("/api/{table}/{id}", get(one).patch(update).delete(remove).put(upsert))
        .layer(middleware::from_fn_with_state(app.clone(), once))
        .layer(middleware::from_fn_with_state(app.clone(), of_table))
        .layer(DefaultBodyLimit::max(4 * 1024 * 1024));
    let own = Router::new()
        .route("/auth/sign-up", post(sign_up))
        .route("/auth/sign-in", post(sign_in))
        .route("/auth/sign-out", post(sign_out))
        .route("/auth/mfa", post(mfa))
        .route("/auth/link", post(link).get(page_link))
        .route("/auth/link/confirm", post(link_confirm))
        .route("/auth/verify", post(verify).get(page_link))
        .route("/auth/reset", post(reset_ask).get(page_link))
        .route("/auth/reset/confirm", post(reset_confirm))
        .route("/auth/password", post(password))
        .route("/auth/sudo", post(sudo))
        .route("/auth/me", get(me).patch(me_change).delete(me_delete))
        .route("/auth/sessions", get(sessions))
        .route("/auth/sessions/{id}", delete(session_end))
        .route("/auth/totp", post(totp).delete(totp_off))
        .route("/auth/totp/confirm", post(totp_confirm))
        .route("/auth/passkeys", get(crate::passkey::list))
        .route("/auth/passkeys/options", post(crate::passkey::add_options))
        .route("/auth/passkeys/add", post(crate::passkey::add))
        .route("/auth/passkeys/{id}", delete(crate::passkey::remove))
        .route("/auth/passkey/options", post(crate::passkey::options))
        .route("/auth/passkey", post(crate::passkey::sign_in))
        .route("/auth/oauth/{provider}", get(oauth))
        .route("/auth/oauth/{provider}/callback", get(oauth_back))
        .route("/auth/external/{provider}", post(external))
        .route("/auth/test-provider", get(test_provider))
        .layer(DefaultBodyLimit::max(64 * 1024));
    let files = Router::new()
        .route("/files", post(upload))
        .route("/files/{id}", get(download).delete(file_delete))
        .route("/files/{id}/link", post(file_link))
        .layer(DefaultBodyLimit::max(1024 * 1024 * 1024));
    let rest = Router::new()
        .route("/health", get(health))
        .route("/events", get(crate::live::events))
        .route("/channels/{name}", post(crate::live::say))
        .route("/fn/{name}", post(call_function))
        .route("/q/{name}", get(crate::admin::run_saved))
        .route("/track", post(crate::track::take))
        .route("/openapi.json", get(openapi));
    Router::new()
        .merge(api)
        .merge(own)
        .merge(files)
        .merge(crate::tus::router())
        .merge(rest)
        .merge(crate::admin::router())
        .merge(crate::panel::router())
        .merge(crate::studio::router())
        .fallback(|| async { Error::not_found() })
        .layer(middleware::from_fn_with_state(app.clone(), around))
        .layer(tower_http::compression::CompressionLayer::new().gzip(true))
        .with_state(app)
}

/// Goes around every request: closed for work, limits, other origins, safe headers, the log.
async fn around(State(app): St, mut req: Request, next: Next) -> Response {
    let start = std::time::Instant::now();
    let s = app.settings();
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    let origin = req.headers().get(header::ORIGIN).cloned();
    let open =
        origin.as_ref().and_then(|o| o.to_str().ok()).is_some_and(|o| s.origins.iter().any(|a| a == o || a == "*"));
    let from = client(&app, req.headers(), req.extensions());
    let net = from.net();
    let caller = who(&app, req.headers(), &method, &path, &from.ip).await;
    let name = caller.as_ref().map_or("visitor".into(), Caller::name);
    let studio = path.starts_with("/admin")
        || path.starts_with("/panel")
        || path.starts_with("/auth")
        || path.starts_with("/studio");
    // Guessing tokens counts too, and has its own count: a page with an old token must not stop its neighbours.
    let limit = match &caller {
        Err(_) => app.limit(format!("refused {net}"), 100.0, 60_000.0),
        // Settings must not lock their own screen.
        Ok(Caller::Visitor(_)) if studio => app.limit(format!("studio {net}"), 600.0, 10_000.0),
        Ok(Caller::Admin { .. } | Caller::As { .. }) => app.limit(format!("studio {name}"), 600.0, 10_000.0),
        Ok(Caller::Visitor(_)) => app.per_minute(format!("all {net}"), s.requests_address),
        Ok(Caller::Person { .. }) => app.per_minute(format!("all {name}"), s.requests_person),
        Ok(Caller::Key { .. }) => app.per_minute(format!("all {name}"), s.requests_key),
    };
    let refused = if method == Method::OPTIONS {
        let mut res = StatusCode::NO_CONTENT.into_response();
        if path.starts_with("/files/tus") {
            crate::tus::describe(&app, &mut res);
        }
        Some(res)
    } else if let Err(e) = limit {
        Some(e.into_response())
    } else if !s.closed.is_empty() && !studio {
        Some(Error::new(StatusCode::SERVICE_UNAVAILABLE, "closed", s.closed.clone()).into_response())
    } else if s.read_only && (!studio || path == "/auth/me") && !matches!(method, Method::GET | Method::HEAD) {
        Some(Error::new(StatusCode::SERVICE_UNAVAILABLE, "read_only", "only reading works now").into_response())
    } else {
        None
    };
    let res = match (refused, caller) {
        (Some(r), _) => r,
        (None, Err(e)) => e.into_response(),
        (None, Ok(c)) => {
            req.extensions_mut().insert(c);
            next.run(req).await
        }
    };
    let status = i64::from(res.status().as_u16());
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    if !path.starts_with("/studio") && path != "/health" && method != Method::OPTIONS {
        let user = Some(name).filter(|n| n != "visitor");
        let ms = crate::value::Val::Float(ms);
        let _ =
            app.logs.try_send([now_ms().into(), method.as_str().into(), path.into(), status.into(), ms, user.into()]);
    }
    finish(&app, res, origin.filter(|_| open))
}

fn finish(app: &App, mut res: Response, origin: Option<HeaderValue>) -> Response {
    let h = res.headers_mut();
    let mut set = |k: header::HeaderName, v: &'static str| {
        h.entry(k).or_insert(HeaderValue::from_static(v));
    };
    set(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    set(header::REFERRER_POLICY, "strict-origin-when-cross-origin");
    set(header::X_FRAME_OPTIONS, "DENY");
    set(header::CACHE_CONTROL, "no-store");
    if app.config.public_url.starts_with("https://") {
        set(header::STRICT_TRANSPORT_SECURITY, "max-age=31536000");
    }
    if let Some(o) = origin {
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, o);
        h.insert(header::VARY, HeaderValue::from_static("origin"));
        h.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("GET, POST, PATCH, PUT, DELETE"));
        h.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static(
                "authorization, content-type, if-match, idempotency-key, last-event-id, \
                 tus-resumable, upload-length, upload-metadata, upload-offset, x-http-method-override",
            ),
        );
        h.insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            HeaderValue::from_static("location, tus-resumable, upload-length, upload-metadata, upload-offset"),
        );
        h.insert(header::ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("600"));
    }
    res
}

async fn of_table(
    State(app): St,
    c: Caller,
    from: Client,
    Path(at): Path<HashMap<String, String>>,
    req: Request,
    next: Next,
) -> Result<Response> {
    if let Some(t) = at.get("table") {
        table_limit(&app, &c, &from, t)?;
    }
    Ok(next.run(req).await)
}

fn table_limit(app: &App, c: &Caller, from: &Client, table: &str) -> Result<()> {
    let who = match c {
        Caller::Admin { .. } | Caller::As { .. } => return Ok(()),
        Caller::Visitor(_) => from.net(),
        c => c.name(),
    };
    match app.settings().table_limits().find(|(t, _)| *t == table) {
        Some((t, n)) => app.per_minute(format!("table {t} {who}"), n),
        None => Ok(()),
    }
}

/// A request with `Idempotency-Key` runs once: a repeat gets the first answer.
async fn once(State(app): St, caller: Caller, req: Request, next: Next) -> Result<Response> {
    let key = req.headers().get("idempotency-key").and_then(|v| v.to_str().ok()).map(str::to_string);
    let Some(key) = key.filter(|_| *req.method() != Method::GET) else { return Ok(next.run(req).await) };
    let (parts, body) = req.into_parts();
    let body = axum::body::to_bytes(body, 4 * 1024 * 1024).await.map_err(|e| Error::bad(e.to_string()))?;
    let what = crate::crypto::sha([parts.method.as_str().as_bytes(), parts.uri.to_string().as_bytes(), &body].concat());
    // Visitors have no name of their own. The name stays readable, so the answers can go together with the person.
    let whose = match &caller {
        Caller::Visitor(_) => client(&app, &parts.headers, &parts.extensions).net(),
        c => c.name(),
    };
    let key = format!("{whose}:{}", crate::crypto::sha(key));
    let mine = app
        .db
        .admin(
            "insert into _idempotency (key, request, status, body, at) values ($1, $2, 0, '', $3) on conflict do nothing returning key",
            &[key.clone().into(), what.clone().into(), now_ms().into()],
        )
        .await?;
    if mine.is_empty() {
        let sql = "select request, status, body from _idempotency where key = $1";
        let r =
            app.db.admin_read(sql, &[key.into()]).await?.pop().ok_or_else(|| Error::conflict("busy", "try again"))?;
        if r[0].text() != what {
            return Err(Error::conflict("reused", "this Idempotency-Key was used for another request"));
        }
        if r[1].int() == 0 {
            return Err(Error::conflict("busy", "the first request with this key is still running"));
        }
        let status = StatusCode::from_u16(r[1].int() as u16).unwrap_or(StatusCode::OK);
        return Ok((status, [(header::CONTENT_TYPE, "application/json")], r[2].text()).into_response());
    }
    // In its own task: a client that hangs up must not leave the key without an answer.
    let run = tokio::spawn(async move {
        let res = next.run(Request::from_parts(parts, Body::from(body))).await;
        keep_answer(&app, key, res).await
    });
    run.await.map_err(Error::internal)?
}

async fn keep_answer(app: &App, key: String, res: Response) -> Result<Response> {
    let (parts, body) = res.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX).await.map_err(Error::internal)?;
    if parts.status.is_server_error() {
        app.db.admin("delete from _idempotency where key = $1", &[key.into()]).await?;
    } else {
        let text = String::from_utf8_lossy(&body).into_owned();
        app.db
            .admin(
                "update _idempotency set status = $1, body = $2 where key = $3",
                &[i64::from(parts.status.as_u16()).into(), text.into(), key.into()],
            )
            .await?;
    }
    Ok(Response::from_parts(parts, Body::from(body)))
}

async fn list(State(app): St, c: Caller, Path(table): Path<String>, Query(q): Query<ListQuery>) -> Result<Json<Value>> {
    let schema = app.schema();
    c.allows_read(&schema, &table)?;
    c.scope(&app, &schema).list(&table, &q).await.map(Json)
}

#[derive(Deserialize)]
struct SelectOnly {
    select: Option<String>,
}

async fn one(
    State(app): St,
    c: Caller,
    Path((table, id)): Path<(String, String)>,
    Query(q): Query<SelectOnly>,
) -> Result<Json<Row>> {
    let schema = app.schema();
    c.allows_read(&schema, &table)?;
    c.scope(&app, &schema).get(&table, &id, q.select.as_deref()).await.map(Json)
}

#[derive(Deserialize)]
struct GroupQuery {
    #[serde(default)]
    by: String,
    show: Option<String>,
    filter: Option<String>,
    search: Option<String>,
}

async fn group(
    State(app): St,
    c: Caller,
    Path(table): Path<String>,
    Query(g): Query<GroupQuery>,
) -> Result<Json<Value>> {
    let schema = app.schema();
    c.allows_read(&schema, &table)?;
    let q = ListQuery { filter: g.filter, search: g.search, ..ListQuery::default() };
    c.scope(&app, &schema).group(&table, &g.by, g.show.as_deref().unwrap_or("count"), &q).await.map(Json)
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Step {
    #[serde(rename = "do")]
    what: String,
    table: String,
    id: Option<String>,
    row: Option<Row>,
    if_updated_at: Option<String>,
}

/// Every change goes through here: one transaction, then listeners wake up.
async fn change(app: &App, c: &Caller, steps: Vec<Step>) -> Result<Vec<Value>> {
    let schema = app.schema();
    let scope = c.scope(app, &schema);
    for s in &steps {
        c.allows(&s.table, "write")?;
        c.may_touch(&s.table, s.row.as_ref(), s.what == "delete")?;
    }
    let mut gone = Vec::new();
    for s in steps.iter().filter(|s| takes_account(&s.table, s.row.as_ref(), s.what == "delete")) {
        gone.extend(crate::panel::address(app, s.id.as_deref().unwrap_or("")).await?);
    }
    let people = steps.iter().any(|s| s.what == "delete" && crate::privacy::takes_people(&schema, &s.table));
    let mut tx = app.db.write(scope.who()).await?;
    tx.by(&c.name()).await?;
    let mut out = Vec::new();
    for (k, s) in steps.iter().enumerate() {
        let done = apply(&scope, &mut tx, s).await;
        out.push(done.map_err(|e| {
            if steps.len() == 1 { e } else { Error { message: format!("step {k}: {}", e.message), ..e } }
        })?);
    }
    tx.commit().await?;
    if people {
        app.answers.clear();
    }
    app.written.notify_waiters();
    for e in gone {
        crate::panel::dismiss_address(app, &e).await?;
    }
    Ok(out)
}

async fn apply(scope: &Scope<'_>, tx: &mut crate::db::Tx, s: &Step) -> Result<Value> {
    let id = || s.id.as_deref().ok_or_else(|| Error::bad("id is missing"));
    let row = || s.row.as_ref().ok_or_else(|| Error::bad("row is missing"));
    Ok(match s.what.as_str() {
        "create" => scope.create_in(tx, &s.table, row()?).await?.into(),
        "update" => scope.update_in(tx, &s.table, id()?, row()?, s.if_updated_at.as_deref()).await?.into(),
        "delete" => {
            scope.delete_in(tx, &s.table, id()?, s.if_updated_at.as_deref()).await?;
            json!({ "id": s.id })
        }
        "upsert" => {
            // Looked for as the caller: a row they cannot see answers like any other id that is taken.
            let blind =
                scope.person.is_some() && scope.schema.tables.get(&s.table).is_some_and(|t| t.rules.read.is_none());
            let known = if blind { None } else { scope.get_in(tx, &s.table, id()?, Some("id")).await? };
            if known.is_some() {
                scope.update_in(tx, &s.table, id()?, row()?, s.if_updated_at.as_deref()).await?.into()
            } else if s.if_updated_at.is_some() {
                return Err(crate::records::changed());
            } else {
                let mut row = row()?.clone();
                row.insert("id".into(), id()?.into());
                scope.create_in(tx, &s.table, &row).await?.into()
            }
        }
        other => return Err(Error::bad(format!("do is create, update, upsert or delete, not {other}"))),
    })
}

fn step(what: &str, table: String, id: Option<String>, row: Option<Row>, h: Option<&HeaderMap>) -> Step {
    let seen = h.and_then(|h| h.get(header::IF_MATCH)).and_then(|v| v.to_str().ok());
    Step { what: what.into(), table, id, row, if_updated_at: seen.map(|s| s.trim_matches('"').into()) }
}

async fn create(State(app): St, c: Caller, Path(table): Path<String>, Body2(v): Body2<Value>) -> Result<Response> {
    let mut rows = match v {
        Value::Object(o) => vec![(o, true)],
        Value::Array(l) if l.len() <= 1000 => l
            .into_iter()
            .map(|v| if let Value::Object(o) = v { Ok((o, false)) } else { Err(Error::bad("a row must be an object")) })
            .collect::<Result<_>>()?,
        _ => return Err(Error::bad("send a row or a list of up to 1000 rows")),
    };
    let single = rows.first().is_some_and(|r| r.1);
    let steps = rows.drain(..).map(|(r, _)| step("create", table.clone(), None, Some(r), None)).collect();
    let mut out = change(&app, &c, steps).await?;
    let body = if single { out.remove(0) } else { json!({ "data": out }) };
    Ok((StatusCode::CREATED, Json(body)).into_response())
}

async fn update(
    State(app): St,
    c: Caller,
    h: HeaderMap,
    Path((t, id)): Path<(String, String)>,
    Body2(r): Body2<Row>,
) -> Result<Json<Value>> {
    change(&app, &c, vec![step("update", t, Some(id), Some(r), Some(&h))]).await.map(|mut v| Json(v.remove(0)))
}

async fn upsert(
    State(app): St,
    c: Caller,
    h: HeaderMap,
    Path((t, id)): Path<(String, String)>,
    Body2(r): Body2<Row>,
) -> Result<Json<Value>> {
    change(&app, &c, vec![step("upsert", t, Some(id), Some(r), Some(&h))]).await.map(|mut v| Json(v.remove(0)))
}

async fn remove(State(app): St, c: Caller, h: HeaderMap, Path((t, id)): Path<(String, String)>) -> Result<StatusCode> {
    change(&app, &c, vec![step("delete", t, Some(id), None, Some(&h))]).await.map(|_| StatusCode::NO_CONTENT)
}

async fn batch(State(app): St, c: Caller, from: Client, Body2(steps): Body2<Vec<Step>>) -> Result<Json<Value>> {
    if steps.len() > 1000 {
        return Err(Error::bad("a batch holds at most 1000 steps"));
    }
    for t in steps.iter().map(|s| s.table.as_str()).collect::<std::collections::BTreeSet<_>>() {
        table_limit(&app, &c, &from, t)?;
    }
    change(&app, &c, steps).await.map(|d| Json(json!({ "data": d })))
}

#[derive(Deserialize)]
struct Filter {
    filter: String,
}

async fn many(app: &App, c: &Caller, table: String, filter: &str, row: Option<Row>) -> Result<Json<Value>> {
    c.allows(&table, "read")?;
    c.allows(&table, "write")?;
    c.may_touch(&table, row.as_ref(), row.is_none())?;
    let schema = app.schema();
    let scope = c.scope(app, &schema);
    let mut tx = app.db.write(scope.who()).await?;
    tx.by(&c.name()).await?;
    let ids = scope.ids(&mut tx, &table, filter).await?;
    let what = if row.is_some() { "update" } else { "delete" };
    let mut gone = Vec::new();
    if takes_account(&table, row.as_ref(), row.is_none()) {
        for id in &ids {
            gone.extend(crate::panel::address(app, id).await?);
        }
    }
    for id in &ids {
        apply(&scope, &mut tx, &step(what, table.clone(), Some(id.clone()), row.clone(), None)).await?;
    }
    tx.commit().await?;
    if row.is_none() && crate::privacy::takes_people(&schema, &table) {
        app.answers.clear();
    }
    app.written.notify_waiters();
    for e in gone {
        crate::panel::dismiss_address(app, &e).await?;
    }
    Ok(Json(json!({ "count": ids.len(), "ids": ids })))
}

async fn update_many(
    State(app): St,
    c: Caller,
    Path(t): Path<String>,
    Query(f): Query<Filter>,
    Body2(r): Body2<Row>,
) -> Result<Json<Value>> {
    many(&app, &c, t, &f.filter, Some(r)).await
}

async fn delete_many(State(app): St, c: Caller, Path(t): Path<String>, Query(f): Query<Filter>) -> Result<Json<Value>> {
    many(&app, &c, t, &f.filter, None).await
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Login {
    email: String,
    password: String,
    code: String,
    token: String,
    mfa: String,
    ticket: String,
    everywhere: bool,
    old: String,
    new: String,
    /// The token goes into a cookie scripts cannot read, instead of the answer.
    cookie: bool,
}

impl Login {
    fn proof(&self) -> Proof<'_> {
        if self.token.is_empty() {
            Proof::Code { email: &self.email, code: &self.code }
        } else {
            Proof::Token(&self.token)
        }
    }
}

pub fn set_cookie(app: &App, token: &str, seconds: i64) -> HeaderValue {
    let secure = if app.config.public_url.starts_with("https://") { "; Secure" } else { "" };
    let v = format!("{}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={seconds}{secure}", cookie_name(app));
    HeaderValue::from_str(&v).expect("a token is plain text")
}

pub fn entered(app: &App, e: Entry, cookie: bool) -> Response {
    match e {
        Entry::In { token, user } if cookie => {
            let c = set_cookie(app, &token, app.settings().session_days * 86_400);
            ([(header::SET_COOKIE, c)], Json(json!({ "user": user }))).into_response()
        }
        e => Json(e).into_response(),
    }
}

async fn sign_up(State(app): St, c: Client, Body2(mut r): Body2<Row>) -> Result<Response> {
    let cookie = r.shift_remove("cookie") == Some(true.into());
    let e = auth::sign_up(&app, r, &c).await?;
    Ok((StatusCode::CREATED, entered(&app, e, cookie)).into_response())
}
async fn sign_in(State(app): St, c: Client, Body2(l): Body2<Login>) -> Result<Response> {
    let e = auth::sign_in(&app, &l.email, l.password.clone(), &c).await?;
    Ok(entered(&app, e, l.cookie))
}
async fn mfa(State(app): St, c: Client, Body2(l): Body2<Login>) -> Result<Response> {
    Ok(entered(&app, auth::use_mfa(&app, &l.mfa, &l.code, &c).await?, l.cookie))
}
async fn link(State(app): St, c: Client, Body2(l): Body2<Login>) -> Result<StatusCode> {
    auth::ask_link(&app, &l.email, &c).await.map(|()| StatusCode::ACCEPTED)
}
async fn link_confirm(State(app): St, c: Client, Body2(l): Body2<Login>) -> Result<Response> {
    Ok(entered(&app, auth::use_link(&app, l.proof(), &c).await?, l.cookie))
}
async fn verify(State(app): St, who: Caller, c: Client, Body2(l): Body2<Login>) -> Result<StatusCode> {
    let me = who.signed_in().ok().filter(|(_, s)| s.via.is_none()).map(|(_, s)| s.user.as_str());
    if let Some(me) = me.filter(|_| l.token.is_empty() && l.code.is_empty()) {
        return auth::ask_verify(&app, me, &c).await.map(|()| StatusCode::ACCEPTED);
    }
    auth::use_verify(&app, l.proof(), me, l.password.clone(), &c).await.map(|()| StatusCode::NO_CONTENT)
}
async fn reset_ask(State(app): St, c: Client, Body2(l): Body2<Login>) -> Result<StatusCode> {
    auth::ask_reset(&app, &l.email, &c).await.map(|()| StatusCode::ACCEPTED)
}
async fn reset_confirm(State(app): St, c: Client, Body2(l): Body2<Login>) -> Result<Response> {
    let e = auth::reset(&app, l.proof(), l.password.clone(), &c).await?;
    Ok(entered(&app, e, l.cookie))
}

/// The page behind links in letters. It asks for a click: mail scanners open links and would use them up.
async fn page_link() -> Response {
    crate::studio::page()
}

async fn sign_out(State(app): St, c: Caller, Body2(l): Body2<Login>) -> Result<Response> {
    let (_, s) = c.signed_in()?;
    if l.everywhere {
        auth::sign_out_all(&app, &s.user).await?;
    } else {
        app.db.admin("delete from _sessions where id = $1", &[s.id.clone().into()]).await?;
    }
    app.rights.send_replace(());
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, set_cookie(&app, "", 0))]).into_response())
}

/// Passwords and keys go only over TLS or to this machine.
pub fn safe_address(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| {
        let host = u.host_str().unwrap_or("");
        let near = host == "localhost"
            || host.trim_matches(['[', ']']).parse::<std::net::IpAddr>().is_ok_and(|a| a.is_loopback());
        u.username().is_empty() && u.password().is_none() && (u.scheme() == "https" || (u.scheme() == "http" && near))
    })
}

async fn password(State(app): St, c: Caller, Body2(l): Body2<Login>) -> Result<StatusCode> {
    let (_, s) = c.signed_in()?;
    auth::change_password(&app, s, l.old, l.new).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn sudo(State(app): St, c: Caller, Body2(l): Body2<Login>) -> Result<StatusCode> {
    let (_, s) = c.signed_in()?;
    let code = Some(l.code.as_str()).filter(|c| !c.is_empty());
    let password = Some(l.password.clone()).filter(|p| !p.is_empty());
    auth::sudo(&app, s, password, code).await.map(|()| StatusCode::NO_CONTENT)
}

async fn me(State(app): St, c: Caller) -> Result<Json<Value>> {
    let (a, s) = c.signed_in()?;
    let schema = app.schema();
    let totp = app
        .db
        .admin_read("select 1 from _accounts where user_id = $1 and totp is not null", &[s.user.clone().into()])
        .await?;
    let user = app.scope(&schema, Some(a)).own().await?;
    Ok(Json(json!({
        "user": user, "admin": s.admin, "personal": s.personal, "mfa": s.mfa, "totp": !totp.is_empty(), "via": s.via,
        "sudo": auth::need_sudo(s).is_ok(),
    })))
}

async fn me_change(State(app): St, c: Caller, Body2(r): Body2<Row>) -> Result<Json<Value>> {
    let (a, s) = c.signed_in()?;
    let person = Caller::Person { auth: a.clone(), session: s.clone() };
    change(&app, &person, vec![step("update", USERS.into(), Some(s.user.clone()), Some(r), None)])
        .await
        .map(|mut v| Json(v.remove(0)))
}

async fn me_delete(State(app): St, c: Caller) -> Result<StatusCode> {
    let (_, s) = c.signed_in()?;
    auth::need_sudo(s)?;
    remove_user(&app, &s.user).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The caller has checked who asks.
pub async fn remove_user(app: &App, id: &str) -> Result<()> {
    let address = crate::panel::address(app, id).await?;
    let schema = app.schema();
    let mut tx = app.db.write(Who::Admin).await?;
    Scope { staff: true, ..app.scope(&schema, None) }.delete_in(&mut tx, USERS, id, None).await?;
    tx.commit().await?;
    app.answers.clear();
    app.written.notify_waiters();
    if let Some(e) = address {
        crate::panel::dismiss_address(app, &e).await?;
    }
    Ok(())
}

/// Owners are locked before any person: `auth::stands`. SQLite has one writer.
pub async fn hold_owners(tx: &mut crate::db::Tx) -> Result<()> {
    if tx.dialect() == crate::sql::Dialect::Postgres {
        tx.query("select 1 from _admins where role = 'owner' order by user_id for update", &[]).await?;
    }
    Ok(())
}

/// The last owner stays, or nobody could enter the studio.
pub async fn keep_an_owner(tx: &mut crate::db::Tx, without: &str) -> Result<()> {
    // Two owners who remove each other would both count the other one.
    hold_owners(tx).await?;
    let r = tx
        .query(
            "select (select count(*) from _admins a join _accounts c on c.user_id = a.user_id
                     where a.role = 'owner' and a.user_id <> $1 and (c.banned_until is null or c.banned_until < $2)),
                    (select count(*) from _admins where role = 'owner' and user_id = $1)",
            &[without.into(), now_ms().into()],
        )
        .await?;
    if r[0][0].int() == 0 && r[0][1].int() > 0 {
        return Err(Error::conflict("last_owner", "this is the last owner of the project"));
    }
    Ok(())
}

async fn sessions(State(app): St, c: Caller) -> Result<Json<Value>> {
    auth::sessions(&app, c.signed_in()?.1).await.map(Json)
}
async fn session_end(State(app): St, c: Caller, Path(id): Path<String>) -> Result<StatusCode> {
    let (_, s) = c.signed_in()?;
    app.db.admin("delete from _sessions where id = $1 and user_id = $2", &[id.into(), s.user.clone().into()]).await?;
    app.rights.send_replace(());
    Ok(StatusCode::NO_CONTENT)
}

async fn totp(State(app): St, c: Caller) -> Result<Json<Value>> {
    let (a, s) = c.signed_in()?;
    auth::need_sudo(s)?;
    auth::totp_start(&app, a).await.map(Json)
}
async fn totp_confirm(State(app): St, c: Caller, Body2(l): Body2<Login>) -> Result<Json<Value>> {
    let (_, s) = c.signed_in()?;
    let codes = auth::totp_finish(&app, &s.user, &s.id, &l.ticket, &l.code).await?;
    Ok(Json(json!({ "recovery": codes })))
}
async fn totp_off(State(app): St, c: Caller) -> Result<StatusCode> {
    let (_, s) = c.signed_in()?;
    auth::need_sudo(s)?;
    let sql = "update _accounts set totp = null, recovery = '[]' where user_id = $1";
    app.db.admin(sql, &[s.user.clone().into()]).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct OAuth {
    to: String,
    code: String,
    state: String,
    nonce: String,
    back: String,
    email: String,
    name: String,
}

/// Only addresses of this project: a free one would carry people to a stranger's page after signing in.
fn own_address(app: &App, to: &str) -> String {
    if may_go(to, &app.settings().origins) { to.into() } else { "/studio".into() }
}

fn may_go(to: &str, origins: &[String]) -> bool {
    // Browsers drop tabs and line breaks, so "/\t/x.com" would be another site.
    if to.contains(|c: char| c.is_control() || c == '\\') {
        return false;
    }
    let own = to.starts_with('/') && !to.starts_with("//");
    own || origins.iter().any(|o| to == o || to.starts_with(&format!("{o}/")))
}

pub fn redirect(to: &str, cookie: Option<HeaderValue>) -> Result<Response> {
    let to = HeaderValue::from_str(to).map_err(|_| Error::bad("a bad address"))?;
    let mut r = (StatusCode::SEE_OTHER, [(header::LOCATION, to)]).into_response();
    if let Some(c) = cookie {
        r.headers_mut().append(header::SET_COOKIE, c);
    }
    Ok(r)
}

fn back_url(app: &App, provider: &str) -> String {
    format!("{}/auth/oauth/{provider}/callback", app.config.public_url)
}

async fn oauth(State(app): St, Path(p): Path<String>, Query(q): Query<OAuth>) -> Result<Response> {
    let idp = app.identities.get(&p).ok_or_else(Error::not_found)?;
    let nonce = crate::crypto::token("n");
    let data = json!({ "to": own_address(&app, &q.to), "nonce": nonce, "provider": p }).to_string();
    let state = auth::put_code(&app, "oauth", None, None, &data, 600_000).await?.0;
    let secure = if app.config.public_url.starts_with("https://") { "; Secure" } else { "" };
    // The state has to come back to the browser that started, or a stranger could sign somebody into his own account.
    let c = format!(
        "velesdb_oauth={}; Path=/auth; HttpOnly; SameSite=Lax; Max-Age=600{secure}",
        crate::crypto::sha(&state)
    );
    let c = HeaderValue::from_str(&c).map_err(Error::internal)?;
    redirect(&idp.start(&state, &nonce, &back_url(&app, &p)), Some(c))
}

async fn oauth_back(
    State(app): St,
    c: Client,
    h: HeaderMap,
    Path(p): Path<String>,
    Query(q): Query<OAuth>,
) -> Result<Response> {
    let idp = app.identities.get(&p).ok_or_else(Error::not_found)?;
    let mine = h.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';'));
    let want = crate::crypto::sha(&q.state);
    if !mine.into_iter().any(|p| p.trim().strip_prefix("velesdb_oauth=") == Some(want.as_str())) {
        return Err(Error::bad("this sign-in was started in another browser"));
    }
    let data = auth::take_code(&app, "oauth", &q.state).await?.data;
    let data: Value = serde_json::from_str(&data).map_err(Error::internal)?;
    if data["provider"] != p.as_str() {
        return Err(Error::bad("this sign-in was started with another provider"));
    }
    let who = idp.finish(&q.code, data["nonce"].as_str().unwrap_or(""), &back_url(&app, &p)).await;
    let who = who.map_err(|e| Error::new(StatusCode::UNAUTHORIZED, "provider", e.to_string()))?;
    let id = auth::use_identity(&app, &p, who).await?;
    let to = data["to"].as_str().unwrap_or("/studio");
    match auth::enter(&app, &id, &c, &p, false, &[auth::Way::Identity(&p)]).await? {
        Entry::In { token, .. } => redirect(to, Some(set_cookie(&app, &token, app.settings().session_days * 86_400))),
        Entry::More { mfa, .. } => redirect(&format!("/studio#mfa={mfa}"), None),
    }
}

/// Trades a token of an outside service, like Clerk, for a session here.
async fn external(State(app): St, c: Client, Path(p): Path<String>, Body2(l): Body2<Login>) -> Result<Response> {
    app.limit(format!("external {}", c.net()), 30.0, 60_000.0)?;
    let idp = app.identities.get(&p).ok_or_else(Error::not_found)?;
    let who =
        idp.verify(&l.token).await.map_err(|e| Error::new(StatusCode::UNAUTHORIZED, "provider", e.to_string()))?;
    let id = auth::use_identity(&app, &p, who).await?;
    Ok(entered(&app, auth::enter(&app, &id, &c, &p, false, &[auth::Way::Identity(&p)]).await?, l.cookie))
}

async fn test_provider(State(app): St, Query(q): Query<OAuth>) -> Result<Response> {
    let t = app.test_identity.as_ref().ok_or_else(Error::not_found)?;
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;");
    if q.email.is_empty() {
        let page = format!(
            "<!doctype html><meta charset=utf-8><meta name=viewport content='width=device-width'><title>Test provider</title>
             <form><input type=hidden name=state value=\"{}\"><input type=hidden name=nonce value=\"{}\"><input type=hidden name=back value=\"{}\">
             <label>Email <input name=email type=email required autofocus></label> <label>Name <input name=name></label> <button>Sign in</button></form>",
            esc(&q.state), esc(&q.nonce), esc(&q.back)
        );
        return Ok(axum::response::Html(page).into_response());
    }
    if !q.back.starts_with(&app.config.public_url) {
        return Err(Error::bad("a bad return address"));
    }
    let who = crate::services::Identity {
        subject: q.email.clone(),
        email: Some(q.email.clone()),
        verified: true,
        name: Some(q.name.clone()).filter(|n| !n.is_empty()),
    };
    let code = t.code(who, &q.nonce, &q.back);
    redirect(&format!("{}?state={}&code={code}", q.back, q.state), None)
}

async fn upload(State(app): St, c: Caller, mut m: axum::extract::Multipart) -> Result<Response> {
    let owner = c.uploader()?;
    let limit = app.settings().file_limit_mb * 1024 * 1024;
    let mut form = crate::files::Form::new(&app)?;
    while let Some(mut f) = m.next_field().await.map_err(|e| Error::bad(e.body_text()))? {
        let Some(name) = f.file_name().map(str::to_string) else { continue };
        let mut body = Vec::new();
        while let Some(part) = f.chunk().await.map_err(|e| Error::bad(e.body_text()))? {
            if (body.len() + part.len()) as u64 > limit {
                return Err(Error::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large", "the file is too large"));
            }
            body.extend_from_slice(&part);
        }
        form.add(&app, &name, body).await?;
    }
    if form.is_empty() {
        return Err(Error::bad("no file in the form"));
    }
    let out = form.save(&app, owner.as_deref(), matches!(c, Caller::Person { .. }), None).await?;
    Ok((StatusCode::CREATED, Json(json!({ "data": out }))).into_response())
}

#[derive(Deserialize)]
struct Signed {
    until: Option<i64>,
    sig: Option<String>,
    download: Option<String>,
}

async fn download(
    State(app): St,
    c: Caller,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<Signed>,
) -> Result<Response> {
    let f = if let (Some(until), Some(sig)) = (q.until, &q.sig) {
        let good = crate::crypto::same(sig.as_bytes(), crate::files::sign(&app, &id, until).as_bytes());
        if !good || until < now_ms() {
            return Err(Error::new(StatusCode::GONE, "expired", "this link does not work any more"));
        }
        let f = crate::files::find(&app, &id).await?;
        // The file of a deleted row stays for the trash, but its links end with the row.
        if f.dropped || f.record.is_some() && !crate::files::named(&app, &f, None).await? {
            return Err(Error::new(StatusCode::GONE, "expired", "this link does not work any more"));
        }
        f
    } else {
        if let Caller::Key { can, .. } = &c {
            can.need("files", "read")?;
        }
        // A link in the studio cannot send the header of an administrator.
        let studio = match &c {
            Caller::Person { session, .. } if session.admin.is_some() => Some(session),
            _ => None,
        };
        let person = if studio.is_some() { None } else { c.person() };
        let veiled = studio.filter(|s| !s.personal).map(|s| s.user.as_str()).or_else(|| c.behind_veil());
        crate::files::readable(&app, &id, person, veiled).await?
    };
    let tag = format!("\"{}\"", &f.sha256[..32]);
    let same = h.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) == Some(tag.as_str());
    let show = if crate::files::inline(&f.mime) && q.download.is_none() { "inline" } else { "attachment" };
    let head = [
        (header::CONTENT_TYPE, f.mime.clone()),
        (header::ETAG, tag),
        (header::CACHE_CONTROL, "private, max-age=0, must-revalidate".into()),
        (header::ACCEPT_RANGES, "bytes".into()),
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'; sandbox".into()),
        (header::CONTENT_DISPOSITION, format!("{show}; filename*=UTF-8''{}", crate::services::urlencode(&f.name))),
    ];
    if same {
        return Ok((StatusCode::NOT_MODIFIED, head).into_response());
    }
    let body =
        app.blobs.get(&crate::files::blob_key(&f.sha256)).await?.ok_or_else(|| Error::internal("a file is lost"))?;
    let len = body.len();
    if let Some((a, b)) = h.get(header::RANGE).and_then(|v| v.to_str().ok()).and_then(|v| range(v, len)) {
        let part = body[a..=b].to_vec();
        return Ok((
            StatusCode::PARTIAL_CONTENT,
            head,
            [(header::CONTENT_RANGE, format!("bytes {a}-{b}/{len}"))],
            part,
        )
            .into_response());
    }
    Ok((head, body).into_response())
}

fn range(v: &str, len: usize) -> Option<(usize, usize)> {
    let (a, b) = v.strip_prefix("bytes=")?.split_once('-')?;
    let (a, b) = match (a.parse::<usize>(), b.parse::<usize>()) {
        (Ok(a), Ok(b)) => (a, b.min(len.checked_sub(1)?)),
        (Ok(a), Err(_)) => (a, len.checked_sub(1)?),
        (Err(_), Ok(n)) => (len.saturating_sub(n), len.checked_sub(1)?),
        _ => return None,
    };
    (a <= b).then_some((a, b))
}

#[derive(Deserialize)]
struct LinkFor {
    minutes: i64,
}

async fn file_link(State(app): St, c: Caller, Path(id): Path<String>, Body2(l): Body2<LinkFor>) -> Result<Json<Value>> {
    if let Caller::Key { can, .. } = &c {
        can.need("files", "read")?;
    }
    crate::files::readable(&app, &id, c.person(), c.behind_veil()).await?;
    if !(1..=10_080).contains(&l.minutes) {
        return Err(Error::field("minutes", "is from 1 to 10080"));
    }
    let until = now_ms() + l.minutes * 60_000;
    let sig = crate::files::sign(&app, &id, until);
    Ok(Json(json!({ "url": format!("{}/files/{id}?until={until}&sig={sig}", app.config.public_url) })))
}

async fn file_delete(State(app): St, c: Caller, Path(id): Path<String>) -> Result<StatusCode> {
    let f = crate::files::find(&app, &id).await?;
    let mine = match &c {
        Caller::Admin { .. } => true,
        Caller::Key { can, .. } => can.allows("files", "write"),
        _ => f.owner.is_some() && c.signed_in().is_ok_and(|(_, s)| f.owner.as_ref() == Some(&s.user)),
    };
    if !mine {
        return Err(Error::not_found());
    }
    if f.record.is_some() {
        return Err(Error::conflict("in_use", "a row holds this file, take it out there"));
    }
    // The sweep removes the content, when no other file has the same.
    app.db.admin("update _files set created_at = 0 where id = $1 and record_id is null", &[id.into()]).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn call_function(
    State(app): St,
    c: Caller,
    Path(name): Path<String>,
    body: axum::body::Bytes,
) -> Result<Json<Value>> {
    let sql = "select config from _functions where name = $1";
    let r = app.db.admin_read(sql, &[name.clone().into()]).await?.pop().ok_or_else(Error::not_found)?;
    let setup: crate::functions::Setup = serde_json::from_str(&r[0].text()).map_err(Error::internal)?;
    let role = c.person().map(|a| (a.id.is_some(), a.role.clone()));
    let ok = match (setup.http.as_deref(), role) {
        (None, _) => return Err(Error::not_found()),
        _ if matches!(c, Caller::Key { .. }) => matches!(&c, Caller::Key { can, .. } if can.allows(&name, "call")),
        (Some("anyone"), _) | (_, None) => true,
        (Some("user"), Some((signed, _))) => signed,
        (Some(want), Some((signed, role))) => signed && role == want,
    };
    if !ok {
        return Err(if matches!(c, Caller::Visitor(_)) {
            Error::sign_in()
        } else {
            Error::forbidden("this function is not for you")
        });
    }
    let input: Value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).map_err(|e| Error::bad(e.to_string()))?
    };
    let user = c.person().and_then(|a| a.id.clone());
    crate::functions::run(&app, &name, json!({ "event": "http", "user": user, "body": input })).await.map(Json)
}

async fn health(State(app): St) -> Result<Json<Value>> {
    app.db.admin_read("select 1", &[]).await?;
    Ok(Json(json!({ "ok": true, "version": env!("CARGO_PKG_VERSION") })))
}

async fn openapi(State(app): St) -> Json<Value> {
    Json(crate::codegen::openapi(&app.schema(), &app.settings().name, &app.config.public_url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(range("bytes=0-9", 100), Some((0, 9)));
        assert_eq!(range("bytes=90-", 100), Some((90, 99)));
        assert_eq!(range("bytes=-10", 100), Some((90, 99)));
        assert_eq!(range("bytes=100-", 100), None);
        assert_eq!(range("bytes=0-", 0), None);
    }

    #[test]
    fn signing_in_never_leads_to_another_site() {
        let origins = ["https://app.x.de".to_string()];
        for to in ["/studio", "/a?b=//c", "https://app.x.de", "https://app.x.de/a"] {
            assert!(may_go(to, &origins), "{to}");
        }
        for to in [
            "",
            "//evil.com",
            "/\t/evil.com",
            "/\n/evil.com",
            "/\\evil.com",
            "https://app.x.de.evil.com",
            "https://evil.com",
        ] {
            assert!(!may_go(to, &origins), "{to:?}");
        }
    }

    #[test]
    fn a_password_never_leaves_in_the_open() {
        for ok in ["https://api.example.com", "http://localhost:8090", "http://127.0.0.1:8090", "http://[::1]:8090"] {
            assert!(super::safe_address(ok), "{ok}");
        }
        for bad in [
            "http://api.example.com",
            "http://localhost.example.com",
            "http://127.example.com",
            "http://localhost@example.com",
            "https://user:pass@example.com",
            "ftp://localhost",
            "localhost:8090",
        ] {
            assert!(!super::safe_address(bad), "{bad}");
        }
    }
}
