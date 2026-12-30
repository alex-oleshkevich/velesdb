use crate::app::App;
use crate::auth::{self, Client};
use crate::crypto::{b64, same, sha, unb64};
use crate::error::{Error, Result};
use crate::http::{Body2, Caller, St, entered};
use crate::value::{Val, iso, now_ms};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use ciborium::Value as Cbor;
use p256::ecdsa::signature::Verifier;
use p256::ecdsa::{Signature, VerifyingKey};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn host(app: &App) -> String {
    let rest = app.config.public_url.split("://").nth(1).unwrap_or("localhost");
    rest.split(['/', ':']).next().unwrap_or("localhost").to_string()
}

fn bad(m: &str) -> Error {
    Error::new(StatusCode::UNAUTHORIZED, "passkey", m)
}

/// What the browser signed: the right question, on the right site.
fn client_data(raw: &[u8], kind: &str, origins: &[String]) -> Result<String> {
    let v: Value = serde_json::from_slice(raw).map_err(|_| bad("the answer cannot be read"))?;
    if v["type"] != kind {
        return Err(bad("the answer is for another action"));
    }
    if !origins.iter().any(|o| v["origin"] == o.as_str()) || v["crossOrigin"] == true {
        return Err(bad("the answer comes from another site"));
    }
    Ok(v["challenge"].as_str().unwrap_or("").to_string())
}

struct AuthData<'a> {
    verified: bool,
    counter: u32,
    rest: &'a [u8],
    has_key: bool,
}

fn auth_data<'a>(raw: &'a [u8], host: &str) -> Result<AuthData<'a>> {
    let short = || bad("the answer is too short");
    let (rp, rest) = raw.split_at_checked(32).ok_or_else(short)?;
    if !same(rp, &Sha256::digest(host.as_bytes())) {
        return Err(bad("the passkey belongs to another site"));
    }
    let (head, rest) = rest.split_at_checked(5).ok_or_else(short)?;
    if head[0] & 1 == 0 {
        return Err(bad("nobody touched the key"));
    }
    let counter = u32::from_be_bytes([head[1], head[2], head[3], head[4]]);
    Ok(AuthData { verified: head[0] & 4 != 0, counter, rest, has_key: head[0] & 0x40 != 0 })
}

/// Id and public key of a new passkey, as the point in SEC1 form.
fn new_key(d: &AuthData<'_>) -> Result<(Vec<u8>, Vec<u8>)> {
    let broken = || bad("the new key cannot be read");
    if !d.has_key {
        return Err(broken());
    }
    let len = d.rest.get(16..18).map(|b| usize::from(u16::from_be_bytes([b[0], b[1]]))).ok_or_else(broken)?;
    let id = d.rest.get(18..18 + len).ok_or_else(broken)?;
    let cose: Cbor = ciborium::from_reader(d.rest.get(18 + len..).ok_or_else(broken)?).map_err(|_| broken())?;
    let map = cose.as_map().ok_or_else(broken)?;
    let get = |n: i64| map.iter().find(|(k, _)| k.as_integer() == Some(n.into())).map(|(_, v)| v);
    let int = |n: i64| get(n).and_then(Cbor::as_integer);
    if int(1) != Some(2.into()) || int(3) != Some((-7).into()) || int(-1) != Some(1.into()) {
        return Err(bad("only ES256 keys are supported"));
    }
    let part = |n: i64| get(n).and_then(|v| v.as_bytes()).filter(|b| b.len() == 32).ok_or_else(broken);
    let point = [&[4u8][..], part(-2)?, part(-3)?].concat();
    VerifyingKey::from_sec1_bytes(&point).map_err(|_| broken())?;
    Ok((id.to_vec(), point))
}

fn check_signature(point: &[u8], auth: &[u8], client: &[u8], sig: &[u8]) -> Result<()> {
    let wrong = |_| bad("the signature is wrong");
    let key = VerifyingKey::from_sec1_bytes(point).map_err(wrong)?;
    let sig = Signature::from_der(sig).map_err(wrong)?;
    key.verify(&[auth, &Sha256::digest(client)].concat(), &sig).map_err(wrong)
}

fn origins(app: &App) -> Vec<String> {
    vec![app.config.public_url.clone()]
}

async fn challenge(app: &App, kind: &str, user: Option<&str>) -> Result<String> {
    // The token is the challenge: when it comes back signed, it is used up like any other code.
    let token = auth::put_code(app, kind, user, None, "", 300_000).await?.0;
    Ok(b64(token.as_bytes()))
}

async fn take(app: &App, kind: &str, challenge: &str) -> Result<auth::Code> {
    let token =
        unb64(challenge).and_then(|b| String::from_utf8(b).ok()).ok_or_else(|| bad("the answer cannot be read"))?;
    auth::take_code(app, kind, &token).await
}

pub async fn add_options(State(app): St, c: Caller) -> Result<Json<Value>> {
    let (me, s) = c.signed_in()?;
    auth::need_sudo(s)?;
    if !app.settings().passkey {
        return Err(Error::forbidden("passkeys are off"));
    }
    auth::may_harden(&app, &s.user).await?;
    let known = app.db.admin_read("select id from _passkeys where user_id = $1", &[s.user.clone().into()]).await?;
    let known: Vec<Value> = known.iter().map(|r| json!({ "type": "public-key", "id": r[0].text() })).collect();
    let name = me.user.get("email").and_then(Value::as_str).unwrap_or(&s.user);
    Ok(Json(json!({
        "challenge": challenge(&app, "passkey-add", Some(&s.user)).await?,
        "rp": { "id": host(&app), "name": app.settings().name },
        "user": { "id": b64(s.user.as_bytes()), "name": name, "displayName": name },
        "pubKeyCredParams": [{ "type": "public-key", "alg": -7 }],
        "authenticatorSelection": { "residentKey": "required", "userVerification": "preferred" },
        "excludeCredentials": known, "attestation": "none", "timeout": 300_000,
    })))
}

#[derive(Deserialize)]
pub struct Added {
    #[serde(default)]
    name: String,
    client_data: String,
    attestation: String,
}

pub async fn add(State(app): St, c: Caller, Body2(a): Body2<Added>) -> Result<Json<Value>> {
    let (_, s) = c.signed_in()?;
    auth::need_sudo(s)?;
    let part = |v: &str| unb64(v).ok_or_else(|| bad("the answer cannot be read"));
    let q = client_data(&part(&a.client_data)?, "webauthn.create", &origins(&app))?;
    if take(&app, "passkey-add", &q).await?.user.as_ref() != Some(&s.user) {
        return Err(bad("the answer is for another person"));
    }
    let att: Cbor = ciborium::from_reader(&part(&a.attestation)?[..]).map_err(|_| bad("the answer cannot be read"))?;
    let data = att
        .as_map()
        .and_then(|m| m.iter().find(|(k, _)| k.as_text() == Some("authData")))
        .and_then(|(_, v)| v.as_bytes());
    let data = auth_data(data.ok_or_else(|| bad("the answer cannot be read"))?, &host(&app))?;
    let (id, point) = new_key(&data)?;
    let id = b64(&id);
    let name = if a.name.trim().is_empty() { "Passkey".into() } else { a.name.chars().take(60).collect::<String>() };
    let mut tx = app.db.write(crate::db::Who::Admin).await?;
    auth::stands(&mut tx, &s.user, &[auth::Way::Session(&s.id)]).await?;
    tx.query(
        "insert into _passkeys (id, user_id, name, public_key, counter, created_at) values ($1, $2, $3, $4, $5, $6)",
        &[
            id.clone().into(),
            s.user.clone().into(),
            name.into(),
            b64(&point).into(),
            i64::from(data.counter).into(),
            now_ms().into(),
        ],
    )
    .await?;
    tx.query("update _sessions set mfa = 1 where id = $1", &[s.id.clone().into()]).await?;
    tx.commit().await?;
    Ok(Json(json!({ "id": id })))
}

pub async fn list(State(app): St, c: Caller) -> Result<Json<Value>> {
    let (_, s) = c.signed_in()?;
    let sql = "select id, name, created_at, used_at from _passkeys where user_id = $1 order by created_at";
    let rows = app.db.admin_read(sql, &[s.user.clone().into()]).await?;
    let list: Vec<Value> = rows
        .iter()
        .map(|r| {
            let used = if r[3] == Val::Null { Value::Null } else { iso(r[3].int()).into() };
            json!({ "id": r[0].text(), "name": r[1].text(), "created_at": iso(r[2].int()), "used_at": used })
        })
        .collect();
    Ok(Json(json!({ "data": list })))
}

pub async fn remove(State(app): St, c: Caller, Path(id): Path<String>) -> Result<StatusCode> {
    let (_, s) = c.signed_in()?;
    auth::need_sudo(s)?;
    let mut tx = app.db.write(crate::db::Who::Admin).await?;
    auth::stands(&mut tx, &s.user, &[]).await?;
    tx.query("delete from _passkeys where id = $1 and user_id = $2", &[id.into(), s.user.clone().into()]).await?;
    auth::drop_tickets(&mut tx, &s.user).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn options(State(app): St, c: Client) -> Result<Json<Value>> {
    app.limit(format!("passkey {}", c.net()), 30.0, 60_000.0)?;
    Ok(Json(json!({
        "challenge": challenge(&app, "passkey", None).await?, "rpId": host(&app),
        "userVerification": "preferred", "timeout": 300_000,
    })))
}

#[derive(Deserialize)]
pub struct Asserted {
    id: String,
    client_data: String,
    auth_data: String,
    signature: String,
    #[serde(default)]
    mfa: String,
    #[serde(default)]
    sudo: bool,
    #[serde(default)]
    cookie: bool,
}

/// Signs in, gives the second factor, or proves again who sits there.
pub async fn sign_in(State(app): St, caller: Caller, c: Client, Body2(a): Body2<Asserted>) -> Result<Response> {
    // As a second factor and as a proof a key that exists goes on working, or nobody could remove it.
    if !app.settings().passkey && !a.sudo && a.mfa.is_empty() {
        return Err(Error::forbidden("passkeys are off"));
    }
    let part = |v: &str| unb64(v).ok_or_else(|| bad("the answer cannot be read"));
    let (client, data) = (part(&a.client_data)?, part(&a.auth_data)?);
    let q = client_data(&client, "webauthn.get", &origins(&app))?;
    take(&app, "passkey", &q).await?;
    let sql = "select user_id, public_key, counter from _passkeys where id = $1";
    let r = app
        .db
        .admin_read(sql, &[a.id.clone().into()])
        .await?
        .pop()
        .ok_or_else(|| bad("this passkey is not known here"))?;
    let d = auth_data(&data, &host(&app))?;
    check_signature(&unb64(&r[1].text()).unwrap_or_default(), &data, &client, &part(&a.signature)?)?;
    let was = r[2].int();
    if i64::from(d.counter) <= was && (d.counter > 0 || was > 0) {
        tracing::warn!("passkey {} counts back, it may be a copy", sha(&a.id));
        return Err(bad("this passkey looks like a copy"));
    }
    let sql = "update _passkeys set counter = $1, used_at = $2 where id = $3";
    app.db.admin(sql, &[i64::from(d.counter).into(), now_ms().into(), a.id.clone().into()]).await?;
    let user = r[0].text();
    if a.sudo {
        let (_, s) = caller.signed_in()?;
        if s.user != user || s.via.is_some() {
            return Err(bad("this is a passkey of somebody else"));
        }
        app.db
            .admin("update _sessions set sudo_at = $1 where id = $2", &[now_ms().into(), s.id.clone().into()])
            .await?;
        return Ok(axum::response::IntoResponse::into_response(StatusCode::NO_CONTENT));
    }
    let mut strong = d.verified;
    let ticket = sha(&a.mfa);
    let mut ways = vec![auth::Way::Passkey(&a.id)];
    if !a.mfa.is_empty() {
        let first = auth::read_ticket(&app, &a.mfa).await?;
        if first.user.as_ref() != Some(&user) {
            return Err(bad("this is a passkey of somebody else"));
        }
        if first.data == "passkey" && !d.verified {
            return Err(bad("touching the same kind of key twice is still one factor"));
        }
        strong = true;
        ways.push(auth::Way::Ticket(&ticket));
    }
    // A key that was touched, but whose device did not check who touched it, is one factor.
    let e = auth::enter(&app, &user, &c, "passkey", strong, &ways).await?;
    Ok(entered(&app, e, a.cookie))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use p256::ecdsa::SigningKey;
    use p256::ecdsa::signature::Signer;

    /// A software key that does what a phone does.
    pub struct SoftKey {
        key: SigningKey,
        pub id: Vec<u8>,
        pub counter: u32,
    }

    impl SoftKey {
        pub fn new() -> SoftKey {
            let key = SigningKey::from_slice(&crate::crypto::random::<32>()).unwrap();
            SoftKey { key, id: crate::crypto::random::<16>().to_vec(), counter: 0 }
        }
        fn head(&mut self, host: &str, flags: u8) -> Vec<u8> {
            self.counter += 1;
            [&Sha256::digest(host.as_bytes())[..], &[flags], &self.counter.to_be_bytes()].concat()
        }
        fn client(kind: &str, challenge: &str, origin: &str) -> Vec<u8> {
            json!({ "type": kind, "challenge": challenge, "origin": origin }).to_string().into_bytes()
        }
        pub fn create(&mut self, host: &str, origin: &str, challenge: &str) -> Value {
            let point = self.key.verifying_key().to_sec1_point(false);
            let b = point.as_bytes();
            let int = |n: i64| Cbor::Integer(n.into());
            let cose = Cbor::Map(vec![
                (int(1), int(2)),
                (int(3), int(-7)),
                (int(-1), int(1)),
                (int(-2), Cbor::Bytes(b[1..33].to_vec())),
                (int(-3), Cbor::Bytes(b[33..].to_vec())),
            ]);
            let mut data = self.head(host, 0x45);
            data.extend([0; 16]);
            data.extend((self.id.len() as u16).to_be_bytes());
            data.extend(&self.id);
            ciborium::into_writer(&cose, &mut data).unwrap();
            let mut att = Vec::new();
            ciborium::into_writer(&Cbor::Map(vec![(Cbor::Text("authData".into()), Cbor::Bytes(data))]), &mut att)
                .unwrap();
            json!({ "client_data": b64(&Self::client("webauthn.create", challenge, origin)), "attestation": b64(&att) })
        }
        pub fn get(&mut self, host: &str, origin: &str, challenge: &str) -> Value {
            let client = Self::client("webauthn.get", challenge, origin);
            let data = self.head(host, 5);
            let sig: Signature = self.key.sign(&[&data[..], &Sha256::digest(&client)].concat());
            json!({ "id": b64(&self.id), "client_data": b64(&client), "auth_data": b64(&data), "signature": b64(sig.to_der().as_bytes()) })
        }
    }

    #[test]
    fn a_signature_fits_only_what_was_signed() {
        let mut k = SoftKey::new();
        let v = k.get("app.test", "https://app.test", "q");
        let part = |n: &str| unb64(v[n].as_str().unwrap()).unwrap();
        let point = k.key.verifying_key().to_sec1_point(false).as_bytes().to_vec();
        let (c, d, s) = (part("client_data"), part("auth_data"), part("signature"));
        assert!(check_signature(&point, &d, &c, &s).is_ok());
        assert!(check_signature(&point, &d, b"other", &s).is_err());
        assert!(auth_data(&d, "evil.test").is_err());
        let own = vec!["https://app.test".to_string()];
        assert_eq!(client_data(&c, "webauthn.get", &own).unwrap(), "q");
        assert!(client_data(&c, "webauthn.create", &own).is_err());
        assert!(client_data(&c, "webauthn.get", &["https://evil.test".to_string()]).is_err());
    }
}
