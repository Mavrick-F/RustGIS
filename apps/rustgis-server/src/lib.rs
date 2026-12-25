//! Serves a RustGIS project over HTTP: OGC API Features, OGC API Tiles and the Esri FeatureServer
//! REST API, from one program and one project file. A prototype: see `README.md` beside it.

// A layer's description is one `json!` of many entries, which the macro takes one at a time.
#![recursion_limit = "256"]

mod auth;
mod drawing;
mod esri;
mod http;
mod ogc;
mod replica;
mod search;
mod server;
mod store;
mod tiles;
mod world;
mod writer;

use std::io::BufRead;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

pub use auth::Access;
pub use server::{Options, Running, Server};

use store::Store;
use writer::{Source, Writer};

const USAGE: &str = "\
Serves the layers of a RustGIS project (or a data file) to QGIS, ArcGIS clients and web maps.

  rustgis-server [PROJECT]                 serve a project; without one, the World Atlas sample
      --port N                             the port (8080)
      --host ADDRESS                       the address to listen on (127.0.0.1: this computer only)
      --db FILE                            where edits and accounts are kept (PROJECT.server.sqlite)
      --name NAME                          the service's name in addresses (the project's)
      --anonymous none|read|edit           what everyone may do without an account
      --allow-origin URL                   a web page elsewhere that may call the server (repeat for more)
      --trust-proxy                        take the address clients used from a proxy's headers
      --log                                write a line for each request to standard error
  rustgis-server user add NAME --role viewer|editor [PROJECT]   the password is read from standard input
  rustgis-server user remove NAME [PROJECT]
  rustgis-server user list [PROJECT]
  rustgis-server permit LAYER NAME none|read|edit [PROJECT]     NAME is an account, or anonymous
  rustgis-server export NEW.rgis [PROJECT] [--keep-ids]         the project with the edits in it

The project file is never written. TLS is a proxy's work: put one in front of a server others reach.
";

/// The words and options of a command line.
struct Line {
    words: Vec<String>,
    options: Vec<(String, String)>,
}

impl Line {
    fn read(args: &[String]) -> Result<Line, String> {
        let (mut words, mut options) = (Vec::new(), Vec::new());
        let mut args = args.iter();
        while let Some(a) = args.next() {
            match a.as_str() {
                "--trust-proxy" | "--keep-ids" | "--log" | "--help" => options.push((a.clone(), String::new())),
                "--port" | "--host" | "--db" | "--name" | "--anonymous" | "--allow-origin" | "--role" => {
                    let v = args.next().ok_or_else(|| format!("{a} needs a value"))?;
                    options.push((a.clone(), v.clone()));
                }
                _ if a.starts_with("--") => return Err(format!("there is no option {a}: see rustgis-server --help")),
                _ => words.push(a.clone()),
            }
        }
        Ok(Line { words, options })
    }

    fn option(&self, name: &str) -> Option<&str> {
        self.options.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    /// The project after a command's own words.
    fn project(&self, after: usize) -> Result<Option<PathBuf>, String> {
        match self.words.get(after..).unwrap_or_default() {
            [] => Ok(None),
            [one] => Ok(Some(PathBuf::from(one))),
            [_, extra, ..] => Err(format!("'{extra}': one project at a time")),
        }
    }

    fn db(&self, project: Option<&Path>) -> PathBuf {
        match (self.option("--db"), project) {
            (Some(db), _) => PathBuf::from(db),
            (None, Some(p)) => {
                let mut name = p.as_os_str().to_owned();
                name.push(".server.sqlite");
                PathBuf::from(name)
            }
            (None, None) => PathBuf::from("rustgis-sample.server.sqlite"),
        }
    }
}

/// Runs a command line, without the program's name.
pub fn run(args: &[String]) -> Result<(), String> {
    let line = Line::read(args)?;
    if line.option("--help").is_some() {
        print!("{USAGE}");
        return Ok(());
    }
    let word = |at: usize| line.words.get(at).map(String::as_str);
    match (word(0), word(1)) {
        (Some("user"), Some("add")) => {
            let name = word(2).ok_or("user add needs a name")?;
            if name.eq_ignore_ascii_case(auth::ANONYMOUS) || name.trim().is_empty() || name.contains(':') {
                return Err(format!("'{name}' can't be an account's name"));
            }
            let role = line.option("--role").ok_or("user add needs --role viewer or editor")?;
            Access::of_role(role)?;
            let store = Store::open(&line.db(line.project(3)?.as_deref()))?;
            eprintln!("Password for {name} (it shows as you type):");
            let mut password = String::new();
            std::io::stdin().lock().read_line(&mut password).map_err(|e| e.to_string())?;
            store.put_user(name, &auth::hash_password(password.trim_end_matches(['\r', '\n']))?, role)?;
            println!("{name} is {role}");
            Ok(())
        }
        (Some("user"), Some("remove")) => {
            let name = word(2).ok_or("user remove needs a name")?;
            let gone = Store::open(&line.db(line.project(3)?.as_deref()))?.remove_user(name)?;
            if gone { Ok(()) } else { Err(format!("there is no account '{name}'")) }
        }
        (Some("user"), Some("list")) => {
            let store = Store::open(&line.db(line.project(2)?.as_deref()))?;
            store.users()?.iter().for_each(|u| println!("{} {}", u.name, u.role));
            store.permits()?.iter().for_each(|(layer, who, access)| println!("{layer}: {who} {access}"));
            Ok(())
        }
        (Some("permit"), Some(layer)) => {
            let (Some(who), Some(access)) = (word(2), word(3)) else {
                return Err("permit needs a layer, a name, and none, read or edit".into());
            };
            Access::read(access)?;
            let store = Store::open(&line.db(line.project(4)?.as_deref()))?;
            if !who.eq_ignore_ascii_case(auth::ANONYMOUS) && !store.users()?.iter().any(|u| u.name.eq_ignore_ascii_case(who)) {
                return Err(format!("there is no account '{who}'"));
            }
            store.put_permit(layer, who, access)
        }
        (Some("export"), Some(to)) => {
            let project = line.project(2)?;
            let store = Store::open(&line.db(project.as_deref()))?;
            let (writer, _, _) = Writer::open(&project.as_deref().map_or(Source::Sample, Source::File), store)?;
            writer.export(Path::new(to), line.option("--keep-ids").is_some())
        }
        (Some("user" | "permit" | "export"), _) => Err("that command needs more: see rustgis-server --help".into()),
        _ => serve(&line),
    }
}

fn serve(line: &Line) -> Result<(), String> {
    let project = line.project(0)?;
    let host: IpAddr = line.option("--host").unwrap_or("127.0.0.1").parse().map_err(|_| "--host is an IP address, such as 0.0.0.0")?;
    let port: u16 = line.option("--port").unwrap_or("8080").parse().map_err(|_| "--port is a number up to 65535")?;
    let named = line.option("--name").map(str::to_string);
    let from_file = project.as_deref().and_then(Path::file_stem).map(|n| n.to_string_lossy().into_owned());
    let name = named.or(from_file).unwrap_or_else(|| "World".into());
    // A name in an address: letters, digits and underscores, as ArcGIS has them.
    let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    let options = Options {
        db: line.db(project.as_deref()),
        project,
        address: (host, port).into(),
        name: name.clone(),
        anonymous: line.option("--anonymous").map(Access::read).transpose()?,
        origins: line.options.iter().filter(|(k, _)| k == "--allow-origin").map(|(_, v)| v.clone()).collect(),
        trust_proxy: line.option("--trust-proxy").is_some(),
        log: line.option("--log").is_some(),
    };
    let running = Server::start(&options)?;
    let shown = if host.is_unspecified() { "THIS-COMPUTER".to_string() } else { host.to_string() };
    let base = format!("http://{shown}:{}", running.address.port());
    running.notes.iter().for_each(|n| eprintln!("note: {n}"));
    println!("Map page            {base}/");
    println!("ArcGIS REST         {base}/arcgis/rest/services/{name}/FeatureServer");
    println!("OGC API             {base}/ogc");
    println!("Edits are kept in   {}", options.db.display());
    running.wait();
    Ok(())
}
