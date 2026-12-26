//! The clip history, in SQLite.

use crate::model::{self, ClipSummary, Content, Hit, Kind, Picture, Pixels};
use crate::text;
use anyhow::{bail, Context};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Row, TransactionBehavior};
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

const PREVIEW_CHARS: usize = 600;
const SUMMARY: &str = "id, kind, substr(text, 1, 600), copied_at, width, height";

/// each entry upgrades the schema by one version, tracked in `PRAGMA user_version`
const MIGRATIONS: &[&str] = &["
	CREATE TABLE clips (
		id           INTEGER PRIMARY KEY AUTOINCREMENT,
		kind         INTEGER NOT NULL,
		copied_at    INTEGER NOT NULL,
		width        INTEGER NOT NULL DEFAULT 0,
		height       INTEGER NOT NULL DEFAULT 0,
		hash         BLOB    NOT NULL UNIQUE,
		embed_failed INTEGER NOT NULL DEFAULT 0,
		text         TEXT    NOT NULL,
		embedding    BLOB,
		thumb        BLOB,
		image        BLOB
	);
	CREATE INDEX clips_recent ON clips (copied_at DESC, id DESC);
	CREATE INDEX clips_unembedded ON clips (copied_at DESC) WHERE embedding IS NULL AND embed_failed = 0;

	CREATE VIRTUAL TABLE clips_fts USING fts5 (text, content = 'clips', content_rowid = 'id', tokenize = 'trigram');
	INSERT INTO clips_fts (clips_fts, rank) VALUES ('secure-delete', 1);
	CREATE TRIGGER clips_inserted AFTER INSERT ON clips BEGIN
		INSERT INTO clips_fts (rowid, text) VALUES (new.id, new.text);
	END;
	CREATE TRIGGER clips_deleted AFTER DELETE ON clips BEGIN
		INSERT INTO clips_fts (clips_fts, rowid, text) VALUES ('delete', old.id, old.text);
	END;

	CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
", "
	-- the model changed from nomic-embed v1.5 to EmbeddingGemma 2, whose vectors mean something else
	UPDATE clips SET embedding = NULL, embed_failed = 0;
"];

/// a clip that still needs an embedding
pub struct Unembedded {
	pub id: i64,
	pub content: Content,
}

pub struct Store {
	conn: Mutex<Connection>,
}

impl Store {
	pub fn open(path: &Path) -> anyhow::Result<Self> {
		let mut conn = Connection::open(path).with_context(|| format!("could not open {}", path.display()))?;
		conn.busy_timeout(std::time::Duration::from_secs(5))?;
		conn.pragma_update(None, "journal_mode", "WAL")?;
		// overwrite deleted clips instead of leaving them readable in the file
		conn.pragma_update(None, "secure_delete", "ON")?;
		migrate(&mut conn)?;
		Ok(Self { conn: Mutex::new(conn) })
	}

	fn conn(&self) -> MutexGuard<'_, Connection> {
		// transactions roll back when a panic unwinds, so the connection is still fine to use
		self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
	}

	/// saves a clip. copying something that is already in the history moves it to the top
	pub fn add(&self, content: &Content, copied_at: i64) -> anyhow::Result<i64> {
		// thumbnails are slow, so make them before taking the lock
		let thumb = thumb_for(content)?;
		insert(&self.conn(), content, thumb.as_deref(), copied_at)
	}

	pub fn delete(&self, id: i64) -> anyhow::Result<()> {
		let conn = self.conn();
		conn.execute("DELETE FROM clips WHERE id = ?1", [id])?;
		wipe_log(&conn)
	}

	/// deletes everything last copied before `cutoff`, returns how many clips that were
	pub fn delete_older_than(&self, cutoff: i64) -> anyhow::Result<usize> {
		let conn = self.conn();
		let deleted = conn.execute("DELETE FROM clips WHERE copied_at < ?1", [cutoff])?;
		if deleted > 0 {
			wipe_log(&conn)?;
		}
		Ok(deleted)
	}

	pub fn count(&self) -> anyhow::Result<usize> {
		Ok(self.conn().query_row("SELECT count(*) FROM clips", [], |r| r.get::<_, i64>(0))? as usize)
	}

	/// newest first
	pub fn recent(&self, offset: usize, limit: usize) -> anyhow::Result<Vec<ClipSummary>> {
		let conn = self.conn();
		let mut statement = conn
			.prepare_cached(&format!("SELECT {SUMMARY} FROM clips ORDER BY copied_at DESC, id DESC LIMIT ?1 OFFSET ?2"))?;
		let rows = statement.query_map(params![limit as i64, offset as i64], summary)?;
		Ok(rows.collect::<Result<_, _>>()?)
	}

	pub fn content(&self, id: i64) -> anyhow::Result<Option<Content>> {
		let conn = self.conn();
		let mut statement = conn.prepare_cached("SELECT kind, text, image, width, height FROM clips WHERE id = ?1")?;
		Ok(statement.query_row([id], |r| read_content(r, 0)).optional()?)
	}

	pub fn thumbnail(&self, id: i64) -> anyhow::Result<Option<Pixels>> {
		let png: Option<Vec<u8>> =
			self.conn().query_row("SELECT thumb FROM clips WHERE id = ?1", [id], |r| r.get(0)).optional()?.flatten();
		png.map(|png| model::decode_pixels(&png)).transpose()
	}

	/// clips containing every word of the query, newest first
	pub fn search_words(&self, query: &str, limit: usize) -> anyhow::Result<Vec<ClipSummary>> {
		let terms = text::terms(query);
		let Some(first) = terms.first() else { return Ok(Vec::new()) };

		// the index only knows sequences of three characters, shorter words need a scan
		let (long, short): (Vec<_>, Vec<_>) = terms.iter().partition(|t| t.chars().count() >= 3);
		let mut values: Vec<String> = vec![first.clone()];
		let mut conditions = Vec::new();
		if !long.is_empty() {
			values.push(long.iter().map(|t| format!("\"{}\"", t.replace('"', "\"\""))).collect::<Vec<_>>().join(" AND "));
			conditions.push(format!("id IN (SELECT rowid FROM clips_fts WHERE clips_fts MATCH ?{})", values.len()));
		}
		for term in short {
			let escaped = term.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
			values.push(format!("%{escaped}%"));
			conditions.push(format!("text LIKE ?{} ESCAPE '\\'", values.len()));
		}

		// start the preview a little before the match, so it's visible even in long clips
		let sql = format!(
			"SELECT id, kind,
				CASE WHEN at > 200 THEN '…' || substr(text, at - 60, {PREVIEW_CHARS}) ELSE substr(text, 1, {PREVIEW_CHARS}) END,
				copied_at, width, height
			FROM (SELECT *, instr(lower(text), lower(?1)) AS at FROM clips WHERE {})
			ORDER BY copied_at DESC, id DESC LIMIT {limit}",
			conditions.join(" AND ")
		);
		let conn = self.conn();
		let mut statement = conn.prepare_cached(&sql)?;
		let rows = statement.query_map(params_from_iter(values), summary)?;
		Ok(rows.collect::<Result<_, _>>()?)
	}

	/// ids of the clips closest in meaning to the query, best first
	fn search_meaning(&self, query: &[f32], limit: usize) -> anyhow::Result<Vec<i64>> {
		let conn = self.conn();
		let mut statement = conn.prepare_cached("SELECT id, embedding FROM clips WHERE embedding IS NOT NULL")?;
		let mut rows = statement.query([])?;
		let mut scores: Vec<(f32, i64)> = Vec::new();
		while let Some(row) = rows.next()? {
			let score = dot(query, row.get_ref(1)?.as_blob()?);
			if score >= MIN_SIMILARITY {
				scores.push((score, row.get(0)?));
			}
		}
		scores.sort_by(|a, b| b.0.total_cmp(&a.0));
		scores.truncate(limit);
		Ok(scores.into_iter().map(|(_, id)| id).collect())
	}

	/// clips containing the words first, then clips that are only similar in meaning
	pub fn search(&self, query: &str, embedding: Option<&[f32]>, limit: usize) -> anyhow::Result<Vec<Hit>> {
		let mut hits: Vec<Hit> =
			self.search_words(query, limit)?.into_iter().map(|clip| Hit { clip, by_meaning: false }).collect();
		if let Some(embedding) = embedding {
			let seen: HashSet<i64> = hits.iter().map(|h| h.clip.id).collect();
			let similar = self.search_meaning(embedding, 50)?;
			let conn = self.conn();
			let mut statement = conn.prepare_cached(&format!("SELECT {SUMMARY} FROM clips WHERE id = ?1"))?;
			for id in similar.into_iter().filter(|id| !seen.contains(id)) {
				// it may have been deleted since it was ranked
				if let Some(clip) = statement.query_row([id], summary).optional()? {
					hits.push(Hit { clip, by_meaning: true });
				}
			}
		}
		Ok(hits)
	}

	/// the newest clip without an embedding
	pub fn next_unembedded(&self) -> anyhow::Result<Option<Unembedded>> {
		let conn = self.conn();
		let mut statement = conn.prepare_cached(
			"SELECT id, kind, text, image, width, height FROM clips
			WHERE embedding IS NULL AND embed_failed = 0 ORDER BY copied_at DESC LIMIT 1",
		)?;
		Ok(statement.query_row([], |r| Ok(Unembedded { id: r.get(0)?, content: read_content(r, 1)? })).optional()?)
	}

	pub fn set_embedding(&self, id: i64, embedding: &[f32]) -> anyhow::Result<()> {
		self.conn().execute("UPDATE clips SET embedding = ?2 WHERE id = ?1", params![id, to_bytes(embedding)])?;
		Ok(())
	}

	/// so a clip the models can't handle isn't retried forever
	pub fn mark_embed_failed(&self, id: i64) -> anyhow::Result<()> {
		self.conn().execute("UPDATE clips SET embed_failed = 1 WHERE id = ?1", [id])?;
		Ok(())
	}

	pub(crate) fn meta(&self, key: &str) -> anyhow::Result<Option<String>> {
		Ok(self.conn().query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0)).optional()?)
	}

	/// runs `work` in one transaction: either all of it is saved, or none of it
	pub(crate) fn transaction<T>(&self, work: impl FnOnce(&Connection) -> anyhow::Result<T>) -> anyhow::Result<T> {
		let mut conn = self.conn();
		let transaction = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
		let result = work(&transaction)?;
		transaction.commit()?;
		Ok(result)
	}
}

/// below this, "similar" results are mostly noise. measured with `Gemma` on 230 clips and 200 searches: it kept 175 of the
/// 176 clips that should be found. raising it to 0.34 halves the noise, but loses five more
const MIN_SIMILARITY: f32 = 0.33;

fn migrate(conn: &mut Connection) -> anyhow::Result<()> {
	let version: usize = conn.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? as usize;
	if version > MIGRATIONS.len() {
		bail!("this history was made by a newer version of shadowpaste");
	}
	for (i, sql) in MIGRATIONS.iter().enumerate().skip(version) {
		let transaction = conn.transaction()?;
		transaction.execute_batch(sql)?;
		transaction.pragma_update(None, "user_version", i as i64 + 1)?;
		transaction.commit()?;
	}
	Ok(())
}

pub(crate) fn thumb_for(content: &Content) -> anyhow::Result<Option<Vec<u8>>> {
	match content {
		Content::Image(picture) => Ok(Some(model::thumbnail(&picture.png)?)),
		_ => Ok(None),
	}
}

pub(crate) fn insert(
	conn: &Connection,
	content: &Content,
	thumb: Option<&[u8]>,
	copied_at: i64,
) -> anyhow::Result<i64> {
	let (image, width, height) = match content {
		Content::Image(p) => (Some(&p.png), p.width, p.height),
		_ => (None, 0, 0),
	};
	let mut statement = conn.prepare_cached(
		"INSERT INTO clips (kind, copied_at, width, height, hash, text, thumb, image)
		VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
		ON CONFLICT (hash) DO UPDATE SET copied_at = max(copied_at, excluded.copied_at)
		RETURNING id",
	)?;
	let id = statement.query_row(
		params![
			content.kind().to_db(),
			copied_at,
			width,
			height,
			content.hash(),
			content.text(),
			thumb,
			image,
		],
		|r| r.get(0),
	)?;
	Ok(id)
}

/// deleted clips also live on in the write-ahead log until it's emptied
fn wipe_log(conn: &Connection) -> anyhow::Result<()> {
	conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
	Ok(())
}

fn summary(row: &Row) -> rusqlite::Result<ClipSummary> {
	Ok(ClipSummary {
		id: row.get(0)?,
		kind: Kind::from_db(row.get(1)?),
		preview: row.get(2)?,
		copied_at: row.get(3)?,
		width: row.get(4)?,
		height: row.get(5)?,
	})
}

/// expects kind, text, image, width, height starting at column `at`
fn read_content(row: &Row, at: usize) -> rusqlite::Result<Content> {
	Ok(match Kind::from_db(row.get(at)?) {
		Kind::Text => Content::Text(row.get(at + 1)?),
		Kind::Files => Content::Files(row.get::<_, String>(at + 1)?.lines().map(String::from).collect()),
		Kind::Image => {
			Content::Image(Picture { png: row.get(at + 2)?, width: row.get(at + 3)?, height: row.get(at + 4)? })
		}
	})
}

/// stored vectors always have length 1, so comparing them is just a dot product
fn to_bytes(embedding: &[f32]) -> Vec<u8> {
	let length = embedding.iter().map(|x| x * x).sum::<f32>().sqrt();
	let scale = if length > 0.0 { 1.0 / length } else { 0.0 };
	embedding.iter().flat_map(|x| (x * scale).to_le_bytes()).collect()
}

fn dot(query: &[f32], stored: &[u8]) -> f32 {
	if stored.len() != query.len() * 4 {
		return 0.0;
	}
	query.iter().zip(stored.as_chunks().0).map(|(q, b)| q * f32::from_le_bytes(*b)).sum()
}

#[cfg(test)]
mod tests {
	use super::*;

	fn store() -> (tempfile::TempDir, Store) {
		let dir = tempfile::tempdir().unwrap();
		let store = Store::open(&dir.path().join("history.db")).unwrap();
		(dir, store)
	}

	fn text(s: &str) -> Content {
		Content::Text(s.into())
	}

	fn picture(shade: u8, width: u32, height: u32) -> Content {
		let image = image::RgbaImage::from_pixel(width, height, image::Rgba([shade, 0, 0, 255]));
		Content::Image(Picture { png: model::encode_png(&image).unwrap(), width, height })
	}

	fn previews(clips: &[ClipSummary]) -> Vec<&str> {
		clips.iter().map(|c| c.preview.as_str()).collect()
	}

	#[test]
	fn clips_are_saved_without_an_embedding() {
		let (dir, store) = store();
		let content = text("copied before the models loaded");
		let id = store.add(&content, 1).unwrap();
		assert!(id > 0);
		drop(store);
		// and are still there after a restart
		let store = Store::open(&dir.path().join("history.db")).unwrap();
		assert_eq!(store.content(id).unwrap(), Some(content));
	}

	#[test]
	fn every_kind_survives_a_round_trip() {
		let (_dir, store) = store();
		for content in [text("héllo\r\nwörld"), Content::Files(vec!["C:\\a b.txt".into(), "D:\\c".into()]), picture(9, 4, 3)] {
			let id = store.add(&content, 1).unwrap();
			assert_eq!(store.content(id).unwrap(), Some(content));
		}
	}

	#[test]
	fn copying_again_moves_to_the_top() {
		let (_dir, store) = store();
		let first = store.add(&text("a"), 1).unwrap();
		store.add(&text("b"), 2).unwrap();
		assert_eq!(store.add(&text("a"), 3).unwrap(), first);
		assert_eq!(previews(&store.recent(0, 10).unwrap()), ["a", "b"]);
		assert_eq!(store.count().unwrap(), 2);
	}

	#[test]
	fn pages_do_not_overlap() {
		let (_dir, store) = store();
		for i in 0..10 {
			store.add(&text(&i.to_string()), i).unwrap();
		}
		assert_eq!(previews(&store.recent(0, 4).unwrap()), ["9", "8", "7", "6"]);
		assert_eq!(previews(&store.recent(8, 4).unwrap()), ["1", "0"]);
	}

	#[test]
	fn word_search() {
		let (_dir, store) = store();
		for (i, s) in ["Hello World", "goodbye world", "100% of a_b", "say \"quoted\" AND more", "ÜBER cool"].iter().enumerate() {
			store.add(&text(s), i as i64).unwrap();
		}
		let find = |q: &str| store.search_words(q, 10).unwrap().iter().map(|c| c.preview.clone()).collect::<Vec<_>>();
		assert_eq!(find("world"), ["goodbye world", "Hello World"]);
		assert_eq!(find("  WORLD  hel "), ["Hello World"]);
		assert_eq!(find("orl"), ["goodbye world", "Hello World"]);
		assert_eq!(find("0%"), ["100% of a_b"]);
		assert_eq!(find("a_"), ["100% of a_b"]);
		assert_eq!(find("\"quoted\""), ["say \"quoted\" AND more"]);
		assert_eq!(find("über"), ["ÜBER cool"]);
		assert!(find("nothing").is_empty());
		assert!(find("   ").is_empty());
	}

	#[test]
	fn preview_shows_matches_deep_in_long_clips() {
		let (_dir, store) = store();
		store.add(&text(&format!("{}needle{}", "x ".repeat(5000), " y".repeat(5000))), 1).unwrap();
		let found = store.search_words("needle", 10).unwrap();
		assert!(found[0].preview.contains("needle"));
		assert!(found[0].preview.chars().count() <= PREVIEW_CHARS + 1);
	}

	#[test]
	fn meaning_comes_after_words_and_images_rank_with_texts() {
		let (_dir, store) = store();
		let word = store.add(&text("cat"), 1).unwrap();
		let near = store.add(&text("kitten"), 2).unwrap();
		let nearer = store.add(&text("feline"), 3).unwrap();
		let far = store.add(&text("invoice"), 4).unwrap();
		let image = store.add(&picture(1, 2, 2), 5).unwrap();
		store.set_embedding(near, &[0.8, 0.6]).unwrap();
		store.set_embedding(nearer, &[9.0, 1.0]).unwrap(); // normalized when stored
		store.set_embedding(far, &[0.0, 1.0]).unwrap();
		store.set_embedding(image, &[0.9, 0.3]).unwrap();
		let hits = store.search("cat", Some(&[1.0, 0.0]), 10).unwrap();
		assert_eq!(hits.iter().map(|h| h.clip.id).collect::<Vec<_>>(), [word, nearer, image, near]);
		assert_eq!(hits.iter().map(|h| h.by_meaning).collect::<Vec<_>>(), [false, true, true, true]);
	}

	#[test]
	fn deleted_text_is_gone_from_disk() {
		let (dir, store) = store();
		let secret = "SENTINEL_hunter2_SENTINEL";
		// enough neighbours that the index has more than one row to rewrite
		for i in 0..200 {
			store.add(&text(&format!("other clip {i}")), i).unwrap();
		}
		let id = store.add(&text(secret), 500).unwrap();
		store.delete(id).unwrap();
		let expired = store.add(&text(&format!("{secret}_2")), -5).unwrap();
		assert_eq!(store.delete_older_than(0).unwrap(), 1);
		assert_eq!(store.content(expired).unwrap(), None);

		for file in std::fs::read_dir(dir.path()).unwrap() {
			let path = file.unwrap().path();
			let bytes = std::fs::read(&path).unwrap();
			assert!(!bytes.windows(8).any(|w| w == b"hunter2_"), "still in {}", path.display());
		}
		assert!(store.search_words(secret, 10).unwrap().is_empty());
		assert_eq!(store.count().unwrap(), 200);
	}

	#[test]
	fn embedding_queue_is_newest_first_and_skips_failures() {
		let (_dir, store) = store();
		let old = store.add(&text("old"), 1).unwrap();
		let new = store.add(&text("new"), 2).unwrap();
		assert_eq!(store.next_unembedded().unwrap().unwrap().id, new);
		store.mark_embed_failed(new).unwrap();
		assert_eq!(store.next_unembedded().unwrap().unwrap().id, old);
		store.set_embedding(old, &[1.0]).unwrap();
		assert!(store.next_unembedded().unwrap().is_none());
	}

	#[test]
	fn vectors_of_the_old_model_are_computed_again() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("history.db");
		let mut conn = Connection::open(&path).unwrap();
		conn.execute_batch(MIGRATIONS[0]).unwrap();
		conn.pragma_update(None, "user_version", 1).unwrap();
		insert(&conn, &text("done"), None, 1).unwrap();
		insert(&conn, &text("failed"), None, 2).unwrap();
		conn.execute("UPDATE clips SET embedding = x'0000803f' WHERE text = 'done'", []).unwrap();
		conn.execute("UPDATE clips SET embed_failed = 1 WHERE text = 'failed'", []).unwrap();
		migrate(&mut conn).unwrap();
		drop(conn);

		let store = Store::open(&path).unwrap();
		for expected in ["failed", "done"] {
			let next = store.next_unembedded().unwrap().unwrap();
			assert_eq!(next.content, text(expected));
			store.set_embedding(next.id, &[1.0]).unwrap();
		}
		// only once
		drop(store);
		assert!(Store::open(&path).unwrap().next_unembedded().unwrap().is_none());
	}

	#[test]
	fn thumbnails_are_small() {
		let (_dir, store) = store();
		let id = store.add(&picture(3, 2000, 1000), 1).unwrap();
		let thumb = store.thumbnail(id).unwrap().unwrap();
		assert_eq!((thumb.width, thumb.height), (640, 320));
		let clip = &store.recent(0, 1).unwrap()[0];
		assert_eq!((clip.width, clip.height), (2000, 1000));
	}
}
