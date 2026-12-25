//! One running server: what a request is answered from, and who may ask.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::auth::{Access, Auth, Caller};
use crate::http::{Request, Response, Upload};
use crate::store::Store;
use crate::world::{Served, World};
use crate::writer::{Handle, Source, Writer};
use crate::{esri, ogc, tiles};

/// Files uploaded and not yet attached: how much is held, and for how long.
const UPLOADS_MAX: usize = 256 << 20;
const UPLOADS_FOR: Duration = Duration::from_secs(3600);

/// How a server is started.
#[derive(Clone, Debug)]
pub struct Options {
    /// The project or data file; none is the sample project.
    pub project: Option<std::path::PathBuf>,
    pub db: std::path::PathBuf,
    pub address: SocketAddr,
    /// The service's name in Esri addresses.
    pub name: String,
    /// What everyone may do without an account; `None` leaves it to [`Server::start`].
    pub anonymous: Option<Access>,
    /// Web pages elsewhere that may call this server from a browser.
    pub origins: Vec<String>,
    /// A proxy in front says the address clients used.
    pub trust_proxy: bool,
    /// Writes a line for each request to standard error.
    pub log: bool,
}

pub struct Server {
    pub name: String,
    pub writer: Handle,
    pub auth: Auth,
    pub trust_proxy: bool,
    pub tiles: tiles::Cache,
    world: Arc<RwLock<Arc<World>>>,
    origins: Vec<String>,
    loopback: bool,
    uploads: Mutex<HashMap<String, (Instant, Upload)>>,
}

/// A server that is running: dropping it stops it.
pub struct Running {
    pub address: SocketAddr,
    pub notes: Vec<String>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Running {
    /// Waits until the server ends.
    pub fn wait(mut self) {
        if let Some(t) = self.thread.take()
            && t.join().is_err()
        {
            eprintln!("rustgis-server: the listening thread failed");
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wakes the listener, which looks at `stop` for each connection.
        drop(std::net::TcpStream::connect_timeout(&self.address, Duration::from_secs(1)));
    }
}

/// One request, by one caller, on the layers as they were when it came.
pub struct Asked<'a> {
    pub server: &'a Server,
    pub request: &'a Request,
    pub caller: Caller,
    pub world: Arc<World>,
}

impl<'a> Asked<'a> {
    pub fn new(server: &'a Server, request: &'a Request, caller: Caller) -> Asked<'a> {
        Asked { server, request, caller, world: server.world() }
    }

    pub fn again(&self) -> Asked<'a> {
        Asked { server: self.server, request: self.request, caller: self.caller.clone(), world: self.world.clone() }
    }

    pub fn access(&self, at: usize) -> Access {
        self.world.layer(at).map_or(Access::None, |l| self.server.auth.access(&self.caller, &l.name))
    }

    pub fn readable(&self) -> impl Iterator<Item = &Arc<Served>> {
        self.world.layers.iter().filter(|l| self.access(l.at) > Access::None)
    }

    /// A layer by its number, for a caller who may read it.
    pub fn layer(&self, at: &str) -> Result<Arc<Served>, esri::Error> {
        let missing = || esri::Error::new(404, "Layer not found");
        let l = at.parse::<usize>().ok().and_then(|at| self.world.layer(at)).ok_or_else(missing)?;
        if self.access(l.at) == Access::None { Err(esri::shut(self)) } else { Ok(l.clone()) }
    }
}

impl Server {
    /// Opens the project and starts answering.
    pub fn start(options: &Options) -> Result<Running, String> {
        let project = options.project.clone();
        let writing = Store::open(&options.db)?;
        let open = move || {
            let source = project.as_deref().map_or(Source::Sample, Source::File);
            Writer::open(&source, writing).map(|(w, world, notes)| (w, (world, notes)))
        };
        let (writer, (world, mut notes)) = Handle::start(open)?;
        let loopback = options.address.ip().is_loopback();
        let reading = Store::open(&options.db)?;
        // On this computer alone, and with no accounts made, whoever runs it may edit. Reached by
        // others, everyone reads and no one edits, until told otherwise.
        let accounts = !reading.users()?.is_empty();
        let anonymous = options.anonymous.unwrap_or(match (loopback, accounts) {
            (_, true) => Access::None,
            (true, false) => Access::Edit,
            (false, false) => Access::Read,
        });
        notes.push(match anonymous {
            Access::None => "an account is needed for every layer without a permission for 'anonymous'".into(),
            Access::Read => "anyone who reaches this server reads its layers; editing needs an account".into(),
            Access::Edit => "anyone who reaches this server reads and edits its layers".to_string(),
        });
        let listener = TcpListener::bind(options.address).map_err(|e| format!("{}: {e}", options.address))?;
        let address = listener.local_addr().map_err(|e| e.to_string())?;
        let server = Server {
            name: options.name.clone(),
            writer,
            auth: Auth::new(reading, anonymous)?,
            trust_proxy: options.trust_proxy,
            tiles: tiles::Cache::default(),
            world,
            origins: options.origins.clone(),
            loopback,
            uploads: Mutex::default(),
        };
        let stop = Arc::new(AtomicBool::new(false));
        let log = options.log;
        let stopping = stop.clone();
        let handler: Arc<dyn Fn(&Request) -> Response + Send + Sync> = Arc::new(move |r| {
            let begun = Instant::now();
            let response = server.answer(r);
            if log {
                // Names and sizes, never values that may be secrets: a token, a password, a feature.
                let secret = |k: &str| ["token", "password"].iter().any(|s| k.eq_ignore_ascii_case(s));
                let query: Vec<String> = r.query.iter().map(|(k, v)| format!("{k}={}", if secret(k) { "…" } else { v })).collect();
                let line = format!(
                    "{} {}?{} {} {}B {:?}",
                    r.method,
                    r.path,
                    query.join("&"),
                    response.status,
                    response.body.len(),
                    begun.elapsed()
                );
                eprintln!("{}", line.chars().filter(|c| !c.is_control()).take(1000).collect::<String>());
            }
            response
        });
        let listen = move || crate::http::serve(&listener, &stopping, &handler);
        let thread = std::thread::Builder::new().name("listener".into()).spawn(listen).map_err(|e| format!("the listening thread: {e}"))?;
        Ok(Running { address, notes, stop, thread: Some(thread) })
    }

    pub fn world(&self) -> Arc<World> {
        self.world.read().map(|w| w.clone()).unwrap_or_else(|e| e.into_inner().clone())
    }

    /// Whether a page of another site is behind a request, and isn't one that may be: a browser
    /// says so itself (`Origin`).
    fn foreign(&self, r: &Request) -> bool {
        let Some(origin) = r.header("origin") else { return false };
        let own = r.base(self.trust_proxy);
        !(origin.eq_ignore_ascii_case(&own) || self.allows_origin(origin))
    }

    fn allows_origin(&self, origin: &str) -> bool {
        self.origins.iter().any(|o| o == "*" || o.trim_end_matches('/').eq_ignore_ascii_case(origin))
    }

    fn answer(&self, r: &Request) -> Response {
        // A server for this computer is asked for by this computer's names: another name is a
        // web page's own, pointed here to pass as the same site.
        if self.loopback && !self.trust_proxy && !names_this_computer(r.header("host").unwrap_or("localhost")) {
            return Response::new(403, "text/plain", "this server answers only to localhost: start it with --host for other names");
        }
        let allowed = r.header("origin").filter(|o| self.allows_origin(o)).map(str::to_string);
        let mut response = if r.method == "OPTIONS" {
            Response::new(204, "text/plain", "")
                .with("Allow", "GET, HEAD, POST, OPTIONS")
                .with("Access-Control-Allow-Methods", "GET, HEAD, POST, OPTIONS")
                .with("Access-Control-Allow-Headers", "Authorization, X-Esri-Authorization, Content-Type")
                .with("Access-Control-Max-Age", "600")
        } else if !matches!(r.method.as_str(), "GET" | "HEAD" | "POST") {
            Response::new(405, "text/plain", "GET, HEAD, POST or OPTIONS").with("Allow", "GET, HEAD, POST, OPTIONS")
        } else if r.method == "POST" && self.foreign(r) {
            Response::new(403, "text/plain", "a page of another site may not call this server: start it with --allow-origin to let it")
        } else {
            self.route(r)
        };
        // The layers change under every address: QGIS keeps an answer that doesn't say so, and
        // shows a feature as it was before its own edit.
        if !response.headers.iter().any(|(k, _)| *k == "Cache-Control") {
            response = response.with("Cache-Control", "no-store");
        }
        if let Some(origin) = allowed {
            response = response
                .with("Access-Control-Allow-Origin", origin)
                .with("Access-Control-Expose-Headers", "Content-Crs, Link, X-RustGIS-Loss");
        }
        response
    }

    fn route(&self, r: &Request) -> Response {
        let path: Vec<&str> = r.path.split('/').filter(|p| !p.is_empty()).collect();
        match path.as_slice() {
            [] => Response::new(200, "text/html; charset=utf-8", include_str!("page.html")).with(
                "Content-Security-Policy",
                "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'",
            ),
            ["live"] => self.live(r),
            // Some clients start at an ArcGIS address without its usual folder.
            ["arcgis", rest @ ..] => esri::answer(self, r, rest),
            ["ogc", rest @ ..] => ogc::answer(self, r, rest),
            _ => Response::new(404, "text/plain", "there is nothing at this address"),
        }
    }

    /// What the page's map looks at: which layers there are and how many edits were made.
    fn live(&self, r: &Request) -> Response {
        let Ok(caller) = self.auth.caller(r) else {
            return Response::new(401, "text/plain", "sign in").with("WWW-Authenticate", "Basic realm=\"RustGIS\"");
        };
        let asked = Asked::new(self, r, caller);
        let layers: Vec<_> = asked
            .readable()
            .map(|l| {
                json!({"at": l.at, "id": l.slug, "name": l.name, "type": l.data.geometry_type.label(), "count": l.len(), "edited": l.edited_at,
                       "editable": asked.access(l.at) == Access::Edit, "drawing": l.drawing})
            })
            .collect();
        let name = &self.name;
        Response::json(&json!({"title": asked.world.title, "service": name, "generation": asked.world.generation, "layers": layers}))
            .with("Cache-Control", "no-store")
    }

    fn uploads(&self) -> std::sync::MutexGuard<'_, HashMap<String, (Instant, Upload)>> {
        let mut held = self.uploads.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        held.retain(|_, (at, _)| at.elapsed() < UPLOADS_FOR);
        held
    }

    pub fn keep_upload(&self, file: Upload) -> Result<String, String> {
        let id: [u8; 16] = crate::writer::random()?;
        let id = format!("i{}", id.iter().map(|b| format!("{b:02x}")).collect::<String>());
        let mut held = self.uploads();
        let size: usize = held.values().map(|(_, u)| u.bytes.len()).sum();
        if size + file.bytes.len() > UPLOADS_MAX {
            return Err("too much is uploaded and not yet attached: try again later".into());
        }
        held.insert(id.clone(), (Instant::now(), file));
        Ok(id)
    }

    pub fn take_upload(&self, id: &str) -> Option<Upload> {
        self.uploads().remove(id).map(|(_, u)| u)
    }
}

/// Whether a `Host` header is `localhost` or a loopback address.
fn names_this_computer(host: &str) -> bool {
    let name = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or_default(),
        None => host.rsplit_once(':').map_or(host, |(name, _)| name),
    };
    name.eq_ignore_ascii_case("localhost") || name.parse::<IpAddr>().is_ok_and(|a| a.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_names_are_this_computer() {
        for yes in ["localhost", "localhost:8080", "127.0.0.1:8080", "[::1]:8080", "[::1]", "LOCALHOST:1"] {
            assert!(names_this_computer(yes), "{yes}");
        }
        for no in ["example.org", "example.org:8080", "localhost.example.org", "127.0.0.1.example.org", "10.0.0.1", ""] {
            assert!(!names_this_computer(no), "{no}");
        }
    }
}
