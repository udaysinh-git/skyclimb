//! Read installed desktop SAPI tokens when WinRT is unavailable.
use super::*;
use windows::Win32::{Foundation::ERROR_NO_MORE_ITEMS, Globalization::LCIDToLocaleName, System::Registry::*};
use windows::core::PWSTR;
const ROOT: &str = r"SOFTWARE\Microsoft\Speech\Voices\Tokens";
struct Key(HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}
fn attribute(key: HKEY, path: &HSTRING, name: &str) -> Result<String> {
    let mut buf = [0u16; 512];
    let mut len = size_of_val(&buf) as u32;
    // SAFETY: len is the byte capacity and REG_SZ is returned NUL terminated.
    unsafe {
        RegGetValueW(
            key,
            path,
            &HSTRING::from(name),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
        .ok()?
    }
    Ok(String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]))
}
pub(super) fn desktop() -> Result<Vec<(Voice, HSTRING)>> {
    let mut raw = HKEY::default();
    // SAFETY: query only, owned key lives through enumeration.
    unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, &HSTRING::from(ROOT), None, KEY_READ, &mut raw).ok()? }
    let key = Key(raw);
    let mut list = Vec::new();
    for i in 0.. {
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        // SAFETY: len is the writable capacity in UTF-16 units.
        let status = unsafe { RegEnumKeyExW(key.0, i, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None) };
        if status == ERROR_NO_MORE_ITEMS {
            break;
        }
        status.ok()?;
        let token = String::from_utf16_lossy(&buf[..len as usize]);
        let path = HSTRING::from(format!(r"{token}\Attributes"));
        let get = |name| attribute(key.0, &path, name);
        let (Ok(name), Ok(language), Ok(gender)) = (get("Name"), get("Language"), get("Gender")) else {
            continue;
        };
        let Ok(lcid) = u32::from_str_radix(language.split(';').next().unwrap_or(""), 16) else {
            continue;
        };
        let mut locale = [0u16; 85];
        let n = unsafe { LCIDToLocaleName(lcid, Some(&mut locale), 0) };
        if n <= 1 {
            continue;
        }
        let voice = Voice {
            natural: name.to_lowercase().contains("natural"),
            name,
            language: String::from_utf16_lossy(&locale[..n as usize - 1]),
            gender: match gender.as_str() {
                "Female" => "female",
                "Male" => "male",
                _ => "unknown",
            },
        };
        list.push((voice, HSTRING::from(format!(r"HKEY_LOCAL_MACHINE\{ROOT}\{token}"))));
    }
    list.sort_by_key(|(v, _)| v.rank());
    Ok(list)
}
