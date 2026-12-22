//! Local IPC between the `mousetrap` CLI and the resident daemon.
//!
//! Protocol: one JSON request line, one JSON response line, per connection,
//! over `$XDG_RUNTIME_DIR/mousetrap.sock`.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub const SOCKET_NAME: &str = "mousetrap.sock";

pub fn socket_path() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    dir.join(SOCKET_NAME)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "kebab-case")]
pub enum Request {
    /// Show the grid, or hide it if it is up (the toggle shortcut).
    Toggle,
    /// Show the grid (or restart it at the top level).
    Activate,
    /// Return to the safe state: no grid, no free mouse.
    Cancel,
    /// Feed a key as if it was typed while the grid is up (for scripts and
    /// tests): `a`, `shift+return`, `left`, `escape`, …
    Key { key: String, pressed: bool },
    /// Machine-readable state, as JSON in the message.
    Status,
    /// Re-read the settings file.
    Reload,
    /// Show the tray icon again (and remember it).
    ShowTray,
    Ping,
    Quit,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    pub exit_code: i32,
    pub message: String,
}

impl Response {
    pub fn ok(message: impl Into<String>) -> Self {
        Self { ok: true, exit_code: 0, message: message.into() }
    }
    pub fn err(message: impl Into<String>) -> Self {
        Self { ok: false, exit_code: 1, message: message.into() }
    }
}

/// Client side: send one request, read one response.
pub fn send(request: &Request) -> std::io::Result<Response> {
    let mut stream = UnixStream::connect(socket_path())?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    let line = serde_json::to_string(request).expect("serialize request");
    stream.write_all(line.as_bytes())?;
    stream.write_all(b"\n")?;
    let mut reader = BufReader::new(stream);
    let mut response = String::new();
    reader.read_line(&mut response)?;
    Ok(serde_json::from_str(&response).unwrap_or_else(|_| Response::err("bad daemon response")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip() {
        for r in [Request::Toggle, Request::Key { key: "shift+a".into(), pressed: true }, Request::Quit] {
            let s = serde_json::to_string(&r).unwrap();
            assert_eq!(serde_json::from_str::<Request>(&s).unwrap(), r);
        }
        assert_eq!(serde_json::to_string(&Request::ShowTray).unwrap(), r#"{"cmd":"show-tray"}"#);
    }
}
