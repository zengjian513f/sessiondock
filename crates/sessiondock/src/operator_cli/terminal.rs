use super::{Client, Result};
use serde_json::{Value, json};

async fn listing(client: &Client, uid: &str) -> Result<Value> {
    if client.is_hub()
        && let Ok((node, _)) = crate::hub::namespace::split(uid, true)
    {
        return client
            .get_global("/api/term/list", &[("nodes", &node), ("force", "1")])
            .await;
    }
    client.get("/api/term/list", &[("force", "1")]).await
}

pub(super) async fn launch(client: &Client, uid: &str) -> Result<Value> {
    let name = uid.strip_prefix("tmux:").ok_or("需要终端启动回执")?;
    let list = listing(client, uid).await?;
    let find = |rows: &Value| rows.as_array()?.iter().find(|r| r["name"] == name).cloned();
    let bound = find(&list["sessions"]);
    let mut status = find(&list["pending"])
        .or_else(|| bound.clone())
        .ok_or("终端启动回执不在当前会话清单中")?;
    status["uid"] = json!(uid);
    if let Some(row) = bound {
        status["native_uid"] = row["uid"].clone();
        if row["frozen"].is_boolean() {
            status["frozen"] = row["frozen"].clone();
        }
    }
    Ok(status)
}

/// A declared SID selects its native catalog record only after that record exists.
pub(super) async fn observe_first_input(client: &Client, uid: &str) -> Result<()> {
    let native = if uid.starts_with("tmux:") {
        let launch = launch(client, uid).await?;
        if let Some(native) = launch["native_uid"].as_str() {
            native.to_owned()
        } else if let (Some(source), Some(sid)) =
            (launch["source"].as_str(), launch["declared_sid"].as_str())
        {
            let qualified = format!("{source}:{sid}");
            let row = client
                .lookup_scoped(&qualified, launch["node_id"].as_str().unwrap_or(""), true)
                .await?;
            let Some(native) = row["session"]["uid"].as_str() else {
                return Ok(());
            };
            native.to_owned()
        } else if launch["running"] == false {
            return Err("终端已退出，原生历史尚未确认这条输入".into());
        } else {
            return Ok(());
        }
    } else {
        uid.to_owned()
    };
    // Reading the native history reconciles user echoes with the ordered PTY
    // submissions; only that reconciliation marks this particular request observed.
    let path = format!("/api/messages/{}", super::route_segment(&native)?);
    client.get_global(&path, &[]).await?;
    Ok(())
}

pub(super) async fn link(client: &Client, uid: &str) -> Result<Value> {
    if uid.starts_with("tmux:") {
        let launch = launch(client, uid).await?;
        if let Some(native) = launch["native_uid"].as_str() {
            return native_link(client, native).await;
        }
        let mut url = client.base.clone();
        let scoped = crate::hub::namespace::split(uid, true).ok();
        let mut query = url.query_pairs_mut();
        query.append_pair("sid", scoped.as_ref().map_or(uid, |(_, local)| local));
        if let Some((owner, _)) = &scoped {
            query.append_pair("node", owner);
        }
        drop(query);
        return Ok(json!({"uid":uid,"url":url.as_str(),"action":"打开启动回执的终端视图。"}));
    }
    native_link(client, uid).await
}

async fn native_link(client: &Client, uid: &str) -> Result<Value> {
    let data = client
        .get_global("/api/session/info", &[("uid", uid)])
        .await?;
    let row = &data["session"];
    let source = row["source"]
        .as_str()
        .ok_or("session is missing its source")?;
    let sid = row["sid"]
        .as_str()
        .ok_or("session is missing its native SID")?;
    let mut url = client.base.clone();
    let mut params = url.query_pairs_mut();
    params.append_pair("sid", &format!("{source}:{sid}"));
    if let Some(node) = row["node_id"].as_str().filter(|node| !node.is_empty()) {
        params.append_pair("node", node);
    }
    if row["record_required"] == true
        && let Some(record) = row["path"].as_str()
    {
        params.append_pair("record", record);
    }
    drop(params);
    Ok(json!({"uid":uid,"url":url.as_str(),"action":"在浏览器打开链接，选择会话的终端视图。"}))
}

/// Open the same guarded byte console as the Web UI. A claim is bound to the
/// exact host instance even when the TUI currently displays another thread.
pub(super) async fn open(args: &super::Args, client: &Client, uid: &str) -> Result<Value> {
    use futures_util::{SinkExt, StreamExt};
    use std::io::{IsTerminal, Read, Write};
    use tokio_tungstenite::{
        WebSocketStream,
        tungstenite::{
            Message,
            handshake::{client::generate_key, derive_accept_key},
            protocol::Role,
        },
    };
    if args.flag("link") || args.flag("json") {
        return link(client, uid).await;
    }
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err("交互式终端需要 TTY；用 terminal --link 获取浏览器地址".into());
    }
    let listing = listing(client, uid).await?;
    let host = uid.strip_prefix("tmux:");
    let mut matches = listing["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| {
            row["uid"] == uid
                || row["current_uid"] == uid
                || host.is_some_and(|name| row["name"] == name)
        });
    let bound = matches.next();
    if matches.next().is_some() {
        return Err("此会话有多个终端，请使用浏览器选择实例".into());
    }
    let row = bound
        .or_else(|| {
            listing["pending"]
                .as_array()?
                .iter()
                .find(|row| host.is_some_and(|name| row["name"] == name) && row["running"] == true)
        })
        .ok_or("此会话没有运行中的交互式终端")?;
    let name = row["name"].as_str().ok_or("缺少终端名称")?;
    let instance = row["instance_id"].as_str().ok_or("缺少绑定实例 ID")?;
    let page = format!("operator-{}", generate_key());
    let mut guard = vec![("instance_id", instance), ("name", name), ("page", &page)];
    if bound.is_some() {
        guard.push(("uid", row["uid"].as_str().ok_or("缺少终端 UID")?));
    } else {
        for key in ["record_id", "launch_id"] {
            guard.push((key, row[key].as_str().ok_or("缺少待绑定终端的启动身份")?));
        }
    }
    let mut body: Value = serde_json::to_value(
        guard
            .iter()
            .copied()
            .collect::<std::collections::BTreeMap<_, _>>(),
    )?;
    body["force"] = json!(args.flag("force"));
    let claim = client.post("/api/term/claim", body).await?;
    let token = claim["token"].as_str().ok_or("未取得终端租约")?;
    let (cols, rows) = console::size();
    let key = generate_key();
    let response = client
        .http()
        .get(client.url("/api/term/attach")?)
        .version(reqwest::Version::HTTP_11)
        .query(&guard)
        .query(&[("token", token)])
        .query(&[("cols", cols), ("rows", rows)])
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", &key)
        .send()
        .await
        .map_err(reqwest::Error::without_url)?;
    if response.status() != reqwest::StatusCode::SWITCHING_PROTOCOLS
        || response
            .headers()
            .get("Sec-WebSocket-Accept")
            .and_then(|v| v.to_str().ok())
            != Some(derive_accept_key(key.as_bytes()).as_str())
    {
        return Err(format!("终端 WebSocket 握手失败（HTTP {}）", response.status()).into());
    }
    let transport = response
        .upgrade()
        .await
        .map_err(reqwest::Error::without_url)?;
    let mut socket = WebSocketStream::from_raw_socket(transport, Role::Client, None).await;
    eprintln!("已连接终端。按 Ctrl+] 断开。");
    let _raw = console::Raw::enter()?;
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut bytes = [0; 4096];
        while let Ok(n) = stdin.read(&mut bytes) {
            if n == 0 {
                break;
            }
            let end = bytes[..n].iter().position(|b| *b == 0x1d).unwrap_or(n);
            if end > 0 && tx.blocking_send(bytes[..end].to_vec()).is_err() {
                break;
            }
            if end < n {
                break;
            }
        }
    });
    let mut dimensions = (cols, rows);
    let mut clock = tokio::time::interval(std::time::Duration::from_millis(350));
    loop {
        tokio::select! {
            input = rx.recv() => match input {
                Some(bytes) => socket.send(Message::Binary(bytes.into())).await?,
                None => {let _ = socket.close(None).await; break;}
            },
            frame = socket.next() => match frame.transpose()? {
                Some(Message::Binary(bytes)) => {let mut out = std::io::stdout().lock();out.write_all(&bytes)?;out.flush()?;}
                Some(Message::Ping(_)) => socket.flush().await?,
                Some(Message::Close(_)) | None => break,
                Some(_) => {}
            },
            _ = clock.tick() => {
                let size = console::size();
                if dimensions != size {
                    dimensions = size;
                    socket.send(Message::Text(json!({"t":"resize","cols":size.0,"rows":size.1}).to_string().into())).await?;
                }
            }
        }
    }
    Ok(json!({"uid":uid,"detached":true}))
}

#[cfg(unix)]
mod console {
    use std::io;
    pub struct Raw(libc::termios);
    impl Raw {
        pub fn enter() -> io::Result<Self> {
            let mut data = std::mem::MaybeUninit::uninit();
            // stdin is a checked interactive terminal. Retain its original mode
            // so ordinary exit, disconnect and I/O errors all restore it.
            unsafe {
                if libc::tcgetattr(0, data.as_mut_ptr()) != 0 {
                    return Err(io::Error::last_os_error());
                }
                let original = data.assume_init();
                let mut raw = original;
                libc::cfmakeraw(&mut raw);
                if libc::tcsetattr(0, libc::TCSANOW, &raw) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(Self(original))
            }
        }
    }
    impl Drop for Raw {
        fn drop(&mut self) {
            unsafe {
                libc::tcsetattr(0, libc::TCSANOW, &self.0);
            }
        }
    }
    pub fn size() -> (u16, u16) {
        let mut ws = std::mem::MaybeUninit::<libc::winsize>::uninit();
        unsafe {
            if libc::ioctl(1, libc::TIOCGWINSZ, ws.as_mut_ptr()) == 0 {
                let ws = ws.assume_init();
                if ws.ws_col > 0 && ws.ws_row > 0 {
                    return (ws.ws_col, ws.ws_row);
                }
            }
        }
        (80, 24)
    }
}

#[cfg(windows)]
mod console {
    use std::io;
    use windows_sys::Win32::{Foundation::HANDLE, System::Console::*};
    struct Mode(HANDLE, u32);
    impl Mode {
        fn set(id: u32, update: impl FnOnce(u32) -> u32) -> io::Result<Self> {
            unsafe {
                let h = GetStdHandle(id);
                let mut saved = 0;
                if GetConsoleMode(h, &mut saved) == 0 || SetConsoleMode(h, update(saved)) == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(Self(h, saved))
            }
        }
    }
    impl Drop for Mode {
        fn drop(&mut self) {
            unsafe {
                SetConsoleMode(self.0, self.1);
            }
        }
    }
    pub struct Raw {
        _input: Mode,
        _output: Mode,
    }
    impl Raw {
        pub fn enter() -> io::Result<Self> {
            Ok(Self {
                _input: Mode::set(STD_INPUT_HANDLE, |m| {
                    (m & !(ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT))
                        | ENABLE_VIRTUAL_TERMINAL_INPUT
                })?,
                _output: Mode::set(STD_OUTPUT_HANDLE, |m| {
                    m | ENABLE_VIRTUAL_TERMINAL_PROCESSING
                })?,
            })
        }
    }
    pub fn size() -> (u16, u16) {
        let mut info = std::mem::MaybeUninit::<CONSOLE_SCREEN_BUFFER_INFO>::uninit();
        unsafe {
            if GetConsoleScreenBufferInfo(GetStdHandle(STD_OUTPUT_HANDLE), info.as_mut_ptr()) != 0 {
                let r = info.assume_init().srWindow;
                return (
                    (i32::from(r.Right) - i32::from(r.Left) + 1) as u16,
                    (i32::from(r.Bottom) - i32::from(r.Top) + 1) as u16,
                );
            }
        }
        (80, 24)
    }
}
