//! Live simulator attach bridge over a local Unix Domain Socket (ADR-0012).
//!
//! Security boundary:
//! - Socket file and sibling `<socket>.token` file are restricted to mode `0600` on Unix.
//! - Every client must present `{"auth":"<token>"}` as its first line before any JSON-RPC
//!   request is forwarded to the live engine's `RpcIn`/`RpcOut`.
//! - Request IDs are rewritten to unique monotonic internal IDs so multiple sequential or
//!   concurrent `--attach` callers never collide, while preserving single-Pending serial
//!   semantics and Phase 1 bypass behavior inside `pureengine`.

use std::path::Path;

use pure_spec::Value;
#[cfg(unix)]
use pure_spec::{
    json,
    rpc::{RequestId, parse_request},
};
#[cfg(unix)]
use pureengine::ctx::{RpcIn, RpcInput, RpcOut};

#[cfg(unix)]
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, Ordering},
        mpsc,
    },
};

/// Server handle attached to a live `Engine` via `Hosts::{rpc_in, rpc_out}`.
pub struct ControlSocketServer {
    #[cfg(unix)]
    socket_path: PathBuf,
    #[cfg(unix)]
    token_path: PathBuf,
    #[cfg(unix)]
    token: String,
    #[cfg(unix)]
    stop: Arc<AtomicBool>,
}

#[cfg(unix)]
fn generate_token() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let pid = std::process::id() as u128;
    let a = nanos ^ (pid << 48) ^ 0x9e37_79b9_7f4a_7c15_u128;
    let b = a.wrapping_mul(0xbf58_476d_1ce4_e5b9_u128).rotate_left(31);
    format!("{a:016x}{b:016x}")
}

#[cfg(unix)]
fn set_mode_0600(path: &Path) -> std::io::Result<()> {
    let perms = std::fs::Permissions::from_mode(0o600);
    std::fs::set_permissions(path, perms)
}

#[cfg(unix)]
struct LineCallbackWriter {
    buf: String,
    on_line: Box<dyn FnMut(String) + Send>,
}

#[cfg(unix)]
impl Write for LineCallbackWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let s = String::from_utf8_lossy(data);
        self.buf.push_str(&s);
        while let Some(pos) = self.buf.find('\n') {
            let line = self.buf[..pos].to_string();
            self.buf.drain(..=pos);
            if !line.trim().is_empty() {
                (self.on_line)(line);
            }
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(unix)]
type PendingRoute = (mpsc::Sender<String>, Option<Value>);

impl ControlSocketServer {
    #[cfg(unix)]
    pub fn start(path: &Path) -> Result<(Self, RpcIn, Arc<RpcOut>), String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create socket dir {}: {e}", parent.display()))?;
        }
        if path.exists() {
            let _ = std::fs::remove_file(path);
        }
        let listener = UnixListener::bind(path)
            .map_err(|e| format!("cannot bind control socket {}: {e}", path.display()))?;
        set_mode_0600(path)
            .map_err(|e| format!("cannot chmod 0600 socket {}: {e}", path.display()))?;

        let token = generate_token();
        let token_path = PathBuf::from(format!("{}.token", path.display()));
        std::fs::write(&token_path, format!("{token}\n"))
            .map_err(|e| format!("cannot write token file {}: {e}", token_path.display()))?;
        set_mode_0600(&token_path)
            .map_err(|e| format!("cannot chmod 0600 token {}: {e}", token_path.display()))?;

        let (rpc_tx, rpc_rx) = mpsc::channel::<RpcInput>();
        let rpc_in = RpcIn::new_ordered(rpc_rx);

        let routes: Arc<Mutex<HashMap<i64, PendingRoute>>> = Arc::new(Mutex::new(HashMap::new()));
        let routes_out = Arc::clone(&routes);
        let rpc_out = Arc::new(RpcOut::new(Box::new(LineCallbackWriter {
            buf: String::new(),
            on_line: Box::new(move |line: String| {
                if let Ok(mut v) = serde_json::from_str::<Value>(&line)
                    && let Some(internal_id) = v.get("id").and_then(Value::as_i64)
                    && let Some((tx, orig_id)) = routes_out
                        .lock()
                        .ok()
                        .and_then(|mut m| m.remove(&internal_id))
                {
                    if let Some(obj) = v.as_object_mut() {
                        if let Some(orig) = orig_id {
                            obj.insert("id".to_string(), orig);
                        } else {
                            obj.remove("id");
                        }
                    }
                    if let Ok(out) = serde_json::to_string(&v) {
                        let _ = tx.send(out);
                    }
                }
            }),
        })));

        let next_id = Arc::new(AtomicI64::new(1));
        let stop = Arc::new(AtomicBool::new(false));
        let stop_accept = Arc::clone(&stop);
        let expected_token = token.clone();
        std::thread::spawn(move || {
            for incoming in listener.incoming() {
                if stop_accept.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(stream) = incoming else {
                    continue;
                };
                let rpc_tx = rpc_tx.clone();
                let routes = Arc::clone(&routes);
                let next_id = Arc::clone(&next_id);
                let expected_token = expected_token.clone();
                std::thread::spawn(move || {
                    handle_client(stream, &expected_token, rpc_tx, routes, next_id);
                });
            }
        });

        Ok((
            Self {
                socket_path: path.to_path_buf(),
                token_path,
                token,
                stop,
            },
            rpc_in,
            rpc_out,
        ))
    }

    #[cfg(not(unix))]
    pub fn start(
        _path: &Path,
    ) -> Result<
        (
            Self,
            pureengine::ctx::RpcIn,
            std::sync::Arc<pureengine::ctx::RpcOut>,
        ),
        String,
    > {
        Err("live attach --control-socket is only supported on Unix platforms in v1".to_string())
    }

    #[cfg(unix)]
    pub fn token_path(&self) -> &Path {
        &self.token_path
    }

    #[cfg(unix)]
    #[allow(dead_code)]
    pub fn token(&self) -> &str {
        &self.token
    }
}

#[cfg(unix)]
impl Drop for ControlSocketServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = UnixStream::connect(&self.socket_path);
        let _ = std::fs::remove_file(&self.socket_path);
        let _ = std::fs::remove_file(&self.token_path);
    }
}

#[cfg(unix)]
fn handle_client(
    stream: UnixStream,
    expected_token: &str,
    rpc_tx: mpsc::Sender<RpcInput>,
    routes: Arc<Mutex<HashMap<i64, PendingRoute>>>,
    next_id: Arc<AtomicI64>,
) {
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut auth_line = String::new();
    if reader.read_line(&mut auth_line).unwrap_or(0) == 0 {
        return;
    }
    let authed = serde_json::from_str::<Value>(&auth_line)
        .ok()
        .and_then(|v| v.get("auth").and_then(Value::as_str).map(str::to_string))
        .is_some_and(|t| constant_time_eq(t.as_bytes(), expected_token.as_bytes()));
    if !authed {
        let _ = writeln!(
            writer,
            "{}",
            json!({"error": {"code": -32001, "message": "unauthorized attach token"}})
        );
        let _ = writer.flush();
        return;
    }
    if writeln!(writer, "{}", json!({"ok": true})).is_err() || writer.flush().is_err() {
        return;
    }

    let (resp_tx, resp_rx) = mpsc::channel::<String>();
    let writer_thread = std::thread::spawn(move || {
        while let Ok(line) = resp_rx.recv() {
            if writeln!(writer, "{line}").is_err() || writer.flush().is_err() {
                break;
            }
        }
    });

    for line_res in reader.lines() {
        let Ok(line) = line_res else {
            break;
        };
        if line.trim().is_empty() {
            continue;
        }
        match parse_request(&line) {
            Ok(Some(mut req)) => {
                if let Some(orig) = req.id.take() {
                    let orig_val = serde_json::to_value(&orig).ok();
                    let internal = next_id.fetch_add(1, Ordering::Relaxed);
                    req.id = Some(RequestId::Number(internal));
                    if let Ok(mut map) = routes.lock() {
                        map.insert(internal, (resp_tx.clone(), orig_val));
                    }
                    if rpc_tx.send(RpcInput::Request(req)).is_err() {
                        break;
                    }
                } else {
                    let _ = rpc_tx.send(RpcInput::Request(req));
                }
            }
            Ok(None) => continue,
            Err(err_resp) => {
                let _ = resp_tx.send(err_resp.to_line().trim_end().to_string());
            }
        }
    }
    drop(resp_tx);
    let _ = writer_thread.join();
}

#[cfg(unix)]
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Client connected to a live simulator control socket.
#[allow(dead_code)]
pub struct AttachClient {
    #[cfg(unix)]
    reader: BufReader<UnixStream>,
    #[cfg(unix)]
    writer: UnixStream,
    #[cfg(unix)]
    next_id: i64,
}

#[allow(dead_code)]
impl AttachClient {
    #[cfg(unix)]
    pub fn connect(socket_path: &Path, explicit_token: Option<&str>) -> Result<Self, String> {
        let token = match explicit_token {
            Some(t) => t.trim().to_string(),
            None => std::env::var("PURE_ATTACH_TOKEN")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    let token_path = format!("{}.token", socket_path.display());
                    std::fs::read_to_string(token_path)
                        .ok()
                        .map(|s| s.trim().to_string())
                })
                .ok_or_else(|| {
                    format!(
                        "missing attach token (pass --token, set PURE_ATTACH_TOKEN, or keep {}.token readable)",
                        socket_path.display()
                    )
                })?,
        };
        let mut writer = UnixStream::connect(socket_path).map_err(|e| {
            format!(
                "cannot connect to control socket {}: {e}",
                socket_path.display()
            )
        })?;
        let reader_stream = writer
            .try_clone()
            .map_err(|e| format!("cannot clone attach socket: {e}"))?;
        let mut reader = BufReader::new(reader_stream);

        writeln!(writer, "{}", json!({"auth": token}))
            .and_then(|()| writer.flush())
            .map_err(|e| format!("failed to send attach handshake: {e}"))?;
        let mut reply = String::new();
        if reader.read_line(&mut reply).unwrap_or(0) == 0 {
            return Err("attach socket closed during handshake".to_string());
        }
        let ack: Value =
            serde_json::from_str(&reply).map_err(|e| format!("invalid handshake reply: {e}"))?;
        if ack.get("ok").and_then(Value::as_bool) != Some(true) {
            return Err(format!("attach rejected: {ack}"));
        }
        Ok(Self {
            reader,
            writer,
            next_id: 1,
        })
    }

    #[cfg(not(unix))]
    pub fn connect(_socket_path: &Path, _explicit_token: Option<&str>) -> Result<Self, String> {
        Err("live attach --attach is only supported on Unix platforms in v1".to_string())
    }

    #[cfg(unix)]
    pub fn call(&mut self, capability: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "call",
            "params": { "capability": capability, "params": params },
        });
        writeln!(self.writer, "{req}")
            .and_then(|()| self.writer.flush())
            .map_err(|e| format!("attach write failed: {e}"))?;
        let mut line = String::new();
        if self.reader.read_line(&mut line).unwrap_or(0) == 0 {
            return Err("attach socket closed before response".to_string());
        }
        serde_json::from_str(&line).map_err(|e| format!("invalid attach response JSON: {e}"))
    }

    #[cfg(not(unix))]
    pub fn call(&mut self, _capability: &str, _params: Value) -> Result<Value, String> {
        Err("live attach --attach is only supported on Unix platforms in v1".to_string())
    }
}
