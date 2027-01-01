use crate::app::App;
use crate::crypto;
use crate::db::Who;
use crate::error::{Error, Result};
use crate::records::Scope;
use crate::schema::{Schema, USERS};
use crate::services::Identity;
use crate::sql::Auth;
use crate::value::{Row, Val, iso, now_ms};
use serde::Serialize;
use serde_json::{Value as Json, json};
use std::sync::Arc;

pub const SUDO_MS: i64 = 10 * 60_000;
const MINUTE: i64 = 60_000;
const DAY: i64 = 86_400_000;

#[derive(Debug, Clone)]
pub struct Session {
    pub id: String,
    pub user: String,
    pub sudo_at: i64,
    pub mfa: bool,
    /// Role in the studio, when this session may enter it.
    pub admin: Option<String>,
    /// Sees personal fields of other people in the studio.
    pub personal: bool,
    pub by_panel: bool,
    /// Who really sits there when an administrator signed in as this person.
    pub via: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Client {
    pub ip: String,
    pub agent: String,
}

impl Client {
    /// What limits count: one home usually has a whole /64 of IPv6.
    pub fn net(&self) -> String {
        match self.ip.parse::<std::net::IpAddr>().map(|a| a.to_canonical()) {
            Ok(std::net::IpAddr::V6(a)) => {
                let [a, b, c, d, ..] = a.segments();
                format!("{a:x}:{b:x}:{c:x}:{d:x}::/64")
            }
            Ok(a) => a.to_string(),
            Err(_) => self.ip.clone(),
        }
    }
}

/// An address like 10.0.0.7 or a network like 10.0.0.0/8.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Net(std::net::IpAddr, u32);

impl std::str::FromStr for Net {
    type Err = ();
    fn from_str(s: &str) -> std::result::Result<Net, ()> {
        let (a, bits) = s.split_once('/').map_or((s, None), |(a, b)| (a, Some(b)));
        let a: std::net::IpAddr = a.parse().map_err(drop)?;
        let all = if a.is_ipv4() { 32 } else { 128 };
        let bits = bits.map_or(Ok(all), |b| b.parse().map_err(drop))?;
        if bits <= all { Ok(Net(a, bits)) } else { Err(()) }
    }
}

impl Net {
    pub fn holds(&self, ip: &str) -> bool {
        use std::net::IpAddr::{V4, V6};
        match (self.0, ip.parse::<std::net::IpAddr>().map(|a| a.to_canonical())) {
            (V4(a), Ok(V4(b))) => (u32::from(a) ^ u32::from(b)).checked_shr(32 - self.1).unwrap_or(0) == 0,
            (V6(a), Ok(V6(b))) => (u128::from(a) ^ u128::from(b)).checked_shr(128 - self.1).unwrap_or(0) == 0,
            _ => false,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Entry {
    In {
        token: String,
        user: Row,
    },
    /// The password was right, a second factor is needed.
    More {
        mfa: String,
        methods: Vec<&'static str>,
    },
}

fn wrong() -> Error {
    Error::new(axum::http::StatusCode::UNAUTHORIZED, "wrong", "the address or the password is wrong")
}

pub fn good_password(p: &str) -> Result<()> {
    const COMMON: [&str; 12] = [
        "password",
        "12345678",
        "123456789",
        "1234567890",
        "qwertyuiop",
        "password1",
        "password123",
        "iloveyou",
        "11111111",
        "00000000",
        "qwerty123",
        "letmein123",
    ];
    let n = p.chars().count();
    if n < 8 {
        return Err(Error::field("password", "must be at least 8 characters"));
    }
    if n > 256 {
        return Err(Error::field("password", "must be at most 256 characters"));
    }
    if COMMON.contains(&p.to_lowercase().as_str()) {
        return Err(Error::field("password", "is on every list of stolen passwords"));
    }
    Ok(())
}

pub fn good_email(e: &str) -> Result<String> {
    let f = crate::schema::Field { required: true, ..crate::schema::Field::of(crate::schema::Kind::Email) };
    crate::value::encode(&f, &e.into()).map(|v| v[0].text()).map_err(|p| Error::field("email", p))
}

pub async fn user_by_email(app: &App, email: &str) -> Result<Option<String>> {
    let r = app.db.admin_read("select \"id\" from \"users\" where \"email\" = $1", &[email.into()]).await?;
    Ok(r.first().map(|r| r[0].text()))
}

async fn account(app: &App, id: &str) -> Result<Option<Vec<Val>>> {
    let sql = "select password, totp, totp_step, recovery, banned_until from _accounts where user_id = $1";
    Ok(app.db.admin_read(sql, &[id.into()]).await?.pop())
}

pub fn may_join(app: &App, email: &str) -> Result<()> {
    let s = app.settings();
    if !s.sign_up {
        return Err(Error::forbidden("new accounts are closed"));
    }
    if s.read_only || !s.closed.is_empty() {
        return Err(Error::new(axum::http::StatusCode::SERVICE_UNAVAILABLE, "read_only", "only reading works now"));
    }
    let domain = email.rsplit('@').next().unwrap_or("");
    if !s.mail_domains.is_empty() && !s.mail_domains.iter().any(|d| d.eq_ignore_ascii_case(domain)) {
        return Err(Error::forbidden("this mail domain cannot sign up"));
    }
    Ok(())
}

/// Adds a person. `fields` may hold own fields of `users`, but none that rules trust.
pub async fn add_user(app: &App, fields: Row, password: Option<String>, trusted: bool) -> Result<String> {
    new_user(app, fields, password, trusted, true).await.map(|(id, _)| id)
}

fn unchecked(mut schema: Schema) -> Schema {
    schema.tables.get_mut(USERS).expect("always there").fields.values_mut().for_each(|f| f.check = None);
    schema
}

/// Answers with the id and the hash of the password.
async fn new_user(
    app: &App,
    mut fields: Row,
    password: Option<String>,
    trusted: bool,
    keep: bool,
) -> Result<(String, Option<String>)> {
    let mut schema = (*app.schema()).clone();
    if !keep {
        // This one has a made-up address. The checks have passed with the real one and may look at it.
        schema = unchecked(schema);
        let email = &mut schema.tables.get_mut(USERS).expect("always there").fields["email"];
        *email = email.stored();
    }
    let hidden = |n: &String| schema.tables[USERS].field(n).is_none_or(|f| f.hidden);
    if !trusted {
        for f in schema.trusted_user_fields().iter().filter(|f| *f != "email") {
            if fields.contains_key(f) {
                return Err(Error::field(f, "only an administrator can set this"));
            }
        }
        if let Some(n) = fields.keys().find(|n| hidden(n)) {
            return Err(Error::field(n, "does not exist"));
        }
        let guarded = |n: &String| schema.tables[USERS].field(n).is_some_and(|f| f.write.is_some());
        if let Some(n) = fields.keys().find(|n| guarded(n)) {
            return Err(Error::field(n, "is set after signing up, by its own rule"));
        }
    }
    if let Some(p) = &password {
        good_password(p)?;
    }
    if let Some(role) = fields.get("role").and_then(Json::as_str)
        && !schema.roles.contains_key(role)
    {
        return Err(Error::field("role", "is not a role of this project"));
    }
    fields.remove("id");
    let hash = match password {
        Some(p) => Some(crypto::hash_password(p).await?),
        None => None,
    };
    let mut tx = app.db.write(Who::Admin).await?;
    let scope = Scope { schema: &schema, db: &app.db, person: None, staff: false, me: None, veil: false, can: None };
    let row = scope.create_in(&mut tx, USERS, &fields).await.map_err(|mut e| {
        if !keep
            && e.code == "taken"
            && e.fields.keys().any(|n| schema.tables[USERS].field_sources(n).contains("email"))
        {
            e.code = "address";
        } else {
            e.fields.retain(|n, _| trusted || !hidden(n));
        }
        e
    })?;
    let id = row["id"].as_str().unwrap_or_default().to_string();
    tx.query("update _accounts set password = $1 where user_id = $2", &[hash.clone().into(), id.clone().into()])
        .await?;
    if keep {
        tx.commit().await?;
        app.written.notify_waiters();
    }
    Ok((id, hash))
}

pub async fn sign_up(app: &Arc<App>, mut fields: Row, c: &Client) -> Result<Entry> {
    app.limit(format!("sign-up {}", c.net()), 10.0, 3_600_000.0)?;
    need_passwords(app)?;
    let password = fields.shift_remove("password").and_then(|p| p.as_str().map(str::to_string));
    let password = password.ok_or_else(|| Error::field("password", "is required"))?;
    let email = good_email(fields.get("email").and_then(Json::as_str).unwrap_or(""))?;
    may_join(app, &email)?;
    good_password(&password)?;
    fields.insert("email".into(), email.clone().into());
    let sent = || Error::new(axum::http::StatusCode::ACCEPTED, "verify", "a letter to confirm the address is sent");
    let quiet = app.settings().verify_email;
    let mut like = fields.clone();
    let (id, hash) = match new_user(app, fields, Some(password), false, true).await {
        // The answer must not tell a stranger that the address is known; its owner gets a way in instead.
        // The database names one taken field of several, and a computed one may stand for the address.
        Err(e) if quiet && e.code == "taken" => {
            let known = user_by_email(app, &email).await?;
            // Even a new address may collide on a computed key such as length(record.email).
            // The address is a new one at random: one that can be guessed could be taken before.
            let host = email.split_once('@').map_or("", |(_, h)| h);
            like.insert("email".into(), format!("{}@{host}", uuid::Uuid::new_v4().simple()).into());
            if let Err(e) = new_user(app, like, None, false, false).await
                && e.code != "address"
            {
                return Err(e);
            }
            if known.is_some() && app.limit(format!("letter {email}"), 15.0, 3_600_000.0).is_ok() {
                later(app, "reset", known, email, 30 * MINUTE);
            }
            return Err(sent());
        }
        r => r?,
    };
    if quiet {
        later(app, "verify", Some(id), email, DAY);
        return Err(sent());
    }
    send_code(app, "verify", Some(&id), &email, "", DAY).await?;
    enter(app, &id, c, "password", false, &[Way::Password(hash.as_deref().unwrap_or(""))]).await
}

pub async fn sign_in(app: &App, email: &str, password: String, c: &Client) -> Result<Entry> {
    let email = email.trim().to_lowercase();
    app.limit(format!("sign-in {}", c.net()), 30.0, 600_000.0)?;
    // Per address and network, so that a stranger cannot lock the person out. The total stops many networks.
    app.limit(format!("sign-in {email} {}", c.net()), 10.0, 600_000.0)?;
    app.limit(format!("sign-in {email}"), 100.0, 600_000.0)?;
    need_passwords(app)?;
    let id = user_by_email(app, &email).await?;
    let acc = match &id {
        Some(id) => account(app, id).await?,
        None => None,
    };
    let hash = acc.and_then(|a| a[0].opt());
    let ok = crypto::check_password(password.clone(), hash.clone()).await;
    let (Some(id), Some(hash), true) = (id, hash, ok) else { return Err(wrong()) };
    if app.settings().verify_email && !is_verified(app, &id).await? {
        send_code(app, "verify", Some(&id), &email, "", DAY).await?;
        return Err(Error::new(
            axum::http::StatusCode::FORBIDDEN,
            "verify",
            "confirm the address first, a letter is sent",
        ));
    }
    let entry = enter(app, &id, c, "password", false, &[Way::Password(&hash)]).await?;
    // A password that came from another database is hashed our way the first time it is shown.
    // bcrypt reads 72 bytes only: a longer password that passed may end in anything.
    if crypto::is_bcrypt(&hash) && password.len() < 72 {
        let new = crypto::hash_password(password).await?;
        let sql = "update _accounts set password = $1 where user_id = $2 and password = $3";
        app.db.admin(sql, &[new.into(), id.into(), hash.into()]).await?;
    }
    Ok(entry)
}

async fn is_verified(app: &App, id: &str) -> Result<bool> {
    let r = app.db.admin_read("select \"verified\" from \"users\" where \"id\" = $1", &[id.into()]).await?;
    Ok(r.first().is_some_and(|r| r[0].truthy()))
}

async fn factors(app: &App, id: &str, acc: &[Val]) -> Result<Vec<&'static str>> {
    let keys = app.db.admin_read("select id from _passkeys where user_id = $1 limit 1", &[id.into()]).await?;
    let mut methods = Vec::new();
    if acc[1] != Val::Null {
        methods.extend(["totp", "recovery"]);
    }
    if !keys.is_empty() {
        methods.push("passkey");
    }
    Ok(methods)
}

/// Lets a proven person in, or asks for the second factor. A passkey counts as two.
pub async fn enter(app: &App, id: &str, c: &Client, method: &str, strong: bool, ways: &[Way<'_>]) -> Result<Entry> {
    let acc = account(app, id).await?.ok_or_else(wrong)?;
    if acc[4].int() > now_ms() {
        return Err(Error::forbidden("this account is blocked"));
    }
    let methods = factors(app, id, &acc).await?;
    // A role that needs a second factor and has none yet is held back in `http::who`.
    if !strong && !methods.is_empty() {
        let mut tx = app.db.write(Who::Admin).await?;
        stands(&mut tx, id, ways).await?;
        let ticket = put_code_in(app, &mut tx, "mfa", Some(id), None, method, 5 * MINUTE).await?.0;
        tx.commit().await?;
        return Ok(Entry::More { mfa: ticket, methods });
    }
    open_session(app, id, c, method, strong, None, ways).await
}

pub async fn open_session(
    app: &App,
    id: &str,
    c: &Client,
    method: &str,
    mfa: bool,
    via: Option<String>,
    ways: &[Way<'_>],
) -> Result<Entry> {
    let token = crypto::token("vs");
    let now = now_ms();
    let me = app.auth_of(id, now).await?.ok_or_else(wrong)?;
    let user = app.scope(&app.schema(), Some(&me)).own().await?;
    // Somebody else's session never counts as proof of being that person.
    let sudo = if via.is_some() || method == "panel" { 0 } else { now };
    let live = if via.is_some() { 60 * MINUTE } else { app.settings().session_days * DAY };
    let mut tx = app.db.write(Who::Admin).await?;
    stands(&mut tx, id, ways).await?;
    let sql =
        "insert into _sessions (id, hash, user_id, created_at, seen_at, expires_at, sudo_at, mfa, method, ip, agent, via)
         values ($1, $2, $3, $4, $4, $5, $6, $7, $8, $9, $10, $11)";
    tx.query(
        sql,
        &[
            uuid::Uuid::now_v7().to_string().into(),
            crypto::sha(&token).into(),
            id.into(),
            now.into(),
            (now + live).into(),
            sudo.into(),
            i64::from(mfa).into(),
            method.into(),
            c.ip.clone().into(),
            c.agent.chars().take(300).collect::<String>().into(),
            via.into(),
        ],
    )
    .await?;
    tx.commit().await?;
    app.db.admin("update _accounts set last_seen = $1 where user_id = $2", &[now.into(), id.into()]).await?;
    Ok(Entry::In { token, user })
}

pub async fn session(app: &App, token: &str) -> Result<Option<Session>> {
    let now = now_ms();
    let r = app
        .db
        .admin_read(
            "select s.id, s.user_id, s.sudo_at, s.mfa, a.role, s.via, s.seen_at, c.banned_until, s.expires_at, s.method, a.personal
             from _sessions s join _accounts c on c.user_id = s.user_id left join _admins a on a.user_id = s.user_id
             where s.hash = $1 and (s.via is null or exists (
                 select 1 from _admins o join _accounts b on b.user_id = o.user_id
                 where o.user_id = s.via and o.role = 'owner' and (b.banned_until is null or b.banned_until < $2)))",
            &[crypto::sha(token).into(), now.into()],
        )
        .await?
        .pop();
    let Some(r) = r else { return Ok(None) };
    let idle = app.settings().idle_days * DAY;
    if r[8].int() < now || r[6].int() + idle < now || r[7].int() > now {
        return Ok(None);
    }
    if r[6].int() < now - MINUTE {
        app.db.admin("update _sessions set seen_at = $1 where id = $2", &[now.into(), r[0].clone()]).await?;
    }
    let via = r[5].opt();
    Ok(Some(Session {
        id: r[0].text(),
        user: r[1].text(),
        sudo_at: r[2].int(),
        mfa: r[3].int() != 0,
        by_panel: r[9].text().starts_with("panel"),
        personal: r[4].text() == "owner" || r[10].int() != 0,
        admin: r[4].opt().filter(|_| via.is_none()),
        via,
    }))
}

/// Six digits are guessed in a moment from a plain hash, so whoever reads the table needs the secret too.
fn short_hash(app: &App, kind: &str, email: &str, code: &str) -> String {
    crypto::hex(&crypto::hmac(&crypto::derive(&app.secret, "short-code"), format!("{kind} {email} {code}").as_bytes()))
}

/// A long token for links and a short code for typing. Both lead to the same record.
pub async fn put_code(
    app: &App,
    kind: &str,
    user: Option<&str>,
    email: Option<&str>,
    data: &str,
    live_ms: i64,
) -> Result<(String, String)> {
    let mut tx = app.db.write(Who::Admin).await?;
    let r = put_code_in(app, &mut tx, kind, user, email, data, live_ms).await?;
    tx.commit().await?;
    Ok(r)
}

async fn put_code_in(
    app: &App,
    tx: &mut crate::db::Tx,
    kind: &str,
    user: Option<&str>,
    email: Option<&str>,
    data: &str,
    live_ms: i64,
) -> Result<(String, String)> {
    let token = crypto::token("vc");
    let n = u32::from_le_bytes(crypto::random::<4>()) % 1_000_000;
    let code = format!("{n:06}");
    let now = now_ms();
    tx.query("delete from _codes where expires_at < $1", &[now.into()]).await?;
    let short = email.map(|e| short_hash(app, kind, e, &code));
    let data = json!({ "data": data, "short": short }).to_string();
    tx.query(
        "insert into _codes (hash, kind, user_id, email, data, created_at, expires_at) values ($1, $2, $3, $4, $5, $6, $7)",
        &[
            crypto::sha(&token).into(),
            kind.into(),
            user.map(str::to_string).into(),
            email.map(str::to_string).into(),
            data.into(),
            now.into(),
            (now + live_ms).into(),
        ],
    )
    .await?;
    Ok((token, code))
}

pub struct Code {
    pub user: Option<String>,
    pub email: Option<String>,
    pub data: String,
}

/// Uses up a token. It works once, also when two requests bring it together.
pub async fn take_code(app: &App, kind: &str, token: &str) -> Result<Code> {
    let r = app
        .db
        .admin(
            "delete from _codes where hash = $1 and kind = $2 returning user_id, email, data, expires_at",
            &[crypto::sha(token).into(), kind.into()],
        )
        .await?
        .pop();
    code_of(r)
}

fn expired() -> Error {
    Error::new(axum::http::StatusCode::GONE, "expired", "this link or code does not work any more")
}

fn code_of(r: Option<Vec<Val>>) -> Result<Code> {
    let r = r.filter(|r| r[3].int() > now_ms());
    let r = r.ok_or_else(expired)?;
    let data: Json = serde_json::from_str(&r[2].text()).unwrap_or(Json::Null);
    Ok(Code { user: r[0].opt(), email: r[1].opt(), data: data["data"].as_str().unwrap_or("").into() })
}

/// The six digits typed by hand, from the last letter only. Five wrong tries burn the digits; the link lives on.
async fn take_short(app: &App, kind: &str, email: &str, code: &str) -> Result<Code> {
    let mut tx = app.db.write(Who::Admin).await?;
    let r = tx
        .query(
            "update _codes set tries = tries + 1 where hash = (
                 select hash from _codes where kind = $1 and email = $2 order by created_at desc, hash limit 1
             ) returning user_id, email, data, expires_at, tries, hash",
            &[kind.into(), email.into()],
        )
        .await?
        .pop();
    let want = short_hash(app, kind, email, code);
    let hit = r.as_ref().is_some_and(|r| {
        let d: Json = serde_json::from_str(&r[2].text()).unwrap_or(Json::Null);
        r[4].int() <= 5 && d["short"].as_str().is_some_and(|s| crypto::same(s.as_bytes(), want.as_bytes()))
    });
    if let Some(r) = r.as_ref().filter(|_| hit) {
        tx.query("delete from _codes where hash = $1", &[r[5].clone()]).await?;
    }
    tx.commit().await?;
    code_of(r.filter(|_| hit))
}

/// The team of the studio goes to the studio, everybody else to the app of the project, when it is known.
pub async fn letter_link(app: &App, kind: &str, user: Option<&str>, token: &str) -> Result<String> {
    let s = app.settings();
    let staff = "select 1 from _admins where user_id = $1";
    let home = if s.app_url.is_empty() || !app.db.admin_read(staff, &[user.unwrap_or("").into()]).await?.is_empty() {
        &app.config.public_url
    } else {
        &s.app_url
    };
    Ok(format!("{home}/auth/{kind}?token={token}"))
}

/// Writes the letter `kind` with a link and a code in it.
pub async fn send_code(app: &App, kind: &str, user: Option<&str>, email: &str, data: &str, live_ms: i64) -> Result<()> {
    let (token, code) = put_code(app, kind, user, Some(email), data, live_ms).await?;
    let link = letter_link(app, kind, user, &token).await?;
    crate::mail::queue(app, "mail", email, kind, &json!({ "link": link, "code": code, "minutes": live_ms / MINUTE }))
        .await
}

/// Sends after the answer: the time it takes would tell that the address is known.
fn later(app: &Arc<App>, kind: &'static str, id: Option<String>, email: String, live_ms: i64) {
    let app = app.clone();
    tokio::spawn(async move {
        if let Err(e) = send_code(&app, kind, id.as_deref(), &email, "", live_ms).await {
            tracing::error!("the letter {kind} was not sent: {}", e.message);
        }
    });
}

fn may_write(app: &App, email: &str, c: &Client) -> Result<()> {
    app.limit(format!("letter {}", c.net()), 20.0, 3_600_000.0)?;
    app.limit(format!("letter {email} {}", c.net()), 3.0, 900_000.0)?;
    app.limit(format!("letter {email}"), 15.0, 3_600_000.0)
}

/// Answers the same whether the address is known or not.
pub async fn ask_link(app: &Arc<App>, email: &str, c: &Client) -> Result<()> {
    let email = good_email(email)?;
    may_write(app, &email, c)?;
    if !app.settings().link {
        return Err(Error::forbidden("signing in by a letter is off"));
    }
    let id = user_by_email(app, &email).await?;
    if id.is_none() && may_join(app, &email).is_err() {
        return Ok(());
    }
    later(app, "link", id, email, 15 * MINUTE);
    Ok(())
}

pub enum Proof<'a> {
    Token(&'a str),
    Code { email: &'a str, code: &'a str },
}

async fn take(app: &App, kind: &str, p: Proof<'_>, c: &Client) -> Result<Code> {
    let code = match p {
        Proof::Token(t) => match take_code(app, kind, t).await {
            Err(_) if kind == "link" => take_code(app, "invite", t).await?,
            r => r?,
        },
        Proof::Code { email, code } => {
            app.limit(format!("code {}", c.net()), 30.0, 600_000.0)?;
            take_short(app, kind, &email.trim().to_lowercase(), code.trim()).await?
        }
    };
    // One used letter ends the others like it.
    let sql = "delete from _codes where kind = $1 and email = $2";
    app.db.admin(sql, &[kind.into(), code.email.clone().into()]).await?;
    Ok(code)
}

pub async fn use_link(app: &App, p: Proof<'_>, c: &Client) -> Result<Entry> {
    let code = take(app, "link", p, c).await?;
    let email = code.email.ok_or_else(wrong)?;
    let id = match user_by_email(app, &email).await? {
        Some(id) => id,
        None => {
            may_join(app, &email)?;
            add_user(app, Row::from_iter([("email".to_string(), email.clone().into())]), None, false).await?
        }
    };
    prove_email(app, &id, &email).await?;
    enter(app, &id, c, "link", false, &[Way::Email(&email)]).await
}

/// The first proof of an address drops every way in made before it: somebody else could have signed up with it.
/// A second factor needs a proven address, see `may_harden`, and goes when the address changes. So whoever has one is the
/// real person already.
pub async fn prove_email(app: &App, id: &str, email: &str) -> Result<()> {
    if is_verified(app, id).await? {
        return Ok(());
    }
    let acc = account(app, id).await?.ok_or_else(wrong)?;
    let bare = factors(app, id, &acc).await?.is_empty();
    let mut tx = app.db.write(Who::Admin).await?;
    stands(&mut tx, id, &[Way::Email(email)]).await?;
    verified(app, &mut tx, id).await?;
    if bare {
        drop_ways_in_tx(&mut tx, id).await?;
    }
    tx.commit().await?;
    app.written.notify_waiters();
    if bare {
        app.rights.send_replace(());
    }
    Ok(())
}

/// What a person has just proven who they are with.
#[derive(Clone, Copy)]
pub enum Way<'a> {
    Email(&'a str),
    /// The hash that fitted.
    Password(&'a str),
    Identity(&'a str),
    Passkey(&'a str),
    Session(&'a str),
    /// The hash of the ticket for the second factor. It works once.
    Ticket(&'a str),
    Totp,
}

/// Fails when one of the ways in was closed since, and keeps them open until `tx` ends. The row of the person is locked
/// before all others, or two writers would wait for each other.
pub async fn stands(tx: &mut crate::db::Tx, id: &str, ways: &[Way<'_>]) -> Result<()> {
    let lock = if tx.dialect() == crate::sql::Dialect::Postgres { " for no key update" } else { "" };
    if !lock.is_empty() {
        tx.query(&format!("select 1 from \"users\" where \"id\" = $1{lock}"), &[id.into()]).await?;
    }
    let once = format!(
        "delete from _codes where user_id = $1 and hash = $2 and kind = 'mfa' and expires_at > {} returning 1",
        now_ms()
    );
    for way in ways {
        let (sql, v) = match way {
            Way::Email(v) => ("select 1 from \"users\" where \"id\" = $1 and \"email\" = $2", v),
            Way::Password(v) => ("select 1 from _accounts where user_id = $1 and password = $2", v),
            Way::Identity(v) => ("select 1 from _identities where user_id = $1 and provider = $2", v),
            Way::Passkey(v) => ("select 1 from _passkeys where user_id = $1 and id = $2", v),
            Way::Session(v) => ("select 1 from _sessions where user_id = $1 and id = $2", v),
            Way::Ticket(v) => (once.as_str(), v),
            Way::Totp => ("select 1 from _accounts where user_id = $1 and totp <> $2", &""),
        };
        let lock = if matches!(way, Way::Ticket(_)) { "" } else { lock };
        if tx.query(&format!("{sql}{lock}"), &[id.into(), (*v).into()]).await?.is_empty() {
            return Err(expired());
        }
    }
    Ok(())
}

async fn verified(app: &App, tx: &mut crate::db::Tx, id: &str) -> Result<()> {
    // A row older than its checks must not shut its owner out.
    let schema = unchecked((*app.schema()).clone());
    let scope = Scope { staff: true, ..app.scope(&schema, None) };
    scope.update_in(tx, USERS, id, &Row::from_iter([("verified".to_string(), true.into())]), None).await.map(drop)
}

/// Adding a second factor waits for a proven address: the letter that proves it would remove the factor.
pub async fn may_harden(app: &App, id: &str) -> Result<()> {
    let sql = "select 1 from \"users\" where \"id\" = $1 and \"email\" is not null and \"verified\" <> $2";
    if app.db.admin_read(sql, &[id.into(), true.into()]).await?.is_empty() {
        return Ok(());
    }
    Err(Error::new(axum::http::StatusCode::FORBIDDEN, "verify", "confirm your address first"))
}

pub async fn ask_verify(app: &App, id: &str, c: &Client) -> Result<()> {
    let r = app.db.admin_read("select \"email\", \"verified\" from \"users\" where \"id\" = $1", &[id.into()]).await?;
    let email = r.first().filter(|r| !r[1].truthy()).and_then(|r| r[0].opt());
    let email = email.ok_or_else(|| Error::conflict("verified", "there is no address to confirm"))?;
    may_write(app, &email, c)?;
    send_code(app, "verify", Some(id), &email, "", DAY).await
}

/// Leaves an account its owner enters only by proving the address again.
pub async fn drop_ways_in(app: &App, id: &str) -> Result<()> {
    let mut tx = app.db.write(Who::Admin).await?;
    verified(app, &mut tx, id).await?;
    drop_ways_in_tx(&mut tx, id).await?;
    tx.commit().await?;
    app.rights.send_replace(());
    Ok(())
}

pub async fn drop_ways_in_tx(tx: &mut crate::db::Tx, id: &str) -> Result<()> {
    tx.query("update _accounts set password = null, totp = null, recovery = '[]' where user_id = $1", &[id.into()])
        .await?;
    for t in ["_sessions", "_passkeys", "_identities"] {
        tx.query(&format!("delete from {t} where user_id = $1"), &[id.into()]).await?;
    }
    drop_tickets(tx, id).await
}

pub async fn sign_out_all(app: &App, id: &str) -> Result<()> {
    let mut tx = app.db.write(Who::Admin).await?;
    stands(&mut tx, id, &[]).await?;
    tx.query("delete from _sessions where user_id = $1", &[id.into()]).await?;
    tx.commit().await?;
    app.rights.send_replace(());
    Ok(())
}

/// A ticket for the second factor is worth as much as the first one, which has just been taken away.
pub async fn drop_tickets(tx: &mut crate::db::Tx, id: &str) -> Result<()> {
    tx.query("delete from _codes where user_id = $1 and kind = 'mfa'", &[id.into()]).await?;
    Ok(())
}

/// The letter alone proves nothing about who set the password, so the account itself must confirm too.
pub async fn use_verify(app: &App, p: Proof<'_>, me: Option<&str>, password: String, c: &Client) -> Result<()> {
    let owner = match &p {
        Proof::Token(t) => {
            let sql = "select user_id, email, data, expires_at from _codes where hash = $1 and kind = 'verify'";
            code_of(app.db.admin_read(sql, &[crypto::sha(t).into()]).await?.pop())?.user
        }
        Proof::Code { email, .. } => user_by_email(app, &email.trim().to_lowercase()).await?,
    };
    if me.is_none() || me != owner.as_deref() {
        if password.is_empty() {
            return Err(Error::field("password", "is required"));
        }
        app.limit(format!("sign-in {}", c.net()), 30.0, 600_000.0)?;
        app.limit(format!("verify {}", owner.as_deref().unwrap_or("")), 10.0, 600_000.0)?;
        let hash = match &owner {
            Some(id) => account(app, id).await?.and_then(|a| a[0].opt()),
            None => None,
        };
        if !crypto::check_password(password, hash).await {
            return Err(wrong());
        }
    }
    let code = take(app, "verify", p, c).await?;
    let (Some(id), Some(email)) = (code.user, code.email) else { return Err(wrong()) };
    let mut tx = app.db.write(Who::Admin).await?;
    stands(&mut tx, &id, &[Way::Email(&email)]).await?;
    verified(app, &mut tx, &id).await?;
    tx.commit().await?;
    app.written.notify_waiters();
    Ok(())
}

fn need_passwords(app: &App) -> Result<()> {
    if app.settings().password { Ok(()) } else { Err(Error::forbidden("signing in by password is off")) }
}

pub async fn ask_reset(app: &Arc<App>, email: &str, c: &Client) -> Result<()> {
    need_passwords(app)?;
    let email = good_email(email)?;
    may_write(app, &email, c)?;
    if let Some(id) = user_by_email(app, &email).await? {
        later(app, "reset", Some(id), email, 30 * MINUTE);
    }
    Ok(())
}

/// Sets a new password and ends every session: the old password may be in other hands.
pub async fn reset(app: &App, p: Proof<'_>, password: String, c: &Client) -> Result<Entry> {
    need_passwords(app)?;
    good_password(&password)?;
    let code = take(app, "reset", p, c).await?;
    let id = code.user.ok_or_else(wrong)?;
    // The letter proves the address it went to, and the account may have another one since.
    let email = code.email.ok_or_else(expired)?;
    if user_by_email(app, &email).await?.as_ref() != Some(&id) {
        return Err(expired());
    }
    prove_email(app, &id, &email).await?;
    set_password(app, &id, password, None, &[Way::Email(&email)]).await?;
    enter(app, &id, c, "reset", false, &[Way::Email(&email)]).await
}

pub async fn set_password(app: &App, id: &str, password: String, keep: Option<&str>, ways: &[Way<'_>]) -> Result<()> {
    good_password(&password)?;
    let hash = crypto::hash_password(password).await?;
    let mut tx = app.db.write(Who::Admin).await?;
    stands(&mut tx, id, ways).await?;
    tx.query("update _accounts set password = $1 where user_id = $2", &[hash.into(), id.into()]).await?;
    tx.query("delete from _sessions where user_id = $1 and id <> $2", &[id.into(), keep.unwrap_or("").into()]).await?;
    drop_tickets(&mut tx, id).await?;
    tx.commit().await?;
    app.rights.send_replace(());
    Ok(())
}

/// The old password is always asked for, a recent proof does not replace it. Who has none needs the proof.
pub async fn change_password(app: &App, s: &Session, old: String, new: String) -> Result<()> {
    good_password(&new).map_err(|e| Error::field("new", e.fields["password"].clone()))?;
    let acc = account(app, &s.user).await?.ok_or_else(wrong)?;
    if s.via.is_some() || acc[0] == Val::Null || acc[1] != Val::Null {
        need_sudo(s)?;
    }
    if acc[0] != Val::Null {
        app.limit(format!("sudo {}", s.user), 5.0, 300_000.0)?;
        if !crypto::check_password(old, acc[0].opt()).await {
            return Err(Error::field("old", "is wrong"));
        }
    }
    set_password(app, &s.user, new, Some(&s.id), &[Way::Session(&s.id)]).await
}

/// A code from the authenticator app or a recovery code. Either works once.
pub async fn second_factor(app: &App, id: &str, code: &str) -> Result<bool> {
    app.limit(format!("mfa {id}"), 5.0, 300_000.0)?;
    let code = code.trim().replace([' ', '-'], "").to_lowercase();
    let mut tx = app.db.write(Who::Admin).await?;
    let sql = "select totp, totp_step, recovery from _accounts where user_id = $1";
    let Some(a) = tx.query(sql, &[id.into()]).await?.pop() else { return Ok(false) };
    let Some(secret) = a[0].opt().and_then(|s| crypto::open(&totp_key(app), &crypto::unb64(&s)?)) else {
        return Ok(false);
    };
    if let Some(step) = crypto::totp(&secret, &code, now_ms()).filter(|s| *s > a[1].int()) {
        // The condition keeps two requests with one code apart on Postgres too.
        let done = tx
            .query(
                "update _accounts set totp_step = $1 where user_id = $2 and totp_step < $1 returning user_id",
                &[step.into(), id.into()],
            )
            .await?;
        tx.commit().await?;
        return Ok(!done.is_empty());
    }
    let mut left: Vec<String> = serde_json::from_str(&a[2].text()).unwrap_or_default();
    let hash = crypto::sha(format!("{id} {code}"));
    let Some(k) = left.iter().position(|h| *h == hash) else { return Ok(false) };
    left.remove(k);
    let done = tx
        .query(
            "update _accounts set recovery = $1 where user_id = $2 and recovery = $3 returning user_id",
            &[json!(left).to_string().into(), id.into(), a[2].clone()],
        )
        .await?;
    tx.commit().await?;
    Ok(!done.is_empty())
}

fn totp_key(app: &App) -> [u8; 32] {
    crypto::derive(&app.secret, "totp")
}

pub async fn read_ticket(app: &App, ticket: &str) -> Result<Code> {
    let sql = "select user_id, email, data, expires_at from _codes where hash = $1 and kind = 'mfa'";
    code_of(app.db.admin_read(sql, &[crypto::sha(ticket).into()]).await?.pop())
}

pub async fn use_mfa(app: &App, ticket: &str, code: &str, c: &Client) -> Result<Entry> {
    let id = read_ticket(app, ticket).await?.user.ok_or_else(wrong)?;
    if !second_factor(app, &id, code).await? {
        return Err(Error::new(axum::http::StatusCode::UNAUTHORIZED, "wrong", "the code is wrong"));
    }
    open_session(app, &id, c, "totp", true, None, &[Way::Ticket(&crypto::sha(ticket)), Way::Totp]).await
}

/// Starts an authenticator app. It works only after the first right code.
pub async fn totp_start(app: &App, me: &Auth) -> Result<Json> {
    let id = me.id.as_deref().ok_or_else(Error::sign_in)?;
    may_harden(app, id).await?;
    let secret = crypto::random::<20>();
    let sealed = crypto::b64(&crypto::seal(&totp_key(app), &secret));
    let ticket = put_code(app, "totp", Some(id), None, &sealed, 15 * MINUTE).await?.0;
    let name = crate::services::urlencode(&app.settings().name);
    let who = crate::services::urlencode(me.user.get("email").and_then(Json::as_str).unwrap_or(id));
    let secret = crypto::base32(&secret);
    Ok(
        json!({ "ticket": ticket, "secret": secret, "uri": format!("otpauth://totp/{name}:{who}?secret={secret}&issuer={name}") }),
    )
}

pub async fn totp_finish(app: &App, id: &str, session: &str, ticket: &str, code: &str) -> Result<Vec<String>> {
    app.limit(format!("mfa {id}"), 5.0, 300_000.0)?;
    let sql = "select user_id, email, data, expires_at from _codes where hash = $1 and kind = 'totp' and user_id = $2";
    let r = app.db.admin_read(sql, &[crypto::sha(ticket).into(), id.into()]).await?.pop();
    let sealed = code_of(r)?.data;
    let secret = crypto::unb64(&sealed).and_then(|s| crypto::open(&totp_key(app), &s)).ok_or_else(wrong)?;
    let step = crypto::totp(&secret, code.trim(), now_ms()).ok_or_else(|| Error::field("code", "is wrong"))?;
    take_code(app, "totp", ticket).await?;
    let codes: Vec<String> = (0..10).map(|_| crypto::base32(&crypto::random::<10>()).to_lowercase()).collect();
    let hashes: Vec<String> = codes.iter().map(|c| crypto::sha(format!("{id} {c}"))).collect();
    let mut tx = app.db.write(Who::Admin).await?;
    stands(&mut tx, id, &[Way::Session(session)]).await?;
    tx.query(
        "update _accounts set totp = $1, totp_step = $2, recovery = $3 where user_id = $4",
        &[sealed.into(), step.into(), json!(hashes).to_string().into(), id.into()],
    )
    .await?;
    tx.query("update _sessions set mfa = 1 where id = $1", &[session.into()]).await?;
    tx.commit().await?;
    Ok(codes)
}

/// Finds or makes the person behind an identity of a provider.
pub async fn use_identity(app: &App, provider: &str, who: Identity) -> Result<String> {
    let sql = "select user_id from _identities where provider = $1 and subject = $2";
    if let Some(r) = app.db.admin_read(sql, &[provider.into(), who.subject.clone().into()]).await?.pop() {
        return Ok(r[0].text());
    }
    // Only a proven address may lead to an account that exists.
    let email = who.email.as_deref().filter(|_| who.verified).map(good_email).transpose()?;
    let known = match &email {
        Some(e) => user_by_email(app, e).await?,
        None => None,
    };
    let id = match known {
        Some(id) => {
            prove_email(app, &id, email.as_deref().unwrap_or("")).await?;
            id
        }
        None => {
            may_join(app, email.as_deref().unwrap_or(""))?;
            let mut f = Row::new();
            if let Some(e) = &email {
                f.insert("email".into(), e.clone().into());
                f.insert("verified".into(), true.into());
            }
            if let Some(n) = who.name {
                f.insert("name".into(), n.into());
            }
            add_user(app, f, None, true).await?
        }
    };
    let mut tx = app.db.write(Who::Admin).await?;
    stands(&mut tx, &id, email.as_deref().map(Way::Email).as_slice()).await?;
    let sql = "insert into _identities (provider, subject, user_id, email, created_at) values ($1, $2, $3, $4, $5)";
    tx.query(sql, &[provider.into(), who.subject.into(), id.clone().into(), email.into(), now_ms().into()]).await?;
    tx.commit().await?;
    Ok(id)
}

pub async fn sudo(app: &App, s: &Session, password: Option<String>, code: Option<&str>) -> Result<()> {
    if s.via.is_some() {
        return Err(Error::forbidden("you are signed in as somebody else"));
    }
    app.limit(format!("sudo {}", s.user), 5.0, 300_000.0)?;
    let acc = account(app, &s.user).await?.ok_or_else(wrong)?;
    let ways = factors(app, &s.user, &acc).await?;
    if ways.is_empty() && acc[0] == Val::Null {
        return Err(Error::forbidden(
            "this account has no password yet: set one by \"Forgot password\" or ask an owner for a link",
        ));
    }
    let ok = match (password, code) {
        (_, Some(c)) if ways.contains(&"totp") => second_factor(app, &s.user, c).await?,
        // With a second factor the password alone is not enough.
        (Some(p), None) if ways.is_empty() => crypto::check_password(p, acc[0].opt()).await,
        _ => false,
    };
    if !ok {
        return Err(Error::new(axum::http::StatusCode::UNAUTHORIZED, "wrong", "this does not prove it is you"));
    }
    app.db.admin("update _sessions set sudo_at = $1 where id = $2", &[now_ms().into(), s.id.clone().into()]).await?;
    Ok(())
}

pub fn need_sudo(s: &Session) -> Result<()> {
    if s.via.is_none() && s.sudo_at > now_ms() - SUDO_MS {
        return Ok(());
    }
    Err(Error::new(axum::http::StatusCode::FORBIDDEN, "sudo", "prove it is you first"))
}

pub async fn sessions(app: &App, s: &Session) -> Result<Json> {
    let sql = "select id, created_at, seen_at, method, ip, agent, mfa, via from _sessions where user_id = $1 and expires_at > $2 order by seen_at desc";
    let rows = app.db.admin_read(sql, &[s.user.clone().into(), now_ms().into()]).await?;
    let list: Vec<Json> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r[0].text(), "created_at": iso(r[1].int()), "seen_at": iso(r[2].int()), "method": r[3].text(),
                "ip": r[4].text(), "agent": r[5].text(), "mfa": r[6].int() != 0, "current": r[0].text() == s.id,
                "admin": r[7] != Val::Null,
            })
        })
        .collect();
    Ok(json!({ "data": list }))
}
