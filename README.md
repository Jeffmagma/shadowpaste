# shadowpaste 🌑

**shadowpaste** is a clipboard manager for Windows, written in Rust with [iced](https://iced.rs). It sits in the tray, remembers what you copy, and finds it again by word or by meaning, using AI models that run on your own computer.

## ✨ Features

*   **⚡ Quick paste:** press `Ctrl+Alt+V` in any app, type to filter, pick with the arrow keys, and `Enter` pastes into the app you came from.
*   **🧠 Search by meaning:** "biology notes" finds a sentence about mitochondria, "red circle" finds a picture of one, and screenshots can be found by the text in them. It understands over 100 languages. Word matches always come first.
*   **📋 Text, images and files:** copying something again moves it to the top instead of duplicating it.
*   **🔒 Private:** everything stays in `%LOCALAPPDATA%\shadowpaste`.
    *   Clips that password managers mark as private are never recorded, and you can exclude apps or pause recording.
    *   Deleted clips are overwritten on disk, and old ones can expire automatically.
    *   The history is **not encrypted**: other programs running as you can read it.

## 🚀 Getting started

You need [Rust](https://rustup.rs/) 1.100 or newer.

```bash
git clone https://github.com/jeffmagma/shadowpaste.git
cd shadowpaste
cargo run --release
```

The first run downloads about 315 MB of models ([EmbeddingGemma 2](https://huggingface.co/google/embeddinggemma-2), from Hugging Face) in the background. Clips are recorded and searchable by word in the meantime, and get indexed once the models are ready.

Closing the window keeps shadowpaste running. Use the tray icon to reopen it, pause recording, or quit.

### Settings

`%LOCALAPPDATA%\shadowpaste\config.toml` is created on the first run. Restart shadowpaste after changing it.

| Setting | Default | |
|---|---|---|
| `hotkey` | `"Ctrl+Alt+V"` | opens quick paste |
| `retention_days` | `0` | delete clips not copied for this many days, `0` keeps everything |
| `semantic_search` | `true` | `false` never downloads or loads the models |
| `excluded_apps` | some password managers | apps whose clips are never recorded, like `"KeePass.exe"` |

### Upgrading from 0.1

The old history (`shadowpaste.db`) is copied into the new one (`history.db`) on the first run. The old file isn't changed or deleted, and still contains everything it did before. Delete it once you're happy with the new version.

## 🛠️ Architecture

`crates/core` does everything except drawing windows, and knows nothing about iced. The app in `src` is a thin layer on top.

```mermaid
graph LR
	Win[Windows clipboard] --> Listener
	subgraph core [crates/core]
		Listener[Listener thread] --> Writer[Writer thread]
		Writer --> DB[(SQLite + full text index)]
		DB <--> Embedder[Embedding thread: EmbeddingGemma 2]
	end
	subgraph app [src]
		UI[iced: history window and popup]
		Tray[Tray icon and hotkey] --> UI
	end
	DB <--> UI
	UI -- search --> Embedder
```

Clips are saved first and embedded later. A clip without an embedding is simply still in the queue, so nothing is lost if the models are slow, missing or broken. They are unloaded after five minutes without use.

To change the model, edit `embed.rs`, add a migration to `store.rs` that clears the embeddings, and measure `MIN_SIMILARITY` again. Vectors from different models can't be compared.

## 🧪 Development

```bash
cargo test --workspace
cargo test --release -p shadowpaste-core real_models -- --ignored # needs the models
```

| Variable | |
|---|---|
| `SHADOWPASTE_DATA_DIR` | use another data folder, so you can test without touching your own history |
| `SHADOWPASTE_MODELS_DIR` | use another folder for the models, `models` in the data folder by default |
| `SHADOWPASTE_LOG` | log filter, like `debug`. The log is `shadowpaste.log` in the data folder, and never contains clips |

## 🗺️ Roadmap
- [x] Sensitive data/password handling
- [x] Global hotkey to open the app
- [ ] History pinning/favoriting
- [ ] Encrypted history
