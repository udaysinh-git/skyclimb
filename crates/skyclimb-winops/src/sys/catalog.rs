use super::*;
use std::path::Path;

struct Com;
impl Com {
    fn init() -> Result<Self, String> {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().map_err(err)?;
        }
        Ok(Self)
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}
// Use a dedicated STA even when the caller already initialized an MTA.
fn sta<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    // The caller's stop guard goes with the work into the thread (R4-4).
    let guard = crate::current_guard();
    std::thread::spawn(move || {
        crate::install_guard(guard);
        let _com = Com::init()?;
        f()
    })
    .join()
    .map_err(|_| "shell thread failed")?
}
fn take(p: PWSTR) -> String {
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0.cast()));
        s
    }
}
fn shortcuts(folder: &Path, index: &mut Index) {
    let entries = match folder.read_dir() {
        Ok(e) => e,
        Err(e) => {
            index.warnings.push(e.to_string());
            return;
        }
    };
    for entry in entries.flatten() {
        let p = entry.path();
        use std::os::windows::fs::MetadataExt;
        let Ok(metadata) = entry.metadata() else { continue };
        // Skip all reparse points, including directory junctions.
        if metadata.file_attributes() & 0x400 != 0 {
            continue;
        }
        if metadata.is_dir() {
            shortcuts(&p, index)
        } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk"))
            && let Some(name) = p.file_stem()
        {
            index.apps.push(App {
                name: name.to_string_lossy().into_owned(),
                source: Source::Shortcut,
                target: p.to_string_lossy().into_owned(),
                score: 0,
            })
        }
    }
}
fn packaged(index: &mut Index) -> ::windows::core::Result<()> {
    unsafe {
        let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)?;
        let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
        loop {
            let mut slot = [None];
            items.Next(&mut slot, None)?;
            let Some(item) = slot[0].take() else { break };
            let Ok(id) = item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING) else {
                continue;
            };
            let target = take(id);
            if !target.contains('!') {
                continue;
            }
            if let Ok(p) = item.GetDisplayName(SIGDN_NORMALDISPLAY) {
                index.apps.push(App {
                    name: take(p),
                    source: Source::Packaged,
                    target,
                    score: 0,
                })
            }
        }
    }
    Ok(())
}
fn paths(index: &mut Index, root: HKEY, view: REG_SAM_FLAGS) {
    unsafe {
        let mut key = HKEY::default();
        let code = RegOpenKeyExW(
            root,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\App Paths"),
            None,
            KEY_READ | view,
            &mut key,
        );
        if code != ERROR_SUCCESS {
            if code != ERROR_FILE_NOT_FOUND {
                index.warnings.push(format!("App Paths: {code:?}"))
            }
            return;
        }
        let mut buf = vec![0u16; 32768];
        for i in 0.. {
            let mut name = [0u16; 260];
            let mut n = name.len() as u32;
            let rc = RegEnumKeyExW(key, i, Some(PWSTR(name.as_mut_ptr())), &mut n, None, None, None, None);
            if rc == ERROR_NO_MORE_ITEMS {
                break;
            }
            if rc != ERROR_SUCCESS {
                index.warnings.push(format!("App Paths: {rc:?}"));
                break;
            }
            let mut bytes = (buf.len() * 2) as u32;
            if RegGetValueW(
                key,
                PCWSTR(name.as_ptr()),
                None,
                RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut bytes),
            ) != ERROR_SUCCESS
            {
                continue;
            }
            let value = String::from_utf16_lossy(&buf[..bytes as usize / 2]);
            let path = Path::new(value.trim_end_matches('\0').trim().trim_matches('"'));
            if !path.is_absolute() || !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) {
                continue;
            }
            let key_name = String::from_utf16_lossy(&name[..n as usize]);
            let name = Path::new(&key_name).file_stem().unwrap_or_default().to_string_lossy().into_owned();
            let target = path.to_string_lossy().into_owned();
            if !index
                .apps
                .iter()
                .any(|a| a.name.eq_ignore_ascii_case(&name) && a.target.eq_ignore_ascii_case(&target))
            {
                index.apps.push(App {
                    name,
                    source: Source::AppPath,
                    target,
                    score: 0,
                })
            }
        }
        let _ = RegCloseKey(key);
    }
}
pub(crate) fn apps() -> Result<Index, String> {
    sta(|| {
        let mut index = Index::default();
        for folder in [FOLDERID_StartMenu, FOLDERID_CommonStartMenu] {
            match unsafe { SHGetKnownFolderPath(&folder, KF_FLAG_DEFAULT, None) } {
                Ok(p) => shortcuts(Path::new(&take(p)), &mut index),
                Err(e) => index.warnings.push(e.to_string()),
            }
        }
        if let Err(e) = packaged(&mut index) {
            index.warnings.push(e.to_string())
        }
        for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
                paths(&mut index, root, view)
            }
        }
        for (name, page) in [
            ("Settings", ""),
            ("Bluetooth settings", "bluetooth"),
            ("Display settings", "display"),
            ("Sound settings", "sound"),
            ("Wi-Fi settings", "network-wifi"),
            ("Network settings", "network"),
            ("Windows Update", "windowsupdate"),
            ("Privacy settings", "privacy"),
            ("Mouse settings", "mousetouchpad"),
        ] {
            index.apps.push(App {
                name: name.into(),
                target: format!("ms-settings:{page}"),
                source: Source::Settings,
                score: 0,
            })
        }
        Ok(index)
    })
}
/// What a shortcut starts: the target path and its arguments ("" when it cannot be read).
pub(crate) fn shortcut_target(lnk: &str) -> Result<(String, String, String), String> {
    let lnk = lnk.to_string();
    sta(move || unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(err)?;
        let file: IPersistFile = ::windows::core::Interface::cast(&link).map_err(err)?;
        file.Load(&HSTRING::from(&lnk), STGM_READ).map_err(err)?;
        let mut path = vec![0u16; 1024];
        link.GetPath(&mut path, std::ptr::null_mut(), 0).map_err(err)?;
        let mut args = vec![0u16; 2048];
        link.GetArguments(&mut args).map_err(err)?;
        let mut dir = vec![0u16; 1024];
        let _ = link.GetWorkingDirectory(&mut dir);
        let z = |v: &[u16]| String::from_utf16_lossy(&v[..v.iter().position(|c| *c == 0).unwrap_or(v.len())]);
        Ok((z(&path), z(&args), z(&dir)))
    })
}
/// Starts a resolved program with its arguments (a shortcut's target, not the shortcut itself), so what
/// runs is what the launch policy looked at.
pub(crate) fn launch_program(program: &str, args: &str, dir: &str) -> Outcome {
    let (program, args, dir) = (program.to_string(), args.to_string(), dir.to_string());
    sta(move || unsafe {
        crate::launch_hook();
        crate::go()?;
        let file = HSTRING::from(&program);
        let params = HSTRING::from(&args);
        let wd = HSTRING::from(&dir);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as _,
            fMask: SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: if args.is_empty() { PCWSTR::null() } else { PCWSTR(params.as_ptr()) },
            lpDirectory: if dir.is_empty() { PCWSTR::null() } else { PCWSTR(wd.as_ptr()) },
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        // R5-4: the last check right before the call that starts the program.
        crate::go()?;
        ShellExecuteExW(&mut info).map_err(err)?;
        Ok(true)
    })
}

/// R5-4: a packaged app: the activation manager is acquired first (an out-of-process COM activation
/// that can take a while), and the stop guard is checked again after it and right before the call
/// that starts the app, so a STOP during the acquisition starts nothing.
pub(crate) fn activate_packaged<M>(
    acquire: impl FnOnce() -> Result<M, String>,
    activate: impl FnOnce(&M) -> Result<(), String>,
) -> Outcome {
    let manager = acquire()?;
    crate::manager_hook();
    crate::go()?;
    activate(&manager)?;
    Ok(true)
}

pub(crate) fn launch(app: &App) -> Outcome {
    let app = app.clone();
    sta(move || unsafe {
        crate::launch_hook();
        crate::go()?;
        let target = HSTRING::from(&app.target);
        if matches!(app.source, Source::Packaged) {
            activate_packaged(
                || {
                    CoCreateInstance::<_, IApplicationActivationManager>(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)
                        .map_err(err)
                },
                |manager| manager.ActivateApplication(&target, None, AO_NONE).map(|_| ()).map_err(err),
            )?;
        } else {
            let mut info = SHELLEXECUTEINFOW {
                cbSize: size_of::<SHELLEXECUTEINFOW>() as _,
                fMask: SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
                lpFile: PCWSTR(target.as_ptr()),
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            crate::go()?;
            ShellExecuteExW(&mut info).map_err(err)?;
        }
        Ok(true)
    })
}
