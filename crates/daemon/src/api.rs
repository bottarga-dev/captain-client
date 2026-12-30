//! Talks to Captain: ordinary requests, and one open connection that says when to ask for work.

use crate::store::Connection;
use serde_json::{Value, json};
use std::net::TcpStream;
use std::time::Duration;
use tungstenite::client::IntoClientRequest;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

#[derive(Debug, Clone, PartialEq)]
pub enum Fault {
    /// No answer, or a passing problem on the server. Try again later.
    Unreachable(String),
    /// This machine was removed from the team.
    Removed,
    /// Captain said no, with its reason.
    Refused { code: String, message: String },
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Fault::Unreachable(why) => write!(f, "Captain cannot be reached: {why}"),
            Fault::Removed => write!(f, "This computer is no longer connected to the team. Connect it again on the website"),
            Fault::Refused { message, .. } => write!(f, "{message}"),
        }
    }
}

/// Accepts an https address, or plain http on this computer for development, and drops any path.
pub fn check_address(text: &str) -> crate::Result<String> {
    let text = text.trim().trim_end_matches('/');
    let local = ["http://localhost", "http://127.0.0.1"].iter().any(|l| text == *l || text.starts_with(&format!("{l}:")));
    let (scheme, rest) = text.split_once("://").unwrap_or_default();
    let host = rest.split('/').next().unwrap_or_default();
    if host.is_empty() || host.contains('@') || !(scheme == "https" || local) {
        return Err("Give the address of your Captain website, such as https://captain.example.com".into());
    }
    Ok(format!("{scheme}://{host}"))
}

#[derive(Clone)]
pub struct Client {
    http: ureq::Agent,
    connection: Connection,
}

impl Client {
    pub fn new(connection: Connection) -> Self {
        let http = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(25))).timeout_connect(Some(Duration::from_secs(6))).http_status_as_error(false).max_redirects(0).build().into();
        Self { http, connection }
    }

    /// Send the same key when trying again, so that nothing happens twice.
    pub fn call(&self, op: &str, input: Value, request_key: Option<&str>) -> Result<Value, Fault> {
        let url = format!("{}/api/machine/call/{op}", self.connection.url);
        let lost = |e: ureq::Error| Fault::Unreachable(e.to_string());
        let body = json!({ "input": input, "request_key": request_key }).to_string();
        let send = || self.http.post(&url).header("authorization", format!("Bearer {}", self.connection.token)).header("content-type", "application/json").send(body.as_str());
        // A first connection can fail where a second works, such as over a network whose IPv6 goes nowhere.
        // Nothing has reached Captain when connecting fails, so trying again repeats nothing.
        let unconnected = |e: &ureq::Error| match e {
            ureq::Error::ConnectionFailed | ureq::Error::HostNotFound | ureq::Error::Timeout(ureq::Timeout::Connect | ureq::Timeout::Resolve) => true,
            ureq::Error::Io(io) => matches!(io.kind(), std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NetworkUnreachable | std::io::ErrorKind::HostUnreachable),
            _ => false,
        };
        let mut tried = send();
        for wait in [300, 1500] {
            if !tried.as_ref().is_err_and(unconnected) {
                break;
            }
            std::thread::sleep(Duration::from_millis(wait));
            tried = send();
        }
        let mut response = tried.map_err(lost)?;
        let status = response.status().as_u16();
        let text = response.body_mut().with_config().limit(20_000_000).read_to_string().map_err(lost)?;
        let answer: Value = serde_json::from_str(&text).unwrap_or_default();
        let part = |k: &str| answer["error"][k].as_str().unwrap_or_default().to_string();
        match status {
            200 => Ok(answer),
            401 => Err(Fault::Removed),
            404 if part("message") == "Team not found" => Err(Fault::Removed),
            400..=499 if status != 429 && !part("code").is_empty() => Err(Fault::Refused { code: part("code"), message: part("message") }),
            _ => Err(Fault::Unreachable(format!("the server answered {status}"))),
        }
    }

    /// Stays connected and calls `wake` whenever there may be something to do. Returns when the connection ends.
    pub fn listen(&self, mut wake: impl FnMut() -> bool) -> Result<(), String> {
        let address = format!("{}/api/machine/live", self.connection.url.replacen("http", "ws", 1));
        let mut request = address.into_client_request().map_err(|e| e.to_string())?;
        let bearer = format!("Bearer {}", self.connection.token).parse().map_err(|_| "The token is damaged".to_string())?;
        request.headers_mut().insert("authorization", bearer);
        let (mut socket, _) = tungstenite::connect(request).map_err(|e| e.to_string())?;
        patience(&mut socket, Duration::from_secs(40));
        let mut waiting = false;
        loop {
            match socket.read() {
                Ok(Message::Text(text)) => {
                    waiting = false;
                    if text.as_str() == "wake" && !wake() {
                        return Ok(());
                    }
                }
                Ok(Message::Close(_)) => return Ok(()),
                Ok(_) => waiting = false,
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                    // Quiet for a while. One question without an answer means the line is dead, as after sleep.
                    if waiting {
                        return Err("the connection went quiet".into());
                    }
                    waiting = true;
                    socket.send(Message::text("ping")).map_err(|e| e.to_string())?;
                }
                Err(e) => return Err(e.to_string()),
            }
        }
    }
}

fn patience(socket: &mut WebSocket<MaybeTlsStream<TcpStream>>, wait: Duration) {
    let stream = match socket.get_mut() {
        MaybeTlsStream::Plain(s) => s,
        MaybeTlsStream::Rustls(s) => &mut s.sock,
        _ => return,
    };
    let _ = stream.set_read_timeout(Some(wait));
    let _ = stream.set_write_timeout(Some(wait));
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_token_is_never_sent_over_plain_http_to_another_computer() {
        let ok = |t: &str| super::check_address(t).ok();
        assert_eq!(ok("https://captain.example.com/t/galata/").as_deref(), Some("https://captain.example.com"));
        assert_eq!(ok("http://localhost:8787").as_deref(), Some("http://localhost:8787"));
        for bad in ["http://captain.example.com", "http://localhost.evil.com", "captain.example.com", "https://", "https://a@b.com"] {
            assert_eq!(ok(bad), None, "{bad}");
        }
    }
}
