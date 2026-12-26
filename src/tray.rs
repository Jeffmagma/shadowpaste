//! The tray icon and the global hotkey. Both have to be created on the main thread, before iced starts.

use crate::app::Message;
use anyhow::Context;
use global_hotkey::{hotkey::HotKey, GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use iced::futures::channel::mpsc::UnboundedSender;
use std::sync::Arc;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

pub fn create(events: &UnboundedSender<Message>) -> anyhow::Result<TrayIcon> {
	let open = MenuItem::new("Open shadowpaste", true, None);
	let pause = CheckMenuItem::new("Pause recording", true, false, None);
	let quit = MenuItem::new("Quit", true, None);
	let menu = Menu::new();
	menu.append_items(&[&open, &pause, &PredefinedMenuItem::separator(), &quit])?;

	let (open, pause, quit) = (open.id().clone(), pause.id().clone(), quit.id().clone());
	let sender = events.clone();
	MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
		let message = match event.id() {
			id if *id == open => Message::ShowMain,
			id if *id == pause => Message::TogglePaused,
			id if *id == quit => Message::Quit,
			_ => return,
		};
		let _ = sender.unbounded_send(message);
	})));

	let sender = events.clone();
	TrayIconEvent::set_event_handler(Some(move |event| {
		if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
			let _ = sender.unbounded_send(Message::ShowMain);
		}
	}));

	let icon = Icon::from_rgba(moon(ICON_SIZE), ICON_SIZE, ICON_SIZE)?;
	TrayIconBuilder::new()
		.with_menu(Box::new(menu))
		.with_menu_on_left_click(false)
		.with_tooltip("shadowpaste")
		.with_icon(icon)
		.build()
		.context("could not create the tray icon")
}

/// the hotkey works for as long as the returned manager exists
pub fn register_hotkey(keys: &str, events: &UnboundedSender<Message>) -> anyhow::Result<GlobalHotKeyManager> {
	let hotkey: HotKey = keys.parse().with_context(|| format!("\"{keys}\" is not a valid hotkey"))?;
	let manager = GlobalHotKeyManager::new()?;
	manager.register(hotkey).with_context(|| format!("{keys} is already used by another app"))?;
	let sender = events.clone();
	GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
		if event.state() == HotKeyState::Pressed {
			let _ = sender.unbounded_send(Message::Hotkey);
		}
	}));
	Ok(manager)
}

pub const ICON_SIZE: u32 = 64;

/// a crescent moon, as rgba pixels
pub fn moon(size: u32) -> Vec<u8> {
	let s = size as f32;
	// 1 inside the circle, 0 outside, smooth in between
	let circle = |x: f32, y: f32, cx: f32, cy: f32, r: f32| {
		(r * s - ((x - cx * s).powi(2) + (y - cy * s).powi(2)).sqrt() + 0.5).clamp(0.0, 1.0)
	};
	let mut pixels = Vec::with_capacity((size * size * 4) as usize);
	for y in 0..size {
		for x in 0..size {
			let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);
			let alpha = circle(x, y, 0.5, 0.5, 0.46) * (1.0 - circle(x, y, 0.68, 0.36, 0.36));
			pixels.extend([0x60, 0xa5, 0xfa, (alpha * 255.0) as u8]);
		}
	}
	pixels
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn default_hotkey_is_valid() {
		assert!(shadowpaste_core::Config::default().hotkey.parse::<HotKey>().is_ok());
	}

	#[test]
	#[ignore = "briefly shows a tray icon"]
	fn menu_items_send_their_messages() {
		use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_COMMAND};
		let (sender, mut receiver) = iced::futures::channel::mpsc::unbounded();
		let tray = create(&sender).unwrap();
		// what Windows sends when an item is clicked. muda numbers them from 1000
		for id in 1000..1010 {
			unsafe { SendMessageW(tray.window_handle(), WM_COMMAND, id, 0) };
		}
		let mut messages = Vec::new();
		while let Ok(message) = receiver.try_recv() {
			messages.push(format!("{message:?}"));
		}
		assert_eq!(messages, ["ShowMain", "TogglePaused", "Quit"]);
	}
}
