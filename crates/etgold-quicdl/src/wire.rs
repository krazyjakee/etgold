//! Request / response framing on a QuicDL bidirectional stream (all integers big-endian).
//!
//! Request (client, then it finishes its send side):
//! `version u8 | client_num u16 | challenge i32 | offset u64 | name_len u16 | name`
//!
//! Response: `status u8 | file_size u64 | message_len u16 | message`, followed for
//! [`ResponseStatus::Ok`] by the file bytes from `offset` to the end; the server then finishes
//! the stream.

use crate::QUICDL_VERSION;

/// Longest accepted pak name (`<mod>/<file>.pk3`).
pub const MAX_NAME_LEN: usize = 256;
/// Longest encoded request.
pub(crate) const MAX_REQUEST_LEN: usize = 1 + 2 + 4 + 8 + 2 + MAX_NAME_LEN;
/// Fixed part of a response header.
pub(crate) const RESPONSE_HEADER_LEN: usize = 1 + 8 + 2;
/// Longest refusal message.
pub(crate) const MAX_MESSAGE_LEN: usize = 512;

/// One file request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// Game connection client number.
    pub client_num: u16,
    /// Game connection challenge (`connect` / `challengeResponse`).
    pub challenge: i32,
    /// First byte wanted (non-zero when resuming).
    pub offset: u64,
    /// Server-side pak name, `<mod>/<file>.pk3`.
    pub name: String,
}

impl Request {
    /// Encodes the request; names longer than [`MAX_NAME_LEN`] are rejected.
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        let name = self.name.as_bytes();
        if name.is_empty() || name.len() > MAX_NAME_LEN {
            return Err(format!("pak name must be 1..={MAX_NAME_LEN} bytes"));
        }
        let mut out = Vec::with_capacity(17 + name.len());
        out.push(QUICDL_VERSION);
        out.extend_from_slice(&self.client_num.to_be_bytes());
        out.extend_from_slice(&self.challenge.to_be_bytes());
        out.extend_from_slice(&self.offset.to_be_bytes());
        out.extend_from_slice(&(name.len() as u16).to_be_bytes());
        out.extend_from_slice(name);
        Ok(out)
    }

    /// Decodes a complete request.
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        let mut r = Reader(bytes);
        let version = r.u8()?;
        if version != QUICDL_VERSION {
            return Err(format!("unsupported QuicDL version {version}"));
        }
        let client_num = r.u16()?;
        let challenge = i32::from_be_bytes(r.array()?);
        let offset = u64::from_be_bytes(r.array()?);
        let len = usize::from(r.u16()?);
        if len == 0 || len > MAX_NAME_LEN {
            return Err("bad pak name length".to_owned());
        }
        let name =
            std::str::from_utf8(r.take(len)?).map_err(|_| "pak name is not UTF-8".to_owned())?;
        if name.contains('\0') {
            return Err("pak name contains NUL".to_owned());
        }
        if !r.0.is_empty() {
            return Err("trailing bytes after request".to_owned());
        }
        Ok(Self {
            client_num,
            challenge,
            offset,
            name: name.to_owned(),
        })
    }
}

/// Response status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ResponseStatus {
    /// File bytes follow.
    Ok = 0,
    /// The server does not offer this pak.
    NotFound = 1,
    /// Client number / challenge / address do not match a connected player.
    Unauthorized = 2,
    /// Malformed request or offset past the end of the file.
    BadRequest = 3,
    /// Downloads are disabled or the server failed to read the file.
    Unavailable = 4,
}

impl ResponseStatus {
    fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0 => Self::Ok,
            1 => Self::NotFound,
            2 => Self::Unauthorized,
            3 => Self::BadRequest,
            4 => Self::Unavailable,
            _ => return None,
        })
    }
}

/// Encodes a response header (the message is truncated to [`MAX_MESSAGE_LEN`]).
pub(crate) fn encode_response(status: ResponseStatus, file_size: u64, message: &str) -> Vec<u8> {
    let mut end = message.len().min(MAX_MESSAGE_LEN);
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    let message = &message.as_bytes()[..end];
    let mut out = Vec::with_capacity(RESPONSE_HEADER_LEN + message.len());
    out.push(status as u8);
    out.extend_from_slice(&file_size.to_be_bytes());
    out.extend_from_slice(&(message.len() as u16).to_be_bytes());
    out.extend_from_slice(message);
    out
}

/// Decodes the fixed response header: `(status, file_size, message_len)`.
pub(crate) fn decode_response_header(
    bytes: &[u8; RESPONSE_HEADER_LEN],
) -> Result<(ResponseStatus, u64, usize), String> {
    let mut r = Reader(bytes);
    let status = r.u8()?;
    let status = ResponseStatus::from_u8(status)
        .ok_or_else(|| format!("unknown response status {status}"))?;
    let size = u64::from_be_bytes(r.array()?);
    let len = usize::from(r.u16()?);
    if len > MAX_MESSAGE_LEN {
        return Err("response message too long".to_owned());
    }
    Ok((status, size, len))
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.0.len() < n {
            return Err("truncated message".to_owned());
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], String> {
        let mut out = [0u8; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_be_bytes(self.array()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_round_trip_and_validation() {
        let req = Request {
            client_num: 77,
            challenge: -123_456,
            offset: 5_000_000_000,
            name: "etmain/iron_valley.pk3".to_owned(),
        };
        let bytes = req.encode().unwrap();
        assert!(bytes.len() <= MAX_REQUEST_LEN);
        assert_eq!(Request::decode(&bytes).unwrap(), req);

        // Truncated, trailing, wrong version.
        assert!(Request::decode(&bytes[..bytes.len() - 1]).is_err());
        let mut long = bytes.clone();
        long.push(0);
        assert!(Request::decode(&long).is_err());
        let mut v2 = bytes;
        v2[0] = 2;
        assert!(Request::decode(&v2).is_err());

        let empty = Request {
            name: String::new(),
            ..req.clone()
        };
        assert!(empty.encode().is_err());
        let huge = Request {
            name: "a".repeat(MAX_NAME_LEN + 1),
            ..req
        };
        assert!(huge.encode().is_err());
    }

    #[test]
    fn response_header_round_trip() {
        let bytes = encode_response(ResponseStatus::NotFound, 42, "no such pak");
        let header: [u8; RESPONSE_HEADER_LEN] = bytes[..RESPONSE_HEADER_LEN].try_into().unwrap();
        let (status, size, len) = decode_response_header(&header).unwrap();
        assert_eq!((status, size), (ResponseStatus::NotFound, 42));
        assert_eq!(&bytes[RESPONSE_HEADER_LEN..], b"no such pak");
        assert_eq!(len, 11);

        // Long messages are cut at a char boundary.
        let long = encode_response(ResponseStatus::Unavailable, 0, &"é".repeat(400));
        assert_eq!(long.len(), RESPONSE_HEADER_LEN + MAX_MESSAGE_LEN);
        let mut bad = [0u8; RESPONSE_HEADER_LEN];
        bad[0] = 99;
        assert!(decode_response_header(&bad).is_err());
    }
}
