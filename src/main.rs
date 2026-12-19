mod control;
mod crsf;
mod input;
mod link;
mod video;
use control::*;
use crsf::fresh;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::{
    cell::RefCell,
    fs,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
slint::include_modules!();
type Shared = Arc<Mutex<State>>;
fn folder() -> PathBuf {
    std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| ".".into())).join(".config")
        })
        .join("DeckCRSF")
}
fn ports() -> Vec<String> {
    serialport::available_ports()
        .unwrap_or_default()
        .into_iter()
        .map(|p| p.port_name)
        .collect()
}
#[derive(serde::Serialize, serde::Deserialize)]
struct Profiles {
    selected: usize,
    items: [Profile; 3],
}
impl Default for Profiles {
    fn default() -> Self {
        Self {
            selected: 0,
            items: std::array::from_fn(|i| Profile {
                name: format!("Профиль {}", i + 1),
                ..Default::default()
            }),
        }
    }
}
impl Profiles {
    fn load() -> Result<Self, String> {
        let data = match fs::read(folder().join("profiles.json")) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.to_string()),
        };
        let profiles: Self = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
        if profiles.selected >= 3 || !profiles.items.iter().all(Profile::valid) {
            return Err("Проверьте profiles.json".into());
        }
        Ok(profiles)
    }
    fn save(&self) -> std::io::Result<()> {
        let path = folder();
        fs::create_dir_all(&path)?;
        fs::write(path.join("profiles.tmp"), serde_json::to_vec_pretty(self)?)?;
        fs::rename(path.join("profiles.tmp"), path.join("profiles.json"))
    }
}
fn options(p: &Profile) -> Vec<String> {
    let mut labels = vec![
        format!("Зона {:.0}%", 100. * p.deadzone),
        format!("Expo {:.1}", p.expo),
        format!("Усиление {:.1}", p.gain),
        format!("Газ {:.0}% / с", 100. * p.rate),
        if p.low_volts == 0. {
            "Батарея · выкл".into()
        } else {
            format!("Порог {:.1} V", p.low_volts)
        },
        format!("Вибрация · {}", if p.rumble { "вкл" } else { "выкл" }),
    ];
    for i in 0..3 {
        labels.push(format!(
            "{}   {}{}",
            ["Roll", "Pitch", "Yaw"][i],
            if p.inverted[i] { "−" } else { "+" },
            ["LX", "LY", "RX", "RY"][p.axes[i]]
        ));
    }
    for (i, b) in p.aux.iter().enumerate() {
        labels.push(format!(
            "{}   {}",
            if i == 2 {
                "REC".into()
            } else {
                format!("AUX {}", i + 2)
            },
            ["B", "X", "R1", "Y", "↑", "↓", "←", "→", "—"][*b]
        ));
    }
    labels.push(if p.betaflight {
        "FC · Betaflight".into()
    } else {
        "FC · CRSF".into()
    });
    labels
}
fn adjust(p: &mut Profile, id: i32, d: i32) {
    let f = d as f32;
    match id {
        20 => p.deadzone = (p.deadzone + 0.01 * f).clamp(0., 0.3),
        21 => p.expo = (p.expo + 0.1 * f).clamp(0.5, 3.),
        22 => p.gain = (p.gain + 0.1 * f).clamp(0.1, 2.),
        23 => p.rate = (p.rate + 0.05 * f).clamp(0.05, 1.),
        24 => {
            p.low_volts = if p.low_volts == 0. {
                if d > 0 { 3. } else { 25. }
            } else if p.low_volts < 3.05 && d < 0 {
                0.
            } else {
                (p.low_volts + f * 0.1).clamp(0., 100.)
            }
        }
        25 => p.rumble = !p.rumble,
        26..=28 => {
            let i = (id - 26) as usize;
            p.inverted[i] = !p.inverted[i];
            if !p.inverted[i] {
                p.axes[i] = (p.axes[i] + 1) % 4;
                p.center[i] = 0.;
                p.span[i] = 1.;
            }
        }
        29..=36 => {
            let idx = (id - 29) as usize;
            let next = (p.aux[idx] + 1) % 9;
            if next < 8 {
                if let Some(other) = p.aux.iter().position(|v| *v == next) {
                    p.aux[other] = 8;
                }
            }
            p.aux[idx] = next;
        }
        _ => {}
    }
}
fn calibrate(s: &mut State) {
    if !s.healthy() {
        s.status = "Нужен геймпад".into();
        return;
    }
    let raw = s.cfg.axes.map(|i| s.raw[i]);
    if let Some((lo, hi)) = s.calibration {
        let span: [f32; 3] = std::array::from_fn(|i| (hi[i] - raw[i]).min(raw[i] - lo[i]));
        if span.iter().any(|v| *v < 0.5) || raw.iter().any(|v| v.abs() > 0.3) {
            s.status = "Полный ход по всем осям, затем отпустите стики".into();
            return;
        }
        s.cfg.center = raw;
        s.cfg.span = span;
        s.calibration = None;
        s.status = "Откалибровано · сохраните профиль".into();
    } else {
        s.calibration = Some((raw, raw));
        s.status = "Опишите круги и отпустите стики".into();
    }
}
fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(v)))
}
fn show(ui: &Root, s: &State, v: &mut video::Video) {
    if let Some(bytes) = v.read() {
        ui.set_video(slint::Image::from_rgb8(
            slint::SharedPixelBuffer::clone_from_slice(&bytes, video::W, video::H),
        ));
    }
    ui.set_visible_video(v.last.is_some());
    let c = &s.ctrl;
    let t = &s.telem;
    let p = &s.cfg;
    ui.set_roll(c.sticks[0]);
    ui.set_pitch(c.sticks[1]);
    ui.set_yaw(c.sticks[2]);
    ui.set_throttle(c.throttle);
    ui.set_armed(c.armed);
    ui.set_busy(s.requested);
    ui.set_controls_enabled(s.controls_enabled());
    ui.set_aux(model(c.aux.to_vec()));
    let warn = s.warning();
    ui.set_alert(!warn.is_empty() || s.status.starts_with("STOP"));
    let details = vec![
        p.name.clone(),
        if p.port.is_empty() {
            "Выбор порта".into()
        } else {
            p.port.clone()
        },
        p.baud.to_string(),
        if warn.is_empty() {
            s.status.clone()
        } else {
            warn.into()
        },
        if s.mode == Mode::Bench {
            format!(
                "TX {:.0} Гц   ·   RX {} байт   ·   ARM выкл.",
                s.hz, t.bytes
            )
        } else if s.mode == Mode::Passive {
            format!("RX {} байт   ·   TX выключен", t.bytes)
        } else {
            format!(
                " {:.0} Гц   ·   Δ max {:.1} мс   ·   ввод {:.1} мс",
                s.hz, s.gap, s.age
            )
        },
        if v.status.is_empty() {
            "Видео выключено".into()
        } else {
            v.status.clone()
        },
        if fresh(t.battery) {
            format!(
                "{:.1} V    {:.1} A    {} mAh    {}%",
                t.voltage, t.current, t.mah, t.percent
            )
        } else {
            "Батарея   —".into()
        },
        if fresh(t.link) {
            format!("LQ {}%    {} dBm    SNR {} dB", t.lq, t.rssi, t.snr)
        } else {
            "LQ   —     RSSI   —     SNR   —".into()
        },
        if fresh(t.mode_at) {
            if p.betaflight {
                format!("BF   {}   ·   {}", t.mode, t.bf_state())
            } else {
                format!("Режим   {}", t.mode)
            }
        } else {
            "Режим FC   —".into()
        },
        if fresh(t.gps) {
            format!("GPS {}   {:.5}   {:.5}", t.sats, t.lat, t.lon)
        } else {
            "GPS   —".into()
        },
        format!(
            "{}    {}",
            if fresh(t.gps) {
                format!("{} м   {:.1} км/ч", t.alt, t.speed)
            } else {
                "Высота   —".into()
            },
            if fresh(t.vario) {
                format!("{:+.1} м/с", t.climb)
            } else {
                "".into()
            }
        ),
        if fresh(t.attitude) {
            format!(
                "P {:.0}°   R {:.0}°   Y {:.0}°",
                t.angles[0], t.angles[1], t.angles[2]
            )
        } else {
            "P   —     R   —     Y   —".into()
        },
        if !s.controls_enabled() {
            "Управление заблокировано".into()
        } else if c.armed {
            "CH5  ·  ARM".into()
        } else if let Some(h) = c.held {
            format!("ARM  {:.1} с", 1.5 - h.elapsed().as_secs_f32())
        } else {
            "CH5  ·  DISARM".into()
        },
        format!(
            "Газ {:.0}%   ·   Yaw {:+.0}%",
            c.throttle * 100.,
            c.sticks[2] * 100.
        ),
        if s.mode != Mode::Control {
            "Для управления переподключитесь".into()
        } else if !s.healthy() {
            "Нужен геймпад".into()
        } else if c.armed {
            "Снять ARM · A + L1".into()
        } else {
            "ARM · A + L1 на 1,5 с".into()
        },
        if s.calibration.is_some() {
            "Готово".into()
        } else {
            "Центр".into()
        },
        if s.live {
            format!("{}  CRC {}   {}", t.device, t.bad, t.raw)
        } else {
            format!(
                "R2 {:.0}%    L2 {:.0}%    ·    F1–F4 / F13–F16   AUX 6–9",
                s.triggers[0] * 100.,
                s.triggers[1] * 100.
            )
        },
        format!("{}   {}", v.status, s.log).trim().to_owned(),
        if s.pad.is_empty() {
            "Нет геймпада".into()
        } else {
            s.pad.clone()
        },
    ];
    ui.set_info(model(details.into_iter().map(SharedString::from).collect()));
    if ui.get_settings() {
        ui.set_opts(model(
            options(p).into_iter().map(SharedString::from).collect(),
        ));
    }
}

fn main() -> Result<(), slint::PlatformError> {
    let preview = std::env::args().any(|a| a == "--snapshot");
    if preview {
        slint::BackendSelector::new()
            .backend_name("winit".into())
            .renderer_name("software".into())
            .select()?;
    }
    let ui = Root::new()?;
    let mut list = if preview { Vec::new() } else { ports() };
    let (mut profiles, status) = match Profiles::load() {
        Ok(p) => (p, "Стенд · передача выключена".to_string()),
        Err(e) => (Profiles::default(), format!("Ошибка настроек · {e}")),
    };
    let index = profiles.selected;
    let s = State {
        cfg: profiles.items[index].clone(),
        index,
        status,
        ..Default::default()
    };
    ui.set_camera(s.cfg.camera.clone().into());
    let shared = Arc::new(Mutex::new(s));
    let video = Rc::new(RefCell::new(video::Video::default()));
    if !preview {
        for worker in [input::poll, link::serial, link::logs] {
            let state = shared.clone();
            thread::spawn(move || worker(state));
        }
    }
    let state = shared.clone();
    ui.on_rear(move |i, down| {
        let mut s = state.lock().unwrap();
        if s.controls_enabled() {
            s.keys[i as usize] = down;
        }
    });
    let state = shared.clone();
    let weak = ui.as_weak();
    let player = video.clone();
    ui.on_act(move |action, d| {
        let ui = weak.unwrap();
        match action {
            6 => {
                ui.window().set_fullscreen(!ui.window().is_fullscreen());
                return;
            }
            5 => {
                player.borrow_mut().toggle(&ui.get_camera());
                return;
            }
            3 => {
                list = ports();
                state.lock().unwrap().status = format!("Портов · {}", list.len());
                return;
            }
            _ => {}
        }
        let mut s = state.lock().unwrap();
        if action == 7 {
            s.ctrl = Default::default();
            return;
        }
        if (10..=17).contains(&action) {
            s.action((action - 10) as usize, d == 1);
            return;
        }
        if s.requested {
            if action == 4 && !s.ctrl.armed {
                s.stop("Передача остановлена");
            }
            return;
        }
        s.cfg.camera = ui.get_camera().trim().into();
        match action {
            0 => {
                profiles.items[s.index] = s.cfg.clone();
                s.index = (s.index + 1) % 3;
                s.cfg = profiles.items[s.index].clone();
                s.ctrl = Default::default();
                s.calibration = None;
                ui.set_camera(s.cfg.camera.clone().into());
                player.borrow_mut().stop();
            }
            1 => {
                if list.is_empty() {
                    s.status = "Порты не найдены".into();
                    s.cfg.port.clear();
                } else {
                    let idx = list
                        .iter()
                        .position(|v| *v == s.cfg.port)
                        .map_or(0, |i| (i + 1) % list.len());
                    s.cfg.port = list[idx].clone();
                }
            }
            2 => {
                s.cfg.baud = match s.cfg.baud {
                    115200 => 420000,
                    420000 => 921600,
                    921600 => 3750000,
                    _ => 115200,
                }
            }
            4 => {
                if preview {
                    return;
                }
                let mode = if d == 2 {
                    Mode::Bench
                } else if d == 0 || !s.healthy() {
                    Mode::Passive
                } else {
                    Mode::Control
                };
                if !list.contains(&s.cfg.port) {
                    s.status = "Выберите доступный порт".into();
                } else if mode == Mode::Control
                    && (s.cfg.axes[0] == s.cfg.axes[1] || s.cfg.axes[..2].contains(&s.cfg.axes[2]))
                {
                    s.status = "Назначьте разные оси".into();
                } else {
                    s.connect(mode);
                }
            }
            9 => {
                s.switch_pad = true;
                s.tick = None;
            }
            8 => {
                s.calibration = None;
                s.keys = [false; 4];
            }
            20..=36 => {
                s.calibration = None;
                adjust(&mut s.cfg, action, d);
            }
            39 => s.cfg.betaflight = !s.cfg.betaflight,
            37 => calibrate(&mut s),
            38 => {
                profiles.selected = s.index;
                profiles.items[s.index] = s.cfg.clone();
                s.status = match profiles.save() {
                    Ok(()) => "Профили сохранены".into(),
                    Err(e) => format!("Ошибка записи · {e}"),
                };
            }
            _ => {}
        }
    });
    let timer = slint::Timer::default();
    let weak = ui.as_weak();
    let state = shared.clone();
    let player = video.clone();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(16),
        move || {
            if let Some(ui) = weak.upgrade() {
                let s = state.lock().unwrap().clone();
                show(&ui, &s, &mut player.borrow_mut());
            }
        },
    );
    show(&ui, &shared.lock().unwrap(), &mut video.borrow_mut());
    if preview {
        let weak = ui.as_weak();
        slint::Timer::single_shot(Duration::from_millis(700), move || {
            let ui = weak.unwrap();
            for settings in [false, true] {
                ui.set_settings(settings);
                show(
                    &ui,
                    &State {
                        status: "Стенд · передача выключена".into(),
                        ..Default::default()
                    },
                    &mut video::Video::default(),
                );
                if let Ok(img) = ui.window().take_snapshot() {
                    let _ = fs::write(
                        format!("target/ui-{settings}-{}x{}.rgba", img.width(), img.height()),
                        img.as_bytes(),
                    );
                }
            }
            let _ = slint::quit_event_loop();
        });
    } else if std::env::args().any(|a| a == "--fullscreen") {
        ui.window().set_fullscreen(true);
    }
    ui.run()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn settings_round_trip() {
        let mut p = Profiles::default();
        for id in 20..=36 {
            adjust(&mut p.items[0], id, 1);
        }
        let q: Profiles = serde_json::from_slice(&serde_json::to_vec(&p).unwrap()).unwrap();
        assert!(q.items[0].valid());
        assert_eq!(q.items[0].axes, p.items[0].axes);
        assert_eq!(options(&q.items[0]).len(), 18);
        let mut invalid = Profile::default();
        invalid.axes[0] = 4;
        assert!(!invalid.valid());
    }
    #[test]
    fn fc_status() {
        let mut t = crsf::Telemetry {
            mode_at: Some(std::time::Instant::now()),
            ..Default::default()
        };
        for (mode, expected) in [
            ("ACRO*", "DISARM"),
            ("ANGL!", "Блокировка"),
            ("AIR", "ARM"),
            ("!FS!", "FAILSAFE"),
            ("UNKNOWN", "—"),
        ] {
            t.mode = mode.into();
            assert_eq!(t.bf_state(), expected);
        }
        t.mode_at = None;
        t.mode = "AIR".into();
        assert_eq!(t.bf_state(), "—");
    }
    #[test]
    fn calibrate_limits() {
        let mut s = State {
            pad: "test".into(),
            tick: Some(std::time::Instant::now()),
            ..Default::default()
        };
        calibrate(&mut s);
        calibrate(&mut s);
        assert!(s.calibration.is_some());
        s.calibration = Some(([-0.8; 3], [0.8; 3]));
        calibrate(&mut s);
        assert_eq!(s.cfg.span, [0.8; 3]);
    }
}
