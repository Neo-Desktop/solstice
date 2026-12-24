//! A connection's blocked reader: `shutdown` has woken it already.

pub(crate) fn wake(_stream: &std::net::TcpStream) {}

/// A Unix host's refusals to listen say what they are.
pub(crate) fn bind_refusal(_error: &std::io::Error) -> Option<String> {
    None
}
