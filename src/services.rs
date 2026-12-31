use crate::crypto;
use crate::value::now_ms;
use anyhow::{Context, Result, bail, ensure};
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Message {
    pub to: String,
    pub subject: String,
    pub text: String,
    pub html: String,
}

#[derive(Debug, PartialEq)]
pub enum Refused {
    /// Worth trying again later.
    Later(String),
    /// The address does not exist or does not want messages.
    Forever(String),
}

/// Mail, SMS, push and webhooks.
// Security: a courier that sends webhooks must refuse private and loopback addresses after resolving the name, and follow no redirects.
pub trait Courier: Send + Sync {
    fn name(&self) -> &'static str;
    fn send<'a>(&'a self, m: &'a Message) -> BoxFuture<'a, Result<(), Refused>>;
}

/// Messages stay in the table `_inbox`, where the studio shows them. `later@` and `never@` refuse, for trying failures.
pub struct Inbox;

impl Courier for Inbox {
    fn name(&self) -> &'static str {
        "inbox"
    }
    fn send<'a>(&'a self, m: &'a Message) -> BoxFuture<'a, Result<(), Refused>> {
        Box::pin(async move {
            match m.to.split('@').next() {
                Some("later") => Err(Refused::Later("the mailbox is busy".into())),
                Some("never") => Err(Refused::Forever("no such mailbox".into())),
                _ => Ok(()),
            }
        })
    }
}

pub trait BlobStore: Send + Sync {
    fn name(&self) -> &'static str;
    /// Never replaces: a key that exists is an error, unless the content is the same.
    fn put<'a>(&'a self, key: &'a str, body: Vec<u8>) -> BoxFuture<'a, Result<()>>;
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Vec<u8>>>>;
    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<()>>;
    /// Keys and sizes under a prefix, sorted.
    fn list<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<(String, u64)>>>;
}

fn good_key(key: &str) -> Result<()> {
    let ok = !key.is_empty()
        && key.split('/').all(|p| !p.is_empty() && !p.starts_with('.'))
        && key.bytes().all(|c| c.is_ascii_alphanumeric() || b"/-_.".contains(&c));
    ensure!(ok, "bad key {key}");
    Ok(())
}

pub struct Disk(pub PathBuf);

impl Disk {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, u64)>) -> Result<()> {
        for e in std::fs::read_dir(dir)? {
            let e = e?;
            if e.file_type()?.is_dir() {
                Self::walk(&e.path(), root, out)?;
            } else if let Some(key) = e.path().strip_prefix(root).ok().and_then(Path::to_str)
                && !key.contains(".part")
            {
                match e.metadata() {
                    // An upload or a journal may go between the two looks.
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    m => out.push((key.replace('\\', "/"), m?.len())),
                }
            }
        }
        Ok(())
    }
}

impl BlobStore for Disk {
    fn name(&self) -> &'static str {
        "disk"
    }
    fn put<'a>(&'a self, key: &'a str, body: Vec<u8>) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            good_key(key)?;
            let path = self.0.join(key);
            tokio::task::spawn_blocking(move || {
                use std::io::Write;
                use std::os::unix::fs::OpenOptionsExt;
                let dir = path.parent().context("a key has a folder")?;
                crate::app::private_dir(dir)?;
                let part = path.with_extension(format!("part{}", crypto::hex(&crypto::random::<6>())));
                let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&part)?;
                f.write_all(&body)?;
                f.sync_all()?;
                // A hard link fails when the name is taken, a rename would replace it.
                let linked = std::fs::hard_link(&part, &path);
                std::fs::remove_file(&part)?;
                match linked {
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        ensure!(std::fs::read(&path)? == body, "{} already exists", path.display());
                    }
                    other => other?,
                }
                std::fs::File::open(dir)?.sync_all()?;
                Ok(())
            })
            .await?
        })
    }
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Vec<u8>>>> {
        Box::pin(async move {
            good_key(key)?;
            match tokio::fs::read(self.0.join(key)).await {
                Ok(b) => Ok(Some(b)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e.into()),
            }
        })
    }
    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            good_key(key)?;
            match tokio::fs::remove_file(self.0.join(key)).await {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            }
        })
    }
    fn list<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<(String, u64)>>> {
        Box::pin(async move {
            let root = self.0.clone();
            let mut out = tokio::task::spawn_blocking(move || -> Result<_> {
                let mut out = Vec::new();
                if root.is_dir() {
                    Self::walk(&root, &root, &mut out)?;
                }
                Ok(out)
            })
            .await??;
            out.retain(|(k, _)| k.starts_with(prefix));
            out.sort();
            Ok(out)
        })
    }
}

#[cfg(test)]
#[derive(Default)]
pub struct Memory(std::sync::Mutex<std::collections::BTreeMap<String, Vec<u8>>>);

#[cfg(test)]
impl BlobStore for Memory {
    fn name(&self) -> &'static str {
        "memory"
    }
    fn put<'a>(&'a self, key: &'a str, body: Vec<u8>) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            good_key(key)?;
            let mut m = self.0.lock().expect("not poisoned");
            ensure!(m.get(key).is_none_or(|b| *b == body), "{key} already exists");
            m.insert(key.into(), body);
            Ok(())
        })
    }
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Vec<u8>>>> {
        Box::pin(async move {
            good_key(key)?;
            Ok(self.0.lock().expect("not poisoned").get(key).cloned())
        })
    }
    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            good_key(key)?;
            self.0.lock().expect("not poisoned").remove(key);
            Ok(())
        })
    }
    fn list<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<(String, u64)>>> {
        Box::pin(async move {
            let m = self.0.lock().expect("not poisoned");
            Ok(m.iter().filter(|(k, _)| k.starts_with(prefix)).map(|(k, v)| (k.clone(), v.len() as u64)).collect())
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Identity {
    pub subject: String,
    pub email: Option<String>,
    pub verified: bool,
    pub name: Option<String>,
}

/// Google, GitHub, Clerk or anything else that knows who a person is.
pub trait IdentityProvider: Send + Sync {
    /// Where the browser goes to sign in.
    fn start(&self, state: &str, nonce: &str, back: &str) -> String;
    /// Trades the code from the return address for the person.
    fn finish<'a>(&'a self, code: &'a str, nonce: &'a str, back: &'a str) -> BoxFuture<'a, Result<Identity>>;
    /// Checks a token the provider gave to the client.
    fn verify<'a>(&'a self, token: &'a str) -> BoxFuture<'a, Result<Identity>>;
}

#[derive(Serialize, Deserialize)]
struct Claims {
    #[serde(flatten)]
    who: Identity,
    nonce: String,
    back: String,
    until: i64,
}

/// Signs in anybody under any name, so it exists only while `test_services` is on.
pub struct TestIdentity {
    pub key: [u8; 32],
    pub page: String,
}

impl TestIdentity {
    pub fn code(&self, who: Identity, nonce: &str, back: &str) -> String {
        let c = Claims { who, nonce: nonce.into(), back: back.into(), until: now_ms() + 300_000 };
        let body = crypto::b64(&serde_json::to_vec(&c).expect("plain data"));
        format!("{body}.{}", crypto::b64(&crypto::hmac(&self.key, body.as_bytes())))
    }
    fn read(&self, code: &str) -> Result<Claims> {
        let (body, sig) = code.split_once('.').context("not a token")?;
        let sig = crypto::unb64(sig).context("not a token")?;
        ensure!(crypto::same(&sig, &crypto::hmac(&self.key, body.as_bytes())), "the signature is wrong");
        let c: Claims = serde_json::from_slice(&crypto::unb64(body).context("not a token")?)?;
        ensure!(c.until > now_ms(), "the token is too old");
        Ok(c)
    }
}

impl IdentityProvider for TestIdentity {
    fn start(&self, state: &str, nonce: &str, back: &str) -> String {
        format!("{}?state={state}&nonce={nonce}&back={}", self.page, urlencode(back))
    }
    fn finish<'a>(&'a self, code: &'a str, nonce: &'a str, back: &'a str) -> BoxFuture<'a, Result<Identity>> {
        Box::pin(async move {
            let c = self.read(code)?;
            if c.nonce != nonce || c.back != back {
                bail!("the code was given for another sign-in");
            }
            Ok(c.who)
        })
    }
    fn verify<'a>(&'a self, token: &'a str) -> BoxFuture<'a, Result<Identity>> {
        Box::pin(async move { Ok(self.read(token)?.who) })
    }
}

pub fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub trait ModelProvider: Send + Sync {
    fn complete<'a>(&'a self, prompt: &'a str) -> BoxFuture<'a, Result<String>>;
}

/// Always the same answer for the same question.
pub struct TestModel;

impl ModelProvider for TestModel {
    fn complete<'a>(&'a self, prompt: &'a str) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let last = prompt.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
            Ok(format!("Test answer to: {}", last.chars().take(200).collect::<String>()))
        })
    }
}

/// What every blob store has to do. A new one runs this in its tests.
#[cfg(test)]
pub async fn check_store(s: &dyn BlobStore, prefix: &str) -> Result<()> {
    let key = format!("{prefix}check-{}", crypto::hex(&crypto::random::<8>()));
    let body = vec![7u8; 100_000];
    ensure!(s.get(&key).await?.is_none(), "a key that was never written is found");
    s.put(&key, body.clone()).await.context("cannot write")?;
    ensure!(s.get(&key).await?.as_ref() == Some(&body), "reads something else than was written");
    ensure!(s.list(prefix).await?.contains(&(key.clone(), body.len() as u64)), "does not list what was written");
    s.put(&key, body).await.context("refuses to write the same again")?;
    ensure!(s.put(&key, vec![8]).await.is_err(), "lets a file be replaced");
    s.delete(&key).await.context("cannot delete")?;
    ensure!(s.get(&key).await?.is_none(), "a deleted file is still there");
    for bad in ["../x", "a//b", "/a", "a/../../b", "a b", ".hidden", ""] {
        ensure!(s.put(bad, vec![1]).await.is_err(), "takes the key {bad:?}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stores_keep_the_contract() {
        let dir = tempfile::tempdir().unwrap();
        check_store(&Disk(dir.path().join("files")), "a/").await.unwrap();
        check_store(&Memory::default(), "a/").await.unwrap();
    }

    #[tokio::test]
    async fn an_identity_cannot_be_forged_or_used_elsewhere() {
        let p = TestIdentity { key: [1; 32], page: "/x".into() };
        let who = Identity { subject: "1".into(), email: None, verified: false, name: None };
        let code = p.code(who.clone(), "n", "/back");
        assert_eq!(p.finish(&code, "n", "/back").await.unwrap(), who);
        assert!(p.finish(&code, "other", "/back").await.is_err());
        assert!(p.finish(&code, "n", "/evil").await.is_err());
        let other = TestIdentity { key: [2; 32], page: "/x".into() };
        assert!(other.verify(&code).await.is_err());
    }
}
