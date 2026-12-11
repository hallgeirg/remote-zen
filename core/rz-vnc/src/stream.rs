//! The connection under a VNC session: the plain socket, or TLS over it (VeNCrypt).
//! The reader thread and the input writer each hold a clone; with TLS they share
//! one rustls connection behind a lock, and each uses its own copy of the socket.

use rz_common::Socket;
use rz_common::tls::rustls;
use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex};

pub enum Stream {
    Plain(Socket),
    Tls(TlsStream),
}

pub struct TlsStream {
    conn: Arc<Mutex<rustls::ClientConnection>>,
    sock: Socket,
    /// TLS bytes read from the socket and not yet given to rustls.
    raw: Vec<u8>,
    used: usize,
}

impl TlsStream {
    /// Runs the TLS handshake on `sock`.
    pub fn handshake(mut conn: rustls::ClientConnection, mut sock: Socket) -> io::Result<TlsStream> {
        while conn.is_handshaking() {
            conn.complete_io(&mut sock)?;
        }
        while conn.wants_write() {
            conn.write_tls(&mut sock)?;
        }
        Ok(TlsStream { conn: Arc::new(Mutex::new(conn)), sock, raw: Vec::new(), used: 0 })
    }
}

impl Stream {
    pub fn try_clone(&self) -> io::Result<Stream> {
        Ok(match self {
            Stream::Plain(s) => Stream::Plain(s.try_clone()?),
            Stream::Tls(t) => Stream::Tls(TlsStream { conn: t.conn.clone(), sock: t.sock.try_clone()?, raw: Vec::new(), used: 0 }),
        })
    }
    /// The socket underneath (to shut the connection down).
    pub fn socket(&self) -> io::Result<Socket> {
        match self {
            Stream::Plain(s) => s.try_clone(),
            Stream::Tls(t) => t.sock.try_clone(),
        }
    }
}

fn tls_err(e: rustls::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("TLS: {e}"))
}

impl Read for TlsStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            {
                let mut c = self.conn.lock().unwrap();
                // Plain text waiting? (Only then is more TLS fed in, so rustls's buffer never fills.)
                match c.reader().read(buf) {
                    Ok(n) => return Ok(n), // 0: the server closed the connection cleanly
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(e),
                }
                if self.used < self.raw.len() {
                    let mut rest = &self.raw[self.used..];
                    let n = c.read_tls(&mut rest)?;
                    self.used += n;
                    c.process_new_packets().map_err(tls_err)?;
                    // Answers rustls owes the server (alerts, key updates).
                    while c.wants_write() {
                        c.write_tls(&mut self.sock)?;
                    }
                    continue;
                }
            }
            // Wait for more from the network without holding the lock (input keeps flowing).
            self.raw.resize(64 * 1024, 0);
            let n = self.sock.read(&mut self.raw)?;
            self.raw.truncate(n);
            self.used = 0;
            if n == 0 {
                return Ok(0);
            }
        }
    }
}

impl Write for TlsStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut c = self.conn.lock().unwrap();
        c.writer().write_all(buf)?;
        while c.wants_write() {
            c.write_tls(&mut self.sock)?;
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(buf),
            Stream::Tls(t) => t.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(buf),
            Stream::Tls(t) => t.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            Stream::Tls(t) => t.flush(),
        }
    }
}
