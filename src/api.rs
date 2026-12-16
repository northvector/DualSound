//! Local control API for the Xbox Game Bar widget (`gamebar/`).
//!
//! A tiny HTTP server on 127.0.0.1 only:
//!
//! - `GET  /api/status` - controller, streaming and settings as JSON
//! - `POST /api/set?streaming=on|off&route=auto|speaker|headset&volume=0-127` - change
//!   settings (any subset), answers with the new status
//!
//! Requests must carry the header `X-DualSound: 1` and a localhost `Host`, so web pages in
//! a browser cannot drive it (a custom header needs a CORS preflight, which is never
//! answered; the Host check stops DNS rebinding).
//!
//! Also registers the `dualsound:` URL protocol for the current user, so the widget can
//! start the app when it is not running.

use crate::settings::OutputRoute;
use crate::shared::Shared;
use serde_json::json;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::time::Duration;

pub const PORT: u16 = 47_921;
const MAX_REQUEST: usize = 8 * 1024;

pub fn spawn(shared: Arc<Shared>) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("api".into())
        .spawn(move || {
            if let Err(err) = run(&shared) {
                shared.log(format!("Game Bar widget API unavailable: {err}"));
            }
        })
        .expect("failed to spawn api thread")
}

fn run(shared: &Shared) -> anyhow::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", PORT))?;
    listener.set_nonblocking(true)?;
    while !shared.quitting() {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = handle(shared, stream);
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
    Ok(())
}

struct Request {
    method: String,
    path: String,
    query: Vec<(String, String)>,
    host_ok: bool,
    marked: bool,
}

fn read_request(stream: &mut TcpStream) -> anyhow::Result<Request> {
    let mut data = Vec::new();
    let mut buf = [0u8; 1024];
    while !data.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut buf)?;
        if n == 0 || data.len() + n > MAX_REQUEST {
            anyhow::bail!("bad request");
        }
        data.extend_from_slice(&buf[..n]);
    }
    let text = String::from_utf8_lossy(&data);
    let mut lines = text.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let method = first.next().unwrap_or("").to_string();
    let target = first.next().unwrap_or("");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let query = query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (k.to_ascii_lowercase(), v.to_ascii_lowercase()))
        .collect();

    let mut host_ok = false;
    let mut marked = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "host" => {
                host_ok = [format!("127.0.0.1:{PORT}"), format!("localhost:{PORT}")]
                    .iter()
                    .any(|h| h.eq_ignore_ascii_case(value))
            }
            "x-dualsound" => marked = value == "1",
            _ => {}
        }
    }
    Ok(Request {
        method,
        path: path.to_string(),
        query,
        host_ok,
        marked,
    })
}

fn handle(shared: &Shared, mut stream: TcpStream) -> anyhow::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let request = read_request(&mut stream)?;

    let (code, body) = if !request.host_ok || !request.marked {
        ("403 Forbidden", json!({ "error": "forbidden" }))
    } else {
        match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/api/status") => ("200 OK", status(shared)),
            ("POST", "/api/set") => match apply(shared, &request.query) {
                Ok(()) => ("200 OK", status(shared)),
                Err(err) => ("400 Bad Request", json!({ "error": err })),
            },
            _ => ("404 Not Found", json!({ "error": "not found" })),
        }
    };
    let body = body.to_string();
    write!(
        stream,
        "HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()?;
    Ok(())
}

fn status(shared: &Shared) -> serde_json::Value {
    let status = shared.status.lock().clone();
    let primary = status
        .controllers
        .iter()
        .max_by_key(|(_, c)| (c.source.is_some(), c.bluetooth));
    let streaming = primary.map(|(_, c)| c).filter(|c| c.source.is_some());
    let settings = shared.settings();
    json!({
        "app": "DualSound",
        "version": crate::update::VERSION,
        "author": "Northvector",
        "controller": primary.map(|(_,c)| json!({"name":c.model.name(),"bluetooth":c.bluetooth,"headset":c.headphones_plugged})),
        "streaming": streaming.is_some(),
        "output": streaming.map(|c| if c.active_headset {"headset"} else {"speaker"}),
        "source": streaming.and_then(|c|c.source.as_ref()),
        "controllers": status.controllers.iter().map(|(id,c)| json!({
            "id":id,"name":c.model.name(),"bluetooth":c.bluetooth,"headset":c.headphones_plugged,
            "streaming":c.source.is_some(),"output":c.source.as_ref().map(|_|if c.active_headset {"headset"} else {"speaker"})
        })).collect::<Vec<_>>(),
        "error": status.last_error,
        "settings": {
            "streaming": settings.streaming_enabled,
            "route": route_name(settings.route),
            "volume": settings.volume,
        },
    })
}

fn route_name(route: OutputRoute) -> &'static str {
    match route {
        OutputRoute::Auto => "auto",
        OutputRoute::Speaker => "speaker",
        OutputRoute::Headset => "headset",
    }
}

fn apply(shared: &Shared, query: &[(String, String)]) -> Result<(), String> {
    let mut streaming = None;
    let mut route = None;
    let mut volume = None;
    for (key, value) in query {
        match key.as_str() {
            "streaming" => {
                streaming = Some(match value.as_str() {
                    "on" | "1" | "true" => true,
                    "off" | "0" | "false" => false,
                    _ => return Err(format!("bad streaming value: {value}")),
                })
            }
            "route" => {
                route = Some(match value.as_str() {
                    "auto" => OutputRoute::Auto,
                    "speaker" => OutputRoute::Speaker,
                    "headset" => OutputRoute::Headset,
                    _ => return Err(format!("bad route: {value}")),
                })
            }
            "volume" => {
                let v: u8 = value.parse().map_err(|_| format!("bad volume: {value}"))?;
                volume = Some(v.min(127));
            }
            _ => return Err(format!("unknown setting: {key}")),
        }
    }
    if streaming.is_none() && route.is_none() && volume.is_none() {
        return Err("nothing to change".into());
    }
    shared.update_settings(|s| {
        if let Some(v) = streaming {
            s.streaming_enabled = v;
        }
        if let Some(v) = route {
            s.route = v;
        }
        if let Some(v) = volume {
            s.volume = v;
        }
    });
    Ok(())
}

/// Registers `dualsound:` for the current user: opening it starts this exe in the tray.
pub fn register_protocol() -> anyhow::Result<()> {
    use windows::core::HSTRING;
    use windows::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};

    let exe = std::env::current_exe()?;
    let set = |key: &str, name: Option<&str>, value: &str| -> anyhow::Result<()> {
        let data: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
        let name = name.map(HSTRING::from);
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(key),
                name.as_ref().map_or(windows::core::PCWSTR::null(), |n| {
                    windows::core::PCWSTR(n.as_ptr())
                }),
                REG_SZ.0,
                Some(data.as_ptr().cast()),
                (data.len() * 2) as u32,
            )
            .ok()?;
        }
        Ok(())
    };
    let base = "Software\\Classes\\dualsound";
    set(base, None, "URL:DualSound")?;
    set(base, Some("URL Protocol"), "")?;
    set(
        &format!("{base}\\shell\\open\\command"),
        None,
        &format!("\"{}\" --minimized", exe.display()),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;
    use std::io::{Read, Write};

    fn call(request: &str) -> String {
        let shared = Arc::new(Shared::new(Settings::default()));
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(addr).unwrap();
        client.write_all(request.as_bytes()).unwrap();
        let (server, _) = listener.accept().unwrap();
        handle(&shared, server).unwrap();
        let mut out = String::new();
        client.read_to_string(&mut out).unwrap();
        out
    }

    #[test]
    fn status_lists_all_controllers_and_keeps_widget_output() {
        use crate::protocol::Model;
        let shared = Shared::new(Settings::default());
        {
            let mut state = shared.status.lock();
            state.connect(1, Model::DualShock4, true);
            state.connect(2, Model::DualSense, true);
            state.connect(3, Model::DualSense, false);
            let active = state.controllers.get_mut(&1).unwrap();
            active.source = Some("Speakers".into());
            active.active_headset = true;
        }
        let response = status(&shared);
        assert_eq!(response["controllers"].as_array().unwrap().len(), 3);
        assert_eq!(response["controller"]["name"], "DualShock 4");
        assert_eq!(response["output"], "headset");
        assert_eq!(response["controllers"][1]["streaming"], false);
    }

    #[test]
    fn status_needs_marker_and_local_host() {
        let ok = call(&format!(
            "GET /api/status HTTP/1.1\r\nHost: 127.0.0.1:{PORT}\r\nX-DualSound: 1\r\n\r\n"
        ));
        assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
        assert!(ok.contains("\"author\":\"Northvector\""));
        let no_marker = call(&format!(
            "GET /api/status HTTP/1.1\r\nHost: 127.0.0.1:{PORT}\r\n\r\n"
        ));
        assert!(no_marker.starts_with("HTTP/1.1 403"));
        let rebinding =
            call("GET /api/status HTTP/1.1\r\nHost: evil.example:47921\r\nX-DualSound: 1\r\n\r\n");
        assert!(rebinding.starts_with("HTTP/1.1 403"));
    }

    #[test]
    fn rejects_bad_values() {
        let bad = call(&format!(
            "POST /api/set?route=moon HTTP/1.1\r\nHost: localhost:{PORT}\r\nX-DualSound: 1\r\n\r\n"
        ));
        assert!(bad.starts_with("HTTP/1.1 400"), "{bad}");
    }
}
