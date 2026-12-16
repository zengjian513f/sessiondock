use std::{
    env,
    io::IoSlice,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use axum::http::HeaderValue;
use base64::Engine;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::TcpStream,
};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

pub(super) fn read_nonempty_env(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

pub(super) fn clean_opt(value: Option<String>) -> Option<String> {
    value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("off"))
}

fn parse_host(url: &str) -> &str {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .or_else(|| url.strip_prefix("ws://"))
        .or_else(|| url.strip_prefix("wss://"))
        .unwrap_or("");
    let authority = rest.split('/').next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    if let Some(bracketed) = host_port.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    }
}

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

pub(super) fn is_loopback_url(url: &str) -> bool {
    is_loopback_host(parse_host(url))
}

pub(super) fn append_url_key(base: &str, key: &str) -> String {
    let sep = if base.contains('?') { '&' } else { '?' };
    format!("{base}{sep}key={key}")
}

pub(super) fn unix_epoch_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(crate) enum MaybeTlsStream {
    Plain(TcpStream),
    Tls(Box<tokio_native_tls::TlsStream<TcpStream>>),
}

impl AsyncRead for MaybeTlsStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for MaybeTlsStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write_vectored(cx, bufs),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_write_vectored(cx, bufs),
        }
    }

    fn is_write_vectored(&self) -> bool {
        match self {
            Self::Plain(s) => AsyncWrite::is_write_vectored(s),
            Self::Tls(s) => AsyncWrite::is_write_vectored(&**s),
        }
    }
}

pub(crate) fn parse_ws_endpoint(url: &str) -> Result<(bool, String, u16), String> {
    let (tls, rest) = if let Some(r) = url.strip_prefix("wss://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("ws://") {
        (false, r)
    } else {
        return Err(format!("无效的 WebSocket URL：{url}"));
    };
    let authority = rest.split('/').next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let default_port = if tls { 443 } else { 80 };
    let (host, port) = if let Some(bracketed) = host_port.strip_prefix('[') {
        let (h, rem) = bracketed
            .split_once(']')
            .ok_or_else(|| "无效的 IPv6 地址".to_string())?;
        let port = rem
            .strip_prefix(':')
            .filter(|p| !p.is_empty())
            .map(|p| p.parse::<u16>().map_err(|_| "无效端口".to_string()))
            .transpose()?
            .unwrap_or(default_port);
        (h.to_string(), port)
    } else if let Some((h, p)) = host_port.rsplit_once(':') {
        let port = p.parse::<u16>().map_err(|_| "无效端口".to_string())?;
        (h.to_string(), port)
    } else {
        (host_port.to_string(), default_port)
    };
    if host.is_empty() {
        return Err("无效的主机名".to_string());
    }
    Ok((tls, host, port))
}

struct ParsedHttpProxy {
    host: String,
    port: u16,
    basic_auth: Option<String>,
}

fn parse_http_proxy(raw: &str) -> Option<ParsedHttpProxy> {
    let rest = raw
        .trim()
        .strip_prefix("http://")
        .or_else(|| raw.trim().strip_prefix("HTTP://"))?;
    let authority = rest.split('/').next()?.trim();
    if authority.is_empty() {
        return None;
    }
    let (auth_part, host_port) = match authority.rsplit_once('@') {
        Some((u, hp)) => (
            Some(base64::engine::general_purpose::STANDARD.encode(u.as_bytes())),
            hp,
        ),
        None => (None, authority),
    };
    let (host, port) = if let Some(bracketed) = host_port.strip_prefix('[') {
        let (h, rem) = bracketed.split_once(']')?;
        let p = rem
            .strip_prefix(':')
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(8080);
        (h.to_string(), p)
    } else if let Some((h, p)) = host_port.rsplit_once(':') {
        (h.to_string(), p.parse::<u16>().ok()?)
    } else {
        (host_port.to_string(), 8080)
    };
    if host.is_empty() {
        return None;
    }
    Some(ParsedHttpProxy {
        host,
        port,
        basic_auth: auth_part,
    })
}

fn resolve_ws_proxy(host: &str, explicit: Option<&str>) -> Option<ParsedHttpProxy> {
    if is_loopback_host(host) {
        return None;
    }
    if let Some(no_proxy) = read_nonempty_env("NO_PROXY").or_else(|| read_nonempty_env("no_proxy"))
    {
        for pat in no_proxy.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if pat == "*"
                || host.eq_ignore_ascii_case(pat)
                || host.to_ascii_lowercase().ends_with(&format!(
                    ".{}",
                    pat.trim_start_matches('.').to_ascii_lowercase()
                ))
            {
                return None;
            }
        }
    }
    let candidate = explicit
        .map(str::to_string)
        .or_else(|| read_nonempty_env("HTTPS_PROXY"))
        .or_else(|| read_nonempty_env("https_proxy"))
        .or_else(|| read_nonempty_env("HTTP_PROXY"))
        .or_else(|| read_nonempty_env("http_proxy"))?;
    parse_http_proxy(&candidate)
}

pub(super) async fn connect_upstream_ws(
    url: &str,
    extra_headers: &[(&str, &str)],
    explicit_proxy: Option<&str>,
) -> Result<tokio_tungstenite::WebSocketStream<MaybeTlsStream>, String> {
    let (tls, host, port) = parse_ws_endpoint(url)?;
    let tcp = if let Some(proxy) = resolve_ws_proxy(&host, explicit_proxy) {
        let mut stream = tokio::time::timeout(
            Duration::from_secs(10),
            TcpStream::connect((proxy.host.as_str(), proxy.port)),
        )
        .await
        .map_err(|_| "连接代理服务器超时".to_string())?
        .map_err(|e| format!("无法连接代理服务器：{e}"))?;
        let _ = stream.set_nodelay(true);
        let target_hp = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        let mut connect_req = format!(
            "CONNECT {target_hp} HTTP/1.1\r\nHost: {target_hp}\r\nProxy-Connection: Keep-Alive\r\n"
        );
        if let Some(auth) = &proxy.basic_auth {
            connect_req.push_str(&format!("Proxy-Authorization: Basic {auth}\r\n"));
        }
        connect_req.push_str("\r\n");
        stream
            .write_all(connect_req.as_bytes())
            .await
            .map_err(|e| format!("代理握手发送失败：{e}"))?;
        let mut resp = Vec::with_capacity(512);
        let mut buf = [0u8; 512];
        while !resp.windows(4).any(|w| w == b"\r\n\r\n") {
            if resp.len() >= 8192 {
                return Err("代理响应头过长".to_string());
            }
            let want = buf.len().min(8192 - resp.len());
            let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut buf[..want]))
                .await
                .map_err(|_| "代理握手超时".to_string())?
                .map_err(|e| format!("代理响应读取失败：{e}"))?;
            if n == 0 {
                return Err("代理连接意外关闭".to_string());
            }
            resp.extend_from_slice(&buf[..n]);
        }
        let status_line = std::str::from_utf8(&resp)
            .unwrap_or("")
            .lines()
            .next()
            .unwrap_or("");
        if !status_line.contains(" 200 ") && !status_line.ends_with(" 200") {
            return Err(format!("代理隧道建立失败：{status_line}"));
        }
        if !resp.ends_with(b"\r\n\r\n") {
            return Err("代理响应包含意外数据".to_string());
        }
        stream
    } else {
        let stream = tokio::time::timeout(
            Duration::from_secs(10),
            TcpStream::connect((host.as_str(), port)),
        )
        .await
        .map_err(|_| "连接实时语音服务超时".to_string())?
        .map_err(|e| format!("无法连接实时语音服务：{e}"))?;
        let _ = stream.set_nodelay(true);
        stream
    };

    let io_stream = if tls {
        let native = native_tls::TlsConnector::new().map_err(|e| format!("TLS 初始化失败：{e}"))?;
        let connector = tokio_native_tls::TlsConnector::from(native);
        let tls_stream =
            tokio::time::timeout(Duration::from_secs(10), connector.connect(&host, tcp))
                .await
                .map_err(|_| "实时语音 TLS 握手超时".to_string())?
                .map_err(|e| format!("实时语音 TLS 握手失败：{e}"))?;
        MaybeTlsStream::Tls(Box::new(tls_stream))
    } else {
        MaybeTlsStream::Plain(tcp)
    };

    let mut request = url
        .into_client_request()
        .map_err(|e| format!("构造 WebSocket 请求失败：{e}"))?;
    for &(name, value) in extra_headers {
        let hname = axum::http::HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| format!("无效请求头：{name}"))?;
        let hval = HeaderValue::from_str(value).map_err(|_| format!("无效请求头值：{name}"))?;
        request.headers_mut().insert(hname, hval);
    }

    let (ws_stream, _) = tokio::time::timeout(
        Duration::from_secs(10),
        tokio_tungstenite::client_async(request, io_stream),
    )
    .await
    .map_err(|_| "实时语音 WebSocket 握手超时".to_string())?
    .map_err(|e| format!("实时语音 WebSocket 握手失败：{e}"))?;
    Ok(ws_stream)
}
