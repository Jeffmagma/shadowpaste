//! Reading and writing the Windows clipboard.

use crate::model::{Content, Picture};
use anyhow::{anyhow, bail, Context};
use clipboard_win::{formats, options::NoClear, raw, Clipboard};
use std::time::Duration;

/// put on everything shadowpaste writes itself, so it isn't recorded as a new clip
const OWN_FORMAT: &str = "shadowpaste.internal";

/// what was on the clipboard, before the slow work of encoding images
pub enum Raw {
	Text(String),
	Files(Vec<String>),
	Pixels { width: usize, height: usize, rgba: Vec<u8> },
}

impl Raw {
	pub fn into_content(self) -> anyhow::Result<Content> {
		Ok(match self {
			Raw::Text(text) => Content::Text(text),
			Raw::Files(paths) => Content::Files(paths),
			Raw::Pixels { width, height, rgba } => {
				let (width, height) = (width as u32, height as u32);
				let image = image::RgbaImage::from_raw(width, height, rgba).context("image has the wrong size")?;
				Content::Image(Picture { png: crate::model::encode_png(&image)?, width, height })
			}
		})
	}
}

/// reads the clipboard. None if there is nothing to record, or it asked not to be recorded
pub fn read(excluded_apps: &[String]) -> anyhow::Result<Option<Raw>> {
	for attempt in 0..5 {
		if attempt > 0 {
			std::thread::sleep(Duration::from_millis(40));
		}
		let before = raw::seq_num();
		let result = read_once(excluded_apps);
		// if another copy happened halfway through, what we read may not belong together
		if raw::seq_num() == before && (result.is_ok() || attempt == 4) {
			return result;
		}
	}
	bail!("the clipboard kept changing")
}

fn read_once(excluded_apps: &[String]) -> anyhow::Result<Option<Raw>> {
	{
		let _open = Clipboard::new_attempts(20).map_err(|e| anyhow!("could not open the clipboard: {e}"))?;
		if has(OWN_FORMAT) || is_private() || from_excluded_app(excluded_apps) {
			return Ok(None);
		}
		if raw::is_format_avail(formats::CF_UNICODETEXT) {
			let mut bytes = Vec::new();
			raw::get_string(&mut bytes).map_err(|e| anyhow!("could not read text: {e}"))?;
			let text = String::from_utf8_lossy(&bytes).into_owned();
			return Ok((!text.is_empty()).then_some(Raw::Text(text)));
		}
		if raw::is_format_avail(formats::CF_HDROP) {
			let mut paths = Vec::new();
			raw::get_file_list(&mut paths).map_err(|e| anyhow!("could not read files: {e}"))?;
			return Ok((!paths.is_empty()).then_some(Raw::Files(paths)));
		}
	}
	// arboard opens the clipboard itself, and knows how to read the many ways images are stored
	match arboard::Clipboard::new()?.get_image() {
		Ok(image) => Ok(Some(Raw::Pixels { width: image.width, height: image.height, rgba: image.bytes.into_owned() })),
		Err(arboard::Error::ContentNotAvailable) => Ok(None),
		Err(e) => Err(e.into()),
	}
}

fn has(format: &str) -> bool {
	raw::register_format(format).is_some_and(|f| raw::is_format_avail(f.get()))
}

/// password managers mark what they copy with these
/// https://learn.microsoft.com/windows/win32/dataxchg/clipboard-formats#cloud-clipboard-and-clipboard-history-formats
fn is_private() -> bool {
	if has("ExcludeClipboardContentFromMonitorProcessing") || has("Clipboard Viewer Ignore") {
		return true;
	}
	let Some(format) = raw::register_format("CanIncludeInClipboardHistory").map(|f| f.get()) else { return false };
	if !raw::is_format_avail(format) {
		return false;
	}
	let mut value = Vec::new();
	// zero means no. if it's there but unreadable, err on the side of not recording
	raw::get_vec(format, &mut value).is_err() || value.iter().take(4).all(|b| *b == 0)
}

fn from_excluded_app(excluded: &[String]) -> bool {
	if excluded.is_empty() {
		return false;
	}
	source_app().is_some_and(|app| excluded.iter().any(|e| e.eq_ignore_ascii_case(&app)))
}

/// file name of the program that wrote the clipboard, like "notepad.exe"
fn source_app() -> Option<String> {
	use windows_sys::Win32::Foundation::CloseHandle;
	use windows_sys::Win32::System::DataExchange::GetClipboardOwner;
	use windows_sys::Win32::System::Threading::{
		OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
	};
	use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

	unsafe {
		let mut window = GetClipboardOwner();
		if window.is_null() {
			// not every program says who it is, but it's usually the one being used
			window = GetForegroundWindow();
		}
		let mut pid = 0;
		if GetWindowThreadProcessId(window, &mut pid) == 0 {
			return None;
		}
		let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
		if process.is_null() {
			return None;
		}
		let mut path = [0u16; 1024];
		let mut length = path.len() as u32;
		let ok = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut length);
		CloseHandle(process);
		if ok == 0 {
			return None;
		}
		String::from_utf16_lossy(&path[..length as usize]).rsplit('\\').next().map(String::from)
	}
}

/// puts a clip on the clipboard, marked as our own
pub fn write(content: &Content) -> anyhow::Result<()> {
	// do the slow part before opening the clipboard, nobody else can use it while it's open
	let dib = match content {
		Content::Image(picture) => Some(to_dib(&picture.png)?),
		_ => None,
	};
	let failed = |e| anyhow!("could not write to the clipboard: {e}");
	let own = raw::register_format(OWN_FORMAT).context("could not register a clipboard format")?.get();

	let _open = Clipboard::new_attempts(20).map_err(failed)?;
	raw::empty().map_err(failed)?;
	raw::set_without_clear(own, &[1]).map_err(failed)?;
	match content {
		Content::Text(text) => raw::set_string_with(text, NoClear).map_err(failed)?,
		Content::Files(paths) => raw::set_file_list_with(paths, NoClear).map_err(failed)?,
		Content::Image(picture) => {
			if let Some(png) = raw::register_format("PNG") {
				raw::set_without_clear(png.get(), &picture.png).map_err(failed)?;
			}
			raw::set_without_clear(formats::CF_DIB, &dib.unwrap_or_default()).map_err(failed)?;
		}
	}
	Ok(())
}

/// a device independent bitmap for programs that don't understand png. it has no transparency, so that becomes white
fn to_dib(png: &[u8]) -> anyhow::Result<Vec<u8>> {
	let image = image::load_from_memory_with_format(png, image::ImageFormat::Png)?.into_rgba8();
	let (width, height) = image.dimensions();
	let size = width * height * 4;

	let mut dib = Vec::with_capacity(40 + size as usize);
	dib.extend(40u32.to_le_bytes()); // header size
	dib.extend((width as i32).to_le_bytes());
	dib.extend((height as i32).to_le_bytes()); // positive means the bottom row comes first
	dib.extend(1u16.to_le_bytes()); // planes
	dib.extend(32u16.to_le_bytes()); // bits per pixel
	dib.extend(0u32.to_le_bytes()); // uncompressed
	dib.extend(size.to_le_bytes());
	dib.extend([0; 16]); // resolution and palette, unused
	for row in image.rows().rev() {
		for pixel in row {
			let [r, g, b, a] = pixel.0.map(u32::from);
			let over_white = |c: u32| ((c * a + 255 * (255 - a)) / 255) as u8;
			dib.extend([over_white(b), over_white(g), over_white(r), 255]);
		}
	}
	Ok(dib)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn dib_is_upside_down_bgr_over_white() {
		let mut image = image::RgbaImage::new(1, 2);
		image.put_pixel(0, 0, image::Rgba([10, 20, 30, 255]));
		image.put_pixel(0, 1, image::Rgba([10, 20, 30, 0]));
		let dib = to_dib(&crate::model::encode_png(&image).unwrap()).unwrap();
		assert_eq!(dib.len(), 48);
		assert_eq!(dib[40..], [255, 255, 255, 255, 30, 20, 10, 255]);
	}
}
