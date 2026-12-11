//! The message framing Wayfire's IPC and greetd share: a native-endian u32
//! length, then a JSON body, over a UNIX socket.

use serde::de::DeserializeOwned;
use serde::Serialize;
use std::io::{self, Read, Write};

/// Replies larger than this are a broken peer, not a message.
const MAX_MESSAGE: usize = 64 << 20;

pub fn send(sock: &mut impl Write, msg: &impl Serialize) -> io::Result<()> {
    let body = serde_json::to_vec(msg)?;
    let len = u32::try_from(body.len()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "message too large"))?;
    sock.write_all(&len.to_ne_bytes())?;
    sock.write_all(&body)
}

pub fn recv<T: DeserializeOwned>(sock: &mut impl Read) -> io::Result<T> {
    let mut len = [0u8; 4];
    sock.read_exact(&mut len)?;
    let len = u32::from_ne_bytes(len) as usize;
    if len > MAX_MESSAGE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("message of {len} bytes")));
    }
    let mut buf = vec![0u8; len];
    sock.read_exact(&mut buf)?;
    serde_json::from_slice(&buf).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn round_trip_and_limits() {
        let mut wire = Vec::new();
        send(&mut wire, &json!({"method": "x", "data": {}})).unwrap();
        assert_eq!(u32::from_ne_bytes(wire[..4].try_into().unwrap()) as usize, wire.len() - 4);
        let back: Value = recv(&mut wire.as_slice()).unwrap();
        assert_eq!(back["method"], "x");

        // a huge announced length is refused before allocating it
        let huge = u32::MAX.to_ne_bytes();
        let e = recv::<Value>(&mut huge.as_slice()).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        // a body that is not JSON / a truncated message
        let mut bad = 3u32.to_ne_bytes().to_vec();
        bad.extend_from_slice(b"no!");
        assert_eq!(recv::<Value>(&mut bad.as_slice()).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(recv::<Value>(&mut [1u8, 0].as_slice()).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }
}
