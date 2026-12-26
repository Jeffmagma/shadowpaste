//! Matching search terms inside text.

use std::ops::Range;

/// the words of a query. a clip has to contain all of them to be a keyword match
pub fn terms(query: &str) -> Vec<String> {
	query.split_whitespace().map(str::to_string).collect()
}

/// byte ranges of `text` that match any of the terms, ignoring case. sorted and never overlapping
///
/// lowercasing can change how many bytes a character takes ("İ" grows, "K" shrinks), so matches found in the
/// lowercased text have to be mapped back to where they came from
pub fn match_ranges(text: &str, terms: &[String]) -> Vec<Range<usize>> {
	let mut lower = String::with_capacity(text.len());
	// for every byte of `lower`, the range of the original character it came from
	let mut origin: Vec<(usize, usize)> = Vec::with_capacity(text.len());
	for (start, c) in text.char_indices() {
		let end = start + c.len_utf8();
		for l in c.to_lowercase() {
			lower.push(l);
			origin.resize(lower.len(), (start, end));
		}
	}

	let mut ranges: Vec<Range<usize>> = Vec::new();
	for term in terms.iter().map(|t| t.to_lowercase()).filter(|t| !t.is_empty()) {
		for (at, found) in lower.match_indices(&term) {
			ranges.push(origin[at].0..origin[at + found.len() - 1].1);
		}
	}
	ranges.sort_by_key(|r| (r.start, r.end));

	let mut merged: Vec<Range<usize>> = Vec::new();
	for range in ranges {
		match merged.last_mut() {
			Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
			_ => merged.push(range),
		}
	}
	merged
}

/// splits text into (fragment, is_match) pieces
pub fn highlight<'a>(text: &'a str, terms: &[String]) -> Vec<(&'a str, bool)> {
	let mut pieces = Vec::new();
	let mut last = 0;
	for range in match_ranges(text, terms) {
		if range.start > last {
			pieces.push((&text[last..range.start], false));
		}
		last = range.end;
		pieces.push((&text[range], true));
	}
	if last < text.len() {
		pieces.push((&text[last..], false));
	}
	pieces
}

/// everything on one line, for compact rows
pub fn single_line(text: &str, max_chars: usize) -> String {
	let mut out = String::new();
	let mut count = 0;
	for word in text.split_whitespace() {
		if count > 0 {
			out.push(' ');
			count += 1;
		}
		for c in word.chars() {
			if count >= max_chars {
				out.push('…');
				return out;
			}
			out.push(c);
			count += 1;
		}
	}
	out
}

#[cfg(test)]
mod tests {
	use super::*;

	fn marked(text: &str, query: &str) -> Vec<String> {
		highlight(text, &terms(query)).into_iter().filter(|p| p.1).map(|p| p.0.to_string()).collect()
	}

	#[test]
	fn characters_that_change_size_when_lowercased() {
		// these three panicked or marked the wrong letters in the old version
		assert_eq!(marked("İstanbul abc", "abc"), ["abc"]);
		assert_eq!(marked("300\u{212A} is warm", "warm"), ["warm"]);
		assert_eq!(marked("\u{212A}é", "é"), ["é"]);
		assert_eq!(marked("İİİ", "i"), ["İİİ"]);
	}

	#[test]
	fn surrounding_spaces_are_ignored() {
		assert_eq!(marked("hello world", " world "), ["world"]);
	}

	#[test]
	fn overlapping_terms_merge() {
		assert_eq!(marked("abcdef", "abcd cdef"), ["abcdef"]);
	}

	#[test]
	fn pieces_always_rebuild_the_text() {
		for (text, query) in [("Hello HELLO", "hello"), ("日本語テキスト", "語"), ("", "x"), ("abc", "")] {
			let joined: String = highlight(text, &terms(query)).iter().map(|p| p.0).collect();
			assert_eq!(joined, text);
		}
	}

	#[test]
	fn single_line_collapses_and_truncates() {
		assert_eq!(single_line("  a\r\n\tb  ", 10), "a b");
		assert_eq!(single_line("abcdef", 3), "abc…");
	}
}
