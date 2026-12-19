use crate::{Shared, control::*, crsf::*, folder};
use std::{
    io::{ErrorKind, Read, Write},
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
const WATCH: Duration = Duration::from_millis(100);
fn receive(
    mut port: Box<dyn serialport::SerialPort>,
    out: mpsc::SyncSender<Result<Telemetry, String>>,
    end: mpsc::Receiver<()>,
) {
    let mut decoder = Decoder::default();
    let mut t = Telemetry::default();
    let mut buf = [0; 512];
    while matches!(end.try_recv(), Err(mpsc::TryRecvError::Empty)) {
        match port.read(&mut buf) {
            Ok(n) if n > 0 => {
                decoder.feed(&buf[..n], &mut t);
                if out.send(Ok(t.clone())).is_err() {
                    break;
                }
            }
            Err(e)
                if !matches!(
                    e.kind(),
                    ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted
                ) =>
            {
                let _ = out.send(Err(e.to_string()));
                break;
            }
            _ => thread::sleep(Duration::from_millis(1)),
        }
    }
}
fn run(state: &Shared, p: &Profile, session: u64) -> Result<(), String> {
    let err = |e: serialport::Error| e.to_string();
    let mut tx = serialport::new(&p.port, p.baud)
        .timeout(Duration::from_millis(10))
        .open()
        .map_err(err)?;
    let rx = tx.try_clone().map_err(err)?;
    let (out, input) = mpsc::sync_channel(16);
    let (_end, stop) = mpsc::channel();
    thread::spawn(move || receive(rx, out, stop));
    {
        let mut s = state.lock().unwrap();
        if !s.requested || s.session != session || (s.mode == Mode::Control && !s.healthy()) {
            return Err("Нет геймпада".into());
        }
        s.live = true;
        s.status = if s.mode == Mode::Bench {
            "Стенд · фиксированный RC"
        } else if s.mode == Mode::Passive {
            "Только телеметрия"
        } else {
            "Порт открыт"
        }
        .into();
        s.ctrl = Control::default();
        s.telem = Telemetry::default();
    }
    transmit(state, p, session, &mut tx, input)
}
fn transmit(
    state: &Shared,
    p: &Profile,
    session: u64,
    tx: &mut impl Write,
    input: mpsc::Receiver<Result<Telemetry, String>>,
) -> Result<(), String> {
    let bench = state.lock().unwrap().mode == Mode::Bench;
    let period = Duration::from_micros(if bench {
        10000
    } else if p.baud == 115200 {
        4000
    } else {
        2000
    });
    let mut last = Instant::now();
    let mut next = last;
    let mut window = last;
    let mut count = 0;
    let mut max_gap = 0f32;
    let mut ping_at = last;
    loop {
        let (packet, probe) = {
            let mut s = state.lock().unwrap();
            if !s.requested || s.session != session {
                return Ok(());
            }
            // A passive session never reaches either write, even if a gamepad appears.
            if s.mode == Mode::Passive {
                drop(s);
                match input.recv_timeout(Duration::from_millis(20)) {
                    Ok(result) => {
                        let mut s = state.lock().unwrap();
                        if !s.requested || s.session != session || s.mode != Mode::Passive {
                            return Ok(());
                        }
                        s.telem = result?;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(_) => return Err("RX остановлен".into()),
                }
                continue;
            }
            let now = Instant::now();
            if (!bench && !s.healthy()) || now.duration_since(last) >= WATCH {
                return Err("STOP · задержка ввода или TX".into());
            }
            for _ in 0..16 {
                match input.try_recv() {
                    Ok(t) => s.telem = t?,
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(_) => return Err("RX остановлен".into()),
                }
            }
            s.age = if bench {
                0.
            } else {
                s.tick.unwrap().elapsed().as_secs_f32() * 1000.
            };
            max_gap = max_gap.max(now.duration_since(last).as_secs_f32() * 1000.);
            if window.elapsed() >= Duration::from_secs(1) {
                s.hz = count as f32 / window.elapsed().as_secs_f32();
                s.gap = max_gap;
                window = now;
                count = 0;
                max_gap = 0.;
            }
            last = now;
            (
                if bench {
                    // Never derive any bench channel from live input or saved profiles.
                    build_crsf_packet(&[
                        992, 992, 172, 992, 172, 172, 172, 172, 172, 172, 172, 172, 172, 172, 172,
                        172,
                    ])
                } else {
                    build_crsf_packet(&s.ctrl.channels())
                },
                !bench && !s.ctrl.armed && s.telem.device.is_empty() && now >= ping_at,
            )
        };
        tx.write_all(&packet).map_err(|e| e.to_string())?;
        count += 1;
        if probe {
            tx.write_all(&ping()).map_err(|e| e.to_string())?;
            ping_at = Instant::now() + Duration::from_secs(3);
        }
        next += period;
        if Instant::now() > next {
            next = Instant::now() + period;
        }
        thread::sleep(next.saturating_duration_since(Instant::now()));
    }
}
pub fn serial(state: Shared) {
    loop {
        let target = {
            let s = state.lock().unwrap();
            s.requested.then(|| (s.cfg.clone(), s.session))
        };
        if let Some((p, id)) = target {
            let result = run(&state, &p, id);
            let mut s = state.lock().unwrap();
            if s.session == id && s.requested {
                s.stop(&format!("STOP · {}", result.err().unwrap_or_default()));
            }
        }
        thread::sleep(Duration::from_millis(40));
    }
}
pub fn logs(state: Shared) {
    let mut session = 0;
    let mut file = None;
    loop {
        thread::sleep(Duration::from_millis(100));
        let s = state.lock().unwrap().clone();
        if !s.live {
            file = None;
            continue;
        }
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        if session != s.session {
            session = s.session;
            let name = format!("{ms}-{session}.csv");
            let dir = folder().join("logs");
            const HEADER: &str = concat!(
                "unix_ms,profile,arm_command,roll,pitch,throttle,yaw,volts,amps,mah,rssi,lq,snr,",
                "lat,lon,alt_m,sats,kmh,climb,fc_pitch,fc_roll,fc_yaw,mode,hz,max_gap_ms,input_age_ms,crc_errors",
                ",aux2,aux3,aux4,aux5,aux6,aux7,aux8,aux9"
            );
            let f = std::fs::create_dir_all(&dir)
                .and_then(|_| std::fs::File::create_new(dir.join(&name)))
                .and_then(|mut f| {
                    writeln!(f, "{HEADER}")?;
                    Ok(f)
                });
            state.lock().unwrap().log = if f.is_ok() {
                name
            } else {
                "Ошибка журнала".into()
            };
            file = f.ok();
        }
        if let Some(f) = file.as_mut() {
            let t = &s.telem;
            let c = s.ctrl.channels();
            let fields = |at: Option<Instant>, data: String| {
                if fresh(at) {
                    data
                } else {
                    ",".repeat(data.matches(',').count())
                }
            };
            let row = [
                ms.to_string(),
                s.index.to_string(),
                s.ctrl.armed.to_string(),
                format!("{},{},{},{}", c[0], c[1], c[2], c[3]),
                fields(t.battery, format!("{},{},{}", t.voltage, t.current, t.mah)),
                fields(t.link, format!("{},{},{}", t.rssi, t.lq, t.snr)),
                fields(
                    t.gps,
                    format!("{},{},{},{},{}", t.lat, t.lon, t.alt, t.sats, t.speed),
                ),
                fields(t.vario, t.climb.to_string()),
                fields(
                    t.attitude,
                    format!("{},{},{}", t.angles[0], t.angles[1], t.angles[2]),
                ),
                fields(
                    t.mode_at,
                    t.mode
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '!' | '*' | '?'))
                        .collect(),
                ),
                format!("{},{},{},{}", s.hz, s.gap, s.age, t.bad),
            ]
            .join(",");
            let aux = c[5..13]
                .iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(",");
            if writeln!(f, "{row},{aux}").is_err() {
                file = None;
                state.lock().unwrap().log = "Ошибка записи".into();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    struct Cable {
        state: Shared,
        frames: usize,
    }
    impl Write for Cable {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            assert_eq!(buf[2], 0x16);
            self.frames += 1;
            self.state.lock().unwrap().stop("STOP");
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    fn connected() -> Shared {
        Arc::new(Mutex::new(State {
            requested: true,
            live: true,
            pad: "mock".into(),
            ctrl: Control {
                armed: true,
                throttle: 0.7,
                ..Default::default()
            },
            tick: Some(Instant::now()),
            ..Default::default()
        }))
    }
    #[test]
    fn disconnect_latches_until_manual_connect() {
        let state = connected();
        let mut cable = Cable {
            state: state.clone(),
            frames: 0,
        };
        let (_sender, input) = mpsc::channel();
        transmit(&state, &Profile::default(), 0, &mut cable, input).unwrap();
        let mut s = state.lock().unwrap();
        assert_eq!(cable.frames, 1);
        assert!(!s.live && !s.requested && !s.ctrl.armed);
        assert_eq!(s.ctrl.channels()[2], 172);
        s.tick = Some(Instant::now());
        drop(s);
        transmit(
            &state,
            &Profile::default(),
            0,
            &mut cable,
            mpsc::channel().1,
        )
        .unwrap();
        assert_eq!(cable.frames, 1);
    }
    #[test]
    fn stale_input_never_written() {
        let state = connected();
        state.lock().unwrap().tick = Some(Instant::now() - WATCH);
        let mut bytes = Vec::new();
        let (_sender, input) = mpsc::channel();
        assert!(transmit(&state, &Profile::default(), 0, &mut bytes, input).is_err());
        assert!(bytes.is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn duplex_pty() {
        use serialport::{SerialPort, TTYPort};
        let (mut master, mut slave) = TTYPort::pair().unwrap();
        master.set_timeout(Duration::from_secs(2)).unwrap();
        slave.set_timeout(Duration::from_millis(10)).unwrap();
        let rx = slave.try_clone().unwrap();
        let state = connected();
        let tx_state = state.clone();
        let (out, input) = mpsc::sync_channel(16);
        let (end, stop) = mpsc::channel();
        let reader = thread::spawn(move || receive(rx, out, stop));
        let sender =
            thread::spawn(move || transmit(&tx_state, &Profile::default(), 0, &mut slave, input));
        let mut packet = [0u8; 26];
        master.read_exact(&mut packet).unwrap();
        assert_eq!(
            packet,
            build_crsf_packet(&state.lock().unwrap().ctrl.channels())
        );
        let frame = [
            0xea,
            4,
            0x07,
            0xff,
            0x9c,
            crate::crsf::crc8_dvb_s2(&[7, 255, 156]),
        ];
        master.write_all(&frame[..3]).unwrap();
        thread::sleep(Duration::from_millis(5));
        master.write_all(&frame[3..]).unwrap();
        let start = Instant::now();
        loop {
            let mut s = state.lock().unwrap();
            s.tick = Some(Instant::now());
            if s.telem.climb == -1. {
                s.stop("STOP");
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(1));
            drop(s);
            thread::sleep(Duration::from_millis(2));
        }
        sender.join().unwrap().unwrap();
        drop(end);
        reader.join().unwrap();
    }

    // Exercise the real pacing loop without opening any serial device.
    #[test]
    #[ignore = "host timing diagnostic"]
    fn measure_tx() {
        struct Sink {
            state: Shared,
            start: Instant,
            frames: u64,
        }
        impl Write for Sink {
            fn write(&mut self, frame: &[u8]) -> std::io::Result<usize> {
                let mut s = self.state.lock().unwrap();
                s.tick = Some(Instant::now());
                if frame[2] == 0x16 {
                    self.frames += 1;
                }
                if self.start.elapsed() >= Duration::from_secs(2) {
                    println!(
                        "Mock TX: {:.1} Hz, last window max gap {:.2} ms",
                        self.frames as f32 / self.start.elapsed().as_secs_f32(),
                        s.gap
                    );
                    s.stop("done");
                }
                Ok(frame.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let state = connected();
        let mut sink = Sink {
            state: state.clone(),
            start: Instant::now(),
            frames: 0,
        };
        let (_sender, input) = mpsc::channel();
        transmit(&state, &Profile::default(), 0, &mut sink, input).unwrap();
        assert!(sink.frames > 1);
    }

    #[test]
    fn passive_session_ignores_controls_and_hotplug() {
        let mut s = State::default();
        s.connect(Mode::Control);
        assert_eq!(s.mode, Mode::Passive);
        s.live = true;
        s.pad = "mock".into();
        s.tick = Some(Instant::now());
        assert!(!s.controls_enabled());
        s.action(0, true);
        s.action(2, true);
        assert!(!s.ctrl.armed && !s.ctrl.aux[0] && !s.rec);
        s.connect(Mode::Control);
        assert_eq!(s.mode, Mode::Passive);
        let id = s.session;
        let state = Arc::new(Mutex::new(s));
        let (out, input) = mpsc::channel();
        out.send(Ok(Telemetry {
            bytes: 42,
            ..Default::default()
        }))
        .unwrap();
        drop(out);
        let mut written = Vec::new();
        assert_eq!(
            transmit(&state, &Profile::default(), id, &mut written, input).unwrap_err(),
            "RX остановлен"
        );
        assert!(written.is_empty());
        let mut s = state.lock().unwrap();
        assert_eq!(s.telem.bytes, 42);
        s.stop("STOP");
        s.tick = Some(Instant::now());
        s.connect(Mode::Control);
        assert!(s.mode == Mode::Control && !s.ctrl.armed);
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn passive_pty_reads_without_writing() {
        use serialport::{SerialPort, TTYPort};
        let (mut master, mut slave) = TTYPort::pair().unwrap();
        slave.set_timeout(Duration::from_millis(10)).unwrap();
        let rx = slave.try_clone().unwrap();
        let (out, input) = mpsc::sync_channel(16);
        let (end, stop) = mpsc::channel();
        let mut s = State::default();
        s.connect(Mode::Control);
        s.live = true;
        let id = s.session;
        let state = Arc::new(Mutex::new(s));
        let other = state.clone();
        let reader = thread::spawn(move || receive(rx, out, stop));
        let worker =
            thread::spawn(move || transmit(&other, &Profile::default(), id, &mut slave, input));
        let frame = [
            0xea,
            4,
            7,
            255,
            156,
            crate::crsf::crc8_dvb_s2(&[7, 255, 156]),
        ];
        master.write_all(&frame).unwrap();
        let start = Instant::now();
        while state.lock().unwrap().telem.climb != -1. {
            assert!(start.elapsed() < Duration::from_secs(2));
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(Duration::from_millis(150));
        assert_eq!(master.bytes_to_read().unwrap(), 0);
        state.lock().unwrap().stop("STOP");
        worker.join().unwrap().unwrap();
        drop(end);
        reader.join().unwrap();
    }

    #[test]
    fn bench_ignores_all_live_channels() {
        let mut s = State::default();
        s.connect(Mode::Bench);
        s.live = true;
        s.pad = "mock".into();
        s.tick = Some(Instant::now());
        assert!(!s.controls_enabled());
        s.action(0, true);
        assert!(!s.ctrl.aux[0]);
        s.ctrl.armed = true;
        s.ctrl.throttle = 1.;
        s.ctrl.aux = [true; 8];
        s.ctrl.sticks = [1.; 3];
        s.tick = None;
        let id = s.session;
        let state = Arc::new(Mutex::new(s));
        struct Capture(Shared, Vec<u8>);
        impl Write for Capture {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                self.1.extend_from_slice(data);
                self.0.lock().unwrap().stop("done");
                Ok(data.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut capture = Capture(state.clone(), Vec::new());
        let (_out, input) = mpsc::channel();
        transmit(&state, &Profile::default(), id, &mut capture, input).unwrap();
        let mut expected = [172; 16];
        for i in [0, 1, 3] {
            expected[i] = 992;
        }
        assert_eq!(capture.1, build_crsf_packet(&expected));
    }
}
