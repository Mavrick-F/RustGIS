//! Who is asking and what they may do: accounts with PBKDF2 password hashes, tokens signed with
//! a secret of the server's, and a permission for each layer and account.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::http::Request;
use crate::store::{Store, User};
use crate::writer::{now_ms, random};

/// Rounds of PBKDF2-HMAC-SHA256, as OWASP's password storage advice asks (2023).
const ROUNDS: u32 = 600_000;
/// Longest a token is good for, in minutes: two weeks.
const LONGEST: i64 = 14 * 24 * 60;
/// Wrong passwords in a row after which a name waits.
const TRIES: u32 = 5;
const WAIT: Duration = Duration::from_secs(60);
const MAX_KEPT: usize = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Access {
    None,
    Read,
    Edit,
}

impl Access {
    pub fn read(text: &str) -> Result<Access, String> {
        match text {
            "none" => Ok(Access::None),
            "read" => Ok(Access::Read),
            "edit" => Ok(Access::Edit),
            other => Err(format!("'{other}': access is none, read or edit")),
        }
    }

    pub fn of_role(role: &str) -> Result<Access, String> {
        match role {
            "viewer" => Ok(Access::Read),
            "editor" => Ok(Access::Edit),
            other => Err(format!("'{other}': a role is viewer or editor")),
        }
    }
}

/// The name permissions are given to for everyone without an account.
pub const ANONYMOUS: &str = "anonymous";

fn mac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    // HMAC takes a key of any length: this never fails.
    let Ok(mut m) = Hmac::<Sha256>::new_from_slice(key) else { return [0; 32] };
    parts.iter().for_each(|p| m.update(p));
    m.finalize().into_bytes().into()
}

/// PBKDF2 (RFC 8018) with HMAC-SHA256, one block: 32 bytes.
fn pbkdf2(password: &[u8], salt: &[u8], rounds: u32) -> [u8; 32] {
    let Ok(keyed) = Hmac::<Sha256>::new_from_slice(password) else { return [0; 32] };
    let round = |parts: &[&[u8]]| -> [u8; 32] {
        let mut m = keyed.clone();
        parts.iter().for_each(|p| m.update(p));
        m.finalize().into_bytes().into()
    };
    let mut u = round(&[salt, &1u32.to_be_bytes()]);
    let mut out = u;
    for _ in 1..rounds {
        u = round(&[&u]);
        out.iter_mut().zip(u).for_each(|(o, b)| *o ^= b);
    }
    out
}

/// Whether two byte strings are the same, taking as long whichever byte differs.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (a, b)| d | (a ^ b)) == 0
}

/// A password's hash as it is kept: `pbkdf2-sha256$rounds$salt$hash`.
pub fn hash_password(password: &str) -> Result<String, String> {
    if password.chars().count() < 8 {
        return Err("a password has at least 8 characters".into());
    }
    let salt: [u8; 16] = random()?;
    Ok(format!("pbkdf2-sha256${ROUNDS}${}${}", STANDARD.encode(salt), STANDARD.encode(pbkdf2(password.as_bytes(), &salt, ROUNDS))))
}

fn check_password(password: &str, kept: &str) -> bool {
    let parts: Vec<&str> = kept.split('$').collect();
    let ["pbkdf2-sha256", rounds, salt, hash] = parts.as_slice() else { return false };
    let (Ok(rounds), Ok(salt), Ok(hash)) = (rounds.parse::<u32>(), STANDARD.decode(salt), STANDARD.decode(hash)) else { return false };
    same(&pbkdf2(password.as_bytes(), &salt, rounds.min(10_000_000)), &hash)
}

/// Accounts and permissions as last read from the store.
#[derive(Default)]
struct Known {
    version: Option<i64>,
    users: Vec<User>,
    permits: Vec<(String, String, String)>,
}

pub struct Auth {
    store: Mutex<Store>,
    known: Mutex<Known>,
    secret: [u8; 32],
    /// What everyone may do without an account, where no permission says.
    anonymous: Access,
    failures: Mutex<HashMap<String, (u32, Instant)>>,
    /// Names and passwords found right lately, hashed with the secret: a client that sends them
    /// with each request (HTTP Basic) doesn't cost a password hash each time.
    right: Mutex<HashMap<[u8; 32], (String, i64, Instant)>>,
}

/// Who a request is from.
#[derive(Clone, Debug, PartialEq)]
pub struct Caller {
    /// Empty for everyone without an account.
    pub name: String,
    role: Access,
}

impl Caller {
    pub fn is_anonymous(&self) -> bool {
        self.name.is_empty()
    }

    /// The name edits are kept under.
    pub fn shown(&self) -> String {
        if self.name.is_empty() { ANONYMOUS.into() } else { self.name.clone() }
    }
}

/// Why a request's credentials were refused.
#[derive(Clone, Debug, PartialEq)]
pub enum Refused {
    /// A token that is wrong, too old, or of an account since changed.
    Token,
    Password,
    /// Too many wrong passwords.
    Wait,
    Failed(String),
}

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // What a panicking thread held is a cache here: usable as it is.
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Auth {
    pub fn new(store: Store, anonymous: Access) -> Result<Auth, String> {
        let secret = match store.meta("secret")?.and_then(|s| STANDARD.decode(s).ok()).and_then(|s| <[u8; 32]>::try_from(s).ok()) {
            Some(secret) => secret,
            None => {
                let secret: [u8; 32] = random()?;
                store.set_meta("secret", &STANDARD.encode(secret))?;
                secret
            }
        };
        let (failures, right) = (Mutex::default(), Mutex::default());
        Ok(Auth { store: Mutex::new(store), known: Mutex::default(), secret, anonymous, failures, right })
    }

    /// The store, for reading: the writer's thread has its own.
    pub fn store(&self) -> std::sync::MutexGuard<'_, Store> {
        held(&self.store)
    }

    /// Runs `f` on the accounts, read again if another program (`rustgis-server user`) or the
    /// writer wrote to the store.
    fn with_known<T>(&self, f: impl FnOnce(&Known) -> T) -> Result<T, String> {
        let store = self.store();
        let mut known = held(&self.known);
        let version = store.data_version()?;
        if known.version != Some(version) {
            *known = Known { version: Some(version), users: store.users()?, permits: store.permits()? };
        }
        drop(store);
        Ok(f(&known))
    }

    pub fn has_accounts(&self) -> Result<bool, String> {
        self.with_known(|k| !k.users.is_empty())
    }

    fn user(&self, name: &str) -> Result<Option<User>, String> {
        self.with_known(|k| k.users.iter().find(|u| u.name.eq_ignore_ascii_case(name)).cloned())
    }

    /// Checks a name and password.
    fn sign_in(&self, name: &str, password: &str) -> Result<User, Refused> {
        let folded = name.to_ascii_lowercase();
        let user = self.user(name).map_err(Refused::Failed)?;
        let key = mac(&self.secret, &[b"basic", folded.as_bytes(), b"\0", password.as_bytes()]);
        if let (Some((held_name, epoch, at)), Some(user)) = (held(&self.right).get(&key), &user)
            && at.elapsed() < Duration::from_secs(600)
            && *held_name == user.name
            && *epoch == user.epoch
        {
            return Ok(user.clone());
        }
        if held(&self.failures).get(&folded).is_some_and(|(n, at)| *n >= TRIES && at.elapsed() < WAIT) {
            return Err(Refused::Wait);
        }
        // A name there is none of takes as long as a wrong password, so which it was isn't told.
        let kept = user.as_ref().map_or("pbkdf2-sha256$600000$AAAAAAAAAAAAAAAAAAAAAA==$AA==", |u| u.hash.as_str());
        let right = check_password(password, kept);
        match user.filter(|_| right) {
            Some(user) => {
                held(&self.failures).remove(&folded);
                let mut held = held(&self.right);
                if held.len() >= MAX_KEPT {
                    held.clear();
                }
                held.insert(key, (user.name.clone(), user.epoch, Instant::now()));
                Ok(user)
            }
            None => {
                let mut failures = held(&self.failures);
                if failures.len() >= MAX_KEPT {
                    failures.retain(|_, (_, at)| at.elapsed() < WAIT);
                }
                if failures.len() < MAX_KEPT {
                    let (n, at) = failures.entry(folded).or_insert((0, Instant::now()));
                    (*n, *at) = (n.saturating_add(1), Instant::now());
                }
                Err(Refused::Password)
            }
        }
    }

    /// A token for a name and password, good for `minutes`: the token and when it ends.
    pub fn token(&self, name: &str, password: &str, minutes: i64) -> Result<(String, i64), Refused> {
        let user = self.sign_in(name, password)?;
        let expires = now_ms() + minutes.clamp(1, LONGEST) * 60_000;
        let said = format!("{expires}.{}.{}", user.epoch, URL_SAFE_NO_PAD.encode(&user.name));
        let signed = URL_SAFE_NO_PAD.encode(mac(&self.secret, &[b"token", said.as_bytes()]));
        Ok((format!("{said}.{signed}"), expires))
    }

    fn token_user(&self, token: &str) -> Result<User, Refused> {
        let (said, signed) = token.trim().rsplit_once('.').ok_or(Refused::Token)?;
        let signed = URL_SAFE_NO_PAD.decode(signed).map_err(|_| Refused::Token)?;
        if !same(&mac(&self.secret, &[b"token", said.as_bytes()]), &signed) {
            return Err(Refused::Token);
        }
        let mut parts = said.splitn(3, '.');
        let expires = parts.next().and_then(|e| e.parse::<i64>().ok()).ok_or(Refused::Token)?;
        let epoch = parts.next().and_then(|e| e.parse::<i64>().ok()).ok_or(Refused::Token)?;
        let name =
            parts.next().and_then(|n| URL_SAFE_NO_PAD.decode(n).ok()).and_then(|n| String::from_utf8(n).ok()).ok_or(Refused::Token)?;
        let user = self.user(&name).map_err(Refused::Failed)?;
        user.filter(|u| u.epoch == epoch && now_ms() < expires).ok_or(Refused::Token)
    }

    /// Who a request is from: by a token (a `token` parameter, or a header Esri's clients send),
    /// a name and password (HTTP Basic), or no one.
    pub fn caller(&self, r: &Request) -> Result<Caller, Refused> {
        let bearer =
            |h: &str| r.header(h).and_then(|v| v.split_once(' ')).filter(|(k, _)| k.eq_ignore_ascii_case("bearer")).map(|(_, t)| t);
        let token = r.param("token").or_else(|| bearer("x-esri-authorization")).or_else(|| bearer("authorization"));
        let basic =
            r.header("authorization").and_then(|v| v.split_once(' ')).filter(|(k, _)| k.eq_ignore_ascii_case("basic")).map(|(_, b)| b);
        let user = if let Some(token) = token {
            self.token_user(token)?
        } else if let Some(basic) = basic {
            let pair = STANDARD.decode(basic.trim()).ok().and_then(|b| String::from_utf8(b).ok()).ok_or(Refused::Password)?;
            let (name, password) = pair.split_once(':').ok_or(Refused::Password)?;
            self.sign_in(name, password)?
        } else {
            return Ok(Caller { name: String::new(), role: self.anonymous });
        };
        Ok(Caller { role: Access::of_role(&user.role).unwrap_or(Access::None), name: user.name })
    }

    /// What a caller may do with a layer: what a permission says, else what their role does.
    pub fn access(&self, caller: &Caller, layer: &str) -> Access {
        let who = caller.shown();
        let given = self.with_known(|k| {
            let permit = k.permits.iter().find(|(l, w, _)| l.eq_ignore_ascii_case(layer) && w.eq_ignore_ascii_case(&who));
            permit.map(|(_, _, a)| Access::read(a).unwrap_or(Access::None))
        });
        match given {
            Ok(Some(access)) => access,
            Ok(None) => caller.role,
            Err(e) => {
                eprintln!("rustgis-server: {e}");
                Access::None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn pbkdf2_gives_the_published_vectors() {
        // RFC 7914, section 11.
        assert!(hex(&pbkdf2(b"passwd", b"salt", 1)).starts_with("55ac046e56e3089fec1691c22544b605"));
        assert!(hex(&pbkdf2(b"Password", b"NaCl", 80_000)).starts_with("4ddcd8f60b98be21830cee5ef22701f9"));
    }

    fn auth(anonymous: Access) -> (tempdir::Dir, Auth) {
        let dir = tempdir::Dir::new();
        let store = Store::open(&dir.0.join("s.sqlite")).unwrap();
        let salt = [7u8; 16];
        let hash = format!("pbkdf2-sha256$10${}${}", STANDARD.encode(salt), STANDARD.encode(pbkdf2(b"correct horse", &salt, 10)));
        store.put_user("Ann", &hash, "editor").unwrap();
        store.put_permit("Lakes", "ann", "read").unwrap();
        store.put_permit("Cities", ANONYMOUS, "edit").unwrap();
        (dir, Auth::new(store, anonymous).unwrap())
    }

    fn with_token(token: &str) -> Request {
        Request { params: [("token".to_string(), token.to_string())].into(), ..Request::default() }
    }

    #[test]
    fn a_token_is_good_until_it_is_changed_or_the_account_is() {
        let (dir, a) = auth(Access::Read);
        let (token, expires) = a.token("ann", "correct horse", 60).unwrap();
        assert!(expires > now_ms());
        let ann = a.caller(&with_token(&token)).unwrap();
        assert_eq!(ann.name, "Ann");
        assert_eq!((a.access(&ann, "lakes"), a.access(&ann, "Rivers")), (Access::Read, Access::Edit));
        let mut bent = token.clone().into_bytes();
        for at in 0..bent.len() {
            bent[at] ^= 1;
            assert!(a.caller(&with_token(&String::from_utf8_lossy(&bent))).is_err(), "{at}");
            bent[at] ^= 1;
        }
        Store::open(&dir.0.join("s.sqlite")).unwrap().put_user("Ann", "x", "editor").unwrap();
        assert_eq!(a.caller(&with_token(&token)), Err(Refused::Token));
    }

    #[test]
    fn no_account_is_what_the_server_allows_everyone() {
        let (_dir, a) = auth(Access::None);
        let anyone = a.caller(&Request::default()).unwrap();
        assert_eq!((a.access(&anyone, "Lakes"), a.access(&anyone, "Cities")), (Access::None, Access::Edit));
    }

    #[test]
    fn wrong_passwords_make_a_name_wait_even_with_the_right_one() {
        let (_dir, a) = auth(Access::Read);
        for _ in 0..TRIES {
            assert_eq!(a.token("Ann", "wrong", 1), Err(Refused::Password));
        }
        assert_eq!(a.token("ANN", "correct horse", 1), Err(Refused::Wait));
    }

    #[test]
    fn a_short_password_is_refused_and_a_kept_one_checks() {
        assert!(hash_password("short").is_err());
        assert!(!check_password("x", "nonsense"));
    }

    mod tempdir {
        /// A folder of a test's own, removed after it.
        pub struct Dir(pub std::path::PathBuf);
        impl Dir {
            pub fn new() -> Dir {
                let name: [u8; 8] = crate::writer::random().unwrap();
                let path = std::env::temp_dir().join(format!("rustgis-server-{}", super::hex(&name)));
                std::fs::create_dir_all(&path).unwrap();
                Dir(path)
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }
}
