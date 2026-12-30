//! Windows services around the browser: one instance per profile, default
//! browser registration, Windows Hello, the clipboard and the file picker.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use webview2_com::take_pwstr;
use windows::core::{factory, w, Error, Result, HSTRING};
use windows::Security::Credentials::UI::{UserConsentVerificationResult, UserConsentVerifier};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, GlobalFree, ERROR_ALREADY_EXISTS, E_FAIL, HANDLE, HWND, LPARAM,
    WPARAM,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardSequenceNumber, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData, COPYDATASTRUCT,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::System::WinRT::IUserConsentVerifierInterop;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    ApplicationAssociationRegistration, FileOpenDialog, IApplicationAssociationRegistration,
    IFileOpenDialog, SHChangeNotify, ShellExecuteW, AL_EFFECTIVE, AT_URLPROTOCOL,
    FOS_DONTADDTORECENT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS,
    SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, PostMessageW,
    SendMessageTimeoutW, SMTO_ABORTIFHUNG, SW_SHOWNORMAL, WM_COPYDATA,
};
use windows_future::IAsyncOperation;

// ── One instance per profile ────────────────────────────────────────────

/// Marks a WM_COPYDATA message as ours ("PLUT").
pub const HANDOFF: usize = 0x504c_5554;

/// Window class (and mutex) name of the instance that owns a profile folder.
pub fn instance_name(profile: &Path) -> HSTRING {
    let path = std::path::absolute(profile).unwrap_or_else(|_| profile.to_owned());
    // FNV-1a: stable between builds, unlike the standard hasher.
    let hash = path
        .to_string_lossy()
        .to_lowercase()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
        });
    HSTRING::from(format!("PlutoWindow-{hash:016x}"))
}

/// Become the instance for this profile, or hand `url` to the one running and
/// return false. A running instance that never answers does not block startup.
pub fn claim_or_hand_off(name: &HSTRING, url: Option<&str>) -> bool {
    let wide: Vec<u16> = url.unwrap_or_default().encode_utf16().collect();
    let data = COPYDATASTRUCT {
        dwData: HANDOFF,
        cbData: (wide.len() * 2) as u32,
        lpData: wide.as_ptr().cast_mut().cast(),
    };
    let end = Instant::now() + Duration::from_secs(8);
    while Instant::now() < end {
        // SAFETY: strings and `data` outlive the synchronous calls. The mutex
        // handle is deliberately kept until the process ends when we own it.
        unsafe {
            let Ok(mutex) = CreateMutexW(None, false, name) else {
                return true;
            };
            if GetLastError() != ERROR_ALREADY_EXISTS {
                return true;
            }
            let _ = CloseHandle(mutex);
            if let Ok(window) = FindWindowW(name, None) {
                let mut process = 0;
                GetWindowThreadProcessId(window, Some(&mut process));
                let _ = AllowSetForegroundWindow(process);
                let mut taken = 0usize;
                SendMessageTimeoutW(
                    window,
                    WM_COPYDATA,
                    WPARAM(0),
                    LPARAM((&raw const data) as isize),
                    SMTO_ABORTIFHUNG,
                    2000,
                    Some(&mut taken),
                );
                if taken == 1 {
                    return false;
                }
            }
        }
        // It is still starting up, or just closing.
        std::thread::sleep(Duration::from_millis(60));
    }
    true
}

// ── Default browser ─────────────────────────────────────────────────────

const PROG_ID: &str = "PlutoHTML";

fn set_value(key: &str, name: &str, value: &str) -> Result<()> {
    let wide: Vec<u16> = value.encode_utf16().chain([0]).collect();
    // SAFETY: all buffers outlive the call; the size is in bytes.
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            &HSTRING::from(name),
            REG_SZ.0,
            Some(wide.as_ptr().cast()),
            (wide.len() * 2) as u32,
        )
        .ok()
    }
}

/// Describe Pluto to Windows as a browser, under `root` (normally `Software`).
fn register(root: &str, exe: &str) -> Result<()> {
    let icon = format!("\"{exe}\",0");
    let about = "A browser with no toolbar, with Magic Guard built in";
    let class = format!(r"{root}\Classes\{PROG_ID}");
    let client = format!(r"{root}\Clients\StartMenuInternet\Pluto");
    let caps = format!(r"{client}\Capabilities");
    for (key, name, value) in [
        (class.clone(), "", "Pluto HTML Document"),
        (format!(r"{class}\DefaultIcon"), "", &icon),
        (format!(r"{class}\Application"), "ApplicationName", "Pluto"),
        (format!(r"{class}\Application"), "ApplicationIcon", &icon),
        (
            format!(r"{class}\shell\open\command"),
            "",
            &format!("\"{exe}\" \"%1\""),
        ),
        (client.clone(), "", "Pluto"),
        (format!(r"{client}\DefaultIcon"), "", &icon),
        (
            format!(r"{client}\shell\open\command"),
            "",
            &format!("\"{exe}\""),
        ),
        (caps.clone(), "ApplicationName", "Pluto"),
        (caps.clone(), "ApplicationIcon", &icon),
        (caps.clone(), "ApplicationDescription", about),
        (format!(r"{caps}\StartMenu"), "StartMenuInternet", "Pluto"),
        (format!(r"{caps}\URLAssociations"), "http", PROG_ID),
        (format!(r"{caps}\URLAssociations"), "https", PROG_ID),
        (format!(r"{caps}\FileAssociations"), ".htm", PROG_ID),
        (format!(r"{caps}\FileAssociations"), ".html", PROG_ID),
        (format!(r"{root}\RegisteredApplications"), "Pluto", &caps),
    ] {
        set_value(&key, name, value)?;
    }
    Ok(())
}

/// Register Pluto, then open its page in Windows Settings. Windows lets only
/// the user, not a program, make the final choice.
pub fn ask_to_be_default(hwnd: HWND) -> Result<()> {
    let exe = std::env::current_exe().map_err(Error::from)?;
    register("Software", &exe.to_string_lossy())?;
    // SAFETY: static strings; no item pointers are used with SHCNF_IDLIST.
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
        let opened = ShellExecuteW(
            Some(hwnd),
            w!("open"),
            w!("ms-settings:defaultapps?registeredAppUser=Pluto"),
            None,
            None,
            SW_SHOWNORMAL,
        );
        if opened.0 as usize <= 32 {
            return Err(Error::new(E_FAIL, "Windows Settings did not open."));
        }
    }
    Ok(())
}

pub fn is_default() -> bool {
    // SAFETY: COM is initialised on this thread; the string is freed by take_pwstr.
    unsafe {
        let Ok(apps) = CoCreateInstance::<_, IApplicationAssociationRegistration>(
            &ApplicationAssociationRegistration,
            None,
            CLSCTX_INPROC_SERVER,
        ) else {
            return false;
        };
        [w!("http"), w!("https")].into_iter().all(|scheme| {
            apps.QueryCurrentDefault(scheme, AT_URLPROTOCOL, AL_EFFECTIVE)
                .is_ok_and(|id| take_pwstr(id) == PROG_ID)
        })
    }
}

// ── Windows Hello ───────────────────────────────────────────────────────

/// Ask for the user's PIN, fingerprint or face. `message` is posted to `hwnd`
/// when they answer, with the result in `passed`. On a PC with no such sign-in
/// set up there is nothing to ask for, and it passes.
pub fn verify_user(hwnd: HWND, passed: &Arc<AtomicBool>, message: u32) -> Result<()> {
    let passed = passed.clone();
    passed.store(false, Ordering::SeqCst);
    let window = hwnd.0 as isize;
    // SAFETY: our own window; the callback only touches Send values.
    unsafe {
        let interop = factory::<UserConsentVerifier, IUserConsentVerifierInterop>()?;
        let ask: IAsyncOperation<UserConsentVerificationResult> = interop
            .RequestVerificationForWindowAsync(
                hwnd,
                &HSTRING::from("Pluto needs to know it's you before using a password."),
            )?;
        ask.when(move |answer| {
            let ok = matches!(
                answer,
                Ok(UserConsentVerificationResult::Verified
                    | UserConsentVerificationResult::DeviceNotPresent
                    | UserConsentVerificationResult::NotConfiguredForUser
                    | UserConsentVerificationResult::DisabledByPolicy)
            );
            passed.store(ok, Ordering::SeqCst);
            let _ = PostMessageW(Some(HWND(window as _)), message, WPARAM(0), LPARAM(0));
        })
    }
}

// ── Clipboard ───────────────────────────────────────────────────────────

struct OpenedClipboard;

impl OpenedClipboard {
    fn new(hwnd: HWND) -> Result<Self> {
        // SAFETY: closed again on drop.
        unsafe { OpenClipboard(Some(hwnd)) }.map(|()| Self)
    }

    fn put(&self, format: u32, bytes: &[u8]) -> Result<()> {
        // SAFETY: the block is `bytes.len()` long, and belongs to Windows once
        // SetClipboardData succeeds.
        unsafe {
            let block = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
            let to = GlobalLock(block);
            if to.is_null() {
                let _ = GlobalFree(Some(block));
                return Err(Error::from_thread());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), to.cast(), bytes.len());
            let _ = GlobalUnlock(block);
            if let Err(e) = SetClipboardData(format, Some(HANDLE(block.0))) {
                let _ = GlobalFree(Some(block));
                return Err(e);
            }
        }
        Ok(())
    }
}

impl Drop for OpenedClipboard {
    fn drop(&mut self) {
        // SAFETY: opened by `new` on this thread.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

pub fn copy_text(hwnd: HWND, text: &str) -> Result<()> {
    let clipboard = OpenedClipboard::new(hwnd)?;
    // SAFETY: the clipboard is open.
    unsafe { EmptyClipboard()? };
    clipboard.put(u32::from(CF_UNICODETEXT.0), &wide(text))
}

fn wide(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// Copy a password, kept out of clipboard history and cloud sync. Returns the
/// clipboard's change counter, for [`clear_secret`].
pub fn copy_secret(hwnd: HWND, secret: &str) -> Result<u32> {
    let clipboard = OpenedClipboard::new(hwnd)?;
    // SAFETY: static format names.
    unsafe {
        EmptyClipboard()?;
        for name in [
            w!("ExcludeClipboardContentFromMonitorProcessing"),
            w!("CanIncludeInClipboardHistory"),
            w!("CanUploadToCloudClipboard"),
        ] {
            clipboard.put(RegisterClipboardFormatW(name), &0u32.to_le_bytes())?;
        }
    }
    clipboard.put(u32::from(CF_UNICODETEXT.0), &wide(secret))?;
    drop(clipboard);
    // SAFETY: no preconditions.
    Ok(unsafe { GetClipboardSequenceNumber() })
}

/// Empty the clipboard, unless something else was copied since.
pub fn clear_secret(hwnd: HWND, counter: u32) {
    // SAFETY: plain clipboard calls.
    unsafe {
        if GetClipboardSequenceNumber() == counter {
            if let Ok(_clipboard) = OpenedClipboard::new(hwnd) {
                let _ = EmptyClipboard();
            }
        }
    }
}

// ── File picker ─────────────────────────────────────────────────────────

/// Ask for a password export. `None` when cancelled. Runs a modal loop.
pub fn pick_export(hwnd: HWND) -> Option<PathBuf> {
    let filter = [
        COMDLG_FILTERSPEC {
            pszName: w!("Password export (*.csv)"),
            pszSpec: w!("*.csv"),
        },
        COMDLG_FILTERSPEC {
            pszName: w!("All files"),
            pszSpec: w!("*.*"),
        },
    ];
    // SAFETY: COM calls on the UI thread; the path is freed by take_pwstr.
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        dialog.SetTitle(w!("Import passwords")).ok()?;
        dialog.SetFileTypes(&filter).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(options | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST | FOS_DONTADDTORECENT)
            .ok()?;
        dialog.Show(Some(hwnd)).ok()?;
        let path = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH);
        Some(take_pwstr(path.ok()?).into())
    }
}

/// Ask for the folder of an unpacked extension. Runs a modal loop.
pub fn pick_folder(hwnd: HWND) -> Option<PathBuf> {
    // SAFETY: as in `pick_export`.
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        dialog.SetTitle(w!("Choose the extension's folder")).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(options | FOS_FORCEFILESYSTEM | FOS_PICKFOLDERS)
            .ok()?;
        dialog.Show(Some(hwnd)).ok()?;
        let path = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH);
        Some(take_pwstr(path.ok()?).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Registry::{RegDeleteTreeW, RegGetValueW, RRF_RT_REG_SZ};

    #[test]
    fn registration_describes_a_browser() {
        // A scratch key, so the test never touches the real registration.
        let root = format!(r"Software\PlutoTest-{}", std::process::id());
        register(&root, r"C:\Some Folder\Pluto.exe").unwrap();
        let read = |key: &str, name: &str| {
            let mut buffer = [0u16; 512];
            let mut size = size_of_val(&buffer) as u32;
            // SAFETY: `size` is the buffer's size in bytes.
            unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    &HSTRING::from(format!(r"{root}\{key}")),
                    &HSTRING::from(name),
                    RRF_RT_REG_SZ,
                    None,
                    Some(buffer.as_mut_ptr().cast()),
                    Some(&mut size),
                )
                .ok()
                .unwrap();
            }
            String::from_utf16_lossy(&buffer[..size as usize / 2 - 1])
        };
        let caps = read("RegisteredApplications", "Pluto");
        let caps = caps.strip_prefix(&format!(r"{root}\")).unwrap();
        for scheme in ["http", "https"] {
            let id = read(&format!(r"{caps}\URLAssociations"), scheme);
            assert_eq!(
                read(&format!(r"Classes\{id}\shell\open\command"), ""),
                r#""C:\Some Folder\Pluto.exe" "%1""#
            );
        }
        // SAFETY: deletes only the scratch key made above.
        unsafe {
            RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(root))
                .ok()
                .unwrap();
        }
    }

    #[test]
    fn each_profile_has_its_own_instance() {
        let a = instance_name(Path::new(r"C:\Data\Pluto"));
        assert_eq!(a, instance_name(Path::new(r"c:\data\pluto")));
        assert_ne!(a, instance_name(Path::new(r"C:\Data\Other")));
    }

    #[test]
    fn unused_names_are_claimed() {
        let name = HSTRING::from(format!("PlutoTest-{}", std::process::id()));
        assert!(claim_or_hand_off(&name, None));
    }
}
