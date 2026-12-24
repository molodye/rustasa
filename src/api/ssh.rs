use crate::state::Result as CasaResult;
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Json, Query,
    },
    response::Response,
};
use futures::{SinkExt, StreamExt};
use nix::pty::{openpty, OpenptyResult};
use serde::{Deserialize, Serialize};
use std::os::fd::{AsRawFd, FromRawFd};
use std::process::{Command, Stdio};

/// ssh hardening/speedup options applied to every invocation.
const SSH_OPTS: [&str; 8] = [
    "-o", "ConnectTimeout=5",
    "-o", "GSSAPIAuthentication=no",
    "-o", "LogLevel=ERROR",
    "-o", "UserKnownHostsFile=/dev/null",
];

#[derive(Deserialize)]
pub struct SshLoginReq {
    pub username: Option<String>,
    pub password: Option<String>,
    pub port: Option<String>,
}

#[derive(Serialize)]
pub struct SshLoginResp {
    pub ok: bool,
}

#[derive(Deserialize)]
pub struct WsSshQuery {
    pub username: Option<String>,
    /// v0.11.2: no longer read from the URL; the password arrives as the first
    /// ws message. Field kept (Option) so old clients fail gracefully instead
    /// of erroring on deserialization.
    pub password: Option<String>,
    pub port: Option<String>,
    pub cols: Option<u32>,
    pub rows: Option<u32>,
}

pub async fn ssh_login(Json(body): Json<SshLoginReq>) -> Json<CasaResult<SshLoginResp>> {
    let user = body.username.unwrap_or_default();
    let pass = body.password.unwrap_or_default();
    let port = body.port.unwrap_or_else(|| "22".to_string());
    if user.is_empty() {
        return Json(CasaResult::ok(SshLoginResp { ok: false }));
    }
    let out = tokio::task::spawn_blocking(move || {
        Command::new("sshpass")
            .arg("-e").env("SSHPASS", &pass)
            .arg("ssh")
            .args(SSH_OPTS)
            .args(["-o", "StrictHostKeyChecking=no"])
            .args(["-p", &port])
            .arg(format!("{}@127.0.0.1", user))
            .arg("true")
            .output()
    }).await;
    let ok = match out {
        Ok(Ok(o)) => o.status.success(),
        _ => false,
    };
    Json(CasaResult::ok(SshLoginResp { ok }))
}

pub async fn ws_ssh(ws: WebSocketUpgrade, Query(q): Query<WsSshQuery>) -> Response {
    ws.on_upgrade(move |socket| ssh_ws_loop(socket, q))
}

async fn ssh_ws_loop(mut socket: WebSocket, q: WsSshQuery) {
    let user = q.username.unwrap_or_default();
    let port = q.port.unwrap_or_else(|| "22".to_string());
    let cols = q.cols.unwrap_or(120) as u16;
    let rows = q.rows.unwrap_or(32) as u16;
    // v0.11.2: the password arrives as the FIRST ws message, not in the URL —
    // query strings end up in access/proxy logs, ws frames do not.
    let pass = match tokio::time::timeout(std::time::Duration::from_secs(5), socket.recv()).await {
        Ok(Some(Ok(Message::Text(t)))) => t,
        _ => {
            let _ = socket.send(Message::Text("missing credentials".into())).await;
            return;
        }
    };
    let pass = pass.trim().to_string();

    let OpenptyResult { master, slave } = match openpty(None, None) {
        Ok(r) => r,
        Err(_) => { let _ = socket.send(Message::Text("pty allocation failed".into())).await; return; }
    };
    set_winsize(master.as_raw_fd(), rows, cols);

    let slave_file = unsafe { std::fs::File::from_raw_fd(slave.as_raw_fd()) };
    let stdin = slave_file.try_clone().unwrap_or_else(|_| std::fs::File::open("/dev/null").unwrap());
    let stdout = slave_file.try_clone().unwrap_or_else(|_| std::fs::File::open("/dev/null").unwrap());
    let stderr = slave_file.try_clone().unwrap_or_else(|_| std::fs::File::open("/dev/null").unwrap());

    let mut cmd = Command::new("sshpass");
    cmd.arg("-e").env("SSHPASS", &pass);
    cmd.arg("ssh");
    cmd.args(SSH_OPTS);
    cmd.args(["-tt", "-o", "StrictHostKeyChecking=no"]);
    cmd.args(["-p", &port]);
    cmd.arg(format!("{}@127.0.0.1", user));
    cmd.stdin(Stdio::from(stdin));
    cmd.stdout(Stdio::from(stdout));
    cmd.stderr(Stdio::from(stderr));

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => { let _ = socket.send(Message::Text("ssh spawn failed".into())).await; return; }
    };

    let master_fd = master.as_raw_fd();

    // split ws into owned sink + stream
    let (mut ws_sink, mut ws_stream) = socket.split();

    // channel: pty reader thread -> ws sink task
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(256);

    // reader thread: blocking read from pty master -> out_tx
    let mfd = master_fd;
    let reader = std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            let n = unsafe { libc::read(mfd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
            if n <= 0 { break; }
            if out_tx.blocking_send(buf[..n as usize].to_vec()).is_err() { break; }
        }
    });

    // writer task: forward pty output -> ws
    let writer_task = tokio::spawn(async move {
        while let Some(data) = out_rx.recv().await {
            if ws_sink.send(Message::Binary(data.into())).await.is_err() { break; }
        }
        let _ = ws_sink.close().await;
    });

    // main: read ws messages -> write to pty master
    while let Some(Ok(msg)) = ws_stream.next().await {
        match msg {
            Message::Text(t) => write_to_pty(mfd, t.as_bytes()),
            Message::Binary(b) => write_to_pty(mfd, b.as_ref()),
            Message::Close(_) => break,
            _ => {}
        }
    }

    let _ = child.kill();
    let _ = child.wait();
    let _ = writer_task.await;
    let _ = reader.join();
}

fn write_to_pty(fd: i32, data: &[u8]) {
    let _ = unsafe { libc::write(fd, data.as_ptr() as *const libc::c_void, data.len()) };
}

fn set_winsize(fd: i32, rows: u16, cols: u16) {
    #[repr(C)]
    struct Winsize {
        ws_row: u16,
        ws_col: u16,
        ws_xpixel: u16,
        ws_ypixel: u16,
    }
    let ws = Winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
    unsafe {
        libc::ioctl(fd, libc::TIOCSWINSZ, &ws as *const Winsize);
    }
}
