use sha2::{Digest, Sha256};
use std::io::Cursor;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
	Text,
	Files,
	Image,
}

impl Kind {
	pub(crate) fn to_db(self) -> i64 {
		match self {
			Kind::Text => 0,
			Kind::Files => 1,
			Kind::Image => 2,
		}
	}

	pub(crate) fn from_db(value: i64) -> Self {
		match value {
			1 => Kind::Files,
			2 => Kind::Image,
			_ => Kind::Text,
		}
	}
}

/// a png, plus the size so nobody has to decode it to lay it out
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
	pub png: Vec<u8>,
	pub width: u32,
	pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
	Text(String),
	/// absolute paths copied from Explorer
	Files(Vec<String>),
	Image(Picture),
}

impl Content {
	pub fn kind(&self) -> Kind {
		match self {
			Content::Text(_) => Kind::Text,
			Content::Files(_) => Kind::Files,
			Content::Image(_) => Kind::Image,
		}
	}

	/// searchable text, empty for images
	pub(crate) fn text(&self) -> String {
		match self {
			Content::Text(text) => text.clone(),
			Content::Files(paths) => paths.join("\n"),
			Content::Image(_) => String::new(),
		}
	}

	/// identifies equal content, so re-copying something moves it to the top instead of duplicating it
	pub(crate) fn hash(&self) -> Vec<u8> {
		let mut hasher = Sha256::new();
		hasher.update([self.kind().to_db() as u8]);
		match self {
			Content::Image(picture) => hasher.update(&picture.png),
			_ => hasher.update(self.text().as_bytes()),
		}
		hasher.finalize().to_vec()
	}
}

/// what a list row needs. never holds full images or full text
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipSummary {
	pub id: i64,
	pub kind: Kind,
	/// the start of the text, or the part around the first search match
	pub preview: String,
	/// unix milliseconds
	pub copied_at: i64,
	pub width: u32,
	pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
	pub clip: ClipSummary,
	/// found through its meaning, rather than containing the searched words
	pub by_meaning: bool,
}

/// raw pixels, ready to be handed to a renderer
#[derive(Debug, Clone)]
pub struct Pixels {
	pub width: u32,
	pub height: u32,
	pub rgba: Vec<u8>,
}

pub(crate) const THUMB_WIDTH: u32 = 640;
pub(crate) const THUMB_HEIGHT: u32 = 320;

pub(crate) fn encode_png(image: &image::RgbaImage) -> anyhow::Result<Vec<u8>> {
	let mut out = Cursor::new(Vec::new());
	image.write_to(&mut out, image::ImageFormat::Png)?;
	Ok(out.into_inner())
}

pub(crate) fn thumbnail(png: &[u8]) -> anyhow::Result<Vec<u8>> {
	let full = image::load_from_memory_with_format(png, image::ImageFormat::Png)?;
	if full.width() <= THUMB_WIDTH && full.height() <= THUMB_HEIGHT {
		return Ok(png.to_vec());
	}
	encode_png(&full.thumbnail(THUMB_WIDTH, THUMB_HEIGHT).into_rgba8())
}

pub(crate) fn decode_pixels(png: &[u8]) -> anyhow::Result<Pixels> {
	let image = image::load_from_memory_with_format(png, image::ImageFormat::Png)?.into_rgba8();
	Ok(Pixels { width: image.width(), height: image.height(), rgba: image.into_raw() })
}
