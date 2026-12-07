//! `--dump-net`: each step of loading a URL with its timing and result, a small version of
//! Chrome's `chrome://net-internals`. It explains *why* a page failed: which step, and for
//! TLS what the certificate actually says.

use std::fmt::Write as _;
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme};
use url::Url;
use x509_parser::extensions::GeneralName;

use crate::Fetcher;
use crate::error::{Code, Error, io_error, tls_code};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// A report on loading `url`, one step per line. Never fails: failures are in the report.
pub fn diagnose(fetcher: &Fetcher, url: &str) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "url    {url}");
    if let Ok(parsed) = Url::parse(url)
        && matches!(parsed.scheme(), "http" | "https")
    {
        connect(fetcher, &parsed, &mut out);
    }

    let start = Instant::now();
    match fetcher.fetch(url) {
        Ok(response) => {
            for (status, from) in &response.redirects {
                let _ = writeln!(out, "http   {status} redirect from {from}");
            }
            let _ = writeln!(
                out,
                "http   {} {} bytes from {} in {}",
                response.status,
                response.body.len(),
                response.url,
                ms(start)
            );
        }
        Err(e) => {
            let _ = writeln!(out, "http   failed in {}: {e}", ms(start));
            // The failure was on a redirect hop: show that hop's connection too.
            // Compare parsed URLs: `https://a` and `https://a/` are the same request.
            if let Some(hop) = e.url.as_deref()
                && let Ok(parsed) = Url::parse(hop)
                && Url::parse(url).ok() != Some(parsed.clone())
            {
                let _ = writeln!(out, "hop    {hop}");
                connect(fetcher, &parsed, &mut out);
            }
        }
    }
    out
}

/// DNS, TCP and (for https) TLS, reported step by step up to the first failure.
fn connect(fetcher: &Fetcher, url: &Url, out: &mut String) {
    let start = Instant::now();
    let addrs = match url.socket_addrs(|| None) {
        Ok(addrs) => addrs,
        Err(e) => {
            let _ = writeln!(out, "dns    {}  {}", ms(start), io_error(&e));
            return;
        }
    };
    let ips: Vec<String> = addrs.iter().map(|a| a.ip().to_string()).collect();
    let _ = writeln!(out, "dns    {}  {}", ms(start), ips.join(" "));

    let start = Instant::now();
    let tcp = match tcp_connect(&addrs) {
        Ok((tcp, addr)) => {
            let _ = writeln!(out, "tcp    {}  {addr}", ms(start));
            tcp
        }
        Err(e) => {
            let _ = writeln!(out, "tcp    {}  {e}", ms(start));
            return;
        }
    };
    if url.scheme() == "https"
        && let Err(e) = tls(fetcher, url, tcp, out)
    {
        let _ = writeln!(out, "tls    {e}");
    }
}

fn tcp_connect(addrs: &[SocketAddr]) -> Result<(TcpStream, SocketAddr), Error> {
    let mut last = Error::new(Code::NameNotResolved, "no addresses");
    for &addr in addrs {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(stream) => return Ok((stream, addr)),
            Err(e) => last = io_error(&e),
        }
    }
    Err(last)
}

fn tls(fetcher: &Fetcher, url: &Url, mut tcp: TcpStream, out: &mut String) -> Result<(), Error> {
    let tls_error = |e: rustls::Error| Error::new(tls_code(&e), e.to_string());
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let inner = WebPkiServerVerifier::builder_with_provider(
        Arc::new(fetcher.root_store()),
        provider.clone(),
    )
    .build()
    .map_err(|e| Error::new(Code::Failed, e.to_string()))?;
    let recorder = Arc::new(Recorder {
        inner,
        chain: Mutex::new(Vec::new()),
    });
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(tls_error)?
        .dangerous()
        .with_custom_certificate_verifier(recorder.clone())
        .with_no_client_auth();
    let host = url.host_str().unwrap_or_default().trim_matches(['[', ']']);
    let name = ServerName::try_from(host.to_string())
        .map_err(|e| Error::new(Code::InvalidUrl, e.to_string()))?;
    let mut conn = ClientConnection::new(Arc::new(config), name).map_err(tls_error)?;

    let start = Instant::now();
    let mut result = Ok(());
    while conn.is_handshaking() {
        if let Err(e) = conn.complete_io(&mut tcp) {
            result = Err(io_error(&e));
            break;
        }
    }
    let elapsed = ms(start);
    match (conn.protocol_version(), conn.negotiated_cipher_suite()) {
        (Some(version), Some(suite)) => {
            let _ = writeln!(out, "tls    {elapsed}  {version:?} {:?}", suite.suite());
        }
        _ => {
            let _ = writeln!(out, "tls    {elapsed}  handshake not finished");
        }
    }
    let chain = recorder.chain.lock().map(|c| c.clone()).unwrap_or_default();
    certificate(&chain, out);
    let verdict = match &result {
        Ok(()) => "ok: trusted, valid now, and issued for this name".to_string(),
        Err(e) => e.to_string(),
    };
    let _ = writeln!(out, "check  {verdict}");
    Ok(())
}

/// The server's certificate, as the user would want to see it.
fn certificate(chain: &[CertificateDer<'static>], out: &mut String) {
    let Some(leaf) = chain.first() else {
        let _ = writeln!(out, "cert   none received");
        return;
    };
    let Ok((_, cert)) = x509_parser::parse_x509_certificate(leaf) else {
        let _ = writeln!(out, "cert   unreadable");
        return;
    };
    let names: Vec<String> = cert
        .subject_alternative_name()
        .ok()
        .flatten()
        .map(|san| {
            san.value
                .general_names
                .iter()
                .filter_map(|name| match name {
                    GeneralName::DNSName(dns) => Some(dns.to_string()),
                    GeneralName::IPAddress(ip) => ip_string(ip),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    let validity = cert.validity();
    let _ = writeln!(out, "cert   subject {}", cert.subject());
    let _ = writeln!(out, "       names   {}", names.join(", "));
    let _ = writeln!(out, "       issuer  {}", cert.issuer());
    let _ = writeln!(
        out,
        "       valid   {} to {}",
        validity.not_before, validity.not_after
    );
    let _ = writeln!(out, "       chain   {} certificate(s)", chain.len());
}

fn ip_string(bytes: &[u8]) -> Option<String> {
    let ip = match *bytes {
        [a, b, c, d] => std::net::IpAddr::from([a, b, c, d]),
        _ => std::net::IpAddr::from(<[u8; 16]>::try_from(bytes).ok()?),
    };
    Some(ip.to_string())
}

fn ms(start: Instant) -> String {
    format!("{:>4} ms", start.elapsed().as_millis())
}

/// Checks certificates like the browser does, but keeps a copy of what the server sent,
/// so the report can show a certificate even when it is rejected.
#[derive(Debug)]
struct Recorder {
    inner: Arc<WebPkiServerVerifier>,
    chain: Mutex<Vec<CertificateDer<'static>>>,
}

impl ServerCertVerifier for Recorder {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if let Ok(mut chain) = self.chain.lock() {
            *chain = std::iter::once(end_entity)
                .chain(intermediates)
                .map(|c| c.clone().into_owned())
                .collect();
        }
        self.inner
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}
