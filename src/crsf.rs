/// CRC8-DVB-S2 (Полином 0xD5)
pub(crate) fn crc8_dvb_s2(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &byte in data {
        crc ^= byte;
        for _ in 0..8 {
            if (crc & 0x80) != 0 {
                crc = (crc << 1) ^ 0xD5;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

pub fn build_crsf_packet(channels: &[u16; 16]) -> [u8; 26] {
    let mut packet = [0u8; 26];
    packet[0] = 0xC8;
    packet[1] = 24;
    packet[2] = 0x16;
    let mut bit_buf: u32 = 0;
    let mut bit_len: u8 = 0;
    let mut idx: usize = 3;
    for &ch in channels.iter() {
        bit_buf |= (ch as u32 & 0x7FF) << bit_len;
        bit_len += 11;
        while bit_len >= 8 {
            if idx < 25 {
                packet[idx] = (bit_buf & 0xFF) as u8;
                idx += 1;
            }
            bit_buf >>= 8;
            bit_len -= 8;
        }
    }
    packet[25] = crc8_dvb_s2(&packet[2..25]);
    packet
}

use std::time::{Duration, Instant};
pub fn ping() -> [u8; 6] {
    let mut p = [0xc8, 4, 0x28, 0xee, 0xea, 0];
    p[5] = crc8_dvb_s2(&p[2..5]);
    p
}
#[derive(Default, Clone)]
pub struct Telemetry {
    pub link: Option<Instant>,
    pub battery: Option<Instant>,
    pub gps: Option<Instant>,
    pub attitude: Option<Instant>,
    pub mode_at: Option<Instant>,
    pub vario: Option<Instant>,
    pub voltage: f32,
    pub current: f32,
    pub mah: u32,
    pub percent: u8,
    pub rssi: i16,
    pub rssi_raw: u8,
    pub frames: u64,
    pub skipped: u64,
    pub lq: u8,
    pub snr: i8,
    pub lat: f64,
    pub lon: f64,
    pub alt: i32,
    pub speed: f32,
    pub sats: u8,
    pub climb: f32,
    pub angles: [f32; 3],
    pub mode: String,
    pub device: String,
    pub raw: String,
    pub bytes: u64,
    pub bad: u64,
}
pub fn fresh(t: Option<Instant>) -> bool {
    t.is_some_and(|t| t.elapsed() < Duration::from_secs(2))
}
impl Telemetry {
    // Betaflight crsfFrameFlightMode suffixes. Other firmware may use different conventions.
    pub fn bf_state(&self) -> &'static str {
        if !fresh(self.mode_at) {
            return "—";
        }
        if self.mode == "!FS!" {
            return "FAILSAFE";
        }
        let mode = self.mode.trim_end_matches(['*', '!', '?']);
        if !matches!(
            mode,
            "ACRO" | "AIR" | "ANGL" | "HOR" | "RTH" | "PASS" | "POSH" | "ALTH" | "CHIR"
        ) {
            return "—";
        }
        match self.mode.chars().last() {
            Some('!') => "Блокировка",
            Some('*' | '?') => "DISARM",
            _ => "ARM",
        }
    }

    pub fn ready(&self) -> bool {
        fresh(self.link)
            && self.lq > 0
            && [self.battery, self.gps, self.attitude, self.mode_at]
                .into_iter()
                .any(fresh)
    }
    fn parse(&mut self, kind: u8, p: &[u8]) {
        let u = |i: usize| u16::from_be_bytes([p[i], p[i + 1]]);
        let now = Some(Instant::now());
        match kind {
            0x08 if p.len() >= 8 => {
                self.voltage = u(0) as f32 / 10.;
                self.current = u(2) as f32 / 10.;
                self.mah = u32::from_be_bytes([0, p[4], p[5], p[6]]);
                self.percent = p[7];
                self.battery = now;
            }
            0x14 if p.len() >= 10 && p[2] <= 100 => {
                self.rssi_raw = p[usize::from(p[4] == 1)];
                // CRSF normally reports a positive magnitude. Some modules send signed dBm.
                self.rssi = if self.rssi_raw > 127 {
                    i16::from(self.rssi_raw as i8)
                } else {
                    -i16::from(self.rssi_raw)
                };
                self.lq = p[2];
                self.snr = p[3] as i8;
                self.link = now;
            }
            0x02 if p.len() >= 15 => {
                self.lat = i32::from_be_bytes(p[..4].try_into().unwrap()) as f64 / 1e7;
                self.lon = i32::from_be_bytes(p[4..8].try_into().unwrap()) as f64 / 1e7;
                self.speed = u(8) as f32 / 10.;
                self.alt = i32::from(u(12)) - 1000;
                self.sats = p[14];
                self.gps = now;
            }
            0x07 if p.len() >= 2 => {
                self.climb = u(0) as i16 as f32 / 100.;
                self.vario = now;
            }
            0x1e if p.len() >= 6 => {
                self.angles = [0, 2, 4].map(|i| (u(i) as i16 as f32 / 10000.).to_degrees());
                self.attitude = now;
            }
            0x21 if !p.is_empty() => {
                self.mode = String::from_utf8_lossy(p.split(|v| *v == 0).next().unwrap())
                    .chars()
                    .filter(|c| c.is_ascii_graphic() || *c == ' ')
                    .take(20)
                    .collect();
                self.mode_at = now;
            }
            0x29 if p.len() > 2 && p[1] == 0xee => {
                if let Some(n) = p[2..].iter().position(|v| *v == 0) {
                    let info = &p[n + 3..];
                    if info.len() >= 14 {
                        self.device = format!(
                            "{} · FW {:02X?}",
                            String::from_utf8_lossy(&p[2..2 + n]),
                            &info[8..12]
                        );
                    }
                }
            }
            _ => return,
        }
    }
}
#[derive(Default)]
pub struct Decoder(Vec<u8>);
impl Decoder {
    #[cfg(test)]
    pub fn feed(&mut self, data: &[u8], t: &mut Telemetry) {
        self.decode(data, t, |_, _| {});
    }
    pub fn decode(
        &mut self,
        data: &[u8],
        t: &mut Telemetry,
        mut event: impl FnMut(&'static str, &[u8]),
    ) {
        t.bytes += data.len() as u64;
        t.raw = format!("{:02X?}", &data[..data.len().min(64)]);
        self.0.extend_from_slice(data);
        while self.0.len() >= 2 {
            if !matches!(self.0[0], 0xc8 | 0xea | 0xee | 0xec | 0x00)
                || !(2..=62).contains(&self.0[1])
            {
                t.skipped += 1;
                self.0.remove(0);
                continue;
            }
            let end = self.0[1] as usize + 2;
            if self.0.len() < end {
                // A corrupt length must not block a complete verified frame behind it.
                if let Some(offset) = (1..self.0.len().saturating_sub(3)).find(|&offset| {
                    let b = &self.0[offset..];
                    let n = b[1] as usize + 2;
                    matches!(b[0], 0xea | 0xc8 | 0xee | 0xec)
                        && (4..=64).contains(&n)
                        && b.len() >= n
                        && matches!(b[2], 0x02 | 0x07 | 0x08 | 0x14 | 0x1e | 0x21 | 0x29)
                        && crc8_dvb_s2(&b[2..n - 1]) == b[n - 1]
                }) {
                    event("RESYNC", &self.0[..offset]);
                    t.skipped += offset as u64;
                    self.0.drain(..offset);
                    continue;
                }
                break;
            }
            if crc8_dvb_s2(&self.0[2..end - 1]) != self.0[end - 1] {
                event("CRC_ERR", &self.0[..end]);
                t.bad += 1;
                t.skipped += 1;
                self.0.remove(0);
                continue;
            }
            t.frames += 1;
            event("FRAME", &self.0[..end]);
            t.parse(self.0[2], &self.0[3..end - 1]);
            self.0.drain(..end);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn frame(kind: u8, p: &[u8]) -> Vec<u8> {
        let mut b = vec![0xea, p.len() as u8 + 2, kind];
        b.extend(p);
        b.push(crc8_dvb_s2(&b[2..]));
        b
    }
    #[test]
    fn stream() {
        let mut d = Decoder::default();
        let mut t = Telemetry::default();
        let b = frame(8, &[0, 168, 0, 20, 0, 1, 1, 99]);
        let mut corrupt = b.clone();
        corrupt[3] = 3;
        d.feed(&[vec![1, 255], corrupt, b[..3].to_vec()].concat(), &mut t);
        assert!(t.battery.is_none());
        d.feed(
            &[
                b[3..].to_vec(),
                frame(0x14, &[75, 60, 98, 253, 0, 0, 0, 0, 0, 0]),
                frame(7, &[255, 156]),
            ]
            .concat(),
            &mut t,
        );
        assert!(t.ready());
        assert_eq!((t.mah, t.rssi, t.snr, t.climb), (257, -75, -3, -1.));
        assert_eq!(t.alt, 0);
        assert!(t.bad > 0);
    }
    #[test]
    fn channels() {
        assert_eq!(crc8_dvb_s2(b"123456789"), 0xbc);
        for k in 0..2048u16 {
            let c = std::array::from_fn(|i| (k + 137 * i as u16) % 2048);
            let p = build_crsf_packet(&c);
            assert_eq!(crc8_dvb_s2(&p[2..]), 0);
            for (i, ch) in c.iter().enumerate() {
                let mut v = 0u16;
                for j in 0..11 {
                    let n = i * 11 + j;
                    v |= (((p[3 + n / 8] >> (n % 8)) & 1) as u16) << j;
                }
                assert_eq!(*ch, v);
            }
        }
    }

    #[test]
    fn both_rssi_encodings_and_active_antenna() {
        let mut t = Telemetry::default();
        for (byte, expected) in [(75, -75), (226, -30), (244, -12), (250, -6), (0, 0)] {
            t.parse(0x14, &[42, byte, 99, 253, 1, 0, 0, 0, 0, 0]);
            assert_eq!((t.rssi_raw, t.rssi, t.snr), (byte, expected, -3));
        }
    }
    #[test]
    fn recover_after_bad_length_and_fragmentation() {
        let mut t = Telemetry::default();
        let mut d = Decoder::default();
        let data = frame(7, &[0, 100]);
        d.feed(&[0xea, 62, 7], &mut t);
        for b in data {
            d.feed(&[b], &mut t);
        }
        assert_eq!((t.frames, t.skipped, t.climb), (1, 3, 1.));
    }
}
