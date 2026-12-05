//! An upper bound on how much audio a file can decode to, read from the
//! compressed frames themselves rather than from a header's or the WebView's
//! estimate (a variable-bitrate MP3 without a seek header, or a crafted file,
//! can claim minutes while holding hours).
//!
//! Every format's decoder emits at most one frame or packet per position where
//! a valid frame header starts. Counting the samples of *every* such position,
//! including ones a decoder would skip as false matches, therefore over-counts
//! slightly but can never under-count, however the file is built.

/// Longest the recording can decode to, in seconds; `None` for formats this
/// does not understand (the caller then treats the length as unknown).
pub fn longest_seconds(bytes: &[u8]) -> Option<f64> {
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        return wav(bytes);
    }
    if bytes.starts_with(b"fLaC") {
        return flac(bytes);
    }
    if bytes.starts_with(b"OggS") {
        return ogg(bytes);
    }
    if bytes.starts_with(b"ID3") || mp3_header(bytes).is_some() {
        return Some(mp3(bytes));
    }
    None
}

/// Uncompressed WAV: every byte after the `data` chunk header is at most
/// `1 / block_align` of a frame, whatever the chunk claims its size is.
fn wav(bytes: &[u8]) -> Option<f64> {
    let mut at = 12usize;
    let mut format = None;
    while let Some(header) = bytes.get(at..at.checked_add(8)?) {
        let size = u32::from_le_bytes(header[4..8].try_into().ok()?) as usize;
        let body = at + 8;
        match &header[..4] {
            b"fmt " => {
                let fmt = bytes.get(body..body + 16)?;
                let tag = u16::from_le_bytes([fmt[0], fmt[1]]);
                let rate = u32::from_le_bytes(fmt[4..8].try_into().ok()?);
                let align = u16::from_le_bytes([fmt[12], fmt[13]]);
                // PCM, IEEE float or extensible (which wraps one of them);
                // compressed WAV codecs are not bounded by their byte count.
                if !matches!(tag, 1 | 3 | 0xFFFE) || rate == 0 || align == 0 {
                    return None;
                }
                format = Some((rate, align));
            }
            b"data" => {
                let (rate, align) = format?;
                let frames = (bytes.len() - body) / usize::from(align);
                return Some(frames as f64 / f64::from(rate));
            }
            _ => {}
        }
        at = body.checked_add(size)?.checked_add(size & 1)?;
    }
    None
}

/// Samples and sample rate of the MPEG audio frame header at the start of
/// `bytes`. Free-format frames (bitrate index 0) count too: their length is
/// unknown, but the bound does not need it.
fn mp3_header(bytes: &[u8]) -> Option<(u32, u32)> {
    let [a, b, c, ..] = *bytes else { return None };
    if a != 0xFF || b & 0xE0 != 0xE0 {
        return None;
    }
    let version = (b >> 3) & 3; // 0: 2.5, 1: reserved, 2: MPEG-2, 3: MPEG-1
    let layer = (b >> 1) & 3; // 0: reserved, 1: III, 2: II, 3: I
    let rate_index = (c >> 2) & 3;
    if version == 1 || layer == 0 || c >> 4 == 15 || rate_index == 3 {
        return None;
    }
    let base = [44_100, 48_000, 32_000][usize::from(rate_index)];
    let rate = match version {
        3 => base,
        2 => base / 2,
        _ => base / 4,
    };
    let samples = match (layer, version) {
        (3, _) => 384,
        (1, 2 | 0) => 576,
        _ => 1152,
    };
    Some((samples, rate))
}

fn mp3(bytes: &[u8]) -> f64 {
    (0..bytes.len())
        .filter_map(|at| mp3_header(&bytes[at..]))
        .map(|(samples, rate)| f64::from(samples) / f64::from(rate))
        .sum()
}

/// FLAC: the sum of the block sizes of every frame header with a valid sync
/// code and CRC-8, at the stream's own sample rate (decoders reject a header
/// whose CRC does not match).
fn flac(bytes: &[u8]) -> Option<f64> {
    // STREAMINFO is always the first metadata block.
    let info = bytes.get(8..42)?;
    let rate = (u32::from(info[10]) << 12) | (u32::from(info[11]) << 4) | u32::from(info[12] >> 4);
    if rate == 0 {
        return None;
    }
    let samples: u64 = (0..bytes.len().saturating_sub(1))
        .filter(|&at| bytes[at] == 0xFF && bytes[at + 1] & 0xFE == 0xF8)
        .filter_map(|at| flac_block(&bytes[at..]))
        .map(u64::from)
        .sum();
    Some(samples as f64 / f64::from(rate))
}

/// Block size of the FLAC frame header at the start of `bytes`, if it is one.
fn flac_block(bytes: &[u8]) -> Option<u32> {
    let head = bytes.get(..4)?;
    let (size_code, rate_code) = (head[2] >> 4, head[2] & 0x0F);
    let (channels, depth) = (head[3] >> 4, (head[3] >> 1) & 7);
    if size_code == 0 || rate_code == 15 || channels > 10 || depth == 3 || head[3] & 1 != 0 {
        return None;
    }
    // The frame or sample number, UTF-8 style: a leading byte then 0–6
    // continuation bytes.
    let lead = *bytes.get(4)?;
    let extra = match lead.leading_ones() {
        0 => 0,
        n @ 2..=7 => n as usize - 1,
        _ => return None,
    };
    let mut at = 5;
    for _ in 0..extra {
        if bytes.get(at)? & 0xC0 != 0x80 {
            return None;
        }
        at += 1;
    }
    let block = match size_code {
        1 => 192,
        2..=5 => 576 << (size_code - 2),
        6 => {
            at += 1;
            u32::from(*bytes.get(at - 1)?) + 1
        }
        7 => {
            at += 2;
            u32::from(u16::from_be_bytes([
                *bytes.get(at - 2)?,
                *bytes.get(at - 1)?,
            ])) + 1
        }
        _ => 256 << (size_code - 8),
    };
    at += match rate_code {
        12 => 1,
        13 | 14 => 2,
        _ => 0,
    };
    let crc = *bytes.get(at)?;
    (crc8(bytes.get(..at)?) == crc).then_some(block)
}

fn crc8(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |mut crc, byte| {
        crc ^= byte;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
        crc
    })
}

/// Ogg Opus or Vorbis: every page, every packet that starts in it. Checksums
/// are not required, since a decoder that skips them would play the page. Opus packets state their own duration (at most 120 ms);
/// a Vorbis audio packet yields at most half the long block size.
fn ogg(bytes: &[u8]) -> Option<f64> {
    let head = &bytes[..bytes.len().min(4096)];
    let find = |magic: &[u8]| head.windows(magic.len()).position(|w| w == magic);
    let vorbis = match (find(b"OpusHead"), find(b"\x01vorbis")) {
        (Some(_), _) => None,
        (None, Some(at)) => {
            // "\x01vorbis", version (4), channels (1), rate (4), three bitrates
            // (12), then the short and long block sizes as two log2 nibbles.
            let rate = u32::from_le_bytes(head.get(at + 12..at + 16)?.try_into().ok()?);
            let long = 1u32 << (head.get(at + 28)? >> 4);
            if rate == 0 {
                return None;
            }
            Some((rate, long))
        }
        (None, None) => return None,
    };
    let mut seconds = 0.0;
    for at in 0..bytes.len().saturating_sub(27) {
        if &bytes[at..at + 4] != b"OggS" {
            continue;
        }
        let Some(packets) = ogg_page(&bytes[at..]) else {
            continue;
        };
        for packet in packets {
            seconds += match vorbis {
                // Header packets have an odd type byte.
                Some((rate, long)) if packet.first().is_some_and(|b| b & 1 == 0) => {
                    f64::from(long / 2) / f64::from(rate)
                }
                Some(_) => 0.0,
                None => opus_ms(packet) / 1000.0,
            };
        }
    }
    Some(seconds)
}

/// The starts of the packets that begin on the page at the start of `bytes`
/// (each slice runs to the end of the page), or `None` if it is not a page.
fn ogg_page(bytes: &[u8]) -> Option<Vec<&[u8]>> {
    if *bytes.get(4)? != 0 {
        return None;
    }
    let segments = usize::from(*bytes.get(26)?);
    let table = bytes.get(27..27 + segments)?;
    let length = 27 + segments + table.iter().map(|&s| usize::from(s)).sum::<usize>();
    let page = bytes.get(..length)?;
    let body = &page[27 + segments..];
    // A page that continues a packet from the previous page does not start it.
    let mut starting = page[5] & 1 == 0;
    let (mut offset, mut packets) = (0usize, Vec::new());
    for &lacing in table {
        if starting {
            packets.push(&body[offset..]);
            starting = false;
        }
        offset += usize::from(lacing);
        if lacing < 255 {
            starting = true;
        }
    }
    Some(packets)
}

/// Duration of one Opus packet from its TOC byte (RFC 6716 §3.1), capped at
/// the format's 120 ms; the identification and comment headers count as 0.
fn opus_ms(packet: &[u8]) -> f64 {
    if packet.starts_with(b"OpusHead") || packet.starts_with(b"OpusTags") {
        return 0.0;
    }
    let Some(&toc) = packet.first() else {
        return 0.0;
    };
    let config = usize::from(toc >> 3);
    let frame = match config {
        0..=11 => [10.0, 20.0, 40.0, 60.0][config % 4],
        12..=15 => [10.0, 20.0][config % 2],
        _ => [2.5, 5.0, 10.0, 20.0][config % 4],
    };
    let frames = match toc & 3 {
        0 => 1.0,
        1 | 2 => 2.0,
        _ => f64::from(packet.get(1).map_or(0, |m| m & 0x3F)),
    };
    (frame * frames).min(120.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ogg_page_bytes(continued: bool, packets: &[&[u8]]) -> Vec<u8> {
        let mut table = Vec::new();
        let mut body = Vec::new();
        for packet in packets {
            let mut left = packet.len();
            while left >= 255 {
                table.push(255);
                left -= 255;
            }
            table.push(left as u8);
            body.extend_from_slice(packet);
        }
        let mut page = b"OggS\0".to_vec();
        page.push(u8::from(continued));
        page.extend([0; 20]);
        page.push(table.len() as u8);
        page.extend(&table);
        page.extend(&body);
        page
    }

    #[test]
    fn wav_length_follows_the_bytes_not_the_declared_size() {
        let bytes = super::super::wav(&vec![0.0; 48_000], 48_000);
        assert_eq!(longest_seconds(&bytes), Some(1.0));
        // A data chunk that claims to be tiny still counts every byte after it.
        let mut lying = bytes.clone();
        lying[40..44].copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(longest_seconds(&lying), Some(1.0));
        // Compressed WAV (ADPCM) is not bounded by its size.
        let mut adpcm = bytes;
        adpcm[20] = 2;
        assert_eq!(longest_seconds(&adpcm), None);
    }

    #[test]
    fn mp3_counts_every_frame_whatever_the_bitrate_claims() {
        // MPEG-1 Layer III, 128 kbit/s, 44.1 kHz: 417-byte frames of 1152 samples.
        let mut frame = vec![0u8; 417];
        frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x64]);
        let honest: Vec<u8> = frame.repeat(100);
        let expected = 100.0 * 1152.0 / 44_100.0;
        assert!((longest_seconds(&honest).unwrap() - expected).abs() < 1e-9);
        // An 8 kbit/s MPEG-2.5 stream (72-byte frames, 576 samples at 8 kHz)
        // packs ~8 s into 8 KB; each frame is counted.
        let mut small = [0u8; 72];
        small[..4].copy_from_slice(&[0xFF, 0xE3, 0x18, 0x00]);
        let tiny = small.repeat(111);
        assert!((longest_seconds(&tiny).unwrap() - 111.0 * 0.072).abs() < 1e-9);
        // An ID3 tag in front does not hide the frames.
        let mut tagged = b"ID3\x04\0\0\0\0\0\x0a".to_vec();
        tagged.extend([0; 10]);
        tagged.extend(&honest);
        assert!((longest_seconds(&tagged).unwrap() - expected).abs() < 1e-9);
    }

    #[test]
    fn flac_sums_block_sizes_of_frames_with_a_valid_crc() {
        let mut bytes = b"fLaC\x80\0\0\x22".to_vec();
        let mut info = [0u8; 34];
        // 44.1 kHz (0x0AC44 in 20 bits), one channel, 16 bits.
        info[10] = 0x0A;
        info[11] = 0xC4;
        info[12] = 0x40;
        bytes.extend(info);
        for n in 0..10u8 {
            // 4096-sample blocks (code 12), rate from STREAMINFO, mono, 16-bit.
            let mut header = vec![0xFF, 0xF8, 0xC0, 0x08, n];
            header.push(crc8(&header));
            bytes.extend(header);
            bytes.extend([0u8; 64]);
        }
        let expected = 10.0 * 4096.0 / 44_100.0;
        assert!((longest_seconds(&bytes).unwrap() - expected).abs() < 1e-9);
        // A sync code without a matching CRC is not a frame.
        bytes.extend([0xFF, 0xF8, 0xC0, 0x08, 0x00, 0x00]);
        assert!((longest_seconds(&bytes).unwrap() - expected).abs() < 1e-9);
    }

    #[test]
    fn opus_reads_each_packet_duration() {
        let mut head = b"OpusHead\x01\x02".to_vec();
        head.extend([0; 9]);
        let mut bytes = ogg_page_bytes(false, &[&head]);
        bytes.extend(ogg_page_bytes(false, &[b"OpusTags\0\0\0\0\0\0\0\0"]));
        // 20 ms CELT packets (config 31, one frame), 50 of them per page.
        let packet = [0xF8u8, 1, 2, 3];
        let audio: Vec<&[u8]> = vec![&packet; 50];
        bytes.extend(ogg_page_bytes(false, &audio));
        // Code 3 with 6 frames of 20 ms is 120 ms.
        bytes.extend(ogg_page_bytes(false, &[&[0xFB, 6, 0]]));
        assert!((longest_seconds(&bytes).unwrap() - 1.12).abs() < 1e-9);
        // A page cut short is not a page.
        let mut cut = ogg_page_bytes(false, &audio);
        cut.truncate(cut.len() - 1);
        bytes.extend(cut);
        assert!((longest_seconds(&bytes).unwrap() - 1.12).abs() < 1e-9);
        // A page that only continues a packet starts none.
        let continued = ogg_page_bytes(true, &[&packet]);
        assert_eq!(ogg_page(&continued).unwrap().len(), 0);
    }

    #[test]
    fn vorbis_counts_half_a_long_block_per_audio_packet() {
        let mut ident = b"\x01vorbis\0\0\0\0\x01".to_vec();
        ident.extend(44_100u32.to_le_bytes());
        ident.extend([0; 12]);
        ident.push(0xB8); // short 256, long 2048
        ident.push(1);
        let mut bytes = ogg_page_bytes(false, &[&ident]);
        let audio = [0u8, 9, 9];
        let packets: Vec<&[u8]> = vec![&audio; 100];
        bytes.extend(ogg_page_bytes(false, &packets));
        let expected = 100.0 * 1024.0 / 44_100.0;
        assert!((longest_seconds(&bytes).unwrap() - expected).abs() < 1e-9);
    }

    #[test]
    fn other_formats_are_unknown() {
        assert_eq!(longest_seconds(b"\0\0\0\x20ftypM4A "), None);
        assert_eq!(longest_seconds(b""), None);
    }
}
