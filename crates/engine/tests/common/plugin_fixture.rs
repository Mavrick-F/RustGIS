use super::Session;
use serde_json::{Value, json};
/// Loads the test plugin as `id` with `perms`.
pub fn plugin(id: &str, perms: &[&str]) {
    let pkg = rustgis_plugins::Package::from_zip(&rustgis_plugins::testing::package(id, perms)).unwrap();
    rustgis_plugins::load(pkg, "test").unwrap();
}

/// Runs the test plugin's forwarding command: it sends `op` with `params` to the host.
pub fn forward(s: &mut Session, id: &str, op: &str, params: Value) -> Result<Value, String> {
    s.run(&format!("plugin:{id}/f"), &json!({"op": op, "params": params}))
}

/// Where the tests' plugins folder keeps what plugins remember: not the user's.
pub fn plugin_settings_dir() -> std::path::PathBuf {
    rustgis_plugins::store::dir().unwrap().join("settings")
}
