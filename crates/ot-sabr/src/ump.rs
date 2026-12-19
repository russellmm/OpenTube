//! Universal Media Protocol (UMP) binary part reader & writer.
//!
//! Each UMP part is encoded as:
//!   `varint(part_type) || varint(part_size) || data[part_size]`
//! where UMP varints use leading 1-bits in the first byte to encode total byte length (1–5 bytes).

use bytes::{BufMut, Bytes, BytesMut};

use crate::error::{Result, SabrError};

/// Standard UMP part type IDs used in YouTube SABR responses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum UmpPartId {
    MediaHeader = 20,
    Media = 21,
    MediaEnd = 22,
    NextRequestPolicy = 35,
    SabrRedirect = 43,
    SabrError = 44,
    ReloadPlayerResponse = 46,
    SabrContextUpdate = 57,
    StreamProtectionStatus = 58,
    SabrContextSendingPolicy = 59,
}

impl UmpPartId {
    pub fn from_u32(v: u32) -> Option<Self> {
        match v {
            20 => Some(Self::MediaHeader),
            21 => Some(Self::Media),
            22 => Some(Self::MediaEnd),
            35 => Some(Self::NextRequestPolicy),
            43 => Some(Self::SabrRedirect),
            44 => Some(Self::SabrError),
            46 => Some(Self::ReloadPlayerResponse),
            57 => Some(Self::SabrContextUpdate),
            58 => Some(Self::StreamProtectionStatus),
            59 => Some(Self::SabrContextSendingPolicy),
            _ => None,
        }
    }
}

/// A decoded UMP part frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UmpPart {
    pub part_type: u32,
    pub data: Bytes,
}

/// Reads a single UMP prefix-coded varint from `buf`, returning `(value, bytes_consumed)`.
pub fn read_varint(buf: &[u8]) -> Option<(u32, usize)> {
    let first = *buf.first()?;
    let size = if first < 128 {
        1
    } else if first < 192 {
        2
    } else if first < 224 {
        3
    } else if first < 240 {
        4
    } else {
        5
    };

    if buf.len() < size {
        return None;
    }

    let value = match size {
        1 => u32::from(first),
        2 => u32::from(first & 0x3F) + (u32::from(buf[1]) << 6),
        3 => u32::from(first & 0x1F) + (u32::from(buf[1]) << 5) + (u32::from(buf[2]) << 13),
        4 => {
            u32::from(first & 0x0F)
                + (u32::from(buf[1]) << 4)
                + (u32::from(buf[2]) << 12)
                + (u32::from(buf[3]) << 20)
        }
        5 => u32::from_le_bytes([buf[1], buf[2], buf[3], buf[4]]),
        _ => unreachable!(),
    };

    Some((value, size))
}

/// Encodes `value` as a UMP prefix-coded varint into `out`.
pub fn write_varint(value: u32, out: &mut BytesMut) {
    if value < 128 {
        out.put_u8(value as u8);
    } else if value < 16_384 {
        out.put_u8(((value & 0x3F) as u8) | 0x80);
        out.put_u8((value >> 6) as u8);
    } else if value < 2_097_152 {
        out.put_u8(((value & 0x1F) as u8) | 0xC0);
        out.put_u8(((value >> 5) & 0xFF) as u8);
        out.put_u8((value >> 13) as u8);
    } else if value < 268_435_456 {
        out.put_u8(((value & 0x0F) as u8) | 0xE0);
        out.put_u8(((value >> 4) & 0xFF) as u8);
        out.put_u8(((value >> 12) & 0xFF) as u8);
        out.put_u8((value >> 20) as u8);
    } else {
        out.put_u8(0xF0);
        out.put_u32_le(value);
    }
}

/// Encodes a slice of `UmpPart`s into a single byte buffer.
pub fn encode_parts(parts: &[UmpPart]) -> Bytes {
    let mut out = BytesMut::new();
    for part in parts {
        write_varint(part.part_type, &mut out);
        write_varint(part.data.len() as u32, &mut out);
        out.extend_from_slice(&part.data);
    }
    out.freeze()
}

/// Parses all complete UMP parts from `bytes`.
pub fn parse_parts(bytes: Bytes) -> Result<Vec<UmpPart>> {
    let mut parts = Vec::new();
    let mut offset = 0usize;

    while offset < bytes.len() {
        let (part_type, n1) = read_varint(&bytes[offset..]).ok_or_else(|| {
            SabrError::InvalidUmp("Truncated UMP part_type varint".into())
        })?;
        offset += n1;

        let (part_size, n2) = read_varint(&bytes[offset..]).ok_or_else(|| {
            SabrError::InvalidUmp("Truncated UMP part_size varint".into())
        })?;
        offset += n2;

        let end = offset
            .checked_add(part_size as usize)
            .ok_or_else(|| SabrError::InvalidUmp("UMP part_size overflow".into()))?;
        if end > bytes.len() {
            return Err(SabrError::InvalidUmp(format!(
                "Truncated UMP payload: expected {part_size} bytes, only {} remaining",
                bytes.len() - offset
            )));
        }

        parts.push(UmpPart {
            part_type,
            data: bytes.slice(offset..end),
        });
        offset = end;
    }

    Ok(parts)
}

/// Streaming UMP frame decoder that extracts complete [`UmpPart`]s as network chunks arrive.
#[derive(Debug, Default)]
pub struct IncrementalUmpParser {
    buf: BytesMut,
}

impl IncrementalUmpParser {
    pub fn new() -> Self {
        Self {
            buf: BytesMut::new(),
        }
    }

    /// Appends raw response bytes and drains every complete UMP part currently available.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<UmpPart>> {
        self.buf.extend_from_slice(chunk);
        let mut parts = Vec::new();
        let mut offset = 0usize;

        while offset < self.buf.len() {
            let Some((part_type, n1)) = read_varint(&self.buf[offset..]) else {
                break;
            };
            let Some((part_size, n2)) = read_varint(&self.buf[offset + n1..]) else {
                break;
            };
            let header_len = n1 + n2;
            let Some(end) = offset
                .checked_add(header_len)
                .and_then(|v| v.checked_add(part_size as usize))
            else {
                return Err(SabrError::InvalidUmp("UMP part_size overflow".into()));
            };
            if end > self.buf.len() {
                break;
            }
            let payload = Bytes::copy_from_slice(&self.buf[offset + header_len..end]);
            parts.push(UmpPart {
                part_type,
                data: payload,
            });
            offset = end;
        }

        if offset > 0 {
            let _ = self.buf.split_to(offset);
        }
        Ok(parts)
    }

    pub fn has_trailing_bytes(&self) -> bool {
        !self.buf.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_round_trips_across_all_width_tiers() {
        let values = [0u32, 1, 127, 128, 16_383, 16_384, 2_097_151, 2_097_152, 268_435_455, 268_435_456, u32::MAX];
        for v in values {
            let mut buf = BytesMut::new();
            write_varint(v, &mut buf);
            let (decoded, used) = read_varint(&buf).expect("decode varint");
            assert_eq!(decoded, v);
            assert_eq!(used, buf.len());
        }
    }

    #[test]
    fn encodes_and_parses_ump_parts() {
        let input = vec![
            UmpPart {
                part_type: UmpPartId::MediaHeader as u32,
                data: Bytes::from_static(b"\x08\x01"),
            },
            UmpPart {
                part_type: UmpPartId::Media as u32,
                data: Bytes::from_static(b"hello media chunk"),
            },
            UmpPart {
                part_type: UmpPartId::MediaEnd as u32,
                data: Bytes::new(),
            },
        ];

        let encoded = encode_parts(&input);
        let decoded = parse_parts(encoded).expect("parse ump");
        assert_eq!(decoded, input);
    }
}
