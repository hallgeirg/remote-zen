//! The few HTTP requests that set a session up and take it down: JSON in, JSON out,
//! one connection each.

use crate::{Dial, TailRemoteError};
use rz_common::Socket;
use rz_common::tls::rustls::{self, pki_types::ServerName};
use serde_json::Value;
use std::cell::Cell;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(10);
/// Far more than any answer here; stops a broken server from filling memory.
const MAX_BODY: u64 = 4 << 20;

pub(crate) struct Http {
    dial: Dial,
    tls: Option<(Arc<rustls::ClientConfig>, ServerName<'static>)>,
    authority: String,
    cookie: Option<String>,
    route: Cell<Option<(SocketAddr, SocketAddr)>>,
}

impl Http {
    /// `https`: through Tailscale Serve, which has a public certificate for the
    /// machine's ts.net name. Otherwise plain HTTP, for the host's direct mode.
    pub(crate) fn new(dial: Dial, host: &str, port: u16, https: bool) -> Result<Http, TailRemoteError> {
        let tls = if https {
            let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
            let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
                .with_safe_default_protocol_versions()
                .map_err(|e| TailRemoteError::Other(e.to_string()))?
                .with_root_certificates(roots)
                .with_no_client_auth();
            let name = ServerName::try_from(host.to_string()).map_err(|e| TailRemoteError::Other(format!("{host}: {e}")))?;
            Some((Arc::new(config), name))
        } else {
            None
        };
        let authority = if https && port == 443 { host.to_string() } else { format!("{host}:{port}") };
        Ok(Http { dial, tls, authority, cookie: None, route: Cell::new(None) })
    }

    /// Trades the access code for the session cookie the host wants in direct mode.
    pub(crate) fn log_in(&mut self, code: &str) -> Result<(), TailRemoteError> {
        let r = self.exchange("POST", "/api/auth", Some(&serde_json::json!({ "token": code })))?;
        let cookie = r.cookie.clone();
        r.into_json()?;
        self.cookie = Some(cookie.ok_or_else(|| TailRemoteError::Other("the host sent no session cookie".into()))?);
        Ok(())
    }

    pub(crate) fn request(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, TailRemoteError> {
        self.exchange(method, path, body)?.into_json()
    }

    /// The two ends (ours, the host's) of the last request's connection.
    pub(crate) fn route(&self) -> Option<(SocketAddr, SocketAddr)> {
        self.route.get()
    }

    fn exchange(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Response, TailRemoteError> {
        let socket = (self.dial)()?;
        let Socket::Tcp(tcp) = &socket else {
            // The built-in Tailscale node carries streams only, and the picture comes over UDP.
            return Err(TailRemoteError::Other("TailRemote needs the Tailscale app to be connected on this device".into()));
        };
        self.route.set(Some((tcp.local_addr()?, tcp.peer_addr()?)));
        tcp.set_read_timeout(Some(TIMEOUT))?;
        tcp.set_write_timeout(Some(TIMEOUT))?;
        match &self.tls {
            Some((config, name)) => {
                let conn = rustls::ClientConnection::new(config.clone(), name.clone()).map_err(io::Error::other)?;
                self.send(rustls::StreamOwned::new(conn, socket), method, path, body)
            }
            None => self.send(socket, method, path, body),
        }
    }

    fn send(&self, mut stream: impl Read + Write, method: &str, path: &str, body: Option<&Value>) -> Result<Response, TailRemoteError> {
        let scheme = if self.tls.is_some() { "https" } else { "http" };
        let body = body.map(Value::to_string).unwrap_or_default();
        // The host refuses changes whose Origin is not its own address.
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {0}\r\nOrigin: {scheme}://{0}\r\nConnection: close\r\nContent-Length: {1}\r\n",
            self.authority,
            body.len()
        );
        if !body.is_empty() {
            head += "Content-Type: application/json\r\n";
        }
        if let Some(c) = &self.cookie {
            head += &format!("Cookie: {c}\r\n");
        }
        stream.write_all(format!("{head}\r\n{body}").as_bytes())?;
        stream.flush()?;
        Ok(read_response(&mut BufReader::new(stream))?)
    }
}

#[derive(Debug, PartialEq)]
struct Response {
    status: u16,
    cookie: Option<String>,
    body: Vec<u8>,
}

impl Response {
    fn into_json(self) -> Result<Value, TailRemoteError> {
        let json: Option<Value> = serde_json::from_slice(&self.body).ok();
        if (200..300).contains(&self.status) {
            return json.ok_or_else(|| TailRemoteError::Other("the host's answer wasn't JSON (is this TailRemote?)".into()));
        }
        let reason = json.as_ref().and_then(|j| j["error"].as_str()).unwrap_or("no reason given").to_string();
        Err(match self.status {
            401 => TailRemoteError::AuthFailed(reason),
            status => TailRemoteError::Refused { status, reason },
        })
    }
}

fn read_response(r: &mut impl BufRead) -> io::Result<Response> {
    let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, format!("HTTP answer: {what}"));
    let status = read_line(r)?.split(' ').nth(1).and_then(|s| s.parse().ok()).ok_or_else(|| bad("no status"))?;
    let (mut length, mut chunked, mut cookie) = (None, false, None);
    loop {
        let line = read_line(r)?;
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else { return Err(bad("header")) };
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "content-length" => length = Some(value.parse::<u64>().map_err(|_| bad("length"))?),
            "transfer-encoding" => chunked = value.eq_ignore_ascii_case("chunked"),
            "set-cookie" => cookie = value.split(';').next().map(String::from),
            _ => {}
        }
    }
    let mut body = Vec::new();
    if chunked {
        loop {
            let line = read_line(r)?;
            let size = u64::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16).map_err(|_| bad("chunk"))?;
            if size == 0 {
                break;
            }
            if body.len() as u64 + size > MAX_BODY {
                return Err(bad("too large"));
            }
            read_exactly(r, size, &mut body)?;
            read_line(r)?;
        }
    } else if let Some(n) = length {
        if n > MAX_BODY {
            return Err(bad("too large"));
        }
        read_exactly(r, n, &mut body)?;
    } else {
        r.take(MAX_BODY).read_to_end(&mut body)?;
    }
    Ok(Response { status, cookie, body })
}

fn read_exactly(r: &mut impl BufRead, n: u64, out: &mut Vec<u8>) -> io::Result<()> {
    if r.take(n).read_to_end(out)? as u64 == n { Ok(()) } else { Err(io::ErrorKind::UnexpectedEof.into()) }
}

fn read_line(r: &mut impl BufRead) -> io::Result<String> {
    let mut line = String::new();
    r.take(16 << 10).read_line(&mut line)?;
    if !line.ends_with('\n') {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> io::Result<Response> {
        read_response(&mut text.as_bytes())
    }

    #[test]
    fn reads_a_body_by_length_and_keeps_only_the_cookie_pair() {
        let r = read("HTTP/1.1 200 OK\r\nSet-Cookie: tr_auth=abc; HttpOnly; Path=/\r\nContent-Length: 2\r\n\r\n{}rest").unwrap();
        assert_eq!(r, Response { status: 200, cookie: Some("tr_auth=abc".into()), body: b"{}".to_vec() });
    }

    #[test]
    fn reads_a_chunked_body() {
        let r = read("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n{\"a\r\n4;x=1\r\n\":1}\r\n0\r\n\r\n").unwrap();
        assert_eq!(r.into_json().unwrap(), serde_json::json!({ "a": 1 }));
    }

    #[test]
    fn a_cut_off_or_oversized_body_is_an_error() {
        assert!(read("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n{}").is_err());
        assert!(read(&format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", MAX_BODY + 1)).is_err());
        assert!(read("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\n").is_err());
        assert!(read("HTTP/1.1 200 OK\r\nContent-Le").is_err());
    }

    #[test]
    fn a_refusal_keeps_the_hosts_reason() {
        let r = |status: u16, body: &str| Response { status, cookie: None, body: body.into() }.into_json().unwrap_err();
        assert!(matches!(r(401, r#"{"error":"Invalid access token."}"#), TailRemoteError::AuthFailed(m) if m == "Invalid access token."));
        assert!(matches!(r(409, r#"{"error":"busy"}"#), TailRemoteError::Refused { status: 409, reason } if reason == "busy"));
        assert!(matches!(r(200, "<html>"), TailRemoteError::Other(_)));
    }
}
