//! The background threads: one listens to the clipboard, one saves clips, one computes embeddings.
//!
//! Clips are always saved first and embedded later, so nothing depends on the models being there.

use crate::clipboard::{self, Raw};
use crate::config::{Config, Paths};
use crate::embed::{Embedder, Gemma};
use crate::legacy;
use crate::model::Hit;
use crate::store::Store;
use anyhow::Context;
use clipboard_master::{CallbackResult, ClipboardHandler, Master};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
	HistoryChanged,
	Semantic(SemanticStatus),
	/// something the user should know about
	Problem(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum SemanticStatus {
	Off,
	/// loading, or downloading the first time
	Loading,
	Ready,
	Unavailable(String),
}

type Notify = Arc<dyn Fn(Event) + Send + Sync>;

pub struct Engine {
	pub store: Arc<Store>,
	embedder: Option<Sender<Job>>,
	paused: Arc<AtomicBool>,
}

impl Engine {
	pub fn start(paths: &Paths, config: &Config, notify: impl Fn(Event) + Send + Sync + 'static) -> anyhow::Result<Self> {
		let store = Arc::new(Store::open(&paths.database())?);
		let notify: Notify = Arc::new(notify);
		let paused = Arc::new(AtomicBool::new(false));

		let embedder = config.semantic_search.then(|| {
			let models = paths.models();
			start_embedder(store.clone(), notify.clone(), Timing::default(), move || Gemma::new(&models))
		});

		let (clips, incoming) = mpsc::channel();
		start_writer(store.clone(), notify.clone(), embedder.clone(), incoming, paths.legacy_database(), config.retention_days);
		start_listener(clips, paused.clone(), config.excluded_apps.clone(), notify);

		Ok(Self { store, embedder, paused })
	}

	/// while paused, nothing that is copied gets recorded
	pub fn set_paused(&self, paused: bool) {
		self.paused.store(paused, Ordering::Relaxed);
	}

	pub fn semantic_search_enabled(&self) -> bool {
		self.embedder.is_some()
	}

	/// get the models into memory before they're needed
	pub fn warm_up(&self) {
		if let Some(embedder) = &self.embedder {
			let _ = embedder.send(Job::Prepare);
		}
	}

	/// finds clips by their words, and by meaning if the models are available. can take a while
	pub fn search_with_meaning(&self, query: &str, limit: usize) -> anyhow::Result<Vec<Hit>> {
		let embedding = self.embedder.as_ref().and_then(|embedder| {
			let (reply, answer) = mpsc::channel();
			embedder.send(Job::Query(query.to_string(), reply)).ok()?;
			answer.recv().ok()
		});
		self.store.search(query, embedding.as_deref(), limit)
	}
}

pub fn now() -> i64 {
	chrono::Utc::now().timestamp_millis()
}

// listening

struct Listener {
	clips: Sender<Raw>,
	paused: Arc<AtomicBool>,
	excluded_apps: Vec<String>,
}

impl ClipboardHandler for Listener {
	fn on_clipboard_change(&mut self) -> CallbackResult {
		if self.paused.load(Ordering::Relaxed) {
			return CallbackResult::Next;
		}
		// some programs open the clipboard several times to write everything
		thread::sleep(Duration::from_millis(50));
		match clipboard::read(&self.excluded_apps) {
			Ok(Some(raw)) => {
				if self.clips.send(raw).is_err() {
					return CallbackResult::Stop;
				}
			}
			Ok(None) => {}
			Err(e) => tracing::warn!("missed a clip: {e:#}"),
		}
		CallbackResult::Next
	}

	fn on_clipboard_error(&mut self, error: io::Error) -> CallbackResult {
		tracing::warn!("clipboard listener: {error}");
		CallbackResult::Next
	}
}

fn start_listener(clips: Sender<Raw>, paused: Arc<AtomicBool>, excluded_apps: Vec<String>, notify: Notify) {
	thread::spawn(move || {
		let result = Master::new(Listener { clips, paused, excluded_apps }).and_then(|mut master| master.run());
		if let Err(e) = result {
			tracing::error!("clipboard listener stopped: {e}");
			notify(Event::Problem(format!("Clips are no longer being recorded: {e}")));
		}
	});
}

// saving

const HOUR: Duration = Duration::from_secs(60 * 60);

fn start_writer(
	store: Arc<Store>,
	notify: Notify,
	embedder: Option<Sender<Job>>,
	clips: Receiver<Raw>,
	legacy_database: PathBuf,
	retention_days: u32,
) {
	thread::spawn(move || {
		// anything copied during the import waits in the channel
		match legacy::import(&store, &legacy_database) {
			Ok(Some(count)) => {
				tracing::info!("imported {count} clips from the old version");
				notify(Event::HistoryChanged);
				wake(&embedder);
			}
			Ok(None) => {}
			Err(e) => {
				tracing::error!("import failed: {e:#}");
				notify(Event::Problem("Your old history could not be imported, see the log".into()));
			}
		}

		let mut last_cleanup: Option<Instant> = None;
		loop {
			if retention_days > 0 && last_cleanup.is_none_or(|at| at.elapsed() >= HOUR) {
				last_cleanup = Some(Instant::now());
				let cutoff = now() - i64::from(retention_days) * 24 * 60 * 60 * 1000;
				match store.delete_older_than(cutoff) {
					Ok(0) => {}
					Ok(count) => {
						tracing::info!("deleted {count} expired clips");
						notify(Event::HistoryChanged);
					}
					Err(e) => tracing::error!("could not delete expired clips: {e:#}"),
				}
			}
			match clips.recv_timeout(HOUR) {
				Ok(raw) => match raw.into_content().and_then(|content| store.add(&content, now())) {
					Ok(_) => {
						notify(Event::HistoryChanged);
						wake(&embedder);
					}
					Err(e) => {
						tracing::error!("could not save a clip: {e:#}");
						notify(Event::Problem("A clip could not be saved, see the log".into()));
					}
				},
				Err(RecvTimeoutError::Timeout) => {}
				Err(RecvTimeoutError::Disconnected) => return,
			}
		}
	});
}

// embedding

enum Job {
	/// there may be new clips to embed
	Wake,
	Prepare,
	Query(String, Sender<Vec<f32>>),
}

fn wake(embedder: &Option<Sender<Job>>) {
	if let Some(embedder) = embedder {
		let _ = embedder.send(Job::Wake);
	}
}

struct Timing {
	/// how long the models stay in memory without being used
	keep_loaded: Duration,
	/// how long to wait after the models failed to load
	retry: Duration,
}

impl Default for Timing {
	fn default() -> Self {
		Self { keep_loaded: Duration::from_secs(5 * 60), retry: Duration::from_secs(5 * 60) }
	}
}

struct Worker<E> {
	store: Arc<Store>,
	notify: Notify,
	timing: Timing,
	embedder: E,
	status: Option<SemanticStatus>,
	/// set after loading failed
	retry_at: Option<Instant>,
}

fn start_embedder<E: Embedder>(
	store: Arc<Store>,
	notify: Notify,
	timing: Timing,
	create: impl FnOnce() -> E + Send + 'static,
) -> Sender<Job> {
	let (jobs, queue) = mpsc::channel();
	thread::spawn(move || {
		Worker { store, notify, timing, embedder: create(), status: None, retry_at: None }.run(queue);
	});
	jobs
}

impl<E: Embedder> Worker<E> {
	fn run(mut self, queue: Receiver<Job>) {
		let mut loaded = true;
		loop {
			// searches go first, so a long backlog never makes them wait for more than one clip
			while let Ok(job) = queue.try_recv() {
				self.handle(job);
				loaded = true;
			}
			if self.embed_next() {
				loaded = true;
				continue;
			}
			let wait = match self.retry_at {
				Some(at) => at.saturating_duration_since(Instant::now()),
				None if loaded => self.timing.keep_loaded,
				None => HOUR,
			};
			match queue.recv_timeout(wait) {
				Ok(job) => {
					self.handle(job);
					loaded = true;
				}
				Err(RecvTimeoutError::Timeout) => {
					if self.retry_at.take().is_none() {
						self.embedder.unload();
						loaded = false;
					}
				}
				Err(RecvTimeoutError::Disconnected) => return,
			}
		}
	}

	fn handle(&mut self, job: Job) {
		match job {
			Job::Wake => {}
			Job::Prepare => {
				self.prepare(None);
			}
			// dropping `reply` tells the search to go on without us
			Job::Query(query, reply) => {
				if self.prepare(None) {
					match self.embedder.embed_query(&query) {
						Ok(embedding) => drop(reply.send(embedding)),
						Err(e) => tracing::error!("could not embed a search: {e:#}"),
					}
				}
			}
		}
	}

	/// embeds one clip. false if there is nothing to do, or no way to do it
	fn embed_next(&mut self) -> bool {
		if self.retry_at.is_some_and(|at| at > Instant::now()) {
			return false;
		}
		let next = match self.store.next_unembedded() {
			Ok(Some(next)) => next,
			Ok(None) => return false,
			Err(e) => {
				tracing::error!("could not read the embedding queue: {e:#}");
				return false;
			}
		};
		if !self.prepare(Some(&next.content)) {
			return false;
		}
		let saved = match self.embedder.embed(&next.content) {
			Ok(embedding) => self.store.set_embedding(next.id, &embedding),
			Err(e) => {
				tracing::warn!("clip {} can't be found by meaning: {e:#}", next.id);
				self.store.mark_embed_failed(next.id)
			}
		};
		if let Err(e) = &saved {
			tracing::error!("could not save an embedding: {e:#}");
		}
		saved.is_ok()
	}

	fn prepare(&mut self, content: Option<&crate::Content>) -> bool {
		if self.retry_at.is_some_and(|at| at > Instant::now()) {
			return false;
		}
		if self.status != Some(SemanticStatus::Ready) {
			self.set_status(SemanticStatus::Loading);
		}
		match self.embedder.prepare(content).context("could not load the models") {
			Ok(()) => {
				self.retry_at = None;
				self.set_status(SemanticStatus::Ready);
				true
			}
			Err(e) => {
				tracing::error!("{e:#}");
				self.retry_at = Some(Instant::now() + self.timing.retry);
				self.set_status(SemanticStatus::Unavailable(format!("{e:#}")));
				false
			}
		}
	}

	fn set_status(&mut self, status: SemanticStatus) {
		if self.status.as_ref() != Some(&status) {
			self.status = Some(status.clone());
			(self.notify)(Event::Semantic(status));
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::model::Content;
	use std::sync::Mutex;

	/// vectors point at (contains "cat", doesn't)
	struct Fake {
		online: Arc<AtomicBool>,
		log: Arc<Mutex<Vec<String>>>,
	}

	impl Embedder for Fake {
		fn prepare(&mut self, _: Option<&Content>) -> anyhow::Result<()> {
			anyhow::ensure!(self.online.load(Ordering::SeqCst), "offline");
			Ok(())
		}
		fn embed(&mut self, content: &Content) -> anyhow::Result<Vec<f32>> {
			let text = content.text();
			anyhow::ensure!(text != "bad", "bad clip");
			self.log.lock().unwrap().push(text.clone());
			Ok(if text.contains("cat") { vec![1.0, 0.0] } else { vec![0.0, 1.0] })
		}
		fn embed_query(&mut self, _: &str) -> anyhow::Result<Vec<f32>> {
			Ok(vec![1.0, 0.0])
		}
		fn unload(&mut self) {
			self.log.lock().unwrap().push("<unload>".into());
		}
	}

	struct Setup {
		_dir: tempfile::TempDir,
		engine: Engine,
		online: Arc<AtomicBool>,
		log: Arc<Mutex<Vec<String>>>,
		events: Receiver<Event>,
	}

	fn setup(online: bool, timing: Timing, clips: &[&str]) -> Setup {
		let dir = tempfile::tempdir().unwrap();
		let store = Arc::new(Store::open(&dir.path().join("history.db")).unwrap());
		for (i, clip) in clips.iter().enumerate() {
			store.add(&Content::Text(clip.to_string()), i as i64).unwrap();
		}
		let online = Arc::new(AtomicBool::new(online));
		let log = Arc::new(Mutex::new(Vec::new()));
		let (sender, events) = mpsc::channel();
		let sender = Mutex::new(sender);
		let fake = Fake { online: online.clone(), log: log.clone() };
		let notify: Notify = Arc::new(move |e| drop(sender.lock().unwrap().send(e)));
		let embedder = start_embedder(store.clone(), notify, timing, move || fake);
		let engine = Engine { store, embedder: Some(embedder), paused: Default::default() };
		Setup { _dir: dir, engine, online, log, events }
	}

	fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
		let start = Instant::now();
		while !done() {
			assert!(start.elapsed() < Duration::from_secs(5), "timed out waiting until {what}");
			thread::sleep(Duration::from_millis(5));
		}
	}

	#[test]
	fn clips_from_before_the_models_loaded_are_embedded_later() {
		let timing = Timing { retry: Duration::from_millis(30), ..Timing::default() };
		let s = setup(false, timing, &["a cat", "a dog"]);
		assert_eq!(s.events.recv().unwrap(), Event::Semantic(SemanticStatus::Loading));
		assert!(matches!(s.events.recv().unwrap(), Event::Semantic(SemanticStatus::Unavailable(_))));
		assert!(s.engine.store.next_unembedded().unwrap().is_some());

		s.online.store(true, Ordering::SeqCst);
		wait_until("everything is embedded", || s.engine.store.next_unembedded().unwrap().is_none());
		assert_eq!(*s.log.lock().unwrap(), ["a dog", "a cat"]);
	}

	#[test]
	fn word_search_works_without_models() {
		let s = setup(false, Timing::default(), &["a cat", "a dog"]);
		let hits = s.engine.search_with_meaning("dog", 10).unwrap();
		assert_eq!(hits.len(), 1);
		assert_eq!(hits[0].clip.preview, "a dog");
	}

	#[test]
	fn finds_by_meaning() {
		let s = setup(true, Timing::default(), &["a cat", "a dog"]);
		wait_until("everything is embedded", || s.engine.store.next_unembedded().unwrap().is_none());
		let hits = s.engine.search_with_meaning("kitten", 10).unwrap();
		assert_eq!(hits.iter().map(|h| (h.clip.preview.as_str(), h.by_meaning)).collect::<Vec<_>>(), [("a cat", true)]);
	}

	#[test]
	fn one_bad_clip_does_not_block_the_rest() {
		let s = setup(true, Timing::default(), &["fine", "bad"]);
		wait_until("the queue is empty", || s.engine.store.next_unembedded().unwrap().is_none());
		assert_eq!(*s.log.lock().unwrap(), ["fine"]);
	}

	#[test]
	fn models_are_unloaded_when_idle() {
		let timing = Timing { keep_loaded: Duration::from_millis(30), ..Timing::default() };
		let s = setup(true, timing, &["a"]);
		wait_until("the models are unloaded", || s.log.lock().unwrap().contains(&"<unload>".to_string()));
		s.engine.store.add(&Content::Text("b".into()), 9).unwrap();
		wake(&s.engine.embedder);
		wait_until("they are used again", || s.log.lock().unwrap().contains(&"b".to_string()));
	}
}
