//! What happens when. How it looks is in `view`.

use crate::list::{List, Metrics, PAGE};
use crate::platform;
use crate::{theme, tray};
use iced::futures::channel::mpsc::{self, UnboundedReceiver};
use iced::keyboard::key::Named;
use iced::widget::scrollable::{AbsoluteOffset, Viewport};
use iced::widget::{image, operation, Id};
use iced::window::settings::platform::CornerPreference;
use iced::window::settings::PlatformSpecific;
use iced::{event, keyboard, task, window, Size, Subscription, Task};
use shadowpaste_core::model::Pixels;
use shadowpaste_core::{clipboard, ClipSummary, Engine, Event, Hit, Kind, SemanticStatus};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// wait for typing to settle before asking the models
const SETTLE: Duration = Duration::from_millis(250);
/// a full size thumbnail is about 0.8 MB
const MAX_THUMBNAILS: usize = 100;

const POPUP_SIZE: Size = Size::new(420.0, 520.0);
const MAIN_SIZE: Size = Size::new(900.0, 640.0);

pub const TEXT_SIZE: f32 = 13.0;
pub const POPUP_METRICS: Metrics =
	Metrics { columns: 52, max_lines: 1, line_height: 20.0, padding: 30.0, image_box: (64.0, 36.0) };

pub fn main_metrics(width: f32) -> Metrics {
	// window padding, card padding and the scrollbar
	let text_width = width - 32.0 - 28.0 - 14.0;
	Metrics {
		columns: (text_width / (TEXT_SIZE * theme::MONO_ADVANCE)) as usize,
		max_lines: 4,
		line_height: 19.0,
		padding: 50.0,
		image_box: (320.0, 160.0),
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
	Popup,
	Main,
}

impl Which {
	pub fn search_id(self) -> Id {
		Id::new(match self {
			Which::Popup => "popup-search",
			Which::Main => "main-search",
		})
	}

	pub fn list_id(self) -> Id {
		Id::new(match self {
			Which::Popup => "popup-list",
			Which::Main => "main-list",
		})
	}
}

#[derive(Debug, Clone)]
pub enum Message {
	Engine(Event),
	// from the tray, the hotkey, and other instances
	Hotkey,
	ShowMain,
	TogglePaused,
	Quit,

	Window(window::Id, window::Event),
	Handle(window::Id, u64),
	Maximized(bool),
	Key(window::Id, Named),

	Typed(Which, String),
	Scrolled(Which, Viewport),
	Loaded { which: Which, generation: u64, requested: usize, hits: Result<Vec<Hit>, String> },
	LoadedMore { which: Which, generation: u64, hits: Result<Vec<Hit>, String> },
	Counted(usize),
	Thumbnail(i64, Option<Pixels>),

	/// put the clip in the app the popup was opened from
	Paste(i64),
	Copy(i64),
	Written(Result<(), String>),
	OpenMenu(i64),
	CloseMenu,
	AskDelete(i64),
	CancelDelete,
	Delete(i64),
	Deleted(i64, Result<(), String>),
	DismissProblem,

	Drag,
	Resize(window::Direction),
	Minimize,
	ToggleMaximize,
	CloseMain,
}

pub struct Popup {
	pub id: window::Id,
	pub list: List,
	handle: Option<platform::Window>,
	visible: bool,
	/// it only closes on losing focus after it had it
	focused: bool,
	/// where to paste
	previous: Option<platform::Window>,
	semantic_search: Option<task::Handle>,
}

pub struct Main {
	pub id: window::Id,
	pub list: List,
	pub size: Size,
	pub maximized: bool,
	/// clip and position of the right click menu
	pub menu: Option<(i64, f32, f32)>,
	pub deleting: Option<i64>,
	handle: Option<platform::Window>,
	semantic_search: Option<task::Handle>,
}

pub struct App {
	engine: Arc<Engine>,
	/// empty if it couldn't be registered
	pub hotkey: String,
	pub popup: Popup,
	pub main: Option<Main>,
	pub count: usize,
	pub semantic: SemanticStatus,
	pub paused: bool,
	pub problems: Vec<String>,
	/// None while loading, or if it can't be shown
	pub thumbnails: HashMap<i64, Option<image::Handle>>,
}

static EVENTS: Mutex<Option<UnboundedReceiver<Message>>> = Mutex::new(None);

/// messages from outside of iced
pub fn connect(events: UnboundedReceiver<Message>) {
	*EVENTS.lock().unwrap() = Some(events);
}

fn outside_events() -> UnboundedReceiver<Message> {
	// iced only calls this once, but an ended stream is better than a crash if that changes
	EVENTS.lock().unwrap().take().unwrap_or_else(|| mpsc::unbounded().1)
}

fn window_settings() -> window::Settings {
	window::Settings {
		decorations: false,
		icon: window::icon::from_rgba(tray::moon(tray::ICON_SIZE), tray::ICON_SIZE, tray::ICON_SIZE).ok(),
		exit_on_close_request: false,
		platform_specific: PlatformSpecific {
			corner_preference: CornerPreference::Round,
			undecorated_shadow: true,
			..Default::default()
		},
		..Default::default()
	}
}

/// runs something slow without blocking the windows
fn blocking<T: Send + 'static>(work: impl FnOnce() -> anyhow::Result<T> + Send + 'static) -> Task<Result<T, String>> {
	Task::future(async move {
		match tokio::task::spawn_blocking(work).await {
			Ok(result) => result.map_err(|e| format!("{e:#}")),
			Err(_) => Err("something went wrong, see the log".into()),
		}
	})
}

fn plain(clips: Vec<ClipSummary>) -> Vec<Hit> {
	clips.into_iter().map(|clip| Hit { clip, by_meaning: false }).collect()
}

impl App {
	pub fn new(engine: Arc<Engine>, hotkey: String, problems: Vec<String>) -> (Self, Task<Message>) {
		// the popup is created once and then only hidden, so it opens instantly
		let settings = window_settings();
		let (popup, open_popup) = window::open(window::Settings {
			size: POPUP_SIZE,
			visible: false,
			resizable: false,
			level: window::Level::AlwaysOnTop,
			platform_specific: PlatformSpecific { skip_taskbar: true, ..settings.platform_specific },
			..settings
		});
		let semantic = if engine.semantic_search_enabled() { SemanticStatus::Ready } else { SemanticStatus::Off };
		let mut app = Self {
			engine,
			hotkey,
			popup: Popup {
				id: popup,
				list: List::new(POPUP_METRICS, POPUP_SIZE.height),
				handle: None,
				visible: false,
				focused: false,
				previous: None,
				semantic_search: None,
			},
			main: None,
			count: 0,
			semantic,
			paused: false,
			problems,
			thumbnails: HashMap::new(),
		};
		let tasks = Task::batch([
			open_popup.then(|id| window::raw_id::<Message>(id).map(move |raw| Message::Handle(id, raw))),
			app.refresh(Which::Popup, false),
			app.recount(),
			app.show_main(),
		]);
		(app, tasks)
	}

	pub fn subscription(&self) -> Subscription<Message> {
		Subscription::batch([
			Subscription::run(outside_events),
			event::listen_with(|event, _, window| match event {
				iced::Event::Window(
					event @ (window::Event::Focused
					| window::Event::Unfocused
					| window::Event::Resized(_)
					| window::Event::CloseRequested
					| window::Event::Closed),
				) => Some(Message::Window(window, event)),
				iced::Event::Keyboard(keyboard::Event::KeyPressed { key: keyboard::Key::Named(key), .. }) => {
					use Named::*;
					matches!(key, ArrowUp | ArrowDown | PageUp | PageDown | Enter | Escape)
						.then_some(Message::Key(window, key))
				}
				_ => None,
			}),
		])
	}

	pub fn update(&mut self, message: Message) -> Task<Message> {
		match message {
			Message::Engine(Event::HistoryChanged) => {
				Task::batch([self.refresh(Which::Popup, false), self.refresh(Which::Main, false), self.recount()])
			}
			Message::Engine(Event::Semantic(status)) => {
				self.semantic = status;
				Task::none()
			}
			Message::Engine(Event::Problem(problem)) => {
				self.problem(problem);
				Task::none()
			}

			Message::Hotkey if self.popup.visible => self.hide_popup(),
			Message::Hotkey => self.show_popup(),
			Message::ShowMain => self.show_main(),
			Message::TogglePaused => {
				self.paused = !self.paused;
				self.engine.set_paused(self.paused);
				Task::none()
			}
			Message::Quit => iced::exit(),

			Message::Window(id, event) => self.window_event(id, event),
			Message::Handle(id, raw) => {
				let handle = Some(platform::Window::from_raw_id(raw));
				if id == self.popup.id {
					self.popup.handle = handle;
				} else if let Some(main) = self.main.as_mut().filter(|m| m.id == id) {
					main.handle = handle;
				}
				Task::none()
			}
			Message::Maximized(maximized) => {
				if let Some(main) = &mut self.main {
					main.maximized = maximized;
				}
				Task::none()
			}
			Message::Key(id, key) if id == self.popup.id => self.popup_key(key),
			Message::Key(_, Named::Escape) => {
				let Some(main) = &mut self.main else { return Task::none() };
				if main.menu.take().is_some() || main.deleting.take().is_some() || main.list.query.is_empty() {
					return Task::none();
				}
				Task::batch([self.type_query(Which::Main, String::new()), operation::focus(Which::Main.search_id())])
			}
			Message::Key(..) => Task::none(),

			Message::Typed(which, query) => self.type_query(which, query),
			Message::Scrolled(which, viewport) => {
				let Some(list) = self.list(which) else { return Task::none() };
				list.scrolled(viewport);
				if let Some(main) = &mut self.main {
					main.menu = None;
				}
				Task::batch([self.load_more(which), self.load_thumbnails()])
			}
			Message::Loaded { which, generation, requested, hits } => {
				match (hits, self.list(which)) {
					(Ok(hits), Some(list)) => drop(list.show(generation, hits, requested)),
					(Err(e), _) => self.problem(format!("Could not read the history: {e}")),
					_ => {}
				}
				Task::batch([self.load_more(which), self.load_thumbnails()])
			}
			Message::LoadedMore { which, generation, hits } => {
				match (hits, self.list(which)) {
					(Ok(hits), Some(list)) => list.append(generation, hits),
					(Err(e), _) => self.problem(format!("Could not read the history: {e}")),
					_ => {}
				}
				self.load_thumbnails()
			}
			Message::Counted(count) => {
				self.count = count;
				Task::none()
			}
			Message::Thumbnail(id, pixels) => {
				let handle = pixels.map(|p| image::Handle::from_rgba(p.width, p.height, p.rgba));
				self.thumbnails.insert(id, handle);
				Task::none()
			}

			Message::Paste(id) => {
				let paste = self.write(id, self.popup.previous);
				Task::batch([self.hide_popup(), paste])
			}
			Message::Copy(id) => {
				if let Some(main) = &mut self.main {
					main.menu = None;
				}
				self.write(id, None)
			}
			Message::Written(result) => {
				if let Err(e) = result {
					tracing::warn!("could not paste: {e}");
					self.problem(format!("Could not paste: {e}"));
				}
				Task::none()
			}
			Message::OpenMenu(id) => {
				if let Some(main) = &mut self.main {
					main.menu = main.handle.and_then(platform::Window::cursor).map(|(x, y)| (id, x, y));
				}
				Task::none()
			}
			Message::CloseMenu => {
				if let Some(main) = &mut self.main {
					main.menu = None;
				}
				Task::none()
			}
			Message::AskDelete(id) => {
				if let Some(main) = &mut self.main {
					main.menu = None;
					main.deleting = Some(id);
				}
				Task::none()
			}
			Message::CancelDelete => {
				if let Some(main) = &mut self.main {
					main.deleting = None;
				}
				Task::none()
			}
			Message::Delete(id) => {
				if let Some(main) = &mut self.main {
					main.deleting = None;
				}
				let store = self.engine.store.clone();
				blocking(move || store.delete(id)).map(move |result| Message::Deleted(id, result))
			}
			Message::Deleted(id, Ok(())) => {
				self.popup.list.remove(id);
				if let Some(main) = &mut self.main {
					main.list.remove(id);
				}
				self.thumbnails.remove(&id);
				Task::batch([self.recount(), self.load_thumbnails()])
			}
			Message::Deleted(_, Err(e)) => {
				self.problem(format!("The clip was not deleted: {e}"));
				Task::none()
			}
			Message::DismissProblem => {
				self.problems.clear();
				Task::none()
			}

			Message::Drag => self.with_main(window::drag),
			Message::Resize(direction) => self.with_main(|id| window::drag_resize(id, direction)),
			Message::Minimize => self.with_main(|id| window::minimize(id, true)),
			Message::ToggleMaximize => self.with_main(window::toggle_maximize),
			Message::CloseMain => self.with_main(window::close),
		}
	}

	fn with_main(&self, action: impl FnOnce(window::Id) -> Task<Message>) -> Task<Message> {
		self.main.as_ref().map_or_else(Task::none, |main| action(main.id))
	}

	fn problem(&mut self, problem: String) {
		if !self.problems.contains(&problem) {
			self.problems.push(problem);
		}
	}

	// windows

	fn show_main(&mut self) -> Task<Message> {
		if let Some(main) = &self.main {
			return Task::batch([window::minimize(main.id, false), window::gain_focus(main.id)]);
		}
		let (id, open) = window::open(window::Settings {
			size: MAIN_SIZE,
			min_size: Some(Size::new(420.0, 320.0)),
			position: window::Position::Centered,
			..window_settings()
		});
		self.main = Some(Main {
			id,
			list: List::new(main_metrics(MAIN_SIZE.width), MAIN_SIZE.height),
			size: MAIN_SIZE,
			maximized: false,
			menu: None,
			deleting: None,
			handle: None,
			semantic_search: None,
		});
		Task::batch([
			open.then(|id| {
				Task::batch([
					window::raw_id::<Message>(id).map(move |raw| Message::Handle(id, raw)),
					window::gain_focus(id),
					operation::focus(Which::Main.search_id()),
				])
			}),
			self.refresh(Which::Main, false),
		])
	}

	fn show_popup(&mut self) -> Task<Message> {
		let id = self.popup.id;
		self.popup.previous = platform::Window::foreground();
		self.popup.visible = true;
		self.popup.focused = false;
		if let Some(handle) = self.popup.handle {
			handle.center_on_active_screen();
		}
		self.engine.warm_up();
		Task::batch([
			window::set_mode(id, window::Mode::Windowed),
			window::gain_focus(id),
			operation::focus(Which::Popup.search_id()),
		])
	}

	fn hide_popup(&mut self) -> Task<Message> {
		self.popup.visible = false;
		// clear it now, so the old search isn't visible for a moment the next time
		Task::batch([
			window::set_mode(self.popup.id, window::Mode::Hidden),
			self.type_query(Which::Popup, String::new()),
		])
	}

	fn window_event(&mut self, id: window::Id, event: window::Event) -> Task<Message> {
		if id == self.popup.id {
			return match event {
				window::Event::Focused => {
					self.popup.focused = true;
					Task::none()
				}
				window::Event::Unfocused if self.popup.visible && self.popup.focused => self.hide_popup(),
				window::Event::CloseRequested => self.hide_popup(),
				_ => Task::none(),
			};
		}
		let Some(main) = self.main.as_mut().filter(|m| m.id == id) else { return Task::none() };
		match event {
			// a minimized window reports a size of 0
			window::Event::Resized(size) if size.width > 0.0 => {
				main.size = size;
				main.menu = None;
				main.list.resized(main_metrics(size.width), size.height);
				Task::batch([window::is_maximized(id).map(Message::Maximized), self.load_thumbnails()])
			}
			window::Event::CloseRequested => window::close(id),
			window::Event::Closed => {
				self.main = None;
				Task::none()
			}
			_ => Task::none(),
		}
	}

	fn popup_key(&mut self, key: Named) -> Task<Message> {
		let step = match key {
			Named::Escape => return self.hide_popup(),
			Named::Enter => {
				return self.popup.list.selected_id().map_or_else(Task::none, |id| self.update(Message::Paste(id)));
			}
			Named::ArrowUp => -1,
			Named::ArrowDown => 1,
			Named::PageUp => -8,
			Named::PageDown => 8,
			_ => return Task::none(),
		};
		let scroll = match self.popup.list.select(step) {
			Some(y) => operation::scroll_to(Which::Popup.list_id(), AbsoluteOffset { x: 0.0, y }),
			None => Task::none(),
		};
		Task::batch([scroll, self.load_more(Which::Popup), self.load_thumbnails()])
	}

	// lists

	pub fn list(&mut self, which: Which) -> Option<&mut List> {
		match which {
			Which::Popup => Some(&mut self.popup.list),
			Which::Main => self.main.as_mut().map(|m| &mut m.list),
		}
	}

	fn type_query(&mut self, which: Which, query: String) -> Task<Message> {
		let Some(list) = self.list(which) else { return Task::none() };
		list.set_query(query);
		Task::batch([
			operation::scroll_to(which.list_id(), AbsoluteOffset { x: 0.0, y: 0.0 }),
			self.refresh(which, true),
		])
	}

	/// loads the results of the current query. `typed` shows word matches right away, before the models are done
	fn refresh(&mut self, which: Which, typed: bool) -> Task<Message> {
		let use_models = self.engine.semantic_search_enabled();
		let engine = self.engine.clone();
		let Some(list) = self.list(which) else { return Task::none() };
		let generation = list.start_loading();
		let requested = list.refresh_size();
		let query = list.query.clone();
		let searching = list.searching();
		let loaded = move |hits| Message::Loaded { which, generation, requested, hits };

		let mut tasks = Vec::new();
		if !searching {
			let store = engine.store.clone();
			tasks.push(blocking(move || Ok(plain(store.recent(0, requested)?))).map(loaded));
		} else if typed || !use_models {
			let (store, query) = (engine.store.clone(), query.clone());
			tasks.push(blocking(move || store.search(&query, None, requested)).map(loaded));
		}
		let handle = (searching && use_models).then(|| {
			let search = Task::future(tokio::time::sleep(if typed { SETTLE } else { Duration::ZERO })).then(move |()| {
				let (engine, query) = (engine.clone(), query.clone());
				blocking(move || engine.search_with_meaning(&query, requested))
			});
			let (task, handle) = search.map(loaded).abortable();
			tasks.push(task);
			// typing more cancels the search before it bothers the models
			handle.abort_on_drop()
		});
		match which {
			Which::Popup => self.popup.semantic_search = handle,
			Which::Main => {
				if let Some(main) = &mut self.main {
					main.semantic_search = handle;
				}
			}
		}
		Task::batch(tasks)
	}

	fn load_more(&mut self, which: Which) -> Task<Message> {
		let store = self.engine.store.clone();
		let Some((generation, offset)) = self.list(which).and_then(List::next_page) else { return Task::none() };
		blocking(move || Ok(plain(store.recent(offset, PAGE)?)))
			.map(move |hits| Message::LoadedMore { which, generation, hits })
	}

	fn recount(&self) -> Task<Message> {
		let store = self.engine.store.clone();
		blocking(move || store.count()).then(|count| count.map_or_else(|_| Task::none(), |n| Task::done(Message::Counted(n))))
	}

	/// loads thumbnails for the rows on screen, and forgets others when there are too many
	fn load_thumbnails(&mut self) -> Task<Message> {
		let mut wanted = Vec::new();
		for list in [Some(&self.popup.list), self.main.as_ref().map(|m| &m.list)].into_iter().flatten() {
			let images = list.items[list.visible()].iter().map(|i| &i.hit.clip).filter(|c| c.kind == Kind::Image);
			wanted.extend(images.map(|c| c.id));
		}
		if self.thumbnails.len() > MAX_THUMBNAILS {
			self.thumbnails.retain(|id, _| wanted.contains(id));
		}
		let mut tasks = Vec::new();
		for id in wanted {
			if self.thumbnails.contains_key(&id) {
				continue;
			}
			self.thumbnails.insert(id, None);
			let store = self.engine.store.clone();
			tasks.push(blocking(move || store.thumbnail(id)).map(move |p| Message::Thumbnail(id, p.ok().flatten())));
		}
		Task::batch(tasks)
	}

	fn write(&self, id: i64, paste_into: Option<platform::Window>) -> Task<Message> {
		let store = self.engine.store.clone();
		blocking(move || {
			let content = store.content(id)?.ok_or_else(|| anyhow::anyhow!("the clip no longer exists"))?;
			clipboard::write(&content)?;
			paste_into.map_or(Ok(()), platform::Window::paste_into)
		})
		.map(Message::Written)
	}
}
