use std::{
    io::Read,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::Instant,
};
pub const W: u32 = 960;
pub const H: u32 = 540;
type Frame = Arc<Mutex<Option<(Instant, Vec<u8>)>>>;
#[derive(Default)]
pub struct Video {
    child: Option<Child>,
    frame: Frame,
    pub last: Option<Instant>,
    pub status: String,
}
impl Video {
    pub fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        self.frame = Default::default();
        self.last = None;
        self.status.clear();
    }
    pub fn toggle(&mut self, source: &str) {
        if self.child.is_some() {
            self.stop();
            return;
        }
        if source.trim().is_empty() {
            self.status = "Укажите устройство UVC".into();
            return;
        }
        let mut cmd = Command::new("ffmpeg");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error"]);
        if source == "testsrc" {
            cmd.args(["-re", "-f", "lavfi", "-i", "testsrc2=size=960x540:rate=30"]);
        } else if cfg!(windows) {
            cmd.args(["-f", "dshow", "-i", &format!("video={source}")]);
        } else {
            cmd.args(["-f", "v4l2", "-i", source]);
        }
        cmd.args([
            "-an",
            "-vf",
            "scale=960:540:force_original_aspect_ratio=decrease,pad=960:540:(ow-iw)/2:(oh-ih)/2",
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .stdout(Stdio::piped());
        match cmd.spawn() {
            Ok(mut child) => {
                self.status = "Запуск UVC".into();
                let mut pipe = child.stdout.take().unwrap();
                self.child = Some(child);
                self.frame = Default::default();
                let frame = self.frame.clone();
                thread::spawn(move || {
                    loop {
                        let mut buf = vec![0; (W * H * 3) as usize];
                        if pipe.read_exact(&mut buf).is_err() {
                            break;
                        }
                        *frame.lock().unwrap() = Some((Instant::now(), buf));
                    }
                });
            }
            Err(e) => self.status = format!("FFmpeg · {e}"),
        }
    }
    pub fn read(&mut self) -> Option<Vec<u8>> {
        if self
            .child
            .as_mut()
            .is_some_and(|c| matches!(c.try_wait(), Ok(Some(_))))
        {
            self.stop();
            self.status = "Нет видео · проверьте UVC".into();
            return None;
        }
        if let Some((at, data)) = self.frame.lock().unwrap().take() {
            self.last = Some(at);
            self.status = "VIDEO".into();
            return Some(data);
        }
        if self.last.is_some_and(|t| t.elapsed().as_millis() > 500) {
            self.last = None;
            self.status = "Видео потеряно".into();
        }
        None
    }
}
impl Drop for Video {
    fn drop(&mut self) {
        self.stop();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "needs ffmpeg"]
    fn test_source() {
        let mut v = Video::default();
        v.toggle("testsrc");
        for _ in 0..100 {
            thread::sleep(std::time::Duration::from_millis(50));
            if let Some(frame) = v.read() {
                assert_eq!(frame.len(), 1555200);
                assert!(frame.iter().any(|b| *b > 0));
                return;
            }
        }
        panic!("{}", v.status);
    }
}
