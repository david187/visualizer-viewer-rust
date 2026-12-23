//! H.264 over MPEG-TS for LAN streaming to many viewers.
//!
//! One software encoder (OpenH264, BSD-2) encodes the latest frame
//! once at ~8 Mbps; TS packets land in a shared ring buffer and
//! every viewer reads the same bytes from its own offset. Viewer
//! count costs socket writes only — no per-viewer encode, and
//! bandwidth per viewer is the encoded bitrate (~8 Mbps), so
//! 40 viewers ≈ 320 Mbps of a 900 Mbps LAN budget (< half).
//!
//! Note on patents: Cisco's patent licence covers its prebuilt
//! OpenH264 binaries; building the source (what the `source`
//! feature does) is not covered by that licence. Fine for
//! internal/noncommercial use; revisit before commercial shipping.

use crate::stream::SharedFrame;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const BITRATE_BPS: u32 = 8_000_000;
pub const FPS: u32 = 20;
/// Keyframe every 1 s: late joiners wait at most this long.
const INTRA_PERIOD: u32 = FPS;
/// Ring keeps ~6 s of stream (plenty for join + jitter).
const RING_MAX_BYTES: usize = 6 * 1024 * 1024;

#[derive(Clone)]
pub struct Chunk {
    pub id: u64,
    pub keyframe: bool,
    /// Presentation time (ms since encoder start) for client pacing.
    pub pts_ms: u64,
    pub ts: Arc<Vec<u8>>,
    /// Raw Annex-B access unit, shared with RTMP/WHIP publishers.
    pub annexb: Arc<Vec<u8>>,
}

pub type Ring = Arc<Mutex<VecDeque<Chunk>>>;

pub fn new_ring() -> Ring {
    Arc::new(Mutex::new(VecDeque::new()))
}

// ---- MPEG-TS muxer -------------------------------------------------

const PID_PAT: u16 = 0x0000;
const PID_PMT: u16 = 0x1000;
const PID_VIDEO: u16 = 0x0100;

fn crc32_mpeg(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= (b as u32) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04C1_1DB7
            } else {
                crc << 1
            };
        }
    }
    crc
}

struct Muxer {
    cc_pat: u8,
    cc_pmt: u8,
    cc_video: u8,
}

impl Muxer {
    fn new() -> Self {
        Self { cc_pat: 0, cc_pmt: 0, cc_video: 0 }
    }

    fn packet(&self, out: &mut Vec<u8>, pid: u16, pusi: bool, cc: u8, payload: &[u8], pcr: Option<u64>) {
        // One TS packet: header + optional adaptation field + payload,
        // stuffed to 188 bytes. payload must fit (caller chunks).
        let mut pkt = [0xFFu8; 188];
        pkt[0] = 0x47;
        pkt[1] = ((pusi as u8) << 6) | ((pid >> 8) as u8 & 0x1F);
        pkt[2] = (pid & 0xFF) as u8;
        let stuffing = 184usize.saturating_sub(payload.len());
        let need_adaptation = pcr.is_some() || stuffing > 0;
        if need_adaptation {
            // adaptation_field_length counts bytes after itself.
            let afl = if pcr.is_some() {
                // flags(1) + PCR(6) + stuffing
                7 + stuffing.saturating_sub(8)
            } else {
                stuffing - 1
            };
            pkt[3] = (0b11 << 4) | (cc & 0x0F);
            pkt[4] = afl as u8;
            if afl > 0 {
                pkt[5] = if pcr.is_some() { 0x10 } else { 0x00 }; // PCR flag
                if let Some(pcr) = pcr {
                    let base = pcr & ((1u64 << 33) - 1);
                    pkt[6] = (base >> 25) as u8;
                    pkt[7] = (base >> 17) as u8;
                    pkt[8] = (base >> 9) as u8;
                    pkt[9] = (base >> 1) as u8;
                    pkt[10] = ((base & 1) as u8) << 7 | 0x7E;
                    pkt[11] = 0;
                }
            }
            let start = 5 + afl;
            pkt[start..start + payload.len()].copy_from_slice(payload);
        } else {
            pkt[3] = (0b01 << 4) | (cc & 0x0F);
            pkt[4..4 + payload.len()].copy_from_slice(payload);
        }
        out.extend_from_slice(&pkt);
    }

    fn table_packet(&mut self, out: &mut Vec<u8>, pid: u16, cc: &mut u8, section: &[u8]) {
        // PSI: pointer_field 0x00 then section, stuffed.
        let mut payload = vec![0u8];
        payload.extend_from_slice(section);
        let c = *cc;
        *cc = (*cc + 1) & 0x0F;
        self.packet(out, pid, true, c, &payload, None);
    }

    fn pat_pmt(&mut self, out: &mut Vec<u8>) {
        // PAT: program 1 -> PMT PID.
        let mut pat = vec![
            0x00, // table_id
            0xB0, 0x0D, // section_length 13
            0x00, 0x01, // transport_stream_id
            0xC1, // version 0, current
            0x00, 0x00, // section numbers
            0x00, 0x01, // program_number 1
            0xE0 | (PID_PMT >> 8) as u8, (PID_PMT & 0xFF) as u8,
        ];
        let crc = crc32_mpeg(&pat);
        pat.extend_from_slice(&crc.to_be_bytes());
        let mut cc = self.cc_pat;
        self.table_packet(out, PID_PAT, &mut cc, &pat);
        self.cc_pat = cc;

        // PMT: one H.264 video stream (0x1B), PCR on video PID.
        let mut pmt = vec![
            0x02, // table_id
            0xB0, 0x12, // section_length 18
            0x00, 0x01, // program_number
            0xC1, 0x00, 0x00,
            0xE0 | (PID_VIDEO >> 8) as u8, (PID_VIDEO & 0xFF) as u8, // PCR PID
            0xF0, 0x00, // program_info_length 0
            0x1B, // stream_type H.264
            0xE0 | (PID_VIDEO >> 8) as u8, (PID_VIDEO & 0xFF) as u8,
            0xF0, 0x00, // ES_info_length 0
        ];
        let crc = crc32_mpeg(&pmt);
        pmt.extend_from_slice(&crc.to_be_bytes());
        let mut cc = self.cc_pmt;
        self.table_packet(out, PID_PMT, &mut cc, &pmt);
        self.cc_pmt = cc;
    }

    /// Wrap one access unit (Annex-B bytes) in PES + TS packets.
    /// pts90k is the presentation timestamp in 90 kHz units.
    fn access_unit(&mut self, out: &mut Vec<u8>, annex_b: &[u8], pts90k: u64, keyframe: bool) {
        if keyframe {
            self.pat_pmt(out);
        }
        // PES header: start code, stream_id 0xE0, length 0 (video),
        // PTS only.
        let pts = pts90k & ((1u64 << 33) - 1);
        let mut pes = Vec::with_capacity(annex_b.len() + 19);
        pes.extend_from_slice(&[0x00, 0x00, 0x01, 0xE0, 0x00, 0x00]);
        pes.push(0x80); // '10' + flags
        pes.push(0x80); // PTS present, no DTS (no B-frames)
        pes.push(5); // PES header data length
        pes.push(0x20 | (((pts >> 30) & 7) as u8) << 1 | 1);
        pes.push((pts >> 22) as u8);
        pes.push((((pts >> 15) & 0x7F) as u8) << 1 | 1);
        pes.push((pts >> 7) as u8);
        pes.push(((pts & 0x7F) as u8) << 1 | 1);
        // AUD helps players sync on access-unit boundaries.
        pes.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x09, 0xF0]);
        pes.extend_from_slice(annex_b);

        let mut offset = 0;
        let mut first = true;
        while offset < pes.len() {
            let room = if first { 184 - 8 } else { 184 }; // PCR adaptation on first
            let take = room.min(pes.len() - offset);
            let cc = self.cc_video;
            self.cc_video = (self.cc_video + 1) & 0x0F;
            self.packet(
                out,
                PID_VIDEO,
                first,
                cc,
                &pes[offset..offset + take],
                if first { Some(pts) } else { None },
            );
            offset += take;
            first = false;
        }
    }
}

// ---- Encoder thread ------------------------------------------------

/// Spawn the single H.264 encoder thread feeding `ring` from the
/// shared latest-frame slot.
pub fn spawn_encoder(shared: SharedFrame, ring: Ring) {
    std::thread::Builder::new()
        .name("h264-encoder".into())
        .spawn(move || {
            use openh264::encoder::{
                BitRate, Complexity, Encoder, EncoderConfig, FrameRate, FrameType,
                IntraFramePeriod, RateControlMode, UsageType,
            };
            use openh264::formats::{RgbSliceU8, YUVBuffer};

            let min_interval = Duration::from_millis(1000 / FPS as u64);
            let mut encoder: Option<Encoder> = None;
            let mut dims: (u32, u32) = (0, 0);
            let mut muxer = Muxer::new();
            let mut last_seq: u64 = 0;
            let mut chunk_id: u64 = 0;
            let start = Instant::now();
            let mut last_done = Instant::now() - min_interval;

            loop {
                let frame = shared.lock().ok().and_then(|g| g.clone());
                let Some(f) = frame else {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                };
                // Heartbeat: even if seq is unchanged (static scene,
                // frozen preview, occluded window), keep encoding the
                // last frame at FPS so the TS stream never stalls.
                // P-frames of a static scene are tiny; bitrate stays
                // well under target.
                if f.3 == last_seq && last_done.elapsed() < min_interval {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                let wait = min_interval.saturating_sub(last_done.elapsed());
                if !wait.is_zero() {
                    std::thread::sleep(wait);
                }
                last_seq = f.3;
                // H.264 needs even dimensions; crop 1px if needed.
                let (w, h) = (f.1 & !1, f.2 & !1);
                if w < 16 || h < 16 {
                    continue;
                }
                if encoder.is_none() || dims != (w, h) {
                    let config = EncoderConfig::new()
                        .bitrate(BitRate::from_bps(BITRATE_BPS))
                        .max_frame_rate(FrameRate::from_hz(FPS as f32))
                        .rate_control_mode(RateControlMode::Bitrate)
                        .usage_type(UsageType::ScreenContentRealTime)
                        .complexity(Complexity::Medium)
                        .intra_frame_period(IntraFramePeriod::from_num_frames(INTRA_PERIOD))
                        .skip_frames(false);
                    match Encoder::with_api_config(
                        openh264::OpenH264API::from_source(),
                        config,
                    ) {
                        Ok(e) => {
                            encoder = Some(e);
                            dims = (w, h);
                            muxer = Muxer::new();
                        }
                        Err(e) => {
                            eprintln!("h264 encoder init failed: {e:?}");
                            std::thread::sleep(Duration::from_secs(1));
                            continue;
                        }
                    }
                }
                // Crop rows to even width if the source was odd.
                let rgb_cropped;
                let rgb: &[u8] = if f.1 == w && f.2 == h {
                    &f.0
                } else {
                    let mut v = Vec::with_capacity((w * h * 3) as usize);
                    for y in 0..h {
                        let row = (y * f.1 * 3) as usize;
                        v.extend_from_slice(&f.0[row..row + (w * 3) as usize]);
                    }
                    rgb_cropped = v;
                    &rgb_cropped
                };
                let t0 = Instant::now();
                let yuv = YUVBuffer::from_rgb_source(RgbSliceU8::new(
                    rgb,
                    (w as usize, h as usize),
                ));
                let yuv_ms = t0.elapsed().as_millis();
                let enc = encoder.as_mut().unwrap();
                match enc.encode(&yuv) {
                    Ok(bitstream) => {
                        let keyframe = matches!(
                            bitstream.frame_type(),
                            FrameType::IDR | FrameType::I
                        );
                        let annex_b = bitstream.to_vec();
                        if annex_b.is_empty() {
                            continue; // skipped frame under rate control
                        }
                        let pts90k =
                            (start.elapsed().as_micros() as u64 * 90) / 1000;
                        // Periodic diagnostics: if encode+yuv exceeds
                        // the 50 ms frame budget, the stream cannot
                        // stay realtime and players buffer/delay.
                        if chunk_id % 100 == 0 {
                            eprintln!(
                                "h264: frame {chunk_id} yuv {yuv_ms} ms encode {} ms {}x{} keyframe={keyframe} {} bytes",
                                t0.elapsed().as_millis() - yuv_ms,
                                w, h, annex_b.len()
                            );
                        }
                        let mut ts = Vec::new();
                        muxer.access_unit(&mut ts, &annex_b, pts90k, keyframe);
                        chunk_id += 1;
                        if let Ok(mut q) = ring.lock() {
                            q.push_back(Chunk {
                                id: chunk_id,
                                keyframe,
                                pts_ms: pts90k / 90,
                                ts: Arc::new(ts),
                                annexb: Arc::new(annex_b),
                            });
                            let mut total: usize =
                                q.iter().map(|c| c.ts.len() + c.annexb.len()).sum();
                            while total > RING_MAX_BYTES && q.len() > 1 {
                                if let Some(old) = q.pop_front() {
                                    total -= old.ts.len() + old.annexb.len();
                                }
                            }
                        }
                    }
                    Err(e) => eprintln!("h264 encode failed: {e:?}"),
                }
                last_done = Instant::now();
            }
        })
        .expect("spawn h264 encoder");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ts_packets_are_188_and_sync() {
        let mut m = Muxer::new();
        let mut out = Vec::new();
        // Fake IDR access unit.
        let au = [0, 0, 0, 1, 0x67, 0x42, 0, 0x1E, 0, 0, 0, 1, 0x68, 0xCE, 0x38, 0x80,
                  0, 0, 0, 1, 0x65, 0x88, 0x84];
        m.access_unit(&mut out, &au, 90_000, true);
        assert_eq!(out.len() % 188, 0);
        for pkt in out.chunks(188) {
            assert_eq!(pkt[0], 0x47, "sync byte");
        }
        // PAT first, then PMT, then video PES.
        let pid = |p: &[u8]| (((p[1] & 0x1F) as u16) << 8) | p[2] as u16;
        assert_eq!(pid(&out[0..188]), PID_PAT);
        assert_eq!(pid(&out[188..376]), PID_PMT);
        assert_eq!(pid(&out[376..564]), PID_VIDEO);
    }

    #[test]
    fn crc32_mpeg_known_vector() {
        // CRC-32/MPEG-2 of "123456789" is 0x0376E6E7.
        assert_eq!(crc32_mpeg(b"123456789"), 0x0376_E6E7);
    }

    #[test]
    fn encoder_produces_annex_b_keyframe() {
        use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameType};
        use openh264::formats::{RgbSliceU8, YUVBuffer};
        let config = EncoderConfig::new().bitrate(BitRate::from_bps(BITRATE_BPS));
        let mut enc =
            Encoder::with_api_config(openh264::OpenH264API::from_source(), config)
                .expect("encoder");
        let rgb = vec![90u8; 320 * 240 * 3];
        let yuv = YUVBuffer::from_rgb_source(RgbSliceU8::new(&rgb, (320, 240)));
        let bs = enc.encode(&yuv).expect("encode");
        assert!(matches!(bs.frame_type(), FrameType::IDR | FrameType::I));
        let bytes = bs.to_vec();
        assert!(bytes.windows(4).any(|w| w == [0, 0, 0, 1]), "Annex-B start code");
        // SPS NAL type 7 present.
        assert!(bytes.windows(5).any(|w| w[..4] == [0, 0, 0, 1] && w[4] & 0x1F == 7));
    }
}
