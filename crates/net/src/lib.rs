//! //net: fetch the bytes behind a URL, resolve relative URLs, and classify failures.

mod diagnose;
mod error;

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ureq::tls::{Certificate, RootCerts, TlsConfig};
use url::Url;

pub use diagnose::diagnose;
pub use error::{Code, Error};

/// Chrome's limit (`net/url_request/redirect_util.h`).
const MAX_REDIRECTS: usize = 20;
const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Response {
    /// The URL the body came from, after redirects.
    pub url: String,
    pub status: u16,
    pub body: Vec<u8>,
    /// Each redirect followed: its status and the URL that sent it.
    pub redirects: Vec<(u16, String)>,
}

/// Fetches URLs, remembering which hosts the user let past a certificate error.
#[derive(Clone)]
pub struct Fetcher {
    verified: ureq::Agent,
    unverified: ureq::Agent,
    /// Trusted roots (DER), or `None` for Mozilla's set.
    roots: Option<Arc<Vec<Vec<u8>>>>,
    /// Hosts whose certificates are not checked: the user chose "Proceed".
    allowed: HashSet<String>,
    local: Option<Arc<LocalOrigin>>,
    /// Another process does the fetching: a renderer asks the browser, which owns the
    /// network and its certificate policy (Chromium's network service).
    remote: Option<Remote>,
}

/// Fetches for a [`Fetcher::remote`]: the URL, and whether it is the page itself.
pub type Remote = Arc<dyn Fn(&str, bool) -> Result<Response, Error> + Send + Sync>;

struct LocalOrigin {
    origin: url::Origin,
    root: std::path::PathBuf,
    base: Url,
    overrides: HashMap<&'static str, String>,
}

impl Default for Fetcher {
    fn default() -> Self {
        Fetcher::build(None)
    }
}

impl Fetcher {
    /// Serve one HTTP origin from disk, with no network or file URL fallback.
    pub fn local_origin(
        origin: &str,
        root: &Path,
        overrides: HashMap<&'static str, String>,
    ) -> Result<Self, Error> {
        let origin = Url::parse(origin).map_err(|e| Error::new(Code::InvalidUrl, e.to_string()))?;
        let root = root.canonicalize().map_err(|e| error::io_error(&e))?;
        let base = Url::from_directory_path(&root)
            .map_err(|()| Error::new(Code::InvalidUrl, "invalid local origin directory"))?;
        Ok(Self {
            local: Some(Arc::new(LocalOrigin {
                origin: origin.origin(),
                root,
                base,
                overrides,
            })),
            ..Self::default()
        })
    }

    /// Send every fetch to `remote` instead of the network.
    pub fn remote(remote: Remote) -> Self {
        Self {
            remote: Some(remote),
            ..Self::default()
        }
    }

    /// Trust only `roots` (DER certificates) instead of Mozilla's set: for tests.
    pub fn with_roots(roots: Vec<Vec<u8>>) -> Self {
        Fetcher::build(Some(Arc::new(roots)))
    }

    fn build(roots: Option<Arc<Vec<Vec<u8>>>>) -> Self {
        let root_certs = match &roots {
            Some(ders) => RootCerts::Specific(Arc::new(
                ders.iter()
                    .map(|der| Certificate::from_der(der).to_owned())
                    .collect(),
            )),
            None => RootCerts::WebPki,
        };
        let agent = |verify: bool| {
            let tls = TlsConfig::builder()
                .root_certs(root_certs.clone())
                .disable_verification(!verify)
                .build();
            ureq::Agent::config_builder()
                .tls_config(tls)
                // Redirects are followed here, so each hop's host is checked on its own.
                .max_redirects(0)
                // A 404 page is still a page.
                .http_status_as_error(false)
                .timeout_global(Some(TIMEOUT))
                .build()
                .new_agent()
        };
        Fetcher {
            verified: agent(true),
            unverified: agent(false),
            roots,
            allowed: HashSet::new(),
            local: None,
            remote: None,
        }
    }

    /// The user chose to proceed past a certificate error on `url`: stop checking
    /// certificates for its host, for this fetcher's lifetime (Chrome: until restart).
    pub fn allow_invalid_certificate(&mut self, url: &str) {
        if let Some(host) = host(url) {
            self.allowed.insert(host);
        }
    }

    /// Fetch `url`: `http(s)://` over the network, `file://` or a bare path from disk.
    pub fn fetch(&self, url: &str) -> Result<Response, Error> {
        match &self.remote {
            Some(remote) => remote(url, false),
            None => self.fetch_inner(url).map_err(|e| e.at(url)),
        }
    }

    /// Fetch the document of a navigation: as [`Fetcher::fetch`], but a remote fetcher
    /// tells the browser, which decides whether its certificate error may be bypassed.
    pub fn fetch_document(&self, url: &str) -> Result<Response, Error> {
        match &self.remote {
            Some(remote) => remote(url, true),
            None => self.fetch(url),
        }
    }

    fn fetch_inner(&self, url: &str) -> Result<Response, Error> {
        if let Some(local) = &self.local {
            return local.fetch(url);
        }
        let Ok(parsed) = Url::parse(url) else {
            return read_file(url, url); // a bare path
        };
        match parsed.scheme() {
            "http" | "https" => self.http(parsed),
            "file" => {
                let path = parsed
                    .to_file_path()
                    .map_err(|()| Error::new(Code::InvalidUrl, "not a local file URL"))?;
                read_file(url, path)
            }
            scheme => Err(Error::new(
                Code::UnknownUrlScheme,
                format!("unsupported URL scheme: {scheme}"),
            )),
        }
    }

    fn http(&self, mut url: Url) -> Result<Response, Error> {
        let mut redirects = Vec::new();
        loop {
            let allowed = url.host_str().is_some_and(|h| self.allowed.contains(h));
            let agent = if allowed {
                &self.unverified
            } else {
                &self.verified
            };
            let at = |e: ureq::Error| Error::from(e).at(url.as_str());
            let mut response = agent.get(url.as_str()).call().map_err(at)?;
            let status = response.status().as_u16();
            let location = response
                .headers()
                .get("location")
                .and_then(|l| l.to_str().ok())
                .and_then(|l| url.join(l).ok());
            if let (300..=399, Some(next)) = (status, location) {
                if redirects.len() == MAX_REDIRECTS {
                    let detail = format!("more than {MAX_REDIRECTS} redirects");
                    return Err(Error::new(Code::TooManyRedirects, detail).at(url.as_str()));
                }
                redirects.push((status, url.to_string()));
                url = next;
                continue;
            }
            let body = response.body_mut().read_to_vec().map_err(at)?;
            return Ok(Response {
                url: url.into(),
                status,
                body,
                redirects,
            });
        }
    }

    pub(crate) fn root_store(&self) -> rustls::RootCertStore {
        match &self.roots {
            None => rustls::RootCertStore {
                roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
            },
            Some(ders) => {
                let mut store = rustls::RootCertStore::empty();
                for der in ders.iter() {
                    let _ = store.add(der.clone().into());
                }
                store
            }
        }
    }
}

impl LocalOrigin {
    fn fetch(&self, url: &str) -> Result<Response, Error> {
        let parsed = Url::parse(url).map_err(|e| Error::new(Code::InvalidUrl, e.to_string()))?;
        if parsed.origin() != self.origin || parsed.scheme() != "http" {
            return Err(Error::new(
                Code::InvalidUrl,
                "outside the local HTTP origin",
            ));
        }
        if let Some(body) = self.overrides.get(parsed.path()) {
            return Ok(Response {
                url: url.to_owned(),
                status: 200,
                body: body.as_bytes().to_vec(),
                redirects: Vec::new(),
            });
        }
        let mut file = self.base.clone();
        file.set_path(&format!(
            "{}{}",
            self.base.path(),
            parsed.path().trim_start_matches('/')
        ));
        let path = file
            .to_file_path()
            .map_err(|()| Error::new(Code::InvalidUrl, "invalid local resource path"))?
            .canonicalize()
            .map_err(|e| error::io_error(&e))?;
        if !path.starts_with(&self.root) || !path.is_file() {
            return Err(Error::new(
                Code::FileNotFound,
                "outside the local resource files",
            ));
        }
        read_file(url, path)
    }
}

fn read_file(url: &str, path: impl AsRef<std::path::Path>) -> Result<Response, Error> {
    Ok(Response {
        url: url.to_string(),
        status: 200,
        body: std::fs::read(path).map_err(|e| error::io_error(&e))?,
        redirects: Vec::new(),
    })
}

/// Fetch `url` with a fresh [`Fetcher`] and return its body.
pub fn fetch(url: &str) -> Result<Vec<u8>, Error> {
    Fetcher::default().fetch(url).map(|r| r.body)
}

/// The host of `url`, if it has one.
pub fn host(url: &str) -> Option<String> {
    Url::parse(url).ok()?.host_str().map(str::to_string)
}

/// Does fetching `url` read the local disk? `file:` URLs, in any spelling the URL parser
/// accepts, and anything that isn't a URL, which [`Fetcher::fetch`] reads as a path.
pub fn is_file(url: &str) -> bool {
    Url::parse(url).map_or(true, |url| url.scheme() == "file")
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
    use super::{Code, fetch, resolve};

    const MANIFEST: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");

    #[test]
    fn file_urls_in_every_spelling_are_files() {
        use super::is_file;
        for url in [
            "file:///etc/passwd",
            "FILE:///etc/passwd",
            " file:///x",
            "/etc/passwd",
            "x",
        ] {
            assert!(is_file(url), "{url}");
        }
        for url in [
            "https://example.test/",
            "about:start",
            "about:proceed",
            "data:,x",
        ] {
            assert!(!is_file(url), "{url}");
        }
    }

    #[test]
    fn fetches_paths_and_file_urls() {
        let by_path = fetch(MANIFEST).unwrap();
        assert!(String::from_utf8_lossy(&by_path).contains("name = \"net\""));
        assert_eq!(fetch(&format!("file://{MANIFEST}")).unwrap(), by_path);
        assert_eq!(fetch("/no/such/file").unwrap_err().code, Code::FileNotFound);
        assert_eq!(
            fetch("gopher://x/").unwrap_err().code,
            Code::UnknownUrlScheme
        );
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
