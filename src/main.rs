#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod list;
mod platform;
mod theme;
mod tray;
mod view;

use app::{App, Message};
use iced::futures::channel::mpsc;
use shadowpaste_core::{Config, Engine, Paths};
use std::fs::File;
use std::path::Path;
use std::sync::{Arc, Mutex};

fn main() -> anyhow::Result<()> {
	let paths = Paths::locate()?;
	std::fs::create_dir_all(&paths.dir)?;

	let (events, receiver) = mpsc::unbounded();
	let sender = events.clone();
	if !platform::claim_instance(&paths.dir, move || drop(sender.unbounded_send(Message::ShowMain))) {
		return Ok(()); // the other one is showing itself now
	}
	start_logging(&paths.log())?;
	let result = run(paths, events, receiver);
	if let Err(e) = &result {
		tracing::error!("{e:#}");
	}
	result
}

fn run(paths: Paths, events: mpsc::UnboundedSender<Message>, receiver: mpsc::UnboundedReceiver<Message>) -> anyhow::Result<()> {
	let mut problems = Vec::new();
	let config = Config::load(&paths.config()).unwrap_or_else(|e| {
		tracing::error!("{e:#}");
		problems.push(format!("Using default settings: {e:#}"));
		Config::default()
	});

	let sender = events.clone();
	let engine = Engine::start(&paths, &config, move |event| drop(sender.unbounded_send(Message::Engine(event))))?;

	// these stop working when they're dropped
	let _tray = tray::create(&events)?;
	let hotkey = tray::register_hotkey(&config.hotkey, &events)
		.inspect_err(|e| {
			tracing::error!("{e:#}");
			problems.push(format!("The quick paste hotkey is off: {e:#}. You can change it in {}", paths.config().display()));
		})
		.ok();

	let shown_hotkey = if hotkey.is_some() { config.hotkey } else { String::new() };

	app::connect(receiver);
	let engine = Arc::new(engine);
	iced::daemon(move || App::new(engine.clone(), shown_hotkey.clone(), problems.clone()), App::update, App::view)
		.title(|_: &App, _| "shadowpaste".to_string())
		.theme(|_: &App, _| theme::theme())
		.subscription(App::subscription)
		.default_font(theme::UI)
		.run()?;
	Ok(())
}

/// there is no console in release builds, so everything goes to a file. clips are never logged
fn start_logging(path: &Path) -> anyhow::Result<()> {
	use tracing_subscriber::{fmt, prelude::*, EnvFilter};
	let file = Mutex::new(File::create(path)?);
	let filter = EnvFilter::try_from_env("SHADOWPASTE_LOG")
		.unwrap_or_else(|_| EnvFilter::new("warn,shadowpaste=info,shadowpaste_core=info"));
	tracing_subscriber::registry()
		.with(filter)
		.with(fmt::layer().with_ansi(false).with_writer(file))
		.with(cfg!(debug_assertions).then(fmt::layer))
		.init();
	let default = std::panic::take_hook();
	std::panic::set_hook(Box::new(move |info| {
		// only where it happened: the message could contain a piece of a clip
		tracing::error!("panic at {}", info.location().map(ToString::to_string).unwrap_or_default());
		default(info);
	}));
	Ok(())
}
