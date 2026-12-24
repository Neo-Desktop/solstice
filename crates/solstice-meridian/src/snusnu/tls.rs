//! TLS for a `wss://` concentrator: rustls on the TCP connection, the concentrator's certificate
//! checked against the roots this host trusts (its certificate store; `SSL_CERT_FILE` /
//! `SSL_CERT_DIR` name others).  Only with the `tls` feature (on by default); built without
//! it, a `wss://` url is refused when the configuration is read ([`super::SnusnuConfig`]).

use super::ws::Stream;
use std::net::TcpStream;

/// TLS to the server `name` on `tcp`: the handshake is made with the first write.
#[cfg(feature = "tls")]
pub fn over(tcp: TcpStream, name: &str) -> Result<Box<dyn Stream>, String> {
    use rustls::pki_types::ServerName;
    let server = ServerName::try_from(name.to_string())
        .map_err(|_| format!("{name:?}: not a server's name for TLS"))?;
    let conn = rustls::ClientConnection::new(config()?, server).map_err(|e| e.to_string())?;
    Ok(Box::new(Tls(rustls::StreamOwned::new(conn, tcp))))
}

#[cfg(not(feature = "tls"))]
pub fn over(_: TcpStream, _: &str) -> Result<Box<dyn Stream>, String> {
    Err("this Meridian was built without TLS".into())
}

/// The client's TLS configuration, made once: the ring provider, rustls's safe protocol
/// versions, and the host's trusted roots.
#[cfg(feature = "tls")]
fn config() -> Result<std::sync::Arc<rustls::ClientConfig>, String> {
    use std::sync::{Arc, OnceLock};
    // only a configuration made is kept: roots added to the host (or SSL_CERT_FILE set) after
    // a failure count at the next dial, without the process started again
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    if let Some(c) = CONFIG.get() {
        return Ok(c.clone());
    }
    let made = (|| {
            let mut roots = rustls::RootCertStore::empty();
            let native = rustls_native_certs::load_native_certs();
            let (added, _) = roots.add_parsable_certificates(native.certs);
            if added == 0 {
                let why = native
                    .errors
                    .first()
                    .map(|e| format!(" ({e})"))
                    .unwrap_or_default();
                return Err(format!(
                    "no trusted root certificates on this host{why}: SSL_CERT_FILE or SSL_CERT_DIR names them"
                ));
            }
            // rustls 0.23.48 deprecates its ring provider for having no post-quantum key
            // exchange; ring stays: the other provider (aws-lc-rs) needs a C toolchain and CMake
            // on every host that builds solstice, and the classical exchange is what a
            // concentrator offers today
            #[allow(deprecated)]
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map(|b| Arc::new(b.with_root_certificates(roots).with_no_client_auth()))
                .map_err(|e| e.to_string())
    })()?;
    Ok(CONFIG.get_or_init(|| made).clone())
}

/// A TLS connection as a socket's stream.
#[cfg(feature = "tls")]
struct Tls(rustls::StreamOwned<rustls::ClientConnection, TcpStream>);

#[cfg(feature = "tls")]
impl std::io::Read for Tls {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}

#[cfg(feature = "tls")]
impl std::io::Write for Tls {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

#[cfg(feature = "tls")]
impl Stream for Tls {
    fn set_read_timeout(&self, wait: Option<std::time::Duration>) -> std::io::Result<()> {
        self.0.sock.set_read_timeout(wait)
    }
    fn set_write_timeout(&self, wait: Option<std::time::Duration>) -> std::io::Result<()> {
        self.0.sock.set_write_timeout(wait)
    }
    fn end(&mut self) {
        self.0.conn.send_close_notify();
        let _ = std::io::Write::flush(&mut self.0);
    }
}

#[cfg(all(test, feature = "tls"))]
mod tests {
    use super::*;

    #[test]
    fn a_name_that_is_no_servers_is_refused() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let tcp = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let e = over(tcp, "not a name").err().expect("refused");
        assert!(e.contains("not a server's name"), "{e}");
    }

    #[test]
    fn a_server_that_is_not_tls_fails_the_handshake_not_the_process() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            use std::io::Write;
            let (mut s, _) = l.accept().unwrap();
            let _ = s.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n");
        });
        let tcp = TcpStream::connect(at).unwrap();
        tcp.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        match over(tcp, "localhost") {
            // a host with no roots: refused before any byte
            Err(e) => assert!(e.contains("no trusted root certificates"), "{e}"),
            Ok(mut s) => {
                let r = s.write_all(b"GET / HTTP/1.1\r\n\r\n").and_then(|_| s.flush());
                let mut buf = [0u8; 16];
                let read = std::io::Read::read(&mut s, &mut buf);
                assert!(r.is_err() || read.is_err(), "the handshake fails");
            }
        }
        server.join().unwrap();
    }
}
