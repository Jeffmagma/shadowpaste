//! How everything looks.

use crate::app::{App, Main, Message, Which, TEXT_SIZE};
use crate::list::{Item, List, Metrics};
use crate::theme::{self, BOLD, FAINT, ICONS, MATCH, MONO, MUTED, TEXT};
use chrono::{Local, TimeZone};
use iced::widget::text::Wrapping;
use iced::widget::{
	button, column, container, hover, image, mouse_area, opaque, pin, rich_text, row, scrollable, space, span, stack, text,
	text_input, Column,
};
use iced::window::{self, Direction};
use iced::{Center, Color, Element, Fill, Font, Padding, Right};
use shadowpaste_core::{Kind, SemanticStatus};

type View<'a> = Element<'a, Message>;

impl App {
	pub fn view(&self, id: window::Id) -> View<'_> {
		if id == self.popup.id {
			return self.popup_view();
		}
		match &self.main {
			Some(main) if main.id == id => self.main_view(main),
			_ => space().into(),
		}
	}

	// quick paste popup

	fn popup_view(&self) -> View<'_> {
		let list = &self.popup.list;
		let rows = list.visible().map(|i| self.popup_row(list, &list.items[i], i == list.selected));
		let status = self.status().map(|(message, color)| text(message).size(12).color(color));
		let hints = row![hint("↑↓ select"), hint("Enter paste"), hint("Esc close"), space().width(Fill), status]
			.spacing(14)
			.align_y(Center);
		let content = column![
			container(search_input(Which::Popup, list, "Search clips...")).padding(8),
			rows_or_message(Which::Popup, list, rows, Padding::from([0, 8])),
			container(hints).padding([7, 14]).style(theme::titlebar),
		];
		container(content).padding(1).width(Fill).height(Fill).style(theme::window).into()
	}

	fn popup_row<'a>(&'a self, list: &'a List, item: &'a Item, selected: bool) -> View<'a> {
		let body: View = match item.hit.clip.kind {
			Kind::Image => row![self.thumbnail(item, list.metrics), line("Image", theme::UI).color(MUTED)]
				.spacing(10)
				.align_y(Center)
				.into(),
			_ => clip_text(item, 20.0),
		};
		let content = column![label(item, "%b %d, %I:%M %p"), body].spacing(2);
		let row = container(content)
			.padding([4, 10])
			.width(Fill)
			.height(item.height - 2.0)
			.clip(true)
			.style(theme::row(selected));
		mouse_area(container(row).height(item.height))
			.on_press(Message::Paste(item.hit.clip.id))
			.interaction(iced::mouse::Interaction::Pointer)
			.into()
	}

	// history window

	fn main_view<'a>(&'a self, main: &'a Main) -> View<'a> {
		let list = &main.list;
		let menu_for = main.menu.map(|(id, ..)| id);
		let rows = list.visible().map(|i| self.card(list, &list.items[i], menu_for == Some(list.items[i].hit.clip.id)));
		let search = search_input(Which::Main, list, "Search by words or meaning...");

		let mut body = Column::new();
		if !self.problems.is_empty() {
			body = body.push(container(self.problem_banner()).padding(Padding::from([0, 16]).top(12)));
		}
		body = body
			.push(container(search).padding(16))
			.push(rows_or_message(Which::Main, list, rows, Padding::from([0, 16])));

		let mut layers = stack![column![self.titlebar(main), body]];
		if !main.maximized {
			layers = layers.push(resize_edges());
		}
		if let Some((id, x, y)) = main.menu {
			layers = layers.push(menu(id, x.min(main.size.width - 170.0), y.min(main.size.height - 90.0)));
		}
		if let Some(id) = main.deleting {
			layers = layers.push(delete_dialog(id));
		}
		container(layers).padding(1).width(Fill).height(Fill).style(theme::window).into()
	}

	fn titlebar(&self, main: &Main) -> View<'_> {
		let status = self.status();
		// what matters least goes first when the window gets narrow
		let (count_from, hotkey_from) = if status.is_some() { (540.0, 740.0) } else { (0.0, 560.0) };
		let small = |message: String, color| text(message).size(12).color(color).wrapping(Wrapping::None);
		let mut title = row![text("shadowpaste").font(BOLD).size(14).color(theme::ACCENT)].spacing(12).align_y(Center);
		if main.size.width >= count_from {
			title = title.push(small(
				match self.hotkey.as_str() {
					hotkey if !hotkey.is_empty() && main.size.width >= hotkey_from => {
						format!("{} clips  ·  {hotkey} to paste", self.count)
					}
					_ => format!("{} clips", self.count),
				},
				FAINT,
			));
		}
		if let Some((message, color)) = status {
			title = title.push(small(message.to_string(), color));
		}
		let caption = |icon, message, danger| {
			button(container(text(icon).font(ICONS).size(10)).center(Fill))
				.width(46)
				.height(Fill)
				.style(theme::caption_button(danger))
				.on_press(message)
		};
		let maximize = if main.maximized { theme::ICON_RESTORE } else { theme::ICON_MAXIMIZE };
		let bar = row![
			container(title).padding([0, 16]).center_y(Fill).width(Fill),
			caption(theme::ICON_MINIMIZE, Message::Minimize, false),
			caption(maximize, Message::ToggleMaximize, false),
			caption(theme::ICON_CLOSE, Message::CloseMain, true),
		];
		mouse_area(container(bar).height(40).style(theme::titlebar))
			.on_press(Message::Drag)
			.on_double_click(Message::ToggleMaximize)
			.into()
	}

	fn status(&self) -> Option<(&'static str, Color)> {
		match &self.semantic {
			_ if self.paused => Some(("Recording paused", theme::DANGER)),
			SemanticStatus::Loading => Some(("Preparing semantic search...", FAINT)),
			SemanticStatus::Unavailable(_) => Some(("Word search only", MUTED)),
			SemanticStatus::Ready | SemanticStatus::Off => None,
		}
	}

	fn problem_banner(&self) -> View<'_> {
		let close = button(text(theme::ICON_CLOSE).font(ICONS).size(9)).style(theme::menu_item(MUTED)).on_press(Message::DismissProblem);
		let message = text(self.problems.join("\n")).size(12).width(Fill);
		container(row![message, close].spacing(8).align_y(Center)).padding([6, 12]).style(theme::problem).into()
	}

	fn card<'a>(&'a self, list: &'a List, item: &'a Item, active: bool) -> View<'a> {
		let id = item.hit.clip.id;
		let body = match item.hit.clip.kind {
			Kind::Image => self.thumbnail(item, list.metrics),
			_ => clip_text(item, 19.0),
		};
		let content = column![label(item, "%b %d %Y, %I:%M %p"), body].spacing(4);
		let card = container(content)
			.padding([10, 14])
			.width(Fill)
			.height(item.height - 8.0)
			.clip(true)
			.style(theme::card(active));
		let delete = button(text(theme::ICON_CLOSE).font(ICONS).size(10))
			.padding(7)
			.style(theme::delete_icon)
			.on_press(Message::AskDelete(id));
		let card = hover(card, container(delete).width(Fill).align_x(Right).padding(6));
		container(mouse_area(card).on_right_press(Message::OpenMenu(id)).on_double_click(Message::Copy(id)))
			.height(item.height)
			.into()
	}

	fn thumbnail(&self, item: &Item, metrics: Metrics) -> View<'_> {
		let (width, height) = metrics.image_size(&item.hit.clip);
		match self.thumbnails.get(&item.hit.clip.id) {
			Some(Some(handle)) => image(handle).width(width).height(height).border_radius(4).into(),
			_ => space().width(width).height(height).into(),
		}
	}
}

fn hint<'a>(label: &'a str) -> iced::widget::Text<'a> {
	text(label).size(12).color(FAINT)
}

fn line<'a>(content: impl text::IntoFragment<'a>, font: Font) -> iced::widget::Text<'a> {
	text(content).font(font).size(TEXT_SIZE).wrapping(Wrapping::None)
}

/// when it was copied, and what's special about it
fn label<'a>(item: &Item, format: &str) -> View<'a> {
	let clip = &item.hit.clip;
	let time = Local.timestamp_millis_opt(clip.copied_at).single().map(|t| t.format(format).to_string()).unwrap_or_default();
	let detail = match clip.kind {
		Kind::Text => String::new(),
		Kind::Image => format!("  ·  {}×{}", clip.width, clip.height),
		Kind::Files => "  ·  Files".into(),
	};
	let mut label = row![text(format!("{time}{detail}")).size(11).line_height(iced::Pixels(18.0)).color(FAINT)].spacing(8);
	if item.hit.by_meaning {
		label = label.push(text("similar").size(11).line_height(iced::Pixels(18.0)).color(theme::ACCENT));
	}
	label.into()
}

fn clip_text<'a>(item: &'a Item, line_height: f32) -> View<'a> {
	let spans: Vec<text::Span<'a, (), Font>> = item
		.pieces
		.iter()
		.map(|(piece, matched)| {
			let piece = span(piece.as_str());
			if *matched {
				piece.color(MATCH).background(MATCH.scale_alpha(0.18))
			} else {
				piece
			}
		})
		.collect();
	rich_text(spans)
		.font(MONO)
		.size(TEXT_SIZE)
		.line_height(iced::Pixels(line_height))
		.wrapping(Wrapping::None)
		.color(TEXT)
		.into()
}

fn search_input<'a>(which: Which, list: &List, placeholder: &str) -> View<'a> {
	text_input(placeholder, &list.query)
		.id(which.search_id())
		.on_input(move |query| Message::Typed(which, query))
		.icon(text_input::Icon {
			font: ICONS,
			code_point: theme::ICON_SEARCH,
			size: Some(13.into()),
			spacing: 10.0,
			side: text_input::Side::Left,
		})
		.padding([9, 12])
		.size(14)
		.style(theme::search)
		.into()
}

/// only builds the visible rows. empty space stands in for the others, so the scrollbar still works
fn rows_or_message<'a>(which: Which, list: &List, rows: impl Iterator<Item = View<'a>>, padding: Padding) -> View<'a> {
	if list.items.is_empty() {
		let message = match (list.loaded, list.searching()) {
			(false, _) => "",
			(true, true) => "Nothing found",
			(true, false) => "Nothing copied yet",
		};
		return container(text(message).size(14).color(FAINT)).center(Fill).into();
	}
	let visible = list.visible();
	let above = list.items.get(visible.start).map_or(0.0, |i| i.top);
	let below = list.items[..visible.end].last().map_or(0.0, |i| list.total_height() - i.top - i.height);
	let rows = Column::with_children(rows);
	scrollable(container(column![space().height(above), rows, space().height(below)]).padding(padding))
		.id(which.list_id())
		.direction(scrollable::Direction::Vertical(scrollable::Scrollbar::new().width(8).scroller_width(6).margin(2)))
		.on_scroll(move |viewport| Message::Scrolled(which, viewport))
		.style(theme::scrollbar)
		.width(Fill)
		.height(Fill)
		.into()
}

fn menu<'a>(id: i64, x: f32, y: f32) -> View<'a> {
	let item = |label, color: Color, message| {
		button(text(label).size(13)).width(Fill).padding([6, 12]).style(theme::menu_item(color)).on_press(message)
	};
	let items = column![item("Copy", TEXT, Message::Copy(id)), item("Delete", theme::DANGER, Message::AskDelete(id))];
	let menu = opaque(container(items).width(150).padding(4).style(theme::floating));
	opaque(mouse_area(pin(menu).x(x).y(y).width(Fill).height(Fill)).on_press(Message::CloseMenu).on_right_press(Message::CloseMenu))
}

fn delete_dialog<'a>(id: i64) -> View<'a> {
	let action = |label, message| button(text(label).size(13)).padding([6, 14]).on_press(message);
	let content = column![
		text("Delete this clip?").font(BOLD).size(16),
		text("It will be erased from disk and can't be recovered.").size(13).color(MUTED),
		row![
			space().width(Fill),
			action("Cancel", Message::CancelDelete).style(theme::plain_button),
			action("Delete", Message::Delete(id)).style(theme::danger_button),
		]
		.spacing(8),
	]
	.spacing(12);
	let dialog = opaque(container(content).width(340).padding(20).style(theme::floating));
	opaque(mouse_area(container(dialog).center(Fill).style(theme::dimmed)).on_press(Message::CancelDelete))
}

/// a window without a title bar from Windows also has no edges to resize it with
fn resize_edges<'a>() -> View<'a> {
	const EDGE: f32 = 5.0;
	let edge = |direction, width: iced::Length, height: iced::Length| {
		use iced::mouse::Interaction::*;
		let interaction = match direction {
			Direction::North | Direction::South => ResizingVertically,
			Direction::East | Direction::West => ResizingHorizontally,
			Direction::NorthEast | Direction::SouthWest => ResizingDiagonallyUp,
			Direction::NorthWest | Direction::SouthEast => ResizingDiagonallyDown,
		};
		mouse_area(space().width(width).height(height)).interaction(interaction).on_press(Message::Resize(direction))
	};
	let thin = iced::Length::Fixed(EDGE);
	column![
		row![edge(Direction::NorthWest, thin, thin), edge(Direction::North, Fill, thin), edge(Direction::NorthEast, thin, thin)],
		row![edge(Direction::West, thin, Fill), space().width(Fill), edge(Direction::East, thin, Fill)].height(Fill),
		row![edge(Direction::SouthWest, thin, thin), edge(Direction::South, Fill, thin), edge(Direction::SouthEast, thin, thin)],
	]
	.into()
}
