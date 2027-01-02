/// A stand-in PostgreSQL server that asks for a password and refuses every one, holding its
/// first `held` connections until `release` is set; `passwords` are those it was sent, and
/// `accepted` how many connections it took.
#[cfg(not(target_arch = "wasm32"))]
pub struct HeldPostgres {
    pub port: u16,
    pub accepted: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub release: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub passwords: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl HeldPostgres {
    pub fn start(held: usize) -> Self {
        Self::starting(held, false)
    }

    /// As [`HeldPostgres::start`]; with `first_drops`, the first connection is closed without
    /// an answer (an error that isn't the login's).
    pub fn starting(held: usize, first_drops: bool) -> Self {
        use std::io::{Read, Write};
        use std::sync::atomic::Ordering;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let release = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let passwords = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let accepted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (released, sent, took) = (release.clone(), passwords.clone(), accepted.clone());
        std::thread::Builder::new()
            .spawn(move || {
                for (i, stream) in listener.incoming().take(16).enumerate() {
                    let Ok(mut stream) = stream else { continue };
                    took.fetch_add(1, Ordering::SeqCst);
                    let (released, sent) = (released.clone(), sent.clone());
                    std::thread::Builder::new()
                        .spawn(move || {
                            while i < held && !released.load(Ordering::SeqCst) {
                                std::thread::sleep(std::time::Duration::from_millis(5)); // test-wait: held until the test lets it go
                            }
                            if first_drops && i == 0 {
                                return;
                            }
                            stream.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
                            let mut length = [0; 4];
                            if stream.read_exact(&mut length).is_err() {
                                return;
                            }
                            let n = u32::from_be_bytes(length);
                            if !(4..=65536).contains(&n) {
                                return;
                            }
                            let mut startup = vec![0; (n - 4) as usize];
                            if stream.read_exact(&mut startup).is_err() || stream.write_all(b"R\0\0\0\x08\0\0\0\x03").is_err() {
                                return;
                            }
                            // A password sent, refused as wrong.
                            let mut head = [0; 5];
                            if stream.read_exact(&mut head).is_err() || head[0] != b'p' {
                                return;
                            }
                            let n = u32::from_be_bytes([head[1], head[2], head[3], head[4]]);
                            let mut password = vec![0; (n.clamp(4, 4096) - 4) as usize];
                            if stream.read_exact(&mut password).is_err() {
                                return;
                            }
                            sent.lock().unwrap().push(String::from_utf8_lossy(&password).trim_end_matches('\0').to_string());
                            let fields = b"SFATAL\0VFATAL\0C28P01\0Mpassword authentication failed\0\0";
                            let mut refusal = vec![b'E'];
                            refusal.extend_from_slice(&(fields.len() as u32 + 4).to_be_bytes());
                            refusal.extend_from_slice(fields);
                            let _ = stream.write_all(&refusal);
                        })
                        .unwrap();
                }
            })
            .unwrap();
        Self { port, accepted, release, passwords }
    }

    pub fn dsn(&self) -> String {
        format!("postgres:host=127.0.0.1 port={} dbname=held user=me sslmode=disable", self.port)
    }

    /// Waits for the server to take `n` connections: an open's password is chosen before it connects.
    pub fn wait_accepted(&self, n: usize) {
        let start = std::time::Instant::now();
        while self.accepted.load(std::sync::atomic::Ordering::SeqCst) < n {
            assert!(start.elapsed() < std::time::Duration::from_secs(30), "the server was never connected to");
            std::thread::sleep(std::time::Duration::from_millis(5)); // test-wait: the opens connect on their own thread; nothing signals it
        }
    }

    pub fn let_go(&self) {
        self.release.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}
