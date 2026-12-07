//! //net: fetch the bytes behind a URL, resolve relative URLs.

use url::Url;

pub type Error = Box<dyn std::error::Error + Send + Sync>;

/// Fetch `url`: `http(s)://` over the network, `file://` or a bare path from disk.
pub fn fetch(url: &str) -> Result<Vec<u8>, Error> {
    let Ok(parsed) = Url::parse(url) else {
        return Ok(std::fs::read(url)?); // a bare path
    };
    match parsed.scheme() {
        "http" | "https" => Ok(ureq::get(url).call()?.into_body().read_to_vec()?),
        "file" => {
            let path = parsed.to_file_path().map_err(|()| "not a local file URL")?;
            Ok(std::fs::read(path)?)
        }
        scheme => Err(format!("unsupported URL scheme: {scheme}").into()),
    }
}

/// Resolve `href` against `base` (a URL or a bare path), as `<link href>` and `<a href>` need.
pub fn resolve(base: &str, href: &str) -> Option<String> {
    let base = match Url::parse(base) {
        Ok(url) => url,
        Err(_) => Url::from_file_path(std::path::absolute(base).ok()?).ok()?,
    };
    base.join(href).ok().map(String::from)
}

#[cfg(test)]
mod tests {
    use super::{fetch, resolve};

    const MANIFEST: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");

    #[test]
    fn fetches_paths_and_file_urls() {
        let by_path = fetch(MANIFEST).unwrap();
        assert!(String::from_utf8_lossy(&by_path).contains("name = \"net\""));
        assert_eq!(fetch(&format!("file://{MANIFEST}")).unwrap(), by_path);
        assert!(fetch("/no/such/file").is_err());
    }

    #[test]
    fn resolves_relative_urls() {
        assert_eq!(
            resolve("https://a.com/x/page.html", "../s.css").as_deref(),
            Some("https://a.com/s.css")
        );
        assert_eq!(
            resolve("/tmp/pages/p.html", "s.css").as_deref(),
            Some("file:///tmp/pages/s.css")
        );
        let resolved = resolve(MANIFEST, "src/lib.rs").unwrap();
        assert!(fetch(&resolved).is_ok());
    }
}
