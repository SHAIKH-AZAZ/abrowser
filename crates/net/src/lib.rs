//! //net: fetch the bytes behind a URL.

pub type Error = Box<dyn std::error::Error + Send + Sync>;

/// Fetch `url`: `http(s)://` over the network, `file://` or a bare path from disk.
pub fn fetch(url: &str) -> Result<Vec<u8>, Error> {
    if url.starts_with("http://") || url.starts_with("https://") {
        return Ok(ureq::get(url).call()?.into_body().read_to_vec()?);
    }
    let path = url.strip_prefix("file://").unwrap_or(url);
    Ok(std::fs::read(path)?)
}

#[cfg(test)]
mod tests {
    use super::fetch;

    const MANIFEST: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");

    #[test]
    fn fetches_paths_and_file_urls() {
        let by_path = fetch(MANIFEST).unwrap();
        assert!(String::from_utf8_lossy(&by_path).contains("name = \"net\""));
        assert_eq!(fetch(&format!("file://{MANIFEST}")).unwrap(), by_path);
        assert!(fetch("/no/such/file").is_err());
    }
}
