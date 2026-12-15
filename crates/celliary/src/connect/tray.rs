//! The message window and the notification icon live on the entry thread.
//! Tokio's worker threads keep forwarding traffic while the menu is open.
use super::{Connected, connect, profile, show};
use std::{
    mem::{size_of, zeroed},
    path::PathBuf,
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{Shell::*, WindowsAndMessaging::*},
    },
    core::w,
};

const CLASS: *const u16 = w!("Celliary.Connect.Session");
const TRAY: u32 = WM_APP + 10;
const COMMAND: u32 = WM_APP + 11;
const OPEN: usize = 1;
const SWITCH: usize = 2;
const EXIT: usize = 3;

pub fn alert(message: &str) {
    rfd::MessageDialog::new()
        .set_title("Celliary Connect")
        .set_level(rfd::MessageLevel::Error)
        .set_description(message)
        .show();
}

fn choose() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Select a trusted Celliary setup or connection profile")
        .add_filter("Celliary profile", &["json"])
        .pick_file()
}

fn select_instead(error: &str) -> bool {
    rfd::MessageDialog::new()
        .set_title("Celliary Connect")
        .set_level(rfd::MessageLevel::Warning)
        .set_description(format!(
            "{error}\n\nChoose another trusted connection profile?"
        ))
        .set_buttons(rfd::MessageButtons::YesNo)
        .show()
        == rfd::MessageDialogResult::Yes
}

// No pointers to application state cross the Win32 callback boundary.
unsafe extern "system" fn procedure(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: Windows supplies a live window for the duration of this callback.
    unsafe {
        match message {
            TRAY => {
                match l as u32 {
                    WM_LBUTTONUP => {
                        PostMessageW(window, COMMAND, OPEN, 0);
                    }
                    WM_RBUTTONUP => {
                        PostMessageW(window, COMMAND, 0, 0);
                    }
                    _ => {}
                }
                0
            }
            WM_CLOSE => {
                PostMessageW(window, COMMAND, EXIT, 0);
                0
            }
            _ => DefWindowProcW(window, message, w, l),
        }
    }
}

struct Tray {
    window: HWND,
    icon: NOTIFYICONDATAW,
    restart: u32,
}

impl Tray {
    fn create() -> Result<Option<Self>, String> {
        // SAFETY: strings are static and NUL-terminated. All handles stay on this thread.
        unsafe {
            let previous = FindWindowW(CLASS, null());
            if !previous.is_null() && PostMessageW(previous, COMMAND, OPEN, 0) != 0 {
                return Ok(None);
            }
            let module = GetModuleHandleW(null());
            let class = WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: module,
                lpszClassName: CLASS,
                ..zeroed()
            };
            if RegisterClassW(&class) == 0 {
                return Err("Could not register the desktop window.".into());
            }
            let window = CreateWindowExW(
                0,
                CLASS,
                w!("Celliary Connect"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                module,
                null(),
            );
            if window.is_null() {
                return Err("Could not create the desktop window.".into());
            }
            let mut icon: NOTIFYICONDATAW = zeroed();
            icon.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            icon.hWnd = window;
            icon.uID = 1;
            icon.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
            icon.uCallbackMessage = TRAY;
            icon.hIcon = LoadIconW(module, std::ptr::without_provenance(1));
            if icon.hIcon.is_null() {
                icon.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
            }
            let mut tray = Self {
                window,
                icon,
                restart: RegisterWindowMessageW(w!("TaskbarCreated")),
            };
            tray.tip("Connecting");
            if Shell_NotifyIconW(NIM_ADD, &tray.icon) == 0 {
                return Err("The Windows notification area is unavailable.".into());
            }
            Ok(Some(tray))
        }
    }

    fn tip(&mut self, text: &str) {
        let mut buf = [0u16; 128];
        for (slot, unit) in buf[..127]
            .iter_mut()
            .zip(format!("Celliary Connect · {text}").encode_utf16())
        {
            *slot = unit;
        }
        self.icon.szTip = buf;
    }

    fn update(&mut self, text: &str) {
        self.tip(text);
        // SAFETY: the icon structure belongs to this live window.
        unsafe {
            Shell_NotifyIconW(NIM_MODIFY, &self.icon);
        }
    }

    fn menu(&self) -> usize {
        // SAFETY: menu strings remain valid until the synchronous menu call returns.
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return 0;
            }
            AppendMenuW(menu, MF_STRING, OPEN, w!("Open panel"));
            AppendMenuW(menu, MF_STRING, SWITCH, w!("Switch profile…"));
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            AppendMenuW(menu, MF_STRING, EXIT, w!("Disconnect and exit"));
            let mut point: POINT = zeroed();
            GetCursorPos(&mut point);
            SetForegroundWindow(self.window);
            let choice = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                0,
                self.window,
                null(),
            );
            DestroyMenu(menu);
            PostMessageW(self.window, WM_NULL, 0, 0);
            choice as usize
        }
    }

    fn next(&self) -> usize {
        // SAFETY: GetMessage initializes msg on success. Dispatch uses the same UI thread.
        unsafe {
            let mut msg: MSG = zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                if msg.hwnd == self.window && msg.message == COMMAND {
                    let id = if msg.wParam == 0 {
                        self.menu()
                    } else {
                        msg.wParam
                    };
                    if matches!(id, OPEN | SWITCH | EXIT) {
                        return id;
                    }
                } else if self.restart != 0 && msg.message == self.restart {
                    Shell_NotifyIconW(NIM_ADD, &self.icon);
                } else {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            EXIT
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        // SAFETY: the handles are owned by this instance and released exactly once.
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, &self.icon);
            DestroyWindow(self.window);
        }
    }
}

pub async fn run(mut path: Option<PathBuf>, mut remember: bool) -> Result<(), String> {
    let Some(mut tray) = Tray::create()? else {
        return Ok(());
    };
    let mut current: Option<Connected> = None;
    let mut action = OPEN;
    loop {
        if action == EXIT {
            return Ok(());
        }
        let pick = action == SWITCH || path.is_none();
        let selection = if pick { choose() } else { path.clone() };
        if let Some(file) = selection {
            let ready = match &current {
                Some(link) if !pick => link.tunnel.verify().await.is_ok(),
                _ => false,
            };
            if !ready {
                tray.update("Connecting");
                match connect(&file, pick || remember).await {
                    Ok(panel) => {
                        current = Some(panel);
                        path = Some(if pick || remember {
                            profile::saved()
                        } else {
                            file
                        });
                        remember = false;
                    }
                    Err(error) => {
                        if select_instead(&error) {
                            action = SWITCH;
                            continue;
                        }
                        if let Some(old) = &current {
                            tray.update(&old.server);
                            action = tray.next();
                            continue;
                        }
                        return Ok(());
                    }
                }
            }
            if let Some(panel) = &current {
                tray.update(&panel.server);
                if let Err(e) = show(panel) {
                    alert(&e);
                }
            }
        } else if current.is_none() {
            return Ok(());
        }
        action = tray.next();
    }
}
