//! OS app discovery. No command text, arguments, or model-provided paths.
//! Portions adapted from Cua (c) 2026 Cua AI, Inc. (MIT, see APP-LICENSES.txt).
#[cfg(any(target_os = "macos", test))]
use std::path::{Path, PathBuf};

fn key(name: &str) -> String {
    let lower = name.trim().replace('İ', "i").to_lowercase();
    let name = lower
        .strip_suffix(".exe")
        .or_else(|| lower.strip_suffix(".app"))
        .unwrap_or(&lower);
    match name {
        "cap cut" => "capcut".into(),
        _ => name.into(),
    }
}

// Conflicting exact matches require clarification. Never choose a fuzzy result.
fn unique<T: PartialEq>(items: impl IntoIterator<Item = T>) -> Result<Option<T>, String> {
    let mut found = None;
    for item in items {
        if found.as_ref().is_some_and(|prior| *prior != item) {
            return Err(
                "Aynı adla birden fazla uygulama bulundu. Tam uygulama adını belirtin.".into(),
            );
        }
        found = Some(item);
    }
    Ok(found)
}

#[cfg(any(target_os = "windows", test))]
fn registered(name: &str, entries: &[(String, String)]) -> Result<Option<String>, String> {
    let target = key(name);
    if target.is_empty() {
        return Ok(None);
    }
    unique(
        entries
            .iter()
            .filter(|(label, id)| {
                key(label) == target
                    && !id.is_empty()
                    && !id.chars().any(char::is_control)
                    && !id.contains("..")
            })
            .map(|(_, id)| format!(r"shell:AppsFolder\{id}")),
    )
}

#[cfg(any(target_os = "macos", test))]
pub fn bundle(roots: &[PathBuf], name: &str) -> Result<Option<PathBuf>, String> {
    // Cua platform-macos/src/apps/names.rs. Limit discovery to two levels
    // without recursing into a bundle or following directory symlinks.
    fn dirs(folder: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(folder)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .collect()
    }
    let is_app = |p: &PathBuf| p.extension().is_some_and(|s| s == "app");
    let mut paths = Vec::new();
    for root in roots {
        let (apps, folders): (Vec<_>, Vec<_>) = dirs(root).into_iter().partition(is_app);
        paths.extend(apps);
        paths.extend(
            folders
                .into_iter()
                .flat_map(|folder| dirs(&folder))
                .filter(is_app),
        );
    }
    let wanted = key(name);
    unique(paths.into_iter().filter(|p| {
        p.file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| key(s) == wanted)
    }))
}

#[cfg(any(target_os = "windows", test))]
fn shortcuts(roots: &[std::path::PathBuf], name: &str) -> Vec<std::path::PathBuf> {
    let mut queue: std::collections::VecDeque<_> = roots.iter().map(|r| (r.clone(), 0)).collect();
    let mut found = Vec::new();
    let mut remaining = 4096;
    // Inspect only the two Programs roots. Never follow junctions or pick
    // a partially enumerated set if the scan exceeds the bound.
    while let Some((folder, depth)) = queue.pop_front() {
        let Ok(entries) = std::fs::read_dir(folder) else {
            continue;
        };
        for entry in entries.flatten() {
            if remaining == 0 {
                return Vec::new();
            }
            remaining -= 1;
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::fs::MetadataExt;
                if entry
                    .metadata()
                    .map_or(true, |m| m.file_attributes() & 0x400 != 0)
                {
                    continue;
                }
            }
            let path = entry.path();
            if kind.is_dir() && depth < 3 {
                queue.push_back((path, depth + 1));
            } else if kind.is_file()
                && path
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("lnk"))
                && path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| key(s) == key(name))
            {
                found.push(path);
            }
        }
    }
    found
}

#[cfg(target_os = "windows")]
pub mod windows_catalog {
    use std::{
        path::PathBuf,
        sync::{Arc, Mutex, OnceLock},
        time::{Duration, Instant},
    };
    use tokio_util::sync::CancellationToken;
    use windows::{
        core::{Interface, GUID, HSTRING, PCWSTR, PWSTR},
        Win32::{
            Foundation::PROPERTYKEY,
            System::Com::{
                CoInitializeEx, CoTaskMemFree, CoUninitialize, IBindCtx, COINIT_APARTMENTTHREADED,
            },
            UI::Shell::{
                BHID_EnumItems, IEnumShellItems, IShellItem, IShellItem2,
                SHCreateItemFromParsingName, SIGDN_NORMALDISPLAY,
            },
        },
    };

    type Entries = Vec<(String, String)>;
    // Cua platform-windows/src/launch_uwp.rs. Copy only display names
    // and OS-supplied IDs out of the STA. Never retain COM interfaces.
    const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3),
        pid: 5,
    };
    fn take(p: PWSTR) -> String {
        if p.is_null() {
            return String::new();
        }
        let s = unsafe { p.to_string().unwrap_or_default() };
        unsafe { CoTaskMemFree(Some(p.0 as *const core::ffi::c_void)) };
        s
    }
    // Adapted from Cua win32/installed_apps.rs. Resolve only matching
    // shortcuts. Never replay shortcut arguments or launch an interpreter.
    fn shortcut_exe(name: &str) -> Result<Option<String>, String> {
        use windows::Win32::{
            System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM},
            UI::Shell::{
                FOLDERID_CommonPrograms, FOLDERID_Programs, IShellLinkW, SHGetKnownFolderPath,
                ShellLink, KF_FLAG_DEFAULT,
            },
        };
        let roots: Vec<_> = [FOLDERID_Programs, FOLDERID_CommonPrograms]
            .iter()
            .filter_map(|id| unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) }.ok())
            .map(take)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .collect();
        super::unique(
            super::shortcuts(&roots, name)
                .into_iter()
                .filter_map(|shortcut| {
                    let link: IShellLinkW =
                        unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.ok()?;
                    let file: IPersistFile = link.cast().ok()?;
                    let path = HSTRING::from(shortcut.to_str()?);
                    unsafe { file.Load(PCWSTR(path.as_ptr()), STGM(0)) }.ok()?;
                    let mut buf = vec![0u16; 32768];
                    unsafe { link.GetPath(&mut buf, std::ptr::null_mut(), 0) }.ok()?;
                    let exe = String::from_utf16(&buf[..buf.iter().position(|&c| c == 0)?]).ok()?;
                    let path = std::path::Path::new(&exe);
                    (path.is_absolute()
                        && !exe.starts_with(r"\")
                        && path
                            .file_name()?
                            .to_str()?
                            .eq_ignore_ascii_case(&format!("{}.exe", super::key(name)))
                        && path.is_file())
                    .then_some(exe)
                }),
        )
    }

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }
    fn initialize() -> windows::core::Result<Apartment> {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        }
        Ok(Apartment)
    }
    fn enumerate() -> windows::core::Result<Entries> {
        let _apartment = initialize()?;
        let folder_path = HSTRING::from("shell:AppsFolder");
        let folder: IShellItem = unsafe {
            SHCreateItemFromParsingName(PCWSTR(folder_path.as_ptr()), None::<&IBindCtx>)?
        };
        let enumerator: IEnumShellItems =
            unsafe { folder.BindToHandler(None::<&IBindCtx>, &BHID_EnumItems)? };
        let mut entries = Vec::with_capacity(256);
        loop {
            let mut slot: [Option<IShellItem>; 1] = [None];
            let mut fetched = 0;
            unsafe {
                enumerator.Next(&mut slot, Some(&mut fetched))?;
            }
            if fetched == 0 {
                break;
            }
            let Some(item) = slot[0].take() else { break };
            let Ok(item2) = item.cast::<IShellItem2>() else {
                continue;
            };
            let Ok(id) = (unsafe { item2.GetString(&PKEY_APP_USER_MODEL_ID) }) else {
                continue;
            };
            let id = take(id);
            let Ok(display) = (unsafe { item2.GetDisplayName(SIGDN_NORMALDISPLAY) }) else {
                continue;
            };
            let display = take(display);
            if !id.is_empty() && !display.is_empty() {
                entries.push((display, id));
            }
        }
        Ok(entries)
    }
    #[derive(Default)]
    struct Cache {
        busy: bool,
        entries: Option<(Instant, Arc<Entries>)>,
    }
    // The worker is read-only. A timeout/cancellation cannot launch an app later.
    fn catalog(cancel: &CancellationToken) -> Result<Arc<Entries>, String> {
        static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
        let cache = CACHE.get_or_init(Mutex::default);
        let start = Instant::now();
        let mut started = false;
        loop {
            if cancel.is_cancelled() {
                return Err("Cancelled".into());
            }
            let mut state = cache.lock().unwrap();
            if let Some((at, entries)) = &state.entries {
                if at.elapsed() < Duration::from_secs(45) {
                    return Ok(entries.clone());
                }
            }
            if start.elapsed() >= Duration::from_millis(1600) {
                return Err("Windows uygulama listesi zamanında yanıt vermedi.".into());
            }
            if !state.busy {
                if started {
                    return Err("Windows uygulama listesi okunamadı.".into());
                }
                started = true;
                state.busy = true;
                if std::thread::Builder::new()
                    .spawn(move || {
                        let result = enumerate().ok();
                        let mut state = cache.lock().unwrap();
                        state.entries = result.map(|v| (Instant::now(), Arc::new(v)));
                        state.busy = false;
                    })
                    .is_err()
                {
                    state.busy = false;
                    return Err("Windows uygulama listesi açılamadı.".into());
                }
            }
            drop(state);
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    pub fn resolve(name: &str, cancel: &CancellationToken) -> Result<Option<String>, String> {
        let paths: &[&str] = match super::key(name).as_str() {
            "capcut" => &[r"CapCut\Apps\CapCut.exe", r"Programs\CapCut\CapCut.exe"],
            "canva" => &[r"Programs\Canva\Canva.exe", r"Canva\Canva.exe"],
            _ => &[],
        };
        if let Some(base) = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        {
            if let Some(path) =
                super::unique(paths.iter().map(|p| base.join(p)).filter(|p| p.is_file()))?
            {
                return Ok(path.to_str().map(String::from));
            }
        }
        if !paths.is_empty() {
            let (sender, receiver) = std::sync::mpsc::sync_channel(1);
            let query = name.to_owned();
            // A redirected Start Menu can be slow. A read-only worker may
            // finish late, but only the calling thread can launch anything.
            let _ = std::thread::Builder::new().spawn(move || {
                if let Ok(_sta) = initialize() {
                    let _ = sender.send(shortcut_exe(&query));
                }
            });
            if let Ok(found) = receiver.recv_timeout(Duration::from_millis(550)) {
                if let Some(exe) = found? {
                    return Ok(Some(exe));
                }
            }
        }
        super::registered(name, catalog(cancel)?.as_slice())
    }

    #[test]
    fn read_real_windows_catalog_without_launching() {
        let catalog = catalog(&CancellationToken::new()).expect("AppsFolder");
        assert!(!catalog.is_empty());
        assert!(catalog
            .iter()
            .any(|(name, _)| super::registered(name, &catalog).is_ok_and(|r| r.is_some())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn match_installed_desktop_and_store_apps_without_guessing() {
        let mut entries = vec![
            ("Canva".into(), "Canva.Store_123!App".into()),
            ("CapCut".into(), "CapCut.Client".into()),
            ("CapCut Uninstall".into(), "remove".into()),
        ];
        assert_eq!(
            registered("cap cut", &entries).unwrap().as_deref(),
            Some(r"shell:AppsFolder\CapCut.Client")
        );
        assert_eq!(
            registered("canva.exe", &entries).unwrap().as_deref(),
            Some(r"shell:AppsFolder\Canva.Store_123!App")
        );
        assert!(registered("Cap", &entries).unwrap().is_none());
        entries.push(entries[1].clone());
        assert!(registered("capcut", &entries).unwrap().is_some());
        entries.push(("CAPCUT".into(), "different".into()));
        assert!(registered("capcut", &entries).is_err());
    }
    #[test]
    fn start_menu_uses_exact_shortcuts_in_both_roots() {
        let temp = tempfile::tempdir().unwrap();
        let folders = [temp.path().join("common"), temp.path().join("user")];
        for dir in &folders {
            std::fs::create_dir_all(dir.join("Studio")).unwrap();
        }
        for file in ["Canva.LNK", "Canva uninstall.lnk", "Canva.exe", "Canva.url"] {
            std::fs::write(folders[0].join("Studio").join(file), []).unwrap();
        }
        std::fs::write(folders[1].join("CapCut.lnk"), []).unwrap();
        assert_eq!(
            shortcuts(&folders, "canva"),
            vec![folders[0].join("Studio/Canva.LNK")]
        );
        assert_eq!(
            shortcuts(&folders, "cap cut"),
            vec![folders[1].join("CapCut.lnk")]
        );
        assert!(shortcuts(&folders, "cap").is_empty());
    }
    #[test]
    fn nested_macos_bundles_are_exact_and_unique() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let path = root.join("Studio/Canva.app");
        std::fs::create_dir_all(path.join("Helper.app")).unwrap();
        let dirs = std::slice::from_ref(&root);
        assert_eq!(bundle(dirs, "canva").unwrap(), Some(path));
        assert_eq!(bundle(dirs, "Helper").unwrap(), None);
        std::fs::create_dir(root.join("Canva.app")).unwrap();
        assert!(bundle(dirs, "canva").is_err());
    }
}
