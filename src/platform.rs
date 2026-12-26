//! The parts of Windows that iced doesn't cover.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
	GetMonitorInfoW, MonitorFromPoint, ScreenToClient, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::Threading::{CreateEventW, CreateMutexW, SetEvent, WaitForSingleObject, INFINITE};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
	GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_CONTROL, VK_LWIN,
	VK_MENU, VK_RWIN, VK_SHIFT, VK_V,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
	AllowSetForegroundWindow, GetCursorPos, GetForegroundWindow, GetWindowRect, IsWindow, SetForegroundWindow,
	SetWindowPos, ASFW_ANY, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
};

/// a window handle, as a number so it can be sent between threads
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window(isize);

impl Window {
	/// from the id iced gives us, which is the handle on Windows
	pub fn from_raw_id(id: u64) -> Self {
		Self(id as isize)
	}

	pub fn foreground() -> Option<Self> {
		let window = unsafe { GetForegroundWindow() };
		(!window.is_null()).then_some(Self(window as isize))
	}

	fn handle(self) -> HWND {
		self.0 as HWND
	}

	/// where the mouse is inside this window, in logical pixels
	pub fn cursor(self) -> Option<(f32, f32)> {
		let mut point = POINT { x: 0, y: 0 };
		let dpi = unsafe {
			if GetCursorPos(&mut point) == 0 || ScreenToClient(self.handle(), &mut point) == 0 {
				return None;
			}
			GetDpiForWindow(self.handle())
		};
		let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
		Some((point.x as f32 / scale, point.y as f32 / scale))
	}

	/// centers this window on the screen the mouse is on
	pub fn center_on_active_screen(self) {
		unsafe {
			let mut point = POINT { x: 0, y: 0 };
			GetCursorPos(&mut point);
			let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..std::mem::zeroed() };
			let mut window: RECT = std::mem::zeroed();
			if GetMonitorInfoW(MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST), &mut info) == 0
				|| GetWindowRect(self.handle(), &mut window) == 0
			{
				return;
			}
			let screen = info.rcWork;
			let x = screen.left + ((screen.right - screen.left) - (window.right - window.left)) / 2;
			let y = screen.top + ((screen.bottom - screen.top) - (window.bottom - window.top)) / 2;
			let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
			SetWindowPos(self.handle(), std::ptr::null_mut(), x, y, 0, 0, flags);
		}
	}

	/// goes back to this window and presses ctrl+v in it. blocks until that's done
	pub fn paste_into(self) -> anyhow::Result<()> {
		unsafe {
			anyhow::ensure!(IsWindow(self.handle()) != 0, "the window is gone");
			SetForegroundWindow(self.handle());
		}
		// the keys go to whatever has focus, so make sure that's the right window
		wait_for("the window to come back", || Self::foreground() == Some(self))?;
		// if enter was pressed with a modifier still held, it would turn ctrl+v into something else
		wait_for("the keyboard to be released", || {
			[VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN]
				.iter()
				.all(|key| unsafe { GetAsyncKeyState(*key as i32) } >= 0)
		})?;
		anyhow::ensure!(Self::foreground() == Some(self), "another window took focus");

		let key = |key, flags| INPUT {
			r#type: INPUT_KEYBOARD,
			Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: key, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
		};
		let inputs =
			[key(VK_CONTROL, 0), key(VK_V, 0), key(VK_V, KEYEVENTF_KEYUP), key(VK_CONTROL, KEYEVENTF_KEYUP)];
		let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
		anyhow::ensure!(sent == inputs.len() as u32, "Windows blocked the key presses");
		Ok(())
	}
}

fn wait_for(what: &str, done: impl Fn() -> bool) -> anyhow::Result<()> {
	let start = Instant::now();
	while !done() {
		anyhow::ensure!(start.elapsed() < Duration::from_millis(1000), "timed out waiting for {what}");
		std::thread::sleep(Duration::from_millis(5));
	}
	Ok(())
}

/// makes sure only one shadowpaste uses a data folder
///
/// returns false if there already is one, after asking it to show itself. otherwise, `on_other` is called
/// whenever someone tries to start another one
pub fn claim_instance(data_dir: &std::path::Path, on_other: impl Fn() + Send + 'static) -> bool {
	static CLAIMED: AtomicBool = AtomicBool::new(false);
	assert!(!CLAIMED.swap(true, Ordering::SeqCst), "claimed twice");

	use std::hash::{DefaultHasher, Hash, Hasher};
	let mut hasher = DefaultHasher::new();
	data_dir.to_string_lossy().to_lowercase().hash(&mut hasher);
	let name = |kind: &str| -> Vec<u16> {
		format!("Local\\shadowpaste-{kind}-{:x}\0", hasher.finish()).encode_utf16().collect()
	};

	unsafe {
		// neither handle is ever closed, Windows does that when we exit
		let show = CreateEventW(std::ptr::null(), 0, 0, name("show").as_ptr());
		let mutex = CreateMutexW(std::ptr::null(), 0, name("running").as_ptr());
		if !mutex.is_null() && GetLastError() == ERROR_ALREADY_EXISTS {
			AllowSetForegroundWindow(ASFW_ANY);
			SetEvent(show);
			return false;
		}
		let show = show as isize;
		std::thread::spawn(move || {
			while WaitForSingleObject(show as _, INFINITE) == 0 {
				on_other();
			}
		});
	}
	true
}
