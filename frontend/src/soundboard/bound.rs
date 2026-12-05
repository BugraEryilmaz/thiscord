//! What a picked file can decode to, read from the compressed frames themselves
//! rather than from a header's or the WebView's estimate (a variable-bitrate MP3
//! without a seek header, or a crafted file, can claim minutes while holding
//! hours).
//!
//! The format is decided the way a decoder decides it, from the start of the
//! file only: a WAV, FLAC or Ogg signature at offset 0 (Ogg also needs its codec
//! header in the first packet of the first page), or a chain of MPEG audio
//! frames right at the start or right after the ID3v2 tags. Anything else,
//! including an ID3 tag followed by other audio (such as AAC) and an Ogg file
//! with more than one logical stream, is unknown and never decoded.
//!
//! Within a recognised format, every decoder emits at most one frame or packet
//! per position where a valid frame header starts. Counting the samples of
//! *every* such position, including ones a decoder would skip as false matches,
//! therefore over-counts slightly but never under-counts.

/// Upper bound on what a file decodes to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bound {
    /// Longest the recording can be, in seconds.
    pub seconds: f64,
    /// Most sample frames the decoder produces at the file's own rate, before
    /// any resampling (the buffer a WebView decodes into first).
    pub frames: f64,
    /// Channels the decoder produces.
    pub channels: u16,
}

/// `None` for formats this does not recognise with certainty (the caller then
/// treats the length as unknown and does not decode).
pub fn bound(bytes: &[u8]) -> Option<Bound> {
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        return wav(bytes);
    }
    if bytes.starts_with(b"fLaC") {
        return flac(bytes);
    }
    if bytes.starts_with(b"OggS") {
        return ogg(bytes);
    }
    mp3(bytes)
}

/// Uncompressed WAV: every byte after the `data` chunk header is at most
/// `1 / block_align` of a frame, whatever the chunk claims its size is.
fn wav(bytes: &[u8]) -> Option<Bound> {
    let mut at = 12usize;
    let mut format = None;
    while let Some(header) = bytes.get(at..at.checked_add(8)?) {
        let size = u32::from_le_bytes(header[4..8].try_into().ok()?) as usize;
        let body = at + 8;
        match &header[..4] {
            // A second format chunk is ambiguous (decoders differ in which
            // one they use), so the file is unknown.
            b"fmt " if format.is_some() => return None,
            b"fmt " => {
                let fmt = bytes.get(body..body + 16)?;
                let tag = u16::from_le_bytes([fmt[0], fmt[1]]);
                let channels = u16::from_le_bytes([fmt[2], fmt[3]]);
                let rate = u32::from_le_bytes(fmt[4..8].try_into().ok()?);
                let align = u16::from_le_bytes([fmt[12], fmt[13]]);
                let bits = u16::from_le_bytes([fmt[14], fmt[15]]);
                // Extensible wraps another format, named by the first two
                // bytes of its sub-format GUID.
                let tag = if tag == 0xFFFE {
                    let sub = bytes.get(body + 24..body + 26)?;
                    u16::from_le_bytes([sub[0], sub[1]])
                } else {
                    tag
                };
                // PCM or IEEE float only; compressed WAV codecs are not
                // bounded by their byte count. Decoders size a frame from the
                // sample format, so a block alignment that disagrees with it
                // (which would shrink the count) makes the file unknown.
                let sized = match tag {
                    1 => matches!(bits, 8 | 16 | 24 | 32),
                    3 => matches!(bits, 32 | 64),
                    _ => false,
                };
                if !sized
                    || rate == 0
                    || channels == 0
                    || u32::from(align) != u32::from(channels) * u32::from(bits / 8)
                {
                    return None;
                }
                format = Some((rate, align, channels));
            }
            b"data" => {
                let (rate, align, channels) = format?;
                let frames = (bytes.len() - body) / usize::from(align);
                return Some(Bound {
                    seconds: frames as f64 / f64::from(rate),
                    frames: frames as f64,
                    channels,
                });
            }
            _ => {}
        }
        at = body.checked_add(size)?.checked_add(size & 1)?;
    }
    None
}

/// An MPEG audio frame header: samples, sample rate and frame length in
/// bytes (`None` for free-format frames, whose length is not in the header).
struct Frame {
    samples: u32,
    rate: u32,
    length: Option<usize>,
}

fn mp3_header(bytes: &[u8]) -> Option<Frame> {
    let [a, b, c, ..] = *bytes else { return None };
    if a != 0xFF || b & 0xE0 != 0xE0 {
        return None;
    }
    let version = (b >> 3) & 3; // 0: 2.5, 1: reserved, 2: MPEG-2, 3: MPEG-1
    let layer = (b >> 1) & 3; // 0: reserved, 1: III, 2: II, 3: I
    let bitrate_index = usize::from(c >> 4);
    let rate_index = (c >> 2) & 3;
    if version == 1 || layer == 0 || bitrate_index == 15 || rate_index == 3 {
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
    // kbit/s by (version, layer); index 0 is free format.
    let kbps: [u32; 15] = match (version == 3, layer) {
        (true, 3) => [
            0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
        ],
        (true, 2) => [
            0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
        ],
        (true, _) => [
            0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
        ],
        (false, 3) => [
            0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
        ],
        (false, _) => [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
    };
    let padding = u32::from((c >> 1) & 1);
    let bits = kbps[bitrate_index] * 1000;
    let length = (bits > 0).then(|| {
        if layer == 3 {
            (12 * bits / rate + padding) * 4
        } else {
            samples / 8 * bits / rate + padding
        }
    });
    Some(Frame {
        samples,
        rate,
        length: length.map(|l| l as usize),
    })
}

/// Frames in a row that make a file MP3, as decoders require before they
/// trust a sync word.
const MP3_CHAIN: usize = 3;

/// MP3: ID3v2 tags (skipped by their own sizes), then a chain of frames that
/// each start where the previous one ends. The bound counts every frame header
/// anywhere in the file.
fn mp3(bytes: &[u8]) -> Option<Bound> {
    let mut at = 0usize;
    while bytes.get(at..)?.starts_with(b"ID3") {
        let tag = bytes.get(at..at + 10)?;
        if tag[6..10].iter().any(|b| b & 0x80 != 0) {
            return None;
        }
        let size = tag[6..10]
            .iter()
            .fold(0usize, |size, b| (size << 7) | usize::from(*b));
        let footer = if tag[5] & 0x10 != 0 { 10 } else { 0 };
        at += 10 + size + footer;
    }
    let mut next = at;
    for _ in 0..MP3_CHAIN {
        if next == bytes.len() && next > at {
            break; // a short file that ends right after its last frame
        }
        next += mp3_header(bytes.get(next..)?)?.length?;
    }
    let (mut seconds, mut frames) = (0.0, 0.0);
    for frame in (0..bytes.len()).filter_map(|at| mp3_header(&bytes[at..])) {
        seconds += f64::from(frame.samples) / f64::from(frame.rate);
        frames += f64::from(frame.samples);
    }
    Some(Bound {
        seconds,
        frames,
        channels: 2,
    })
}

/// FLAC: every frame header with a valid sync code and CRC-8 counts (decoders
/// reject a header whose CRC does not match). A frame header may state its own
/// sample rate and channel layout, which a crafted file can make disagree with
/// STREAMINFO, and decoders differ in which one they follow. So each frame
/// counts its block at the lower of the two rates (the longer duration), and
/// the channel count is the largest either states: an upper bound whichever
/// one the decoder uses.
fn flac(bytes: &[u8]) -> Option<Bound> {
    // STREAMINFO is always the first metadata block (type 0, 34 bytes).
    if bytes.get(4)? & 0x7F != 0 || bytes.get(5..8)? != [0, 0, 34] {
        return None;
    }
    let info = bytes.get(8..42)?;
    let rate = (u32::from(info[10]) << 12) | (u32::from(info[11]) << 4) | u32::from(info[12] >> 4);
    let channels = u16::from((info[12] >> 1) & 0x07) + 1;
    if rate == 0 {
        return None;
    }
    let (mut seconds, mut frames, mut most) = (0.0, 0.0, channels);
    for frame in (0..bytes.len().saturating_sub(1))
        .filter(|&at| bytes[at] == 0xFF && bytes[at + 1] & 0xFE == 0xF8)
        .filter_map(|at| flac_frame(&bytes[at..]))
    {
        let own = frame.rate.filter(|&own| own > 0).unwrap_or(rate);
        seconds += f64::from(frame.block) / f64::from(own.min(rate));
        frames += f64::from(frame.block);
        most = most.max(frame.channels);
    }
    Some(Bound {
        seconds,
        frames,
        channels: most,
    })
}

/// A FLAC frame header: its block size, the sample rate it states (`None`:
/// STREAMINFO's) and its channel count.
struct FlacFrame {
    block: u32,
    rate: Option<u32>,
    channels: u16,
}

/// The FLAC frame header at the start of `bytes`, if it is one.
fn flac_frame(bytes: &[u8]) -> Option<FlacFrame> {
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
    let rate = match rate_code {
        0 => None,
        1 => Some(88_200),
        2 => Some(176_400),
        3 => Some(192_000),
        4 => Some(8_000),
        5 => Some(16_000),
        6 => Some(22_050),
        7 => Some(24_000),
        8 => Some(32_000),
        9 => Some(44_100),
        10 => Some(48_000),
        11 => Some(96_000),
        12 => {
            at += 1;
            Some(u32::from(*bytes.get(at - 1)?) * 1000)
        }
        _ => {
            at += 2;
            let value = u32::from(u16::from_be_bytes([
                *bytes.get(at - 2)?,
                *bytes.get(at - 1)?,
            ]));
            Some(if rate_code == 13 { value } else { value * 10 })
        }
    };
    let crc = *bytes.get(at)?;
    (crc8(bytes.get(..at)?) == crc).then_some(FlacFrame {
        block,
        rate,
        // 0–7: that many channels plus one; 8–10: stereo decorrelation.
        channels: if channels < 8 {
            u16::from(channels) + 1
        } else {
            2
        },
    })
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

/// Ogg Opus or Vorbis with a single logical stream: the first page must begin
/// it (BOS) with the codec's identification header as its first packet, and
/// every page must carry that stream's serial number (a second stream, chained
/// or multiplexed, could be another codec). Every page and every packet that
/// starts in it counts; checksums are not required, since a decoder that skips
/// them would play the page. Opus packets state their own duration (at most
/// 120 ms); a Vorbis audio packet yields at most half the long block size.
fn ogg(bytes: &[u8]) -> Option<Bound> {
    if bytes.get(5)? & 2 == 0 {
        return None;
    }
    let serial = bytes.get(14..18)?;
    let first = *ogg_page(bytes)?.first()?;
    let (vorbis, channels) = if first.starts_with(b"OpusHead") {
        (None, *first.get(9)?)
    } else if first.starts_with(b"\x01vorbis") {
        // "\x01vorbis", version (4), channels (1), rate (4), three bitrates
        // (12), then the short and long block sizes as two log2 nibbles.
        let rate = u32::from_le_bytes(first.get(12..16)?.try_into().ok()?);
        let long = 1u32 << (first.get(28)? >> 4);
        if rate == 0 {
            return None;
        }
        (Some((rate, long)), *first.get(11)?)
    } else {
        return None;
    };
    if channels == 0 {
        return None;
    }
    let (mut seconds, mut frames) = (0.0, 0.0);
    for at in 0..bytes.len().saturating_sub(27) {
        if &bytes[at..at + 4] != b"OggS" {
            continue;
        }
        let Some(packets) = ogg_page(&bytes[at..]) else {
            continue;
        };
        if &bytes[at + 14..at + 18] != serial {
            return None;
        }
        for packet in packets {
            let (rate, count) = match vorbis {
                // Header packets have an odd type byte.
                Some((rate, long)) if packet.first().is_some_and(|b| b & 1 == 0) => {
                    (rate, f64::from(long / 2))
                }
                Some(_) => continue,
                // Opus always decodes at 48 kHz.
                None => (48_000, opus_ms(packet) * 48.0),
            };
            seconds += count / f64::from(rate);
            frames += count;
        }
    }
    Some(Bound {
        seconds,
        frames,
        channels: u16::from(channels),
    })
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

    fn seconds(bytes: &[u8]) -> Option<f64> {
        bound(bytes).map(|bound| bound.seconds)
    }

    fn close(bytes: &[u8], expected: f64) -> bool {
        seconds(bytes).is_some_and(|seconds| (seconds - expected).abs() < 1e-9)
    }

    /// One Ogg page of `serial` (`flags`: 1 continued, 2 first page).
    fn page(flags: u8, serial: u32, packets: &[&[u8]]) -> Vec<u8> {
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
        page.push(flags);
        page.extend([0; 8]);
        page.extend(serial.to_le_bytes());
        page.extend([0; 8]);
        page.push(table.len() as u8);
        page.extend(&table);
        page.extend(&body);
        page
    }

    fn opus_head(channels: u8) -> Vec<u8> {
        let mut head = b"OpusHead\x01".to_vec();
        head.push(channels);
        head.extend([0; 9]);
        head
    }

    fn vorbis_ident(channels: u8) -> Vec<u8> {
        let mut ident = b"\x01vorbis\0\0\0\0".to_vec();
        ident.push(channels);
        ident.extend(44_100u32.to_le_bytes());
        ident.extend([0; 12]);
        ident.push(0xB8); // short 256, long 2048
        ident.push(1);
        ident
    }

    /// MPEG-1 Layer III, 128 kbit/s, 44.1 kHz: 417-byte frames of 1152 samples.
    fn mp3_frames(count: usize) -> Vec<u8> {
        let mut frame = vec![0u8; 417];
        frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x64]);
        frame.repeat(count)
    }

    #[test]
    fn wav_length_follows_the_bytes_not_the_declared_size() {
        let bytes = super::super::wav(&vec![0.0; 48_000], 48_000);
        assert_eq!(
            bound(&bytes),
            Some(Bound {
                seconds: 1.0,
                frames: 48_000.0,
                channels: 1
            })
        );
        // A data chunk that claims to be tiny still counts every byte after it.
        let mut lying = bytes.clone();
        lying[40..44].copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(seconds(&lying), Some(1.0));
        // A block alignment that disagrees with the sample format would make
        // each frame look larger than the decoder reads it.
        let mut aligned = bytes.clone();
        aligned[32] = 200;
        assert_eq!(bound(&aligned), None);
        // Two format chunks are ambiguous: a decoder may use the second one
        // (here eight channels) while the first says mono.
        let mut twice = bytes[..36].to_vec();
        twice.extend(b"fmt \x10\0\0\0\x01\0\x08\0");
        twice.extend(48_000u32.to_le_bytes());
        twice.extend((48_000u32 * 16).to_le_bytes());
        twice.extend([16, 0, 16, 0]);
        twice.extend(&bytes[36..]);
        assert_eq!(bound(&twice), None);
        // So would an unusual sample size.
        let mut odd = bytes.clone();
        odd[34] = 12;
        assert_eq!(bound(&odd), None);
        // Compressed WAV (ADPCM) is not bounded by its size.
        let mut adpcm = bytes;
        adpcm[20] = 2;
        assert_eq!(bound(&adpcm), None);
    }

    #[test]
    fn extensible_wav_is_bounded_only_when_it_wraps_pcm() {
        let extensible = |sub: u16| {
            let mut bytes = b"RIFF\0\0\0\0WAVEfmt \x28\0\0\0\xfe\xff\x06\0".to_vec();
            bytes.extend(48_000u32.to_le_bytes());
            bytes.extend((48_000u32 * 12).to_le_bytes());
            bytes.extend([12, 0, 16, 0, 22, 0, 16, 0, 0x3F, 0, 0, 0]);
            bytes.extend(sub.to_le_bytes());
            bytes.extend([0; 14]);
            bytes.extend(b"data\0\0\0\0");
            bytes.extend(vec![0; 48_000 * 12]);
            bytes
        };
        assert_eq!(
            bound(&extensible(1)),
            Some(Bound {
                seconds: 1.0,
                frames: 48_000.0,
                channels: 6
            })
        );
        assert_eq!(bound(&extensible(2)), None);
    }

    #[test]
    fn mp3_counts_every_frame_whatever_the_bitrate_claims() {
        let honest = mp3_frames(100);
        let expected = 100.0 * 1152.0 / 44_100.0;
        assert!(close(&honest, expected));
        assert_eq!(bound(&honest).unwrap().channels, 2);
        // An 8 kbit/s MPEG-2.5 stream (72-byte frames, 576 samples at 8 kHz)
        // packs ~8 s into 8 KB; each frame is counted.
        let mut small = [0u8; 72];
        small[..4].copy_from_slice(&[0xFF, 0xE3, 0x18, 0x00]);
        assert!(close(&small.repeat(111), 111.0 * 0.072));
        // ID3 tags in front (one with a footer) are skipped by their sizes.
        let mut tagged = b"ID3\x04\0\0\0\0\0\x0a".to_vec();
        tagged.extend([0; 10]);
        tagged.extend(b"ID3\x04\0\x10\0\0\0\x02");
        tagged.extend([0; 12]);
        tagged.extend(&honest);
        assert!(close(&tagged, expected));
        // Two whole frames make a short file.
        assert!(close(&mp3_frames(2), 2.0 * 1152.0 / 44_100.0));
    }

    #[test]
    fn mp3_needs_a_frame_chain_right_after_its_tags() {
        // ID3-tagged ADTS AAC: decoders play it as AAC, whose length this
        // cannot bound, so it is unknown even with chance MPEG sync words.
        let mut adts = vec![0xFFu8, 0xF1, 0x50, 0x80, 0x02, 0x1F, 0xFC];
        adts.extend([0; 9]);
        let mut aac = b"ID3\x04\0\0\0\0\0\0".to_vec();
        for _ in 0..1000 {
            aac.extend(&adts);
        }
        aac.extend(&mp3_frames(1));
        assert_eq!(bound(&aac), None);
        // A single sync word is not a chain.
        let mut lone = mp3_frames(1);
        lone.extend([1; 1000]);
        assert_eq!(bound(&lone), None);
        // Garbage right after the tag, even with real frames later.
        let mut late = b"ID3\x04\0\0\0\0\0\0junk".to_vec();
        late.extend(mp3_frames(10));
        assert_eq!(bound(&late), None);
        // A tag size with its high bits set is not ID3v2.
        let mut bad = b"ID3\x04\0\0\x80\0\0\0".to_vec();
        bad.extend(mp3_frames(10));
        assert_eq!(bound(&bad), None);
        // Free-format frames have no length to chain.
        let mut free = vec![0u8; 400];
        free[..4].copy_from_slice(&[0xFF, 0xFB, 0x00, 0x64]);
        assert_eq!(bound(&free.repeat(5)), None);
    }

    #[test]
    fn flac_sums_block_sizes_of_frames_with_a_valid_crc() {
        let mut bytes = b"fLaC\x80\0\0\x22".to_vec();
        let mut info = [0u8; 34];
        // 44.1 kHz (0x0AC44 in 20 bits), two channels, 16 bits.
        info[10] = 0x0A;
        info[11] = 0xC4;
        info[12] = 0x42;
        bytes.extend(info);
        for n in 0..10u8 {
            // 4096-sample blocks (code 12), rate from STREAMINFO, stereo, 16-bit.
            let mut header = vec![0xFF, 0xF8, 0xC0, 0x18, n];
            header.push(crc8(&header));
            bytes.extend(header);
            bytes.extend([0u8; 64]);
        }
        let expected = 10.0 * 4096.0 / 44_100.0;
        assert!(close(&bytes, expected));
        assert_eq!(bound(&bytes).unwrap().channels, 2);
        assert_eq!(bound(&bytes).unwrap().frames, 40_960.0);
        // A sync code without a matching CRC is not a frame.
        bytes.extend([0xFF, 0xF8, 0xC0, 0x18, 0x00, 0x00]);
        assert!(close(&bytes, expected));
        // The first metadata block must be STREAMINFO.
        let mut other = bytes.clone();
        other[4] = 0x84;
        assert_eq!(bound(&other), None);
        // Frames that state a lower rate (8 kHz, code 4) and more channels
        // (six, code 5) than STREAMINFO count at their rate with their
        // channels, since a decoder may follow the frame header.
        for n in 10..20u8 {
            let mut header = vec![0xFF, 0xF8, 0xC4, 0x58, n];
            header.push(crc8(&header));
            bytes.extend(header);
            bytes.extend([0u8; 64]);
        }
        assert!(close(&bytes, expected + 10.0 * 4096.0 / 8_000.0));
        assert_eq!(bound(&bytes).unwrap().channels, 6);
        // The decoder's own buffer holds every block, whatever the rate.
        assert_eq!(bound(&bytes).unwrap().frames, 81_920.0);
        // A frame stating a higher rate still counts at STREAMINFO's.
        let mut header = vec![0xFF, 0xF8, 0xCB, 0x18, 20];
        header.push(crc8(&header));
        bytes.extend(header);
        assert!(close(
            &bytes,
            expected + 10.0 * 4096.0 / 8_000.0 + 4096.0 / 44_100.0
        ));
        // A rate given in the header itself (code 13, in Hz) is read there.
        let mut header = vec![0xFF, 0xF8, 0xCD, 0x18, 21, 0x00, 0x64];
        header.push(crc8(&header));
        bytes.extend(header);
        assert!(close(
            &bytes,
            expected + 10.0 * 4096.0 / 8_000.0 + 4096.0 / 44_100.0 + 4096.0 / 100.0
        ));
    }

    #[test]
    fn opus_reads_each_packet_duration() {
        let mut bytes = page(2, 7, &[&opus_head(2)]);
        bytes.extend(page(0, 7, &[b"OpusTags\0\0\0\0\0\0\0\0"]));
        // 20 ms CELT packets (config 31, one frame), 50 of them per page.
        let packet = [0xF8u8, 1, 2, 3];
        let audio: Vec<&[u8]> = vec![&packet; 50];
        bytes.extend(page(0, 7, &audio));
        // Code 3 with 6 frames of 20 ms is 120 ms.
        bytes.extend(page(0, 7, &[&[0xFB, 6, 0]]));
        assert!(close(&bytes, 1.12));
        assert_eq!(bound(&bytes).unwrap().channels, 2);
        // Opus always decodes at 48 kHz.
        assert!((bound(&bytes).unwrap().frames - 1.12 * 48_000.0).abs() < 1e-6);
        // A page cut short is not a page.
        let mut cut = page(0, 7, &audio);
        cut.truncate(cut.len() - 1);
        bytes.extend(cut);
        assert!(close(&bytes, 1.12));
        // A page that only continues a packet starts none.
        let continued = page(1, 7, &[&packet]);
        assert_eq!(ogg_page(&continued).unwrap().len(), 0);
    }

    #[test]
    fn vorbis_counts_half_a_long_block_per_audio_packet() {
        let mut bytes = page(2, 3, &[&vorbis_ident(1)]);
        // "OpusHead" inside a comment does not make it Opus.
        bytes.extend(page(0, 3, &[b"\x03vorbis OpusHead"]));
        let audio = [0u8, 9, 9];
        let packets: Vec<&[u8]> = vec![&audio; 100];
        bytes.extend(page(0, 3, &packets));
        let expected = 100.0 * 1024.0 / 44_100.0;
        assert!(close(&bytes, expected));
        assert_eq!(bound(&bytes).unwrap().channels, 1);
    }

    #[test]
    fn ogg_codec_comes_from_the_first_page_of_a_single_stream() {
        let audio = [0u8, 9, 9];
        // The identification header must be the first page's first packet.
        let mut late = page(2, 3, &[b"junk"]);
        late.extend(page(0, 3, &[&vorbis_ident(1)]));
        assert_eq!(bound(&late), None);
        // The first page must begin the stream.
        assert_eq!(bound(&page(0, 3, &[&vorbis_ident(1)])), None);
        // A second logical stream (chained or multiplexed) could be another
        // codec, so the file is unknown.
        let mut chained = page(2, 3, &[&vorbis_ident(1)]);
        chained.extend(page(0, 3, &[&audio]));
        chained.extend(page(2, 4, &[&opus_head(2)]));
        chained.extend(page(0, 4, &[&[0xF8, 1]]));
        assert_eq!(bound(&chained), None);
    }

    #[test]
    fn other_formats_are_unknown() {
        assert_eq!(bound(b"\0\0\0\x20ftypM4A "), None);
        assert_eq!(bound(b""), None);
        assert_eq!(bound(b"RIFF\0\0\0\0WAVEfmt \xff\xff\xff\xff"), None);
    }
}
