//! Small system queries: theme, high contrast, random numbers, memory.

use windows::Win32::UI::WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};

/// Windows app theme: `AppsUseLightTheme` (missing counts as light, as Windows does).
pub fn apps_use_light_theme() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;
    let mut v: u32 = 1;
    let mut n = 4u32;
    // SAFETY: reads one DWORD into a local.
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut core::ffi::c_void),
            Some(&mut n),
        )
    }
    .is_ok();
    !ok || v != 0
}

/// High contrast colours (window, text, highlight, highlight text, gray text) as 0xRRGGBB when
/// high contrast is on.
pub fn high_contrast_colors() -> Option<(u32, u32, u32, u32, u32)> {
    use windows::Win32::Graphics::Gdi::{
        COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT, GetSysColor,
    };
    use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
    let mut hc = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: fills a local struct whose size is given.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            hc.cbSize,
            Some(&mut hc as *mut _ as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .is_ok();
    if !ok || hc.dwFlags & HCF_HIGHCONTRASTON != HCF_HIGHCONTRASTON {
        return None;
    }
    // SAFETY: plain colour queries.
    let c = |i| {
        let v = unsafe { GetSysColor(i) };
        ((v & 0xff) << 16) | (v & 0xff00) | ((v >> 16) & 0xff)
    };
    Some((
        c(COLOR_WINDOW),
        c(COLOR_WINDOWTEXT),
        c(COLOR_HIGHLIGHT),
        c(COLOR_HIGHLIGHTTEXT),
        c(COLOR_GRAYTEXT),
    ))
}

/// A random number from the system generator.
pub fn random_u32() -> u32 {
    use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
    let mut b = [0u8; 4];
    // SAFETY: the buffer outlives the call.
    let r = unsafe { BCryptGenRandom(None, &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    assert!(r.is_ok(), "BCryptGenRandom failed: {r:?}");
    u32::from_le_bytes(b)
}

/// This process's working set in bytes.
pub fn working_set() -> Option<usize> {
    mem().map(|m| m.0)
}

/// (working set, private bytes) of this process.
pub fn mem() -> Option<(usize, usize)> {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: the EX struct starts with the plain counters and `cb` gives its size.
    unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut c as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            c.cb,
        )
        .ok()?
    };
    Some((c.WorkingSetSize, c.PrivateUsage))
}

/// User plus kernel CPU time of this process, in milliseconds.
pub fn cpu_ms() -> Option<u64> {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let (mut a, mut b, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY: four local out-parameters; the pseudo handle needs no closing.
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u).ok()? };
    let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) / 10_000;
    Some(t(k) + t(u))
}

/// Drops this process's pages from its working set (for a fair "closed" measurement).
pub fn trim() {
    use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
    use windows::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: the pseudo handle of our own process.
    unsafe {
        let _ = EmptyWorkingSet(GetCurrentProcess());
    }
}
