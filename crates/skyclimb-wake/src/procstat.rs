//! Memory and CPU of this process (Windows).

use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

#[derive(Clone, Copy, Debug, Default)]
pub struct Mem {
    pub working_set: u64,
    pub peak_working_set: u64,
    pub private: u64,
}

pub fn mem() -> Mem {
    let mut c = PROCESS_MEMORY_COUNTERS_EX::default();
    let cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: the struct is the size we pass; the pseudo handle needs no closing.
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast::<PROCESS_MEMORY_COUNTERS>(), cb) };
    if ok.is_err() {
        return Mem::default();
    }
    Mem {
        working_set: c.WorkingSetSize as u64,
        peak_working_set: c.PeakWorkingSetSize as u64,
        private: c.PrivateUsage as u64,
    }
}

fn ft(f: FILETIME) -> u64 {
    (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime)
}

/// User plus kernel CPU time of this process, in seconds.
pub fn cpu_secs() -> f64 {
    let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY: plain out-parameters.
    let ok = unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) };
    if ok.is_err() {
        return 0.0;
    }
    (ft(k) + ft(u)) as f64 / 1e7
}

pub fn mb(b: u64) -> f64 {
    b as f64 / (1024.0 * 1024.0)
}
