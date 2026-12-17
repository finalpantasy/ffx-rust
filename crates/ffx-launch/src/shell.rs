//! The player's Windows shell: the documents folder `FFX.exe` uses and a
//! message box. One file for two crates: `ffx-launch` uses it, and
//! `ffx-host`'s Windows platform compiles it too (`#[path]`, as the hook's
//! `rust_audio_out.rs`).

/// The folder `FFX.exe` asks Windows for: `SHGetFolderPathW(CSIDL_PERSONAL)`.
#[must_use]
pub fn documents() -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::Shell::{CSIDL_PERSONAL, SHGetFolderPathW};
    let mut buf = [0u16; 260];
    // SAFETY: MAX_PATH wide characters, as the call requires.
    let hr = unsafe {
        SHGetFolderPathW(
            std::ptr::null_mut(),
            i32::try_from(CSIDL_PERSONAL).ok()?,
            std::ptr::null_mut(),
            0,
            buf.as_mut_ptr(),
        )
    };
    let len = buf.iter().position(|&c| c == 0)?;
    (hr == 0 && len > 0).then(|| std::ffi::OsString::from_wide(&buf[..len]).into())
}

/// A message box with `text` under `title`, an OK button and the warning
/// or the error icon; returns when the player closed it. It has no owner
/// window, so it is topmost and in the foreground (`MB_TOPMOST`,
/// `MB_SETFOREGROUND`): over the game's borderless or full-screen window
/// too, which may be the one thing on the screen (a box behind it would
/// leave the program waiting with nothing to see).
pub fn message_box(title: &str, text: &str, warning: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MB_ICONERROR, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MessageBoxW,
    };
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let text = wide(text);
    let title = wide(title);
    let icon = if warning {
        MB_ICONWARNING
    } else {
        MB_ICONERROR
    };
    // SAFETY: two NUL-terminated wide strings that outlive the call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_TOPMOST | MB_SETFOREGROUND | icon,
        );
    }
}

/// What `ffx-rust.exe` needs from the Visual C++ redistributable (x64):
/// it links the C runtime as DLLs, since the `OpenXR` loader built into it
/// is compiled that way. `ffx-launch.exe` and the launcher link it in and
/// so can check this before they start the game (`ffx-host` doesn't).
#[allow(dead_code)]
const VC_RUNTIME: [&str; 3] = ["VCRUNTIME140.dll", "VCRUNTIME140_1.dll", "MSVCP140.dll"];

/// Without the Visual C++ runtime `ffx-rust.exe` can't start (Windows
/// shows a missing-DLL error, or nothing at all when the program is
/// started without a window): the message for the player, naming the
/// first DLL this system can't load, or `None` when all load.
#[allow(dead_code)]
#[must_use]
pub fn missing_vc_runtime() -> Option<String> {
    use windows_sys::Win32::Foundation::FreeLibrary;
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
    let missing = VC_RUNTIME.iter().find(|name| {
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        // SAFETY: a NUL-terminated name; the library is freed at once.
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        if module.is_null() {
            return true;
        }
        // SAFETY: the handle LoadLibraryW just returned.
        unsafe { FreeLibrary(module) };
        false
    })?;
    Some(format!(
        "{missing} is missing from Windows, and ffx-rust needs it: it comes with the \
         Microsoft Visual C++ Redistributable (x64).\n\nInstall it from Microsoft \
         (https://aka.ms/vs/17/release/vc_redist.x64.exe), then start ffx-rust again."
    ))
}
