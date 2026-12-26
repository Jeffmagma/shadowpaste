//! Copies the history of the dioxus version (0.1) into the new database.
//!
//! The old file is only ever read, so nothing is lost if this goes wrong.

use crate::model::{Content, Picture};
use crate::store::{self, Store};
use anyhow::Context;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use rusqlite::{params, Connection, OpenFlags};
use std::path::Path;

const DONE: &str = "legacy_imported";

/// returns how many old entries were read, or None if there was nothing to import
pub fn import(store: &Store, old: &Path) -> anyhow::Result<Option<usize>> {
	if !old.exists() || store.meta(DONE)?.is_some() {
		return Ok(None);
	}
	let old = Connection::open_with_flags(old, OpenFlags::SQLITE_OPEN_READ_ONLY)
		.with_context(|| format!("could not open {}", old.display()))?;

	// its embeddings are from another model, so they're left behind and computed again
	let mut statement = old.prepare("SELECT content_type, content, copied_at FROM clipboard_history ORDER BY id")?;

	store.transaction(|new| {
		let mut rows = statement.query([])?;
		let (mut imported, mut skipped) = (0, 0);
		let mut copied_at = 0;
		while let Some(row) = rows.next()? {
			let kind: String = row.get(0)?;
			let content: String = row.get(1)?;
			// if a date can't be read, the clip before it is the best guess
			if let Ok(date) = chrono::DateTime::parse_from_rfc3339(&row.get::<_, String>(2)?) {
				copied_at = date.timestamp_millis();
			}

			let content = match kind.as_str() {
				"text" if !content.is_empty() => Content::Text(content),
				"image" => match picture(&content) {
					Ok(picture) => Content::Image(picture),
					Err(_) => {
						skipped += 1;
						continue;
					}
				},
				_ => continue, // the old version also stored "empty" clips
			};
			let thumb = store::thumb_for(&content)?;
			store::insert(new, &content, thumb.as_deref(), copied_at)?;
			imported += 1;
		}
		if skipped > 0 {
			tracing::warn!("{skipped} old images could not be read and were not imported");
		}
		new.execute("INSERT INTO meta (key, value) VALUES (?1, ?2)", params![DONE, imported.to_string()])?;
		Ok(Some(imported))
	})
}

fn picture(data_uri: &str) -> anyhow::Result<Picture> {
	let (_, encoded) = data_uri.split_once(";base64,").context("not a data uri")?;
	let png = STANDARD.decode(encoded)?;
	let decoded = image::load_from_memory_with_format(&png, image::ImageFormat::Png)?;
	Ok(Picture { width: decoded.width(), height: decoded.height(), png })
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::model::encode_png;

	fn old_database(dir: &Path) -> std::path::PathBuf {
		let path = dir.join("shadowpaste.db");
		let conn = Connection::open(&path).unwrap();
		// the schema the old version created
		conn.execute_batch(
			"CREATE TABLE clipboard_history (
				id INTEGER PRIMARY KEY AUTOINCREMENT, content_type TEXT NOT NULL, content TEXT NOT NULL,
				copied_at TEXT NOT NULL, embedding BLOB NOT NULL);",
		)
		.unwrap();
		let png = encode_png(&image::RgbaImage::from_pixel(3, 2, image::Rgba([1, 2, 3, 255]))).unwrap();
		let uri = format!("data:image/png;base64,{}", STANDARD.encode(png));
		let vector: Vec<u8> = [3.0f32, 4.0].iter().flat_map(|f| f.to_le_bytes()).collect();
		// the first two are out of order when sorted as text: the clocks went back between them
		for (kind, content, at) in [
			("text", "before", "2026-11-01T01:50:00-04:00"),
			("text", "after", "2026-11-01T01:10:00-05:00"),
			("image", uri.as_str(), "2026-11-02T00:00:00-05:00"),
			("empty", "", "2026-11-03T00:00:00-05:00"),
			("image", "broken", "2026-11-03T00:00:00-05:00"),
			("text", "before", "2026-11-04T00:00:00-05:00"),
		] {
			conn.execute(
				"INSERT INTO clipboard_history (content_type, content, copied_at, embedding) VALUES (?1, ?2, ?3, ?4)",
				params![kind, content, at, vector],
			)
			.unwrap();
		}
		path
	}

	#[test]
	fn imports_once_and_leaves_the_old_file_alone() {
		let dir = tempfile::tempdir().unwrap();
		let old = old_database(dir.path());
		let original = std::fs::read(&old).unwrap();
		let store = Store::open(&dir.path().join("history.db")).unwrap();

		assert_eq!(import(&store, &old).unwrap(), Some(4));
		let clips = store.recent(0, 10).unwrap();
		assert_eq!(clips.iter().map(|c| c.preview.as_str()).collect::<Vec<_>>(), ["before", "", "after"]);
		assert_eq!((clips[1].width, clips[1].height), (3, 2));
		assert!(store.next_unembedded().unwrap().is_some());

		assert_eq!(import(&store, &old).unwrap(), None);
		assert_eq!(std::fs::read(&old).unwrap(), original);
	}

	#[test]
	fn nothing_to_import() {
		let dir = tempfile::tempdir().unwrap();
		let store = Store::open(&dir.path().join("history.db")).unwrap();
		assert_eq!(import(&store, &dir.path().join("shadowpaste.db")).unwrap(), None);
	}

	#[test]
	fn a_failed_import_leaves_nothing_behind() {
		let dir = tempfile::tempdir().unwrap();
		let path = old_database(dir.path());
		Connection::open(&path)
			.unwrap()
			.execute("UPDATE clipboard_history SET copied_at = x'00ff' WHERE id = 5", [])
			.unwrap();
		let store = Store::open(&dir.path().join("history.db")).unwrap();
		assert!(import(&store, &path).is_err());
		assert_eq!(store.count().unwrap(), 0);
	}
}
