use anyhow::Context;
use serde::Deserialize;
use std::path::{Path, PathBuf};

/// where shadowpaste keeps its files, `%LOCALAPPDATA%\shadowpaste` unless SHADOWPASTE_DATA_DIR is set
#[derive(Debug, Clone)]
pub struct Paths {
	pub dir: PathBuf,
}

impl Paths {
	pub fn new(dir: impl Into<PathBuf>) -> Self {
		Self { dir: dir.into() }
	}

	pub fn locate() -> anyhow::Result<Self> {
		if let Some(dir) = std::env::var_os("SHADOWPASTE_DATA_DIR") {
			return Ok(Self::new(dir));
		}
		let base = dirs::data_local_dir().context("could not find %LOCALAPPDATA%")?;
		Ok(Self::new(base.join("shadowpaste")))
	}

	pub fn database(&self) -> PathBuf {
		self.dir.join("history.db")
	}

	/// written by the dioxus version (0.1)
	pub fn legacy_database(&self) -> PathBuf {
		self.dir.join("shadowpaste.db")
	}

	pub fn config(&self) -> PathBuf {
		self.dir.join("config.toml")
	}

	pub fn log(&self) -> PathBuf {
		self.dir.join("shadowpaste.log")
	}

	pub fn models(&self) -> PathBuf {
		match std::env::var_os("SHADOWPASTE_MODELS_DIR") {
			Some(dir) => dir.into(),
			None => self.dir.join("models"),
		}
	}
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
	pub hotkey: String,
	pub retention_days: u32,
	pub semantic_search: bool,
	pub excluded_apps: Vec<String>,
}

impl Default for Config {
	fn default() -> Self {
		Self {
			hotkey: "Ctrl+Alt+V".into(),
			retention_days: 0,
			semantic_search: true,
			excluded_apps: ["KeePass.exe", "KeePassXC.exe", "1Password.exe", "Bitwarden.exe"].map(String::from).to_vec(),
		}
	}
}

const TEMPLATE: &str = r#"# shadowpaste settings. restart shadowpaste after changing them

# opens the quick paste popup from any app
hotkey = "Ctrl+Alt+V"

# delete clips that were last copied more than this many days ago. 0 keeps everything
retention_days = 0

# find clips by meaning as well as by the words in them.
# downloads about 315 MB of models the first time, everything runs on this computer
semantic_search = true

# never record what these apps copy. apps that mark their clipboard data as private are always skipped
excluded_apps = ["KeePass.exe", "KeePassXC.exe", "1Password.exe", "Bitwarden.exe"]
"#;

impl Config {
	/// reads the config, writing a commented default one if there is none
	pub fn load(path: &Path) -> anyhow::Result<Self> {
		match std::fs::read_to_string(path) {
			Ok(text) => toml::from_str(&text).with_context(|| format!("invalid settings in {}", path.display())),
			Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
				std::fs::write(path, TEMPLATE)?;
				Ok(Self::default())
			}
			Err(e) => Err(e).with_context(|| format!("could not read {}", path.display())),
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn template_matches_defaults() {
		assert_eq!(toml::from_str::<Config>(TEMPLATE).unwrap(), Config::default());
	}

	#[test]
	fn missing_settings_use_defaults() {
		let config: Config = toml::from_str("retention_days = 30").unwrap();
		assert_eq!(config.retention_days, 30);
		assert_eq!(config.hotkey, Config::default().hotkey);
	}
}
