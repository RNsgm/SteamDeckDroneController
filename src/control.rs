use crate::crsf::*;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub name: String,
    pub port: String,
    pub baud: u32,
    pub camera: String,
    pub deadzone: f32,
    pub expo: f32,
    pub gain: f32,
    pub rate: f32,
    pub low_volts: f32,
    pub center: [f32; 3],
    pub span: [f32; 3],
    pub inverted: [bool; 3],
    pub axes: [usize; 3],
    pub aux: [usize; 8],
    pub rumble: bool,
    pub betaflight: bool,
}
impl Default for Profile {
    fn default() -> Self {
        Self {
            name: "Deck".into(),
            port: String::new(),
            baud: 921600,
            camera: if cfg!(windows) {
                String::new()
            } else {
                "/dev/video0".into()
            },
            deadzone: 0.05,
            expo: 1.3,
            gain: 1.2,
            rate: 0.35,
            low_volts: 0.,
            center: [0.; 3],
            span: [1.; 3],
            inverted: [false; 3],
            axes: [0, 1, 2],
            aux: [2, 0, 3, 4, 5, 6, 7, 8],
            rumble: true,
            betaflight: false,
        }
    }
}
impl Profile {
    pub fn valid(&self) -> bool {
        matches!(self.baud, 115200 | 420000 | 921600 | 3750000)
            && (0.0..=0.3).contains(&self.deadzone)
            && (0.5..=3.).contains(&self.expo)
            && (0.1..=2.).contains(&self.gain)
            && (0.05..=1.).contains(&self.rate)
            && (0.0..=100.).contains(&self.low_volts)
            && self.center.iter().all(|v| v.abs() <= 0.3)
            && self.span.iter().all(|v| (0.5..=1.3).contains(v))
            && self.axes.iter().all(|v| *v < 4)
            && self.aux.iter().all(|v| *v < 9)
    }
    pub fn sticks(&self, raw: [f32; 4]) -> [f32; 3] {
        std::array::from_fn(|i| {
            let a = (raw[self.axes[i]] - self.center[i]) / self.span[i];
            let x = ((a.abs() - self.deadzone) / (1. - self.deadzone))
                .clamp(0., 1.)
                .powf(self.expo)
                * self.gain;
            x.min(1.) * a.signum() * if self.inverted[i] { -1. } else { 1. }
        })
    }
}
#[derive(Default, Clone)]
pub struct Control {
    pub armed: bool,
    pub throttle: f32,
    pub sticks: [f32; 3],
    pub aux: [bool; 8],
    pub held: Option<Instant>,
    pub released: bool,
}
impl Control {
    pub fn channels(&self) -> [u16; 16] {
        let mut c = [992; 16];
        for (i, x) in [0, 1, 3].into_iter().zip(self.sticks) {
            c[i] = (992. + x * 820.).round().clamp(172., 1811.) as u16;
        }
        c[2] = if self.armed {
            (172. + 1639. * self.throttle.clamp(0., 1.)).round() as u16
        } else {
            172
        };
        c[4] = if self.armed { 1811 } else { 172 };
        for (i, on) in self.aux.iter().enumerate() {
            c[i + 5] = if *on { 1811 } else { 172 };
        }
        c
    }
    pub fn step(
        &mut self,
        now: Instant,
        dt: f32,
        arm: bool,
        gas: [f32; 2],
        ready: bool,
        rate: f32,
    ) {
        if !arm {
            self.held = None;
            self.released = true;
        }
        if self.armed {
            if arm && self.released {
                *self = Self::default();
                return;
            }
            self.throttle =
                (self.throttle + (gas[0] - gas[1]) * rate * dt.clamp(0., 0.05)).clamp(0., 1.);
        } else {
            self.throttle = 0.;
            if ready
                && arm
                && self.released
                && gas.iter().all(|v| *v <= 0.02)
                && self.sticks.iter().all(|v| v.abs() < 0.08)
            {
                let start = self.held.get_or_insert(now);
                if now.duration_since(*start) >= Duration::from_millis(1500) {
                    self.armed = true;
                    self.released = false;
                    self.held = None;
                }
            } else {
                self.held = None;
                if arm {
                    self.released = false;
                }
            }
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Control,
    TelemetryOnly,
}

#[derive(Default, Clone)]
pub struct State {
    pub cfg: Profile,
    pub index: usize,
    pub ctrl: Control,
    pub telem: Telemetry,
    pub pad: String,
    pub switch_pad: bool,
    pub triggers: [f32; 2],
    pub raw: [f32; 4],
    pub tick: Option<Instant>,
    pub requested: bool,
    pub mode: Mode,
    pub live: bool,
    pub status: String,
    pub hz: f32,
    pub gap: f32,
    pub age: f32,
    pub log: String,
    pub log_base: String,
    pub write_ms: f32,
    pub trace_lost: u64,
    pub keys: [bool; 4],
    pub calibration: Option<([f32; 3], [f32; 3])>,
    pub rec: bool,
    pub session: u64,
}
impl State {
    pub fn controls_enabled(&self) -> bool {
        self.mode == Mode::Control && self.healthy()
    }
    pub fn connect(&mut self, mode: Mode) {
        if self.requested {
            return;
        }
        self.mode = if mode == Mode::Control && !self.healthy() {
            Mode::TelemetryOnly
        } else {
            mode
        };
        self.ctrl = Default::default();
        self.rec = false;
        self.keys = [false; 4];
        self.session += 1;
        self.requested = true;
        self.status = "Открытие порта".into();
        self.log.clear();
        self.trace_lost = 0;
        self.write_ms = 0.;
        self.gap = 0.;
        self.age = 0.;
    }
    pub fn stop(&mut self, msg: &str) {
        self.requested = false;
        self.mode = Mode::Control;
        self.keys = [false; 4];
        self.live = false;
        self.ctrl = Control::default();
        self.status = msg.into();
        self.hz = 0.;
        self.rec = false;
        self.telem = Telemetry::default();
    }
    pub fn healthy(&self) -> bool {
        !self.pad.is_empty()
            && self
                .tick
                .is_some_and(|t| t.elapsed() < Duration::from_millis(100))
    }
    pub fn warning(&self) -> &'static str {
        if !self.live || self.mode != Mode::Control {
            return "";
        }
        if !self.telem.ready() {
            return "Нет свежей связи с бортом";
        }
        if self.cfg.betaflight {
            match self.telem.bf_state() {
                "—" => return "FC · нет статуса Betaflight",
                "FAILSAFE" => return "FC · FAILSAFE",
                "Блокировка" if !self.ctrl.armed => return "FC · ARM заблокирован",
                "ARM" if !self.ctrl.armed => return "FC · ARM при низком CH5",
                _ => {}
            }
        }
        if self.telem.lq < 60 {
            return "Низкий LQ";
        }
        if fresh(self.telem.battery)
            && self.cfg.low_volts > 0.
            && self.telem.voltage < self.cfg.low_volts
        {
            return "Низкое напряжение";
        }
        if (self.cfg.low_volts > 0. || self.telem.battery.is_some()) && !fresh(self.telem.battery) {
            return "Батарея · нет данных";
        }
        ""
    }
    pub fn action(&mut self, i: usize, down: bool) {
        if !self.controls_enabled() {
            return;
        }
        if i == 2 {
            self.rec = down;
        } else if down {
            self.ctrl.aux[i] = !self.ctrl.aux[i];
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn limits() {
        let p = Profile::default();
        let c = Control {
            sticks: p.sticks([-1., 1., 0.04, 0.]),
            ..Default::default()
        };
        assert_eq!(&c.channels()[..5], &[172, 1811, 172, 992, 172]);
    }
    #[test]
    fn guard() {
        let mut c = Control::default();
        let t = Instant::now();
        for (arm, gas, ready) in [
            (true, 0., true),
            (false, 0., true),
            (true, 1., true),
            (true, 0., false),
        ] {
            c.step(t, 0.01, arm, [gas, 0.], ready, 0.35);
            assert!(c.held.is_none());
        }
        c.step(t, 0.01, false, [0.; 2], true, 0.35);
        c.step(t, 0.01, true, [0.; 2], true, 0.35);
        assert!(!c.armed);
        c.step(t + Duration::from_secs(2), 0.01, true, [0.; 2], true, 0.35);
        assert!(c.armed);
        c.step(t, 0.02, false, [0.5, 0.], false, 0.35);
        assert!((c.throttle - 0.0035).abs() < 0.0001);
        c.step(t, 0.01, false, [0.; 2], true, 0.35);
        c.step(t, 0.01, true, [0.; 2], true, 0.35);
        assert!(!c.armed);
        assert_eq!(c.throttle, 0.);
    }
}
