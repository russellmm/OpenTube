//! Byte-offset to presentation-timestamp segment index parser for YouTube DASH streams.
//!
//! Parses ISO BMFF `sidx` boxes (fMP4) and EBML/Matroska `Cues` elements (WebM) directly
//! from the cached initialization + index header bytes (`0..=index_end`) so SABR seeks
//! resolve any Shaka HTTP byte-range request to its **exact** `player_time_ms` on the
//! very first upstream round-trip.

/// A single indexed media segment mapping a file byte span to its presentation timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexedSegment {
    pub start_byte: u64,
    /// Exclusive end byte offset (`start_byte + size`).
    pub end_byte: u64,
    pub start_ms: i64,
    pub duration_ms: i64,
    /// 1-based segment sequence number matching YouTube SABR `MediaHeader.sequence_number`.
    pub sequence_number: i32,
}

/// Parsed, byte-sorted segment index for one DASH track (video or audio).
#[derive(Debug, Clone, Default)]
pub struct SegmentIndex {
    segments: Vec<IndexedSegment>,
}

impl SegmentIndex {
    /// Parses either an ISO BMFF `sidx` box (MP4) or an EBML `Cues` table (WebM) from the
    /// track's contiguous header bytes starting at file offset `0`.
    pub fn parse(
        header_bytes: &[u8],
        mime_type: &str,
        init_range: Option<(u64, u64)>,
        index_range: Option<(u64, u64)>,
        content_length: Option<u64>,
        duration_seconds: i64,
    ) -> Option<Self> {
        let (idx_start, idx_end) = index_range?;
        let idx_end_excl = idx_end.saturating_add(1) as usize;
        let idx_start_usize = idx_start as usize;
        if idx_start_usize >= idx_end_excl || idx_end_excl > header_bytes.len() {
            return None;
        }

        let lower = mime_type.to_ascii_lowercase();
        let parsed = if lower.contains("mp4") {
            parse_mp4_sidx(header_bytes, idx_start_usize, idx_end_excl)
        } else if lower.contains("webm") {
            parse_webm_cues(
                header_bytes,
                init_range,
                idx_start_usize,
                idx_end_excl,
                content_length,
                duration_seconds,
            )
        } else {
            parse_mp4_sidx(header_bytes, idx_start_usize, idx_end_excl).or_else(|| {
                parse_webm_cues(
                    header_bytes,
                    init_range,
                    idx_start_usize,
                    idx_end_excl,
                    content_length,
                    duration_seconds,
                )
            })
        };

        let segments = parsed?;
        if segments.is_empty() {
            None
        } else {
            Some(Self { segments })
        }
    }

    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    pub fn len(&self) -> usize {
        self.segments.len()
    }

    pub fn segments(&self) -> &[IndexedSegment] {
        &self.segments
    }

    /// Resolves a requested media byte offset to the segment that covers it.
    pub fn lookup_by_byte(&self, byte_offset: u64) -> Option<IndexedSegment> {
        if self.segments.is_empty() {
            return None;
        }
        let pp = self.segments.partition_point(|s| s.start_byte <= byte_offset);
        if pp == 0 {
            // Offset falls slightly before the first indexed segment (e.g. padding right after index).
            let first = self.segments[0];
            if first.start_byte.saturating_sub(byte_offset) <= 4096 {
                return Some(first);
            }
            return None;
        }
        let seg = self.segments[pp - 1];
        if byte_offset < seg.end_byte || pp == self.segments.len() {
            Some(seg)
        } else {
            // Byte offset lies in a small inter-segment gap; return the next segment if close,
            // otherwise the preceding segment.
            Some(seg)
        }
    }

    /// Resolves a presentation timestamp in milliseconds to the segment covering it.
    pub fn lookup_by_time_ms(&self, time_ms: i64) -> Option<IndexedSegment> {
        if self.segments.is_empty() {
            return None;
        }
        let pp = self.segments.partition_point(|s| s.start_ms <= time_ms);
        let idx = pp.saturating_sub(1);
        self.segments.get(idx).copied()
    }
}

/// Parses an ISO BMFF `sidx` (Segment Index) box within `data[idx_start..idx_end_excl]`.
fn parse_mp4_sidx(data: &[u8], idx_start: usize, idx_end_excl: usize) -> Option<Vec<IndexedSegment>> {
    let mut pos = idx_start;
    while pos + 8 <= idx_end_excl {
        let size32 = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
        let fourcc = &data[pos + 4..pos + 8];
        let (box_size, header_len) = if size32 == 1 {
            if pos + 16 > idx_end_excl {
                return None;
            }
            let sz = u64::from_be_bytes([
                data[pos + 8],
                data[pos + 9],
                data[pos + 10],
                data[pos + 11],
                data[pos + 12],
                data[pos + 13],
                data[pos + 14],
                data[pos + 15],
            ]) as usize;
            (sz, 16usize)
        } else if size32 == 0 {
            (idx_end_excl - pos, 8usize)
        } else {
            (size32 as usize, 8usize)
        };

        if box_size < header_len || pos.saturating_add(box_size) > idx_end_excl {
            return None;
        }

        if fourcc == b"sidx" {
            let box_end = pos + box_size;
            let mut cur = pos + header_len;
            // FullBox version + flags (4) + reference_ID (4) + timescale (4)
            if cur + 12 > box_end {
                return None;
            }
            let version = data[cur];
            cur += 4; // version + flags
            cur += 4; // reference_ID
            let timescale =
                u32::from_be_bytes([data[cur], data[cur + 1], data[cur + 2], data[cur + 3]]);
            cur += 4;
            if timescale == 0 {
                return None;
            }

            let (earliest_pts, first_offset): (u64, u64) = if version == 0 {
                if cur + 8 > box_end {
                    return None;
                }
                let ept =
                    u32::from_be_bytes([data[cur], data[cur + 1], data[cur + 2], data[cur + 3]]);
                let fo = u32::from_be_bytes([
                    data[cur + 4],
                    data[cur + 5],
                    data[cur + 6],
                    data[cur + 7],
                ]);
                cur += 8;
                (u64::from(ept), u64::from(fo))
            } else if version == 1 {
                if cur + 16 > box_end {
                    return None;
                }
                let ept = u64::from_be_bytes([
                    data[cur],
                    data[cur + 1],
                    data[cur + 2],
                    data[cur + 3],
                    data[cur + 4],
                    data[cur + 5],
                    data[cur + 6],
                    data[cur + 7],
                ]);
                let fo = u64::from_be_bytes([
                    data[cur + 8],
                    data[cur + 9],
                    data[cur + 10],
                    data[cur + 11],
                    data[cur + 12],
                    data[cur + 13],
                    data[cur + 14],
                    data[cur + 15],
                ]);
                cur += 16;
                (ept, fo)
            } else {
                return None;
            };

            // reserved (2) + reference_count (2)
            if cur + 4 > box_end {
                return None;
            }
            cur += 2;
            let ref_count = u16::from_be_bytes([data[cur], data[cur + 1]]) as usize;
            cur += 2;
            if ref_count == 0 || cur.saturating_add(ref_count * 12) > box_end {
                return None;
            }

            let mut byte_cursor = (box_end as u64).saturating_add(first_offset);
            let mut time_ticks = u128::from(earliest_pts);
            let scale = u128::from(timescale);
            let mut segments = Vec::with_capacity(ref_count);

            for i in 0..ref_count {
                let w0 =
                    u32::from_be_bytes([data[cur], data[cur + 1], data[cur + 2], data[cur + 3]]);
                let w1 = u32::from_be_bytes([
                    data[cur + 4],
                    data[cur + 5],
                    data[cur + 6],
                    data[cur + 7],
                ]);
                cur += 12;

                let ref_size = u64::from(w0 & 0x7FFF_FFFF);
                let sub_dur = u128::from(w1);
                let start_ms = ((time_ticks.saturating_mul(1000)) / scale) as i64;
                let duration_ms = ((sub_dur.saturating_mul(1000)) / scale).max(1) as i64;
                let end_byte = byte_cursor.saturating_add(ref_size);

                segments.push(IndexedSegment {
                    start_byte: byte_cursor,
                    end_byte,
                    start_ms,
                    duration_ms,
                    sequence_number: (i + 1) as i32,
                });

                byte_cursor = end_byte;
                time_ticks = time_ticks.saturating_add(sub_dur);
            }

            return Some(segments);
        }

        pos += box_size;
    }
    None
}

// =============================================================================
// EBML / WebM Cues Parser
// =============================================================================

const EBML_ID_SEGMENT: u32 = 0x1853_8067;
const EBML_ID_INFO: u32 = 0x1549_A966;
const EBML_ID_TIMECODE_SCALE: u32 = 0x002A_D7B1;
const EBML_ID_CUES: u32 = 0x1C53_BB6B;
const EBML_ID_CUE_POINT: u32 = 0xBB;
const EBML_ID_CUE_TIME: u32 = 0xB3;
const EBML_ID_CUE_TRACK_POSITIONS: u32 = 0xB7;
const EBML_ID_CUE_CLUSTER_POSITION: u32 = 0xF1;

/// Reads an EBML Element ID (preserving the leading length marker bit).
fn read_ebml_id(buf: &[u8]) -> Option<(u32, usize)> {
    let first = *buf.first()?;
    if first == 0 {
        return None;
    }
    let len = (first.leading_zeros() as usize) + 1;
    if len > 4 || buf.len() < len {
        return None;
    }
    let mut val = 0u32;
    for &b in &buf[..len] {
        val = (val << 8) | u32::from(b);
    }
    Some((val, len))
}

/// Reads an EBML VINT data size (stripping the leading marker bit).
/// Returns `(Option<size>, bytes_consumed)` where `None` represents an unknown/indeterminate size.
fn read_ebml_size(buf: &[u8]) -> Option<(Option<u64>, usize)> {
    let first = *buf.first()?;
    if first == 0 {
        return None;
    }
    let lz = first.leading_zeros() as usize;
    let len = lz + 1;
    if len > 8 || buf.len() < len {
        return None;
    }
    let mask = if lz >= 7 { 0u8 } else { (1u8 << (7 - lz)) - 1 };
    let mut val = u64::from(first & mask);
    let mut all_ones = u64::from(mask);
    for &b in &buf[1..len] {
        val = (val << 8) | u64::from(b);
        all_ones = (all_ones << 8) | 0xFF;
    }
    let size = if val == all_ones { None } else { Some(val) };
    Some((size, len))
}

fn read_ebml_uint(buf: &[u8]) -> Option<u64> {
    if buf.is_empty() || buf.len() > 8 {
        return None;
    }
    let mut v = 0u64;
    for &b in buf {
        v = (v << 8) | u64::from(b);
    }
    Some(v)
}

/// Locates the WebM `Segment` data payload start offset and optional `TimecodeScale` (default 1ms).
fn parse_webm_segment_header(init_bytes: &[u8]) -> Option<(u64, u64)> {
    let mut pos = 0usize;
    let mut segment_data_offset: Option<u64> = None;
    let mut segment_end = init_bytes.len();

    while pos < init_bytes.len() {
        let (id, id_len) = read_ebml_id(&init_bytes[pos..])?;
        let (size_opt, sz_len) = read_ebml_size(&init_bytes[pos + id_len..])?;
        let payload_start = pos + id_len + sz_len;
        if id == EBML_ID_SEGMENT {
            segment_data_offset = Some(payload_start as u64);
            if let Some(sz) = size_opt {
                segment_end = payload_start
                    .saturating_add(sz.min(usize::MAX as u64) as usize)
                    .min(init_bytes.len());
            }
            break;
        }
        let sz = size_opt?;
        let next = payload_start.checked_add(sz as usize)?;
        if next > init_bytes.len() {
            return None;
        }
        pos = next;
    }

    let seg_offset = segment_data_offset?;
    let mut timecode_scale = 1_000_000u64; // Matroska/WebM default = 1,000,000 ns (1 ms)

    // Scan top-level children of Segment inside the init bytes for `Info` -> `TimecodeScale`.
    let mut cur = seg_offset as usize;
    while cur < segment_end {
        let Some((id, id_len)) = read_ebml_id(&init_bytes[cur..segment_end]) else {
            break;
        };
        let Some((size_opt, sz_len)) = read_ebml_size(&init_bytes[cur + id_len..segment_end]) else {
            break;
        };
        let payload_start = cur + id_len + sz_len;
        let Some(sz) = size_opt else {
            break;
        };
        let payload_end = payload_start.saturating_add(sz as usize);
        if payload_end > segment_end {
            break;
        }
        if id == EBML_ID_INFO {
            let mut icur = payload_start;
            while icur < payload_end {
                let Some((iid, i_id_len)) = read_ebml_id(&init_bytes[icur..payload_end]) else {
                    break;
                };
                let Some((isz_opt, i_sz_len)) =
                    read_ebml_size(&init_bytes[icur + i_id_len..payload_end])
                else {
                    break;
                };
                let ipay = icur + i_id_len + i_sz_len;
                let Some(isz) = isz_opt else {
                    break;
                };
                let iend = ipay.saturating_add(isz as usize);
                if iend > payload_end {
                    break;
                }
                if iid == EBML_ID_TIMECODE_SCALE {
                    if let Some(scale) = read_ebml_uint(&init_bytes[ipay..iend]).filter(|&s| s > 0)
                    {
                        timecode_scale = scale;
                    }
                    break;
                }
                icur = iend;
            }
            break;
        }
        cur = payload_end;
    }

    Some((seg_offset, timecode_scale))
}

fn parse_webm_cues(
    data: &[u8],
    init_range: Option<(u64, u64)>,
    idx_start: usize,
    idx_end_excl: usize,
    content_length: Option<u64>,
    duration_seconds: i64,
) -> Option<Vec<IndexedSegment>> {
    let init_end_excl = init_range
        .map(|(_, e)| (e.saturating_add(1) as usize).min(data.len()))
        .unwrap_or(idx_start.min(data.len()));
    let (segment_data_offset, timecode_scale) =
        parse_webm_segment_header(&data[..init_end_excl])?;

    let cues_slice = &data[idx_start..idx_end_excl];
    let (cues_id, id_len) = read_ebml_id(cues_slice)?;
    if cues_id != EBML_ID_CUES {
        return None;
    }
    let (cues_size_opt, sz_len) = read_ebml_size(&cues_slice[id_len..])?;
    let cues_body_start = id_len + sz_len;
    let cues_body_end = cues_size_opt
        .map(|s| cues_body_start.saturating_add(s as usize).min(cues_slice.len()))
        .unwrap_or(cues_slice.len());

    let mut raw_cues: Vec<(u64, i64)> = Vec::new(); // (abs_byte_offset, start_ms)
    let mut cur = cues_body_start;

    while cur < cues_body_end {
        let Some((el_id, el_id_len)) = read_ebml_id(&cues_slice[cur..cues_body_end]) else {
            break;
        };
        let Some((el_sz_opt, el_sz_len)) =
            read_ebml_size(&cues_slice[cur + el_id_len..cues_body_end])
        else {
            break;
        };
        let body_start = cur + el_id_len + el_sz_len;
        let Some(el_sz) = el_sz_opt else {
            break;
        };
        let body_end = body_start.saturating_add(el_sz as usize);
        if body_end > cues_body_end {
            break;
        }

        if el_id == EBML_ID_CUE_POINT {
            let mut cue_time: Option<u64> = None;
            let mut cluster_pos: Option<u64> = None;
            let mut cp = body_start;

            while cp < body_end {
                let Some((cid, cid_len)) = read_ebml_id(&cues_slice[cp..body_end]) else {
                    break;
                };
                let Some((csz_opt, csz_len)) = read_ebml_size(&cues_slice[cp + cid_len..body_end])
                else {
                    break;
                };
                let cpay = cp + cid_len + csz_len;
                let Some(csz) = csz_opt else {
                    break;
                };
                let cend = cpay.saturating_add(csz as usize);
                if cend > body_end {
                    break;
                }

                if cid == EBML_ID_CUE_TIME {
                    cue_time = read_ebml_uint(&cues_slice[cpay..cend]);
                } else if cid == EBML_ID_CUE_TRACK_POSITIONS && cluster_pos.is_none() {
                    let mut tp = cpay;
                    while tp < cend {
                        let Some((tid, tid_len)) = read_ebml_id(&cues_slice[tp..cend]) else {
                            break;
                        };
                        let Some((tsz_opt, tsz_len)) =
                            read_ebml_size(&cues_slice[tp + tid_len..cend])
                        else {
                            break;
                        };
                        let tpay = tp + tid_len + tsz_len;
                        let Some(tsz) = tsz_opt else {
                            break;
                        };
                        let tend = tpay.saturating_add(tsz as usize);
                        if tend > cend {
                            break;
                        }
                        if tid == EBML_ID_CUE_CLUSTER_POSITION {
                            cluster_pos = read_ebml_uint(&cues_slice[tpay..tend]);
                            break;
                        }
                        tp = tend;
                    }
                }
                cp = cend;
            }

            if let (Some(ct), Some(pos)) = (cue_time, cluster_pos) {
                let abs_byte = segment_data_offset.saturating_add(pos);
                let start_ms =
                    ((u128::from(ct).saturating_mul(u128::from(timecode_scale))) / 1_000_000) as i64;
                raw_cues.push((abs_byte, start_ms));
            }
        }

        cur = body_end;
    }

    if raw_cues.is_empty() {
        return None;
    }

    raw_cues.sort_unstable_by_key(|&(b, _)| b);
    raw_cues.dedup_by_key(|x| x.0);

    let total_ms = duration_seconds.max(1).saturating_mul(1000);
    let mut segments = Vec::with_capacity(raw_cues.len());
    for i in 0..raw_cues.len() {
        let (start_byte, start_ms) = raw_cues[i];
        let end_byte = if i + 1 < raw_cues.len() {
            raw_cues[i + 1].0
        } else {
            content_length
                .filter(|&cl| cl > start_byte)
                .unwrap_or_else(|| start_byte.saturating_add(1))
        };
        let duration_ms = if i + 1 < raw_cues.len() {
            raw_cues[i + 1].1.saturating_sub(start_ms).max(1)
        } else {
            total_ms.saturating_sub(start_ms).max(1)
        };
        segments.push(IndexedSegment {
            start_byte,
            end_byte,
            start_ms,
            duration_ms,
            sequence_number: (i + 1) as i32,
        });
    }

    Some(segments)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_test_sidx_v0(
        prefix_len: usize,
        timescale: u32,
        earliest_pts: u32,
        first_offset: u32,
        refs: &[(u32, u32)],
    ) -> (Vec<u8>, (u64, u64)) {
        let mut buf = vec![0u8; prefix_len];
        let idx_start = buf.len();
        let box_size = 8 + 4 + 4 + 4 + 4 + 4 + 4 + refs.len() * 12;
        buf.extend_from_slice(&(box_size as u32).to_be_bytes());
        buf.extend_from_slice(b"sidx");
        buf.extend_from_slice(&[0, 0, 0, 0]); // version=0, flags=0
        buf.extend_from_slice(&1u32.to_be_bytes()); // reference_ID
        buf.extend_from_slice(&timescale.to_be_bytes());
        buf.extend_from_slice(&earliest_pts.to_be_bytes());
        buf.extend_from_slice(&first_offset.to_be_bytes());
        buf.extend_from_slice(&0u16.to_be_bytes()); // reserved
        buf.extend_from_slice(&(refs.len() as u16).to_be_bytes());
        for &(size, dur) in refs {
            buf.extend_from_slice(&size.to_be_bytes());
            buf.extend_from_slice(&dur.to_be_bytes());
            buf.extend_from_slice(&0x9000_0000u32.to_be_bytes()); // SAP
        }
        let idx_end = (buf.len() - 1) as u64;
        (buf, (idx_start as u64, idx_end))
    }

    #[test]
    fn parses_mp4_sidx_and_resolves_vbr_seeks_exactly() {
        // Simulate a wildly VBR 4K video: seg 1 = 1 MB (5s), seg 2 = 20 MB (5s), seg 3 = 3 MB (5s).
        let (header, index_range) = build_test_sidx_v0(
            700,
            90_000,
            0,
            0,
            &[
                (1_000_000, 450_000),  // 0..5s
                (20_000_000, 450_000), // 5..10s
                (3_000_000, 450_000),  // 10..15s
            ],
        );
        let first_media = index_range.1 + 1;
        let index = SegmentIndex::parse(
            &header,
            "video/mp4; codecs=\"av01.0.12M.08\"",
            Some((0, 699)),
            Some(index_range),
            Some(first_media + 24_000_000),
            15,
        )
        .expect("parse sidx");

        assert_eq!(index.len(), 3);
        let seg1 = index.lookup_by_byte(first_media).expect("seg1");
        assert_eq!(seg1.start_ms, 0);
        assert_eq!(seg1.duration_ms, 5_000);
        assert_eq!(seg1.sequence_number, 1);

        let seg2 = index.lookup_by_byte(first_media + 1_000_000).expect("seg2");
        assert_eq!(seg2.start_ms, 5_000);
        assert_eq!(seg2.sequence_number, 2);

        // Linear scaling for byte offset (first_media + 21_000_000) / 24_000_000 * 15s = 13.1s (WRONG!).
        // sidx resolves it to the exact start of segment 3: 10_000 ms!
        let seg3 = index.lookup_by_byte(first_media + 21_000_000).expect("seg3");
        assert_eq!(seg3.start_ms, 10_000);
        assert_eq!(seg3.sequence_number, 3);
    }

    fn ebml_vint_size(val: usize) -> Vec<u8> {
        assert!(val < 127);
        vec![(val as u8) | 0x80]
    }

    fn ebml_el(id: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(id);
        out.extend_from_slice(&ebml_vint_size(payload.len()));
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn parses_webm_cues_with_segment_offset_and_timecode_scale() {
        // Build minimal EBML header + Segment(unknown size) + Info(TimecodeScale=1_000_000) + Cues.
        let mut buf = Vec::new();
        buf.extend_from_slice(&ebml_el(&[0x1A, 0x45, 0xDF, 0xA3], &[0x42, 0x86, 0x81, 0x01]));
        // Segment header with unknown size (0x01 FF FF FF FF FF FF FF)
        buf.extend_from_slice(&[0x18, 0x53, 0x80, 0x67]);
        buf.extend_from_slice(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
        let seg_data_offset = buf.len() as u64;

        // Info -> TimecodeScale = 1_000_000 (0x0F4240)
        let ts_el = ebml_el(&[0x2A, 0xD7, 0xB1], &[0x0F, 0x42, 0x40]);
        buf.extend_from_slice(&ebml_el(&[0x15, 0x49, 0xA9, 0x66], &ts_el));
        let init_end = (buf.len() - 1) as u64;

        // Cues containing 2 CuePoints:
        //   t = 0ms -> cluster_pos = 1000
        //   t = 5001ms (0x1389) -> cluster_pos = 15_000_000 (0xE4E1C0)
        let cp1_pos = ebml_el(&[0xF1], &[0x03, 0xE8]); // 1000
        let cp1_tp = ebml_el(&[0xB7], &cp1_pos);
        let mut cp1_body = ebml_el(&[0xB3], &[0x00]); // 0ms
        cp1_body.extend_from_slice(&cp1_tp);
        let cp1 = ebml_el(&[0xBB], &cp1_body);

        let cp2_pos = ebml_el(&[0xF1], &[0xE4, 0xE1, 0xC0]); // 15_000_000
        let cp2_tp = ebml_el(&[0xB7], &cp2_pos);
        let mut cp2_body = ebml_el(&[0xB3], &[0x13, 0x89]); // 5001ms
        cp2_body.extend_from_slice(&cp2_tp);
        let cp2 = ebml_el(&[0xBB], &cp2_body);

        let mut cues_body = Vec::new();
        cues_body.extend_from_slice(&cp1);
        cues_body.extend_from_slice(&cp2);
        let idx_start = buf.len() as u64;
        buf.extend_from_slice(&ebml_el(&[0x1C, 0x53, 0xBB, 0x6B], &cues_body));
        let idx_end = (buf.len() - 1) as u64;

        let index = SegmentIndex::parse(
            &buf,
            "video/webm; codecs=\"vp9\"",
            Some((0, init_end)),
            Some((idx_start, idx_end)),
            Some(seg_data_offset + 25_000_000),
            10,
        )
        .expect("parse webm cues");

        assert_eq!(index.len(), 2);
        let s1 = index.lookup_by_byte(seg_data_offset + 1000).expect("s1");
        assert_eq!(s1.start_ms, 0);
        assert_eq!(s1.duration_ms, 5001);

        let s2 = index
            .lookup_by_byte(seg_data_offset + 15_000_000)
            .expect("s2");
        assert_eq!(s2.start_ms, 5001);
        assert_eq!(s2.end_byte, seg_data_offset + 25_000_000);
        assert_eq!(s2.sequence_number, 2);
    }
}
