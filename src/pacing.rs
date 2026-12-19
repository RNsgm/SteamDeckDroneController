use std::time::{Duration, Instant};

/// A per-thread timer. No changes to the system-wide timer resolution.
#[cfg(windows)]
mod platform {
    use std::{ptr, time::Duration};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
        System::Threading::*,
    };
    pub struct Timer(HANDLE);
    impl Timer {
        pub fn new() -> Self {
            // SAFETY: unnamed private timer with default security attributes.
            Self(unsafe {
                CreateWaitableTimerExW(
                    ptr::null(),
                    ptr::null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS,
                )
            })
        }
        pub fn wait(&self, duration: Duration) {
            if duration.is_zero() {
                return;
            }
            if !self.0.is_null() {
                // Negative values are relative deadlines in units of 100 ns.
                let due = -(duration.as_nanos().div_ceil(100) as i64);
                // SAFETY: we own the handle, due is valid during the call, no callback.
                let armed = unsafe { SetWaitableTimer(self.0, &due, 0, None, ptr::null(), 0) };
                if armed != 0 && unsafe { WaitForSingleObject(self.0, 100) } == WAIT_OBJECT_0 {
                    return;
                }
            }
            std::thread::sleep(duration);
        }
    }
    impl Drop for Timer {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: this is the sole owner of the handle.
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }
}
#[cfg(not(windows))]
mod platform {
    pub struct Timer;
    impl Timer {
        pub fn new() -> Self {
            Self
        }
        pub fn wait(&self, duration: std::time::Duration) {
            std::thread::sleep(duration)
        }
    }
}
pub use platform::Timer;

pub fn next_deadline(previous: Instant, period: Duration, now: Instant) -> Instant {
    let next = previous + period;
    // Skip missed slots instead of sending a catch-up burst.
    if next <= now { now + period } else { next }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_burst_after_stall() {
        let t = Instant::now();
        let p = Duration::from_millis(2);
        assert_eq!(next_deadline(t, p, t + p / 2), t + p);
        assert_eq!(next_deadline(t, p, t + p * 5), t + p * 6);
    }
}
