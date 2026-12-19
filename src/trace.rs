use crate::folder;
use std::{
    io::{self, BufWriter, Write},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

struct Event {
    at: Instant,
    kind: &'static str,
    bytes: Vec<u8>,
    write_us: u64,
}

#[derive(Clone)]
pub struct Trace {
    queue: mpsc::SyncSender<Event>,
    lost: Arc<AtomicU64>,
}
impl Trace {
    pub fn start(base: &str, baud: u32) -> Self {
        let (queue, rx) = mpsc::sync_channel(2048);
        let lost = Arc::new(AtomicU64::new(0));
        let errors = lost.clone();
        let name = format!("{base}.rx.log");
        let start = Instant::now();
        let epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_micros();
        thread::spawn(move || {
            let result = (|| -> io::Result<()> {
                let dir = folder().join("logs");
                std::fs::create_dir_all(&dir)?;
                let file = std::fs::File::create_new(dir.join(name))?;
                let mut out = BufWriter::new(file);
                writeln!(out, "# start_unix_us={epoch} baud={baud}")?;
                write_events(&mut out, start, rx, &errors)
            })();
            if result.is_err() {
                errors.fetch_add(1, Ordering::Relaxed);
            }
        });
        Self { queue, lost }
    }
    pub fn lost(&self) -> u64 {
        self.lost.load(Ordering::Relaxed)
    }
    pub fn record(&self, at: Instant, kind: &'static str, bytes: &[u8], write_us: u64) {
        if self
            .queue
            .try_send(Event {
                at,
                kind,
                bytes: bytes.to_vec(),
                write_us,
            })
            .is_err()
        {
            self.lost.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn write_events(
    out: &mut impl Write,
    start: Instant,
    rx: mpsc::Receiver<Event>,
    lost: &AtomicU64,
) -> io::Result<()> {
    writeln!(out, "elapsed_us,event,write_us,lost,hex")?;
    let mut last = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(e) => {
                write!(
                    out,
                    "{},{},{},{},",
                    e.at.saturating_duration_since(start).as_micros(),
                    e.kind,
                    e.write_us,
                    lost.load(Ordering::Relaxed)
                )?;
                for b in e.bytes {
                    write!(out, "{b:02X}")?;
                }
                writeln!(out)?;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return out.flush(),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if last.elapsed() >= Duration::from_millis(250) {
            out.flush()?;
            last = Instant::now();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_wire_bytes_and_order() {
        let start = Instant::now();
        let (queue, rx) = mpsc::sync_channel(4);
        let lost = Arc::new(AtomicU64::new(0));
        let trace = Trace {
            queue,
            lost: lost.clone(),
        };
        trace.record(start, "RX", &[0, 255, 1], 0);
        trace.record(
            start + Duration::from_micros(901),
            "CRC_ERR",
            &[0xea, 0x04],
            0,
        );
        drop(trace);
        let mut bytes = Vec::new();
        write_events(&mut bytes, start, rx, &lost).unwrap();
        assert!(
            String::from_utf8(bytes)
                .unwrap()
                .ends_with("0,RX,0,0,00FF01\n901,CRC_ERR,0,0,EA04\n")
        );
    }
}
