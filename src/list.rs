//! The clip list behind both windows: search, paging, selection, and which rows are visible.

use iced::widget::scrollable::Viewport;
use shadowpaste_core::{text, ClipSummary, Hit, Kind};
use std::ops::Range;
use unicode_width::UnicodeWidthChar;

pub const PAGE: usize = 200;

/// sizes the rows of a list depend on
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics {
	/// monospace characters that fit on a line
	pub columns: usize,
	pub max_lines: usize,
	pub line_height: f32,
	/// everything in a row besides its text or image, including the gap below it
	pub padding: f32,
	/// images are shrunk to fit in this
	pub image_box: (f32, f32),
}

impl Metrics {
	/// how large to show an image, never larger than it is
	pub fn image_size(&self, clip: &ClipSummary) -> (f32, f32) {
		let (width, height) = (clip.width.max(1) as f32, clip.height.max(1) as f32);
		let scale = (self.image_box.0 / width).min(self.image_box.1 / height).min(1.0);
		(width * scale, height * scale)
	}
}

#[derive(Debug, Clone)]
pub struct Item {
	pub hit: Hit,
	/// the text as it's displayed, already broken into lines. true marks search matches
	pub pieces: Vec<(String, bool)>,
	pub top: f32,
	pub height: f32,
}

#[derive(Debug)]
pub struct List {
	pub query: String,
	pub items: Vec<Item>,
	pub selected: usize,
	pub loaded: bool,
	pub metrics: Metrics,
	/// goes up whenever the results should change, so late answers to old questions can be ignored
	generation: u64,
	/// there may be more clips after the loaded ones
	more: bool,
	loading_more: bool,
	scroll: f32,
	height: f32,
}

impl List {
	pub fn new(metrics: Metrics, height: f32) -> Self {
		Self {
			query: String::new(),
			items: Vec::new(),
			selected: 0,
			loaded: false,
			metrics,
			generation: 0,
			more: false,
			loading_more: false,
			scroll: 0.0,
			height,
		}
	}

	pub fn searching(&self) -> bool {
		!self.query.trim().is_empty()
	}

	pub fn set_query(&mut self, query: String) {
		self.query = query;
		self.selected = 0;
		self.scroll = 0.0;
	}

	/// call before loading results, and pass the generation back with them
	pub fn start_loading(&mut self) -> u64 {
		self.generation += 1;
		self.loading_more = false;
		self.generation
	}

	/// how many clips to load to refresh the list without losing the user's place
	pub fn refresh_size(&self) -> usize {
		if self.searching() { PAGE } else { self.items.len().max(PAGE) }
	}

	/// returns false if the results are outdated
	pub fn show(&mut self, generation: u64, hits: Vec<Hit>, requested: usize) -> bool {
		if generation != self.generation {
			return false;
		}
		// keep the same clip selected when something is added above it
		let selected = self.selected_id().filter(|_| self.selected > 0);
		self.more = !self.searching() && hits.len() >= requested;
		self.loaded = true;
		self.items = self.lay_out(hits);
		self.place();
		self.selected = selected.and_then(|id| self.items.iter().position(|i| i.hit.clip.id == id)).unwrap_or(0);
		self.scroll = self.scroll.min((self.total_height() - self.height).max(0.0));
		true
	}

	/// if the user is close to the end, returns what to load next: (generation, offset)
	pub fn next_page(&mut self) -> Option<(u64, usize)> {
		let near_end = self.scroll + self.height * 3.0 >= self.total_height();
		if !self.more || self.loading_more || !near_end {
			return None;
		}
		self.loading_more = true;
		Some((self.generation, self.items.len()))
	}

	pub fn append(&mut self, generation: u64, hits: Vec<Hit>) {
		if generation != self.generation {
			return;
		}
		self.loading_more = false;
		self.more = hits.len() >= PAGE;
		let new = self.lay_out(hits);
		self.items.extend(new);
		self.place();
	}

	pub fn remove(&mut self, id: i64) {
		self.items.retain(|i| i.hit.clip.id != id);
		self.place();
		self.selected = self.selected.min(self.items.len().saturating_sub(1));
	}

	pub fn scrolled(&mut self, viewport: Viewport) {
		self.scroll = viewport.absolute_offset().y;
		self.height = viewport.bounds().height;
	}

	pub fn resized(&mut self, metrics: Metrics, height: f32) {
		self.height = height;
		if self.metrics != metrics {
			self.metrics = metrics;
			let hits = std::mem::take(&mut self.items).into_iter().map(|i| i.hit).collect();
			self.items = self.lay_out(hits);
			self.place();
		}
	}

	pub fn total_height(&self) -> f32 {
		self.items.last().map_or(0.0, |i| i.top + i.height)
	}

	/// the rows worth drawing, with a few extra on both sides
	pub fn visible(&self) -> Range<usize> {
		let margin = 200.0;
		let start = self.items.partition_point(|i| i.top + i.height < self.scroll - margin);
		let end = self.items.partition_point(|i| i.top < self.scroll + self.height + margin);
		start..end.max(start)
	}

	pub fn selected_id(&self) -> Option<i64> {
		self.items.get(self.selected).map(|i| i.hit.clip.id)
	}

	/// moves the selection, returns where to scroll to if it went out of view
	pub fn select(&mut self, step: isize) -> Option<f32> {
		let last = self.items.len().checked_sub(1)?;
		self.selected = self.selected.saturating_add_signed(step).min(last);
		let item = &self.items[self.selected];
		let target = if item.top < self.scroll {
			item.top
		} else if item.top + item.height > self.scroll + self.height {
			item.top + item.height - self.height
		} else {
			return None;
		};
		self.scroll = target;
		Some(target)
	}

	fn lay_out(&self, hits: Vec<Hit>) -> Vec<Item> {
		let terms = text::terms(&self.query);
		let m = self.metrics;
		hits.into_iter()
			.map(|hit| {
				if hit.clip.kind == Kind::Image {
					let height = m.padding + m.image_size(&hit.clip).1.max(m.line_height);
					return Item { hit, pieces: Vec::new(), top: 0.0, height };
				}
				let shown = displayed(&hit.clip, m.max_lines);
				// short words also turn up inside unrelated ones, which only matters if they're why the clip was found
				let marked = if hit.by_meaning { &[] } else { terms.as_slice() };
				let (pieces, lines) = wrap(&text::highlight(&shown, marked), m.columns, m.max_lines);
				Item { hit, pieces, top: 0.0, height: m.padding + lines as f32 * m.line_height }
			})
			.collect()
	}

	fn place(&mut self) {
		let mut top = 0.0;
		for item in &mut self.items {
			item.top = top;
			top += item.height;
		}
	}
}

fn displayed(clip: &ClipSummary, max_lines: usize) -> String {
	if max_lines == 1 {
		return text::single_line(&clip.preview, 300);
	}
	clip.preview.replace('\r', "").replace('\t', "    ").trim_matches('\n').trim_end().to_string()
}

/// breaks text into lines of `columns` monospace characters, returns how many lines there are
///
/// doing this here instead of in the renderer means row heights are known without drawing the rows
fn wrap(pieces: &[(&str, bool)], columns: usize, max_lines: usize) -> (Vec<(String, bool)>, usize) {
	let columns = columns.max(4);
	let mut out: Vec<(String, bool)> = Vec::new();
	let mut lines = 1;
	let mut column = 0;
	for &(piece, matched) in pieces {
		let mut current = String::new();
		for c in piece.chars() {
			let width = c.width().unwrap_or(0);
			let last_line = lines == max_lines;
			// leave room for the ellipsis on the last line
			let full = column + width > if last_line { columns - 1 } else { columns };
			if c == '\n' || full {
				if last_line {
					current.push('…');
					out.push((current, matched));
					return (out, lines);
				}
				current.push('\n');
				lines += 1;
				column = 0;
			}
			if c != '\n' {
				current.push(c);
				column += width;
			}
		}
		if !current.is_empty() {
			out.push((current, matched));
		}
	}
	(out, lines)
}

#[cfg(test)]
mod tests {
	use super::*;

	const METRICS: Metrics = Metrics { columns: 10, max_lines: 4, line_height: 20.0, padding: 30.0, image_box: (100.0, 50.0) };

	fn hit(id: i64, preview: &str) -> Hit {
		let clip = ClipSummary { id, kind: Kind::Text, preview: preview.into(), copied_at: 0, width: 0, height: 0 };
		Hit { clip, by_meaning: false }
	}

	fn hits(ids: Range<i64>) -> Vec<Hit> {
		ids.map(|id| hit(id, "x")).collect()
	}

	fn loaded(count: i64) -> List {
		let mut list = List::new(METRICS, 500.0);
		let generation = list.start_loading();
		list.show(generation, hits(0..count), PAGE);
		list
	}

	#[test]
	fn wrapping() {
		let joined = |pieces: &[(&str, bool)]| {
			let (out, lines) = wrap(pieces, 10, 3);
			(out.into_iter().map(|p| p.0).collect::<String>(), lines)
		};
		assert_eq!(joined(&[("short", false)]), ("short".into(), 1));
		assert_eq!(joined(&[("0123456789", false)]), ("0123456789".into(), 1));
		assert_eq!(joined(&[("01234567", false), ("89ab", true)]), ("0123456789\nab".into(), 2));
		assert_eq!(joined(&[("a\nb\nc\nd", false)]), ("a\nb\nc…".into(), 3));
		// wide characters take two columns
		assert_eq!(joined(&[("日本語日本語", false)]), ("日本語日本\n語".into(), 2));
	}

	#[test]
	fn a_match_across_a_line_break_stays_marked() {
		let (out, _) = wrap(&[("01234567", false), ("89ab", true)], 10, 3);
		assert_eq!(out[1], ("89\nab".into(), true));
	}

	#[test]
	fn image_rows_fit_their_image() {
		let height = |width, height| {
			let mut image = hit(1, "");
			image.clip = ClipSummary { kind: Kind::Image, width, height, ..image.clip };
			let mut list = List::new(METRICS, 500.0);
			let generation = list.start_loading();
			list.show(generation, vec![image], PAGE);
			list.total_height() - METRICS.padding
		};
		assert_eq!(height(1000, 1000), 50.0);
		assert_eq!(height(1000, 250), 25.0);
		assert_eq!(height(40, 30), 30.0);
		assert_eq!(height(40, 2), 20.0); // at least one line of text
	}

	#[test]
	fn only_nearby_rows_are_visible() {
		let mut list = loaded(1000);
		assert_eq!(list.total_height(), 50_000.0);
		assert_eq!(list.visible(), 0..14);
		list.scroll = 25_000.0;
		let visible = list.visible();
		assert!(visible.contains(&500) && visible.contains(&509));
		assert!(visible.len() < 25);
	}

	#[test]
	fn outdated_results_are_ignored() {
		let mut list = List::new(METRICS, 500.0);
		let old = list.start_loading();
		list.set_query("new".into());
		let new = list.start_loading();
		assert!(list.show(new, hits(5..6), PAGE));
		assert!(!list.show(old, hits(0..3), PAGE));
		assert_eq!(list.selected_id(), Some(5));
	}

	#[test]
	fn selection_moves_and_scrolls() {
		let mut list = loaded(100);
		assert_eq!(list.select(-1), None);
		assert_eq!(list.selected, 0);
		assert_eq!(list.select(9), None);
		assert_eq!(list.select(1), Some(50.0));
		assert_eq!(list.select(1000), Some(4500.0));
		assert_eq!(list.selected, 99);
		assert_eq!(loaded(0).select(1), None);
	}

	#[test]
	fn selection_follows_its_clip() {
		let mut list = loaded(10);
		list.select(3);
		let generation = list.start_loading();
		let mut with_new = vec![hit(99, "new")];
		with_new.extend(hits(0..10));
		list.show(generation, with_new, PAGE);
		assert_eq!(list.selected_id(), Some(3));
		// but the default selection stays at the top
		let mut list = loaded(10);
		let generation = list.start_loading();
		list.show(generation, vec![hit(99, "new"), hit(0, "x")], PAGE);
		assert_eq!(list.selected_id(), Some(99));
	}

	#[test]
	fn pages_load_once_near_the_end() {
		let mut list = loaded(PAGE as i64);
		assert_eq!(list.next_page(), None);
		list.scroll = 9_000.0;
		let (generation, offset) = list.next_page().unwrap();
		assert_eq!(offset, PAGE);
		assert_eq!(list.next_page(), None);
		list.append(generation, hits(1000..1010));
		assert_eq!(list.items.len(), PAGE + 10);
		assert_eq!(list.next_page(), None);
	}
}
