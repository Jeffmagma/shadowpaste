//! Fetches model files the first time they're needed.

use anyhow::{ensure, Context};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

pub struct Remote {
	pub name: &'static str,
	pub size: u64,
	pub sha256: &'static str,
}

/// returns where the file is, downloading it from `base_url` if it isn't in `dir` yet
///
/// a download that was cut off continues where it stopped. files only get their real name once they are complete and
/// have the right checksum
pub fn fetch(dir: &Path, base_url: &str, file: &Remote) -> anyhow::Result<PathBuf> {
	let path = dir.join(file.name);
	if size(&path) == Some(file.size) {
		return Ok(path);
	}
	fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
	let partial = dir.join(format!("{}.part", file.name));
	download(&format!("{base_url}/{}", file.name), &partial, file.size)
		.with_context(|| format!("could not download {}", file.name))?;

	let mut hasher = Sha256::new();
	io::copy(&mut File::open(&partial)?, &mut HashWriter(&mut hasher))?;
	let actual: String = hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
	if actual != file.sha256 {
		fs::remove_file(&partial)?;
		anyhow::bail!("{} was damaged while downloading", file.name);
	}
	fs::rename(&partial, &path)?;
	Ok(path)
}

fn size(path: &Path) -> Option<u64> {
	fs::metadata(path).ok().map(|m| m.len())
}

fn download(url: &str, partial: &Path, expected: u64) -> anyhow::Result<()> {
	let have = size(partial).filter(|have| *have <= expected).unwrap_or(0);
	if have == expected {
		return Ok(());
	}
	tracing::info!("downloading {url}");
	let tls = TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build();
	let agent = ureq::Agent::config_builder()
		.tls_config(tls)
		.timeout_connect(Some(Duration::from_secs(30)))
		.timeout_recv_response(Some(Duration::from_secs(60)))
		// a stalled download must not block the thread forever. a slow one continues with the next attempt
		.timeout_recv_body(Some(Duration::from_secs(10 * 60)))
		.build()
		.new_agent();
	let mut request = agent.get(url);
	if have > 0 {
		request = request.header("Range", format!("bytes={have}-"));
	}
	let response = request.call()?;
	let resumed = response.status() == 206;
	let mut out = OpenOptions::new().create(true).write(true).append(resumed).truncate(!resumed).open(partial)?;
	io::copy(&mut response.into_body().into_reader(), &mut out)?;
	let received = out.metadata()?.len();
	ensure!(received == expected, "got {received} of {expected} bytes");
	Ok(())
}

struct HashWriter<'a>(&'a mut Sha256);

impl io::Write for HashWriter<'_> {
	fn write(&mut self, data: &[u8]) -> io::Result<usize> {
		self.0.update(data);
		Ok(data.len())
	}
	fn flush(&mut self) -> io::Result<()> {
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::io::{BufRead, BufReader, Write};
	use std::net::TcpListener;
	use std::sync::mpsc;

	const HELLO: Remote = Remote {
		name: "hello.txt",
		size: 11,
		sha256: "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9",
	};

	/// answers requests with these bodies, one connection each, and reports the Range headers
	fn server(replies: Vec<&'static str>) -> (String, mpsc::Receiver<Option<String>>) {
		let listener = TcpListener::bind("127.0.0.1:0").unwrap();
		let url = format!("http://{}", listener.local_addr().unwrap());
		let (sender, ranges) = mpsc::channel();
		std::thread::spawn(move || {
			for reply in replies {
				let (mut stream, _) = listener.accept().unwrap();
				let lines = BufReader::new(stream.try_clone().unwrap()).lines().map(Result::unwrap);
				let headers: Vec<String> = lines.take_while(|l| !l.is_empty()).map(|l| l.to_lowercase()).collect();
				let range = headers.iter().find_map(|l| l.strip_prefix("range: ").map(String::from));
				let status = if range.is_some() { "206 Partial Content" } else { "200 OK" };
				let length = reply.len();
				write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{reply}").unwrap();
				sender.send(range).unwrap();
			}
		});
		(url, ranges)
	}

	#[test]
	fn downloads_once() {
		let dir = tempfile::tempdir().unwrap();
		let (url, ranges) = server(vec!["hello world"]);
		let models = dir.path().join("new folder");
		let path = fetch(&models, &url, &HELLO).unwrap();
		assert_eq!(fs::read_to_string(&path).unwrap(), "hello world");
		assert_eq!(ranges.recv().unwrap(), None);
		// the server is gone now, so this only works without asking it again
		assert_eq!(fetch(&models, &url, &HELLO).unwrap(), path);
		assert_eq!(fs::read_dir(&models).unwrap().count(), 1);
	}

	#[test]
	fn continues_where_it_stopped() {
		let dir = tempfile::tempdir().unwrap();
		let (url, ranges) = server(vec!["hello", " world"]);
		assert!(fetch(dir.path(), &url, &HELLO).is_err());
		assert!(!dir.path().join("hello.txt").exists());
		let path = fetch(dir.path(), &url, &HELLO).unwrap();
		assert_eq!(fs::read_to_string(path).unwrap(), "hello world");
		assert_eq!(ranges.iter().collect::<Vec<_>>(), [None, Some("bytes=5-".to_string())]);
	}

	#[test]
	fn damaged_files_are_thrown_away() {
		let dir = tempfile::tempdir().unwrap();
		let (url, _ranges) = server(vec!["jello world", "hello world"]);
		let error = fetch(dir.path(), &url, &HELLO).unwrap_err();
		assert!(error.to_string().contains("damaged"), "{error}");
		assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
		assert!(fetch(dir.path(), &url, &HELLO).is_ok());
	}
}
