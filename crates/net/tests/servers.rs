//! Network errors against local servers: certificates are generated per test, so nothing
//! touches the internet. Servers bind 127.0.0.1 and URLs use the IP, so `localhost`
//! resolving to `::1` first can't make tests flaky.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;

use net::{Code, Fetcher};
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair, SanType};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

const LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

struct Ca {
    issuer: Issuer<'static, KeyPair>,
    der: Vec<u8>,
}

fn ca() -> Ca {
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "rustBrowser test CA");
    let key = KeyPair::generate().unwrap();
    let der = params.self_signed(&key).unwrap().der().to_vec();
    Ca {
        issuer: Issuer::new(params, key),
        der,
    }
}

/// A server certificate for `name` (signed by `ca`, or self-signed): (cert, key) as DER.
fn leaf(ca: Option<&Ca>, name: SanType, expired: bool) -> (Vec<u8>, Vec<u8>) {
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.subject_alt_names = vec![name];
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "test server");
    if expired {
        params.not_before = rcgen::date_time_ymd(2000, 1, 1);
        params.not_after = rcgen::date_time_ymd(2001, 1, 1);
    }
    let key = KeyPair::generate().unwrap();
    let cert = match ca {
        Some(ca) => params.signed_by(&key, &ca.issuer).unwrap(),
        None => params.self_signed(&key).unwrap(),
    };
    (cert.der().to_vec(), key.serialize_der())
}

/// Serve every request with `respond(path)` on a fresh port, over TLS if given a cert.
fn serve(
    tls: Option<(Vec<u8>, Vec<u8>)>,
    respond: impl Fn(&str) -> String + Send + 'static,
) -> u16 {
    let config = tls.map(|(cert, key)| {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key));
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![CertificateDer::from(cert)], key)
            .unwrap();
        Arc::new(config)
    });
    let listener = TcpListener::bind((LOCAL, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            match &config {
                Some(config) => {
                    let conn = rustls::ServerConnection::new(config.clone()).unwrap();
                    handle(rustls::StreamOwned::new(conn, stream), &respond);
                }
                None => handle(stream, &respond),
            }
        }
    });
    port
}

/// Read one request and answer it. Errors (a client rejecting our certificate) end it.
fn handle(mut stream: impl Read + Write, respond: &impl Fn(&str) -> String) {
    let mut request = Vec::new();
    let mut buf = [0; 1024];
    while !request.ends_with(b"\r\n\r\n") {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => request.extend_from_slice(&buf[..n]),
        }
    }
    let request = String::from_utf8_lossy(&request);
    let path = request.split(' ').nth(1).unwrap_or("/");
    let _ = stream.write_all(respond(path).as_bytes());
    let _ = stream.flush();
}

fn ok(_: &str) -> String {
    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".into()
}

fn https(port: u16) -> String {
    format!("https://127.0.0.1:{port}/")
}

#[test]
fn certificate_errors_are_classified() {
    let ca = ca();
    let trusting = Fetcher::with_roots(vec![ca.der.clone()]);
    let code = |fetcher: &Fetcher, port| fetcher.fetch(&https(port)).err().map(|e| e.code);

    let self_signed = serve(Some(leaf(None, SanType::IpAddress(LOCAL), false)), ok);
    assert_eq!(
        code(&trusting, self_signed),
        Some(Code::CertAuthorityInvalid)
    );
    assert_eq!(
        code(&Fetcher::default(), self_signed),
        Some(Code::CertAuthorityInvalid)
    );

    let other = SanType::DnsName("other.test".try_into().unwrap());
    let wrong_name = serve(Some(leaf(Some(&ca), other, false)), ok);
    assert_eq!(
        code(&trusting, wrong_name),
        Some(Code::CertCommonNameInvalid)
    );

    let expired = serve(Some(leaf(Some(&ca), SanType::IpAddress(LOCAL), true)), ok);
    assert_eq!(code(&trusting, expired), Some(Code::CertDateInvalid));

    let valid = serve(Some(leaf(Some(&ca), SanType::IpAddress(LOCAL), false)), ok);
    let response = trusting.fetch(&https(valid)).unwrap();
    assert_eq!((response.status, response.body), (200, b"ok".to_vec()));
}

#[test]
fn proceeding_skips_certificate_checks_for_that_host() {
    let port = serve(Some(leaf(None, SanType::IpAddress(LOCAL), false)), ok);
    let mut fetcher = Fetcher::default();
    fetcher.allow_invalid_certificate("https://other.test/");
    assert!(
        fetcher.fetch(&https(port)).is_err(),
        "other hosts stay checked"
    );
    let before_proceed = fetcher.clone();
    fetcher.allow_invalid_certificate(&https(port));
    assert_eq!(fetcher.clone().fetch(&https(port)).unwrap().body, b"ok");
    assert!(before_proceed.fetch(&https(port)).is_err());
}

#[test]
fn a_bad_certificate_on_a_redirect_hop_is_reported_for_that_hop() {
    let bad = serve(Some(leaf(None, SanType::IpAddress(LOCAL), false)), ok);
    let start = serve(None, move |_: &str| {
        format!(
            "HTTP/1.1 302 Found\r\nLocation: {}\r\nContent-Length: 0\r\n\r\n",
            https(bad)
        )
    });
    let start = format!("http://127.0.0.1:{start}/");
    let mut fetcher = Fetcher::default();
    let error = fetcher.fetch(&start).unwrap_err();
    assert_eq!(error.code, Code::CertAuthorityInvalid);
    assert_eq!(error.url.as_deref(), Some(https(bad).as_str()));
    // Proceeding for the failing hop's host lets the original URL load.
    fetcher.allow_invalid_certificate(&https(bad));
    let response = fetcher.fetch(&start).unwrap();
    assert_eq!((response.url, response.body), (https(bad), b"ok".to_vec()));
}

#[test]
fn redirects_are_followed_and_error_statuses_keep_their_body() {
    fn routes(path: &str) -> String {
        let (status, extra, body) = match path {
            "/a" => ("302 Found", "Location: /b\r\n", ""),
            "/b" => ("200 OK", "", "done"),
            "/loop" => ("301 Moved Permanently", "Location: /loop\r\n", ""),
            _ => ("404 Not Found", "", "nope"),
        };
        format!(
            "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }
    let base = format!("http://127.0.0.1:{}", serve(None, routes));
    let fetcher = Fetcher::default();

    let response = fetcher.fetch(&format!("{base}/a")).unwrap();
    assert_eq!(response.url, format!("{base}/b"));
    assert_eq!(response.redirects, vec![(302, format!("{base}/a"))]);
    assert_eq!(response.body, b"done");

    let missing = fetcher.fetch(&format!("{base}/missing")).unwrap();
    assert_eq!((missing.status, missing.body), (404, b"nope".to_vec()));

    let looped = fetcher.fetch(&format!("{base}/loop")).unwrap_err();
    assert_eq!(looped.code, Code::TooManyRedirects);
}

#[test]
fn connection_failures_are_classified() {
    let closed = TcpListener::bind((LOCAL, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let refused = net::fetch(&format!("http://127.0.0.1:{closed}/")).unwrap_err();
    assert_eq!(refused.code, Code::ConnectionRefused);
    // `.invalid` never resolves (RFC 6761).
    let unresolved = net::fetch("http://no-such-host.invalid/").unwrap_err();
    assert_eq!(unresolved.code, Code::NameNotResolved);
    // A port that accepts and then closes without answering.
    let listener = TcpListener::bind((LOCAL, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            drop::<TcpStream>(stream);
        }
    });
    assert!(net::fetch(&format!("http://127.0.0.1:{port}/")).is_err());
}

#[test]
fn diagnose_shows_the_certificate_and_why_it_failed() {
    let ca = ca();
    let other = SanType::DnsName("other.test".try_into().unwrap());
    let port = serve(Some(leaf(Some(&ca), other, false)), ok);
    let report = net::diagnose(&Fetcher::with_roots(vec![ca.der.clone()]), &https(port));
    for expected in [
        "dns ",
        "127.0.0.1",
        "tcp ",
        "subject CN=test server",
        "names   other.test",
        "issuer  CN=rustBrowser test CA",
        "chain   1 certificate(s)",
        "check  ERR_CERT_COMMON_NAME_INVALID",
        "http   failed",
    ] {
        assert!(
            report.contains(expected),
            "missing {expected:?} in\n{report}"
        );
    }

    // A direct failure (no redirect) is reported once, with or without the trailing slash.
    let no_slash = format!("https://127.0.0.1:{port}");
    let report = net::diagnose(&Fetcher::with_roots(vec![ca.der.clone()]), &no_slash);
    assert!(!report.contains("hop "), "{report}");
    assert_eq!(report.matches("check ").count(), 1, "{report}");

    let port = serve(Some(leaf(Some(&ca), SanType::IpAddress(LOCAL), false)), ok);
    let report = net::diagnose(&Fetcher::with_roots(vec![ca.der]), &https(port));
    assert!(report.contains("names   127.0.0.1"), "{report}");
    assert!(report.contains("check  ok"), "{report}");
    assert!(report.contains("http   200 2 bytes"), "{report}");
}
