use serialport;
use gilrs::{Gilrs, Button, Axis};
use std::time::{Duration, Instant};
use std::thread;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::rc::Rc;

slint::include_modules!();

// Параметры управления стиками
const STICK_DEADZONE: f32 = 0.05;
const STICK_SENSITIVITY: f32 = 1.2;
const STICK_EXPO: f32 = 1.3;

/// CRC8-DVB-S2 (Полином 0xD5)
fn crc8_dvb_s2(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &byte in data {
        crc ^= byte;
        for _ in 0..8 {
            if (crc & 0x80) != 0 { crc = (crc << 1) ^ 0xD5; } 
            else { crc <<= 1; }
        }
    }
    crc
}

fn map_trigger(val: f32) -> u16 { (val * 1639.0 + 172.0) as u16 }

fn map_axis(val: f32) -> u16 { 
    let val_with_dz = if val.abs() < STICK_DEADZONE {
        0.0 
    } else {
        (val - val.signum() * STICK_DEADZONE) / (1.0 - STICK_DEADZONE)
    };
    let expo_val = val_with_dz.abs().powf(STICK_EXPO) * val_with_dz.signum();
    (expo_val * 819.0 * STICK_SENSITIVITY + 992.0) as u16 
}

fn build_crsf_packet(channels: &[u16; 16]) -> [u8; 26] {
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
            if idx < 25 { packet[idx] = (bit_buf & 0xFF) as u8; idx += 1; }
            bit_buf >>= 8; bit_len -= 8;
        }
    }
    packet[25] = crc8_dvb_s2(&packet[2..25]);
    packet
}

#[derive(Clone, Default)]
struct TelemetryData {
    voltage: f32,
    current: f32,
    capacity: i32,
    rssi: i8,
    lat: f32,
    lon: f32,
    alt: f32,
    speed: f32,
    sats: u8,
    pitch: f32,
    roll: f32,
    yaw: f32,
    raw_hex: String,
    version: String, // НОВОЕ ПОЛЕ
}

struct AppState {
    channels: [u16; 16],
    armed: bool,
    aux2: bool,
    aux3: bool,
    aux4: bool,
    aux5: bool,
    aux6: bool,
    aux7: bool,
    aux8: bool,
    aux9: bool,
    throttle_val: f32,
    gamepad_name: String,
    port_status: String,
    reconnect_requested: bool,
    available_ports: Vec<String>,
    selected_port: String,
    selected_baud: u32,
    telemetry: TelemetryData,
    last_telemetry_time: Instant,
    roll: f32,
    pitch: f32,
    yaw: f32,
}

fn main() {
    let initial_ports: Vec<String> = serialport::available_ports()
        .map(|ports| ports.into_iter().map(|p| p.port_name).collect())
        .unwrap_or_default();
    
    let default_port = initial_ports.first().cloned().unwrap_or_else(|| "COM3".to_string());

    let state = Arc::new(Mutex::new(AppState {
        channels: [992; 16],
        armed: false,
        aux2: false,
        aux3: false,
        aux4: false,
        aux5: false,
        aux6: false,
        aux7: false,
        aux8: false,
        aux9: false,
        throttle_val: 0.0,
        gamepad_name: "Не подключен".to_string(),
        port_status: "Ожидание...".to_string(),
        reconnect_requested: false,
        available_ports: initial_ports.clone(),
        selected_port: default_port.clone(),
        selected_baud: 921_600,
        telemetry: TelemetryData {
            version: "---".to_string(), // Инициализация версии
            ..Default::default()
        },
        last_telemetry_time: Instant::now(),
        roll: 0.0,
        pitch: 0.0,
        yaw: 0.0,
    }));
    let state_clone = Arc::clone(&state);

    // Serial/Gamepad thread
    thread::spawn(move || {
        let mut port_tx: Option<Box<dyn serialport::SerialPort>> = None;
        let mut gilrs = Gilrs::new().unwrap();
        let period = Duration::from_micros(2000);
        let dt = period.as_secs_f32();
        let throttle_speed: f32 = 0.35;
        let mut current_port_name = String::new();
        let mut current_baud = 0;
        let mut last_ping = Instant::now();

        loop {
            let start = Instant::now();
            let mut reconnect = false;
            let mut target_port = String::new();
            let mut target_baud = 921_600;
            
            {
                let mut s = state_clone.lock().unwrap();
                if s.reconnect_requested || s.selected_port != current_port_name || s.selected_baud != current_baud {
                    s.reconnect_requested = false;
                    reconnect = true;
                    target_port = s.selected_port.clone();
                    target_baud = s.selected_baud;
                    current_port_name = target_port.clone();
                    current_baud = target_baud;
                }
            }

            if reconnect || (port_tx.is_none() && !target_port.is_empty()) {
                port_tx = None;
                if !target_port.is_empty() {
                    match serialport::new(&target_port, target_baud)
                        .timeout(Duration::from_millis(10))
                        .open() 
                    {
                        Ok(p) => {
                            state_clone.lock().unwrap().port_status = "OK".to_string();
                            port_tx = Some(p);
                        },
                        Err(e) => {
                            state_clone.lock().unwrap().port_status = format!("Ошибка: {}", e);
                        }
                    };
                }
            }
            
            // Принудительный запрос телеметрии каждые 500мс
            if last_ping.elapsed() >= Duration::from_millis(500) {
                if let Some(ref mut port) = port_tx {
                    // Link Statistics
                    let mut ping = [0u8; 15];
                    ping[0] = 0xC8;
                    ping[1] = 13;
                    ping[2] = 0x14;
                    for j in 3..13 { ping[j] = 0x64; }
                    ping[14] = crc8_dvb_s2(&ping[2..14]);
                    let _ = port.write_all(&ping);

                    // MSP Request
                    let mut msp_req = [0xC8, 0x06, 0x7A, 0x00, 0x65, 0x00, 0x00, 0x00];
                    msp_req[7] = crc8_dvb_s2(&msp_req[2..7]);
                    let _ = port.write_all(&msp_req);

                    // Device Info (Запрос версии)
                    let mut device_info = [0xC8, 0x04, 0x29, 0xEE, 0xEF, 0x00];
                    device_info[5] = crc8_dvb_s2(&device_info[2..5]);
                    let _ = port.write_all(&device_info);

                    let _ = port.flush();
                    last_ping = Instant::now();
                }
            }

            // Gamepad events
            while let Some(event) = gilrs.next_event() {
                let mut s = state_clone.lock().unwrap();
                match event.event {
                    gilrs::EventType::ButtonPressed(Button::South, _) | 
                    gilrs::EventType::ButtonPressed(Button::LeftTrigger, _) => {
                        s.armed = !s.armed;
                        if !s.armed { s.throttle_val = 0.0; }
                    }
                    gilrs::EventType::ButtonPressed(Button::RightTrigger, _) => {
                        s.aux2 = !s.aux2;
                    }
                    gilrs::EventType::ButtonPressed(Button::East, _) => {
                        s.aux3 = !s.aux3;
                    }
                    gilrs::EventType::ButtonPressed(Button::West, _) => {
                        s.throttle_val = 0.75;
                    }
                    _ => {}
                }
            }

            {
                let mut s = state_clone.lock().unwrap();
                
                // Чтение телеметрии
                if let Some(ref mut port) = port_tx {
                    let mut read_buf = [0u8; 256]; // Увеличили буфер для длинных пакетов
                    if let Ok(n) = port.read(&mut read_buf) {
                        if n > 0 {
                            // Ограничиваем вывод HEX, чтобы UI не лагал
                            s.telemetry.raw_hex = read_buf[..std::cmp::min(n, 64)].iter()
                                .map(|b| format!("{:02X}", b))
                                .collect::<Vec<_>>()
                                .join(" ");
                            
                            for i in 0..n {
                                // Батарея
                                if i + 10 < n && read_buf[i] == 0xC8 && read_buf[i+2] == 0x08 {
                                    s.telemetry.voltage = ((read_buf[i+3] as u16) << 8 | read_buf[i+4] as u16) as f32 / 10.0;
                                    s.telemetry.current = ((read_buf[i+5] as u16) << 8 | read_buf[i+6] as u16) as f32 / 10.0;
                                    s.telemetry.capacity = ((read_buf[i+7] as u32) << 16 | (read_buf[i+8] as u32) << 8 | read_buf[i+9] as u32) as i32;
                                    s.last_telemetry_time = Instant::now();
                                }
                                // Link Stat
                                if i + 12 < n && read_buf[i] == 0xC8 && read_buf[i+2] == 0x14 {
                                    s.telemetry.rssi = read_buf[i+3] as i8;
                                    s.last_telemetry_time = Instant::now();
                                }
                                // GPS
                                if i + 17 < n && read_buf[i] == 0xC8 && read_buf[i+2] == 0x02 {
                                    s.telemetry.lat = i32::from_be_bytes([read_buf[i+3], read_buf[i+4], read_buf[i+5], read_buf[i+6]]) as f32 / 1e7;
                                    s.telemetry.lon = i32::from_be_bytes([read_buf[i+7], read_buf[i+8], read_buf[i+9], read_buf[i+10]]) as f32 / 1e7;
                                    s.telemetry.speed = u16::from_be_bytes([read_buf[i+11], read_buf[i+12]]) as f32 * 0.1;
                                    s.telemetry.alt = u16::from_be_bytes([read_buf[i+15], read_buf[i+16]]) as f32 - 1000.0;
                                    s.telemetry.sats = read_buf[i+17];
                                    s.last_telemetry_time = Instant::now();
                                }
                                // Vario / Sonar Altitude (0x07)
                                if i + 6 < n && read_buf[i] == 0xC8 && read_buf[i+2] == 0x07 {
                                    // Высота (байты 5 и 6 payload)
                                    let raw_alt = i16::from_be_bytes([read_buf[i+5], read_buf[i+6]]) as f32;
                                    
                                    // Если высота маленькая (например, < 3м), скорее всего, это данные сонара
                                    s.telemetry.alt = raw_alt / 100.0; // Конвертируем см в метры
                                    
                                    s.last_telemetry_time = Instant::now();
                                }
                                // Attitude
                                if i + 8 < n && read_buf[i] == 0xC8 && read_buf[i+2] == 0x1E {
                                    s.telemetry.pitch = i16::from_be_bytes([read_buf[i+3], read_buf[i+4]]) as f32 / 10000.0 * 57.2958;
                                    s.telemetry.roll = i16::from_be_bytes([read_buf[i+5], read_buf[i+6]]) as f32 / 10000.0 * 57.2958;
                                    s.telemetry.yaw = i16::from_be_bytes([read_buf[i+7], read_buf[i+8]]) as f32 / 10000.0 * 57.2958;
                                    s.last_telemetry_time = Instant::now();
                                }
                                
                                // === НОВОЕ: Парсинг версии (0x2B Device Info) ===
                                if i + 5 < n && read_buf[i] == 0xC8 && read_buf[i+2] == 0x2B {
                                    let packet_len = read_buf[i+1] as usize;
                                    if i + packet_len + 2 <= n {
                                        let mut null_idx = 0;
                                        // Ищем конец строки имени
                                        for j in (i + 5)..(i + packet_len) {
                                            if read_buf[j] == 0x00 {
                                                null_idx = j;
                                                break;
                                            }
                                        }
                                        if null_idx > 0 && null_idx + 12 < (i + packet_len + 2) {
                                            let sw_offset = null_idx + 9; // Смещение до версии
                                            let major = read_buf[sw_offset];
                                            let minor = read_buf[sw_offset + 1];
                                            let patch = read_buf[sw_offset + 2];
                                            s.telemetry.version = format!("{}.{}.{}", major, minor, patch);
                                            s.last_telemetry_time = Instant::now();
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Gamepad input
                if let Some((_, gamepad)) = gilrs.gamepads().next() {
                    s.gamepad_name = gamepad.name().to_string();
                    if gamepad.is_pressed(Button::RightTrigger2) {
                        s.throttle_val = (s.throttle_val + throttle_speed * dt).min(1.0);
                    }
                    if gamepad.is_pressed(Button::LeftTrigger2) {
                        s.throttle_val = (s.throttle_val - throttle_speed * dt).max(0.0);
                    }
                    
                    let lx = gamepad.value(Axis::LeftStickX);
                    let ly = gamepad.value(Axis::LeftStickY);
                    let rx = gamepad.value(Axis::RightStickX);
                    
                    s.channels[0] = map_axis(lx);
                    s.channels[1] = map_axis(ly);
                    s.channels[3] = map_axis(rx);
                    s.channels[2] = map_trigger(s.throttle_val);
                    
                    // Для UI
                    s.roll = lx;
                    s.pitch = -ly;
                    s.yaw = rx;
                } else {
                    s.gamepad_name = "Не подключен".to_string();
                }

                // AUX channels
                s.channels[4] = if s.armed { 1811 } else { 172 };
                s.channels[5] = if s.aux2 { 1811 } else { 172 };
                s.channels[6] = if s.aux3 { 1811 } else { 172 };
                s.channels[7] = if s.aux4 { 1811 } else { 172 };
                s.channels[8] = if s.aux5 { 1811 } else { 172 };
                s.channels[9] = if s.aux6 { 1811 } else { 172 };
                s.channels[10] = if s.aux7 { 1811 } else { 172 };
                s.channels[11] = if s.aux8 { 1811 } else { 172 };
                s.channels[12] = if s.aux9 { 1811 } else { 172 };

                // Отправка
                if let Some(ref mut port) = port_tx {
                    let out_packet = build_crsf_packet(&s.channels);
                    if port.write_all(&out_packet).is_ok() {
                        let _ = port.flush();
                        // УДАЛЕНО port.clear() - чтобы не стирать телеметрию!
                    }
                }
            }

            let elapsed = start.elapsed();
            if period > elapsed { thread::sleep(period - elapsed); }
        }
    });

    // Slint UI
    let app = Root::new().unwrap();
    let app_weak = app.as_weak();
    let state_ui = Arc::clone(&state);

    // Timer для обновления UI
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(16), move || {
        let app = app_weak.upgrade().unwrap();
        let s = state_ui.lock().unwrap();
        
        app.set_gamepad_name(s.gamepad_name.clone().into());
        app.set_port_status(s.port_status.clone().into());
        app.set_armed(s.armed);
        app.set_aux2(s.aux2);
        app.set_aux3(s.aux3);
        app.set_aux4(s.aux4);
        app.set_aux5(s.aux5);
        app.set_aux6(s.aux6);
        app.set_aux7(s.aux7);
        app.set_aux8(s.aux8);
        app.set_aux9(s.aux9);
        app.set_roll(s.roll);
        app.set_pitch(s.pitch);
        app.set_yaw(s.yaw);
        app.set_throttle(s.throttle_val);
        
        // Передаем телеметрию
        app.set_telem_version(s.telemetry.version.clone().into()); // НОВОЕ СВОЙСТВО
        app.set_telem_voltage(s.telemetry.voltage);
        app.set_telem_current(s.telemetry.current);
        app.set_telem_sats(s.telemetry.sats as i32);
        app.set_telem_alt(s.telemetry.alt);
        app.set_telem_speed(s.telemetry.speed);
        app.set_telem_rssi(s.telemetry.rssi as f32);
        app.set_telem_pitch(s.telemetry.pitch);
        app.set_telem_roll(s.telemetry.roll);
        app.set_telem_yaw(s.telemetry.yaw);
        app.set_telem_lat(s.telemetry.lat);
        app.set_telem_lon(s.telemetry.lon);
        app.set_telem_raw_hex(s.telemetry.raw_hex.clone().into());
        
        // Обновление портов
        let ports_model: ModelRc<SharedString> = ModelRc::from(
            Rc::new(VecModel::from(
                s.available_ports.iter().map(|p| SharedString::from(p.as_str())).collect::<Vec<_>>()
            ))
        );
        app.set_port_model(ports_model);
    });

    // Callbacks
    let state_cb = Arc::clone(&state);
    app.on_arm_toggled(move || {
        let mut s = state_cb.lock().unwrap();
        s.armed = !s.armed;
        if !s.armed { s.throttle_val = 0.0; }
    });

    let state_cb = Arc::clone(&state);
    app.on_aux2_toggled(move || {
        let mut s = state_cb.lock().unwrap();
        s.aux2 = !s.aux2;
    });

    let state_cb = Arc::clone(&state);
    app.on_aux3_toggled(move || {
        let mut s = state_cb.lock().unwrap();
        s.aux3 = !s.aux3;
    });
    let state_cb = Arc::clone(&state);
    app.on_aux4_pressed(move || {
        state_cb.lock().unwrap().aux4 = true;
    });

    let state_cb = Arc::clone(&state);
    app.on_aux4_released(move || {
        state_cb.lock().unwrap().aux4 = false;
    });

    let state_cb = Arc::clone(&state);
    app.on_aux5_toggled(move || {
        let mut s = state_cb.lock().unwrap();
        s.aux5 = !s.aux5;
    });

    let state_cb = Arc::clone(&state);
    app.on_aux6_toggled(move || {
        let mut s = state_cb.lock().unwrap();
        s.aux6 = !s.aux6;
    });

    let state_cb = Arc::clone(&state);
    app.on_aux7_toggled(move || {
        let mut s = state_cb.lock().unwrap();
        s.aux7 = !s.aux7;
    });

    let state_cb = Arc::clone(&state);
    app.on_aux8_toggled(move || {
        let mut s = state_cb.lock().unwrap();
        s.aux8 = !s.aux8;
    });

    let state_cb = Arc::clone(&state);
    app.on_aux9_toggled(move || {
        let mut s = state_cb.lock().unwrap();
        s.aux9 = !s.aux9;
    });
    let state_cb = Arc::clone(&state);
    app.on_port_selected(move |port: SharedString| {
        state_cb.lock().unwrap().selected_port = port.to_string();
    });

    let state_cb = Arc::clone(&state);
    app.on_baud_selected(move |baud: SharedString| {
        if let Ok(b) = baud.to_string().parse::<u32>() {
            state_cb.lock().unwrap().selected_baud = b;
        }
    });

    let state_cb = Arc::clone(&state);    
    app.on_reconnect(move || {
        state_cb.lock().unwrap().reconnect_requested = true;
    });

    let state_cb = Arc::clone(&state);
    app.on_refresh_ports(move || {
        if let Ok(ports) = serialport::available_ports() {
            state_cb.lock().unwrap().available_ports = ports.into_iter().map(|p| p.port_name).collect();
        }
    });

    app.run().unwrap();
}