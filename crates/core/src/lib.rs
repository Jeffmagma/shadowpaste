//! Everything shadowpaste does that isn't drawing windows.

pub mod clipboard;
pub mod config;
mod download;
pub mod embed;
pub mod engine;
pub mod legacy;
pub mod model;
pub mod store;
pub mod text;

pub use config::{Config, Paths};
pub use engine::{Engine, Event, SemanticStatus};
pub use model::{ClipSummary, Content, Hit, Kind, Picture};
pub use store::Store;
