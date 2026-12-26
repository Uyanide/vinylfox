//! Messages on the socket: a kind byte, the payload's length and the payload.

use std::io::{self, Read, Write};

use serde::{Serialize, de::DeserializeOwned};

use crate::link::ToTerminal;

/// Far above a frame that carries a large cover; a longer message is no message of ours.
const MAX_PAYLOAD: u32 = 64 << 20;

/// A value as JSON.
const VALUE: u8 = b'v';
/// The bytes of a frame as they are.
const FRAME: u8 = b'f';

pub fn send(to: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    write(to, VALUE, &serde_json::to_vec(value)?)
}

/// `None` once the other side closed the connection between two messages.
pub fn receive<T: DeserializeOwned>(from: &mut impl Read) -> io::Result<Option<T>> {
    match read(from)? {
        Some((VALUE, payload)) => Ok(Some(serde_json::from_slice(&payload)?)),
        Some((kind, _)) => Err(unexpected(kind)),
        None => Ok(None),
    }
}

pub fn send_to_terminal(to: &mut impl Write, message: &ToTerminal) -> io::Result<()> {
    match message {
        ToTerminal::Frame(frame) => write(to, FRAME, frame),
        message => send(to, message),
    }
}

pub fn receive_at_terminal(from: &mut impl Read) -> io::Result<Option<ToTerminal>> {
    match read(from)? {
        Some((FRAME, payload)) => Ok(Some(ToTerminal::Frame(payload))),
        Some((VALUE, payload)) => Ok(Some(serde_json::from_slice(&payload)?)),
        Some((kind, _)) => Err(unexpected(kind)),
        None => Ok(None),
    }
}

fn unexpected(kind: u8) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("unexpected message kind {kind}"))
}

fn write(to: &mut impl Write, kind: u8, payload: &[u8]) -> io::Result<()> {
    let length = u32::try_from(payload.len()).ok().filter(|length| *length <= MAX_PAYLOAD);
    let length = length.ok_or_else(|| io::Error::from(io::ErrorKind::FileTooLarge))?;
    let [a, b, c, d] = length.to_le_bytes();
    to.write_all(&[kind, a, b, c, d])?;
    to.write_all(payload)
}

fn read(from: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut kind = [0];
    loop {
        match from.read(&mut kind) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    let mut length = [0; 4];
    from.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length);
    if length > MAX_PAYLOAD {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "oversized message"));
    }
    // Grows as bytes arrive: a length alone must not claim memory.
    let mut payload = Vec::new();
    from.take(length.into()).read_to_end(&mut payload)?;
    if payload.len() < length as usize {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Some((kind[0], payload)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::ToCore;

    #[test]
    fn messages_keep_their_bounds_and_broken_ones_are_errors() {
        let mut bytes = Vec::new();
        send_to_terminal(&mut bytes, &ToTerminal::Frame(vec![0, 255])).unwrap();
        send_to_terminal(&mut bytes, &ToTerminal::Restore).unwrap();
        let mut from = bytes.as_slice();
        let frame = receive_at_terminal(&mut from).unwrap();
        assert!(matches!(frame, Some(ToTerminal::Frame(frame)) if frame == [0, 255]));
        assert!(matches!(receive_at_terminal(&mut from), Ok(Some(ToTerminal::Restore))));
        assert!(matches!(receive_at_terminal(&mut from), Ok(None)));

        assert!(receive_at_terminal(&mut &bytes[..3]).is_err());
        assert!(receive_at_terminal(&mut &bytes[..6]).is_err());
        assert!(receive::<ToCore>(&mut bytes.as_slice()).is_err());
        assert!(receive::<ToCore>(&mut [VALUE, 255, 255, 255, 255].as_slice()).is_err());
        assert!(receive::<ToCore>(&mut [VALUE, 2, 0, 0, 0, b'{', b'}'].as_slice()).is_err());
    }
}
