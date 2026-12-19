use crate::{Shared, control::Mode};
use gilrs::{Axis, Button::*, Gilrs, ff::*};
use std::time::{Duration, Instant};
pub fn poll(state: Shared) {
    let Ok(mut g) = Gilrs::new() else {
        state.lock().unwrap().status = "Ошибка Gilrs".into();
        return;
    };
    let timer = crate::pacing::Timer::new();
    let mut active = None;
    let mut prev = [true; 8];
    let mut last = Instant::now();
    let mut warning = false;
    let mut _effect = None;
    loop {
        timer.wait(Duration::from_millis(2));
        let mut lost = false;
        while let Some(e) = g.next_event() {
            if Some(e.id) == active && matches!(e.event, gilrs::EventType::Disconnected) {
                lost = true;
            }
        }
        let mut s = state.lock().unwrap();
        if std::mem::take(&mut s.switch_pad) && !s.requested {
            let ids: Vec<_> = g.gamepads().map(|(id, _)| id).collect();
            if let Some(i) = ids.iter().position(|id| Some(*id) == active) {
                active = Some(ids[(i + 1) % ids.len()]);
            }
            s.ctrl = Default::default();
            s.calibration = None;
            prev = [true; 8];
            s.pad.clear();
            _effect = None;
        }
        let found = g
            .gamepads()
            .find(|(id, _)| active.is_none() || active == Some(*id));
        let now = Instant::now();
        let elapsed = now.duration_since(last);
        last = now;
        if found.is_none() || lost || elapsed >= Duration::from_millis(100) {
            if s.requested && s.mode == Mode::Control {
                s.stop("STOP · потеря ввода");
            }
            s.pad.clear();
            s.tick = None;
            s.triggers = [0.; 2];
            s.ctrl = Default::default();
            s.calibration = None;
            s.rec = false;
            s.keys = [false; 4];
            active = None;
            _effect = None;
            prev = [true; 8];
            continue;
        }
        let (id, pad) = found.unwrap();
        if active.is_none() || s.pad.is_empty() {
            active = Some(id);
            s.pad = format!("#{} {}", id, pad.name());
        }
        s.tick = Some(now);
        if s.mode != Mode::Control {
            prev = [true; 8];
            continue;
        }
        s.raw = [
            Axis::LeftStickX,
            Axis::LeftStickY,
            Axis::RightStickX,
            Axis::RightStickY,
        ]
        .map(|a| pad.value(a));
        let raw = s.cfg.axes.map(|i| s.raw[i]);
        if let Some((lo, hi)) = &mut s.calibration {
            for i in 0..3 {
                lo[i] = lo[i].min(raw[i]);
                hi[i] = hi[i].max(raw[i]);
            }
        }
        let trigger = |button| {
            pad.button_data(button)
                .map_or(0., |b| b.value().clamp(0., 1.))
        };
        let gas = [trigger(RightTrigger2), trigger(LeftTrigger2)];
        s.triggers = gas;
        let chord = pad.is_pressed(South) && pad.is_pressed(LeftTrigger);
        let rate = s.cfg.rate;
        let ready = s.live && s.telem.ready() && s.warning().is_empty();
        s.ctrl.sticks = s.cfg.sticks(s.raw);
        s.ctrl
            .step(now, elapsed.as_secs_f32(), chord, gas, ready, rate);
        let buttons = [
            East,
            West,
            RightTrigger,
            North,
            DPadUp,
            DPadDown,
            DPadLeft,
            DPadRight,
        ]
        .map(|b| pad.is_pressed(b));
        let mut rec = s.rec;
        for (i, was) in prev.iter_mut().enumerate() {
            let b = s.cfg.aux[i];
            let down = (b < 8 && buttons[b]) || (i >= 4 && s.keys[i - 4]);
            if i == 2 {
                rec |= down;
            } else if down && !*was {
                s.action(i, true);
            }
            *was = down;
        }
        s.ctrl.aux[2] = rec;
        let alert = s.cfg.rumble && (!s.warning().is_empty() || s.status.starts_with("STOP"));
        let vibrate = alert && !warning && pad.is_ff_supported();
        warning = alert;
        drop(s);
        if vibrate {
            let duration = Ticks::from_ms(250);
            _effect = EffectBuilder::new()
                .add_effect(BaseEffect {
                    kind: BaseEffectType::Strong { magnitude: 40000 },
                    scheduling: Replay {
                        play_for: duration,
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .repeat(Repeat::For(duration))
                .gamepads(&[id])
                .finish(&mut g)
                .ok();
            if let Some(e) = &_effect {
                let _ = e.play();
            }
        }
    }
}
