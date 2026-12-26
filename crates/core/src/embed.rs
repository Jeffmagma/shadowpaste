//! Turning clips and queries into vectors that can be compared by meaning.

use crate::download::{self, Remote};
use crate::model::Content;
use anyhow::{anyhow, ensure, Context};
use image::imageops::{self, FilterType};
use ort::environment::Environment;
use ort::memory::Allocator;
use ort::session::Session;
use ort::value::Tensor;
use std::path::{Path, PathBuf};
use tokenizers::{EncodeOptions, Override, Tokenizer, TruncationParams};

pub trait Embedder {
	/// loads whatever `content` needs. an error here means the models are unavailable, not that the clip is bad
	fn prepare(&mut self, content: Option<&Content>) -> anyhow::Result<()>;
	fn embed(&mut self, content: &Content) -> anyhow::Result<Vec<f32>>;
	/// the dot product with a clip's vector says how similar they are. unlike a clip's, it doesn't have to have length 1
	fn embed_query(&mut self, query: &str) -> anyhow::Result<Vec<f32>>;
	/// frees the memory used by the models, they are loaded again when needed
	fn unload(&mut self);
}

/// pinned, because vectors from different versions can't be compared
const SOURCE: &str =
	"https://huggingface.co/onnx-community/embeddinggemma-2-ONNX/resolve/daa72c51243991dfcaf9f9137d2c573d8f7790c0";
const TOKENIZER: Remote = Remote {
	name: "tokenizer.json",
	size: 32_170_510,
	sha256: "4d777ef5bdc1aa36227abdfb77c3e49e7b9c892d16e1b6bda41c393504828be4",
};
/// each model is a small graph, and a file with its weights that has to be next to it
const TEXT: [Remote; 2] = [
	Remote {
		name: "model_q4.onnx",
		size: 490_742,
		sha256: "f9eeba97acddf139b8ee2ddf04bc30dceafa88de93fadf74d7644e0d61a477a9",
	},
	Remote {
		name: "model_q4.onnx_data",
		size: 174_028_800,
		sha256: "c3975f2d1ab7a1878ae31a7d7a9b7804a827aff3800b60dfceafce21cac3df49",
	},
];
const VISION: [Remote; 2] = [
	Remote {
		name: "vision_encoder_q4.onnx",
		size: 159_400,
		sha256: "7ea284226d4938f0ad921ab091f1d80a9ca699aa802984ef5cd5eec4f4761d96",
	},
	Remote {
		name: "vision_encoder_q4.onnx_data",
		size: 108_957_696,
		sha256: "0a9d6c927334f152a33dd90874f65d6ea5228999abe6a450d3f7813677fa704c",
	},
];

/// the model could read 8192 tokens, but that takes far too long for a background task
const MAX_TOKENS: usize = 512;
/// more than enough to fill `MAX_TOKENS`, so huge clips aren't tokenized for nothing
const MAX_CHARS: usize = 8_000;
/// size of the vectors that the vision model hands to the text model
const FEATURES: usize = 512;

/// how much of the similarity to an empty search is taken away. `MIN_SIMILARITY` has to change with it
const BLANK_WEIGHT: f32 = 0.5;

// special tokens, see tokenizer.json
const START: i64 = 2;
const END: i64 = 1;
const IMAGE_START: i64 = 255_999;
const IMAGE: i64 = 258_880;
const IMAGE_END: i64 = 258_882;

/// EmbeddingGemma 2, with 4-bit weights. one model reads text and images, so their vectors can be compared
///
/// an image goes through the vision model first, which turns it into something the text model can read
pub struct Gemma {
	dir: PathBuf,
	/// there can only be one per process, so it stays when the models are unloaded
	runtime: Option<Environment>,
	text: Option<TextModel>,
	vision: Option<Session>,
}

struct TextModel {
	tokenizer: Tokenizer,
	session: Session,
	/// what an empty search looks like
	blank: Vec<f32>,
}

impl Gemma {
	pub fn new(models: &Path) -> Self {
		Self { dir: models.join("embeddinggemma-2"), runtime: None, text: None, vision: None }
	}

	fn load(&mut self, [graph, weights]: &[Remote; 2]) -> anyhow::Result<Session> {
		download::fetch(&self.dir, &format!("{SOURCE}/onnx"), weights)?;
		let graph = download::fetch(&self.dir, &format!("{SOURCE}/onnx"), graph)?;
		let runtime = match &self.runtime {
			Some(runtime) => runtime,
			None => self.runtime.insert(ort::init().build()?),
		};
		let mut builder = Session::builder(runtime)?.with_intra_threads(threads()).map_err(|e| anyhow!("{e}"))?;
		Ok(builder.commit_from_file(graph)?)
	}

	fn embed_image(&mut self, png: &[u8]) -> anyhow::Result<Vec<f32>> {
		let vision = self.vision.as_mut().context("image model is not loaded")?;
		let image = image::load_from_memory_with_format(png, image::ImageFormat::Png)?.into_rgb8();
		let patches = Patches::new(&image);
		let outputs = vision.run(ort::inputs![
			"pixel_values" => Tensor::from_array(([1, patches.count, PATCH_VALUES], patches.pixels))?,
			"pixel_position_ids" => Tensor::from_array(([1, patches.count, 2], patches.positions))?,
		])?;
		let (_, features) = outputs["image_features"].try_extract_tensor::<f32>()?;

		let mut tokens = vec![START, IMAGE_START];
		tokens.resize(tokens.len() + features.len() / FEATURES, IMAGE);
		tokens.extend([IMAGE_END, END]);
		let model = self.text.as_mut().context("text model is not loaded")?;
		model.run(tokens, Some(features.to_vec()))
	}
}

impl TextModel {
	fn embed_text(&mut self, text: &str) -> anyhow::Result<Vec<f32>> {
		let tokens = tokenize(&self.tokenizer, text)?;
		self.run(tokens, None)
	}

	fn embed_query(&mut self, query: &str) -> anyhow::Result<Vec<f32>> {
		self.embed_text(&format!("task: search result | query: {query}"))
	}

	fn run(&mut self, tokens: Vec<i64>, image: Option<Vec<f32>>) -> anyhow::Result<Vec<f32>> {
		let nothing = || Tensor::<f32>::new(&Allocator::default(), [0, FEATURES]);
		let image = match image {
			Some(features) => Tensor::from_array(([features.len() / FEATURES, FEATURES], features))?,
			None => nothing()?,
		};
		let count = tokens.len();
		let outputs = self.session.run(ort::inputs![
			"input_ids" => Tensor::from_array(([1, count], tokens))?,
			"attention_mask" => Tensor::from_array(([1, count], vec![1i64; count]))?,
			"image_features" => image,
			"video_features" => nothing()?,
			"audio_features" => nothing()?,
		])?;
		let (_, embedding) = outputs["sentence_embedding"].try_extract_tensor::<f32>()?;
		Ok(embedding.to_vec())
	}
}

fn tokenize(tokenizer: &Tokenizer, text: &str) -> anyhow::Result<Vec<i64>> {
	let mut truncation = TruncationParams::default();
	truncation.max_length = MAX_TOKENS;
	let mut options = EncodeOptions::default();
	options.truncation = Override::With(truncation);
	// a clip that contains "<|image|>" is about the token, there is no image
	options.encode_special_tokens = true;
	let encodings = tokenizer.encode(text, &options).wait().map_err(|e| anyhow!("could not tokenize: {e}"))?;
	let encoding = encodings.first().context("the tokenizer returned nothing")?;
	Ok(encoding.ids().iter().map(|id| i64::from(*id)).collect())
}

/// leave most of the processor to whatever the user is doing
fn threads() -> usize {
	std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, 4))
}

impl Embedder for Gemma {
	fn prepare(&mut self, content: Option<&Content>) -> anyhow::Result<()> {
		if self.text.is_none() {
			let tokenizer = download::fetch(&self.dir, SOURCE, &TOKENIZER)?;
			let tokenizer = tokenizers::from_file(tokenizer).map_err(|e| anyhow!("could not load the tokenizer: {e}"))?;
			let mut model = TextModel { tokenizer, session: self.load(&TEXT)?, blank: Vec::new() };
			model.blank = model.embed_query("")?;
			self.text = Some(model);
		}
		if matches!(content, Some(Content::Image(_))) && self.vision.is_none() {
			self.vision = Some(self.load(&VISION)?);
		}
		Ok(())
	}

	fn embed(&mut self, content: &Content) -> anyhow::Result<Vec<f32>> {
		match content {
			Content::Image(picture) => self.embed_image(&picture.png),
			_ => {
				let text: String = content.text().trim_start().chars().take(MAX_CHARS).collect();
				// blank text is a little similar to everything, so it would show up in every search
				ensure!(!text.is_empty(), "it is blank");
				let model = self.text.as_mut().context("text model is not loaded")?;
				model.embed_text(&format!("title: none | text: {text}"))
			}
		}
	}

	fn embed_query(&mut self, query: &str) -> anyhow::Result<Vec<f32>> {
		let model = self.text.as_mut().context("text model is not loaded")?;
		let embedding = model.embed_query(query)?;
		// clips that say little, like "ok", are close to every search, above all to short ones. they are just as close to
		// an empty search, so taking some of that away leaves what the clip has to do with this one
		Ok(embedding.iter().zip(&model.blank).map(|(query, blank)| query - BLANK_WEIGHT * blank).collect())
	}

	fn unload(&mut self) {
		self.text = None;
		self.vision = None;
	}
}

/// width and height of a patch in pixels
const PATCH: u32 = 16;
const PATCH_VALUES: usize = (PATCH * PATCH * 3) as usize;
/// the vision model merges blocks of 3x3 patches into one token
const TOKEN: u32 = PATCH * 3;
/// how many tokens an image may become: 70, 140, 280, 560 or 1120. 70 is about five times faster than the default of
/// 280, and found screenshots by their small text just as well
const IMAGE_TOKENS: u32 = 70;

/// an image, cut up the way the vision model wants it
struct Patches {
	count: usize,
	/// red, green and blue from 0 to 1, patch by patch
	pixels: Vec<f32>,
	/// column and row of each patch
	positions: Vec<i64>,
}

impl Patches {
	fn new(image: &image::RgbImage) -> Self {
		let (width, height) = fit(image.width(), image.height());
		let image = imageops::resize(image, width, height, FilterType::CatmullRom);
		let (columns, rows) = (width / PATCH, height / PATCH);
		let count = (columns * rows) as usize;
		let mut pixels = Vec::with_capacity(count * PATCH_VALUES);
		let mut positions = Vec::with_capacity(count * 2);
		for row in 0..rows {
			for column in 0..columns {
				positions.extend([i64::from(column), i64::from(row)]);
				for y in 0..PATCH {
					for x in 0..PATCH {
						let pixel = image.get_pixel(column * PATCH + x, row * PATCH + y);
						pixels.extend(pixel.0.map(|value| f32::from(value) / 255.0));
					}
				}
			}
		}
		Self { count, pixels, positions }
	}
}

/// the largest size with about the same shape that fits into `IMAGE_TOKENS`
fn fit(width: u32, height: u32) -> (u32, u32) {
	let (w, h) = (f64::from(width.max(1)), f64::from(height.max(1)));
	let tokens = |size: f64| size as u32;
	let scale = (f64::from(IMAGE_TOKENS) / (w * h)).sqrt();
	// very long images are one token wide
	let (columns, rows) = match (tokens(w * scale), tokens(h * scale)) {
		(0, _) => (1, tokens(h / w).min(IMAGE_TOKENS)),
		(_, 0) => (tokens(w / h).min(IMAGE_TOKENS), 1),
		size => size,
	};
	(columns * TOKEN, rows * TOKEN)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn images_fit_the_token_budget() {
		assert_eq!(fit(1920, 1080), (11 * 48, 6 * 48));
		assert_eq!(fit(1, 1), (8 * 48, 8 * 48));
		assert_eq!(fit(50_000, 10), (70 * 48, 48));
		assert_eq!(fit(10, 50_000), (48, 70 * 48));
		for (width, height) in [(100, 6999), (6999, 100), (100, 7001), (7001, 100), (3, 200), (1366, 768)] {
			let (w, h) = fit(width, height);
			assert!(w > 0 && h > 0 && w * h <= IMAGE_TOKENS * TOKEN * TOKEN, "{width}x{height} became {w}x{h}");
		}
	}

	#[test]
	fn patches_are_in_reading_order() {
		// left half red, right half blue
		let image = image::RgbImage::from_fn(384, 384, |x, _| image::Rgb(if x < 192 { [255, 0, 0] } else { [0, 0, 255] }));
		let patches = Patches::new(&image);
		assert_eq!(patches.count, 24 * 24);
		assert_eq!(patches.pixels.len(), patches.count * PATCH_VALUES);
		assert_eq!(patches.positions[..4], [0, 0, 1, 0]);
		assert_eq!(patches.positions[48..50], [0, 1]);
		assert_eq!(patches.pixels[..3], [1.0, 0.0, 0.0]);
		assert_eq!(patches.pixels[23 * PATCH_VALUES..][..3], [0.0, 0.0, 1.0]);
	}

	/// there is only one of these, because a process can only have one onnx runtime
	#[test]
	#[ignore = "downloads the models if they aren't there yet"]
	fn real_models_work() {
		use crate::model::{encode_png, Picture};
		let paths = crate::Paths::locate().unwrap();
		let mut gemma = Gemma::new(&paths.models());
		let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f32>();

		// the example from the model's page, with the scores it lists
		gemma.prepare(None).unwrap();
		let query = gemma.text.as_mut().unwrap().embed_query("Which planet is known as the Red Planet?").unwrap();
		for (text, expected) in [
			("Venus is often called Earth's twin because of its similar size and proximity.", 0.684),
			("Mars, known for its reddish appearance, is often referred to as the Red Planet.", 0.854),
		] {
			let score = dot(&query, &gemma.embed(&Content::Text(text.into())).unwrap());
			assert!((score - expected).abs() < 0.005, "{score} instead of {expected}");
		}

		let dir = tempfile::tempdir().unwrap();
		let store = crate::Store::open(&dir.path().join("history.db")).unwrap();
		let circle = image::RgbaImage::from_fn(300, 200, |x, y| {
			let inside = (x as i32 - 150).pow(2) + (y as i32 - 100).pow(2) < 70 * 70;
			image::Rgba(if inside { [220, 20, 20, 255] } else { [255, 255, 255, 255] })
		});
		let circle = Picture { png: encode_png(&circle).unwrap(), width: 300, height: 200 };
		let clips = [
			Content::Text("The mitochondria is the powerhouse of the cell".into()),
			Content::Text("a clip about the <|image|> token".into()), // must not be mistaken for an actual image
			Content::Text("long ".repeat(20_000)),
			Content::Files(vec!["C:\\Users\\me\\holiday photos.zip".into()]),
			Content::Image(circle),
			Content::Text("allowed".into()),
			Content::Text("last one".into()),
		];
		let ids: Vec<i64> = clips.iter().enumerate().map(|(i, clip)| store.add(clip, i as i64).unwrap()).collect();
		while let Some(next) = store.next_unembedded().unwrap() {
			gemma.prepare(Some(&next.content)).unwrap();
			store.set_embedding(next.id, &gemma.embed(&next.content).unwrap()).unwrap();
		}
		gemma.unload();
		gemma.prepare(None).unwrap();
		for (query, expected) in [("biology notes", ids[0]), ("a red dot", ids[4])] {
			let embedding = gemma.embed_query(query).unwrap();
			let hits = store.search(query, Some(&embedding), 10).unwrap();
			assert_eq!(hits.first().map(|hit| hit.clip.id), Some(expected), "{query}");
		}
		// "allowed" and "last one" would be here if the empty search didn't count
		let embedding = gemma.embed_query("guitar lesson").unwrap();
		assert!(store.search("guitar lesson", Some(&embedding), 10).unwrap().is_empty());
		assert!(gemma.embed(&Content::Text(" \r\n\t".into())).is_err());
	}
}
