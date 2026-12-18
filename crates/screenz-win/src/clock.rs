use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

use crate::WinError;

/// Monotonic high-resolution timer backed by `QueryPerformanceCounter`.
#[derive(Debug, Clone, Copy)]
pub struct QpcClock {
    inv_freq_ms: f64,
}

impl QpcClock {
    pub fn new() -> Result<Self, WinError> {
        let mut freq = 0i64;
        // SAFETY: `freq` is a valid aligned pointer to an `i64`.
        unsafe { QueryPerformanceFrequency(&mut freq) }
            .map_err(|e| WinError::windows("QueryPerformanceFrequency", e))?;
        if freq <= 0 {
            return Err(WinError::Unsupported("non-positive QPC frequency"));
        }
        Ok(Self {
            inv_freq_ms: 1000.0 / (freq as f64),
        })
    }

    #[inline]
    pub fn now(&self) -> i64 {
        let mut counter = 0i64;
        // SAFETY: `counter` is a valid aligned pointer to an `i64`.
        let _ = unsafe { QueryPerformanceCounter(&mut counter) };
        counter
    }

    #[inline]
    pub fn elapsed_ms(&self, start: i64, end: i64) -> f64 {
        ((end - start) as f64) * self.inv_freq_ms
    }

    #[inline]
    pub fn since_ms(&self, start: i64) -> f64 {
        self.elapsed_ms(start, self.now())
    }
}
