//! Chromium's `net/base/net_error_list.h`: every failure gets one code, so error pages and
//! tests can tell a DNS failure from a refused connection from a bad certificate.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Code {
    NameNotResolved,
    ConnectionRefused,
    ConnectionReset,
    ConnectionFailed,
    TimedOut,
    SslProtocolError,
    CertCommonNameInvalid,
    CertDateInvalid,
    CertAuthorityInvalid,
    CertRevoked,
    CertInvalid,
    TooManyRedirects,
    FileNotFound,
    UnknownUrlScheme,
    InvalidUrl,
    Failed,
}

impl Code {
    /// Chrome's name for the code, as its error pages show it.
    pub fn name(self) -> &'static str {
        match self {
            Code::NameNotResolved => "ERR_NAME_NOT_RESOLVED",
            Code::ConnectionRefused => "ERR_CONNECTION_REFUSED",
            Code::ConnectionReset => "ERR_CONNECTION_RESET",
            Code::ConnectionFailed => "ERR_CONNECTION_FAILED",
            Code::TimedOut => "ERR_TIMED_OUT",
            Code::SslProtocolError => "ERR_SSL_PROTOCOL_ERROR",
            Code::CertCommonNameInvalid => "ERR_CERT_COMMON_NAME_INVALID",
            Code::CertDateInvalid => "ERR_CERT_DATE_INVALID",
            Code::CertAuthorityInvalid => "ERR_CERT_AUTHORITY_INVALID",
            Code::CertRevoked => "ERR_CERT_REVOKED",
            Code::CertInvalid => "ERR_CERT_INVALID",
            Code::TooManyRedirects => "ERR_TOO_MANY_REDIRECTS",
            Code::FileNotFound => "ERR_FILE_NOT_FOUND",
            Code::UnknownUrlScheme => "ERR_UNKNOWN_URL_SCHEME",
            Code::InvalidUrl => "ERR_INVALID_URL",
            Code::Failed => "ERR_FAILED",
        }
    }

    /// The server's certificate failed a check: the user may choose to proceed anyway.
    pub fn is_cert(self) -> bool {
        matches!(
            self,
            Code::CertCommonNameInvalid
                | Code::CertDateInvalid
                | Code::CertAuthorityInvalid
                | Code::CertRevoked
                | Code::CertInvalid
        )
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Error {
    pub code: Code,
    /// What the underlying library said, for the error page's details.
    pub detail: String,
    /// The URL that failed: after redirects, not always the one requested.
    pub url: Option<String>,
}

impl Error {
    pub fn new(code: Code, detail: impl Into<String>) -> Self {
        Error {
            code,
            detail: detail.into(),
            url: None,
        }
    }

    /// Record that `url` failed, unless a more specific URL is already recorded.
    pub(crate) fn at(mut self, url: &str) -> Self {
        self.url.get_or_insert_with(|| url.to_string());
        self
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}: {}", self.code.name(), self.detail)
    }
}

impl std::error::Error for Error {}

impl From<ureq::Error> for Error {
    fn from(e: ureq::Error) -> Self {
        let code = match &e {
            ureq::Error::Io(io) => return io_error(io),
            ureq::Error::Rustls(tls) => tls_code(tls),
            ureq::Error::HostNotFound => Code::NameNotResolved,
            ureq::Error::Timeout(_) => Code::TimedOut,
            ureq::Error::ConnectionFailed => Code::ConnectionFailed,
            ureq::Error::TooManyRedirects => Code::TooManyRedirects,
            ureq::Error::BadUri(_) => Code::InvalidUrl,
            _ => Code::Failed,
        };
        Error::new(code, e.to_string())
    }
}

/// Classify an I/O error: TLS failures arrive wrapped in one.
pub(crate) fn io_error(e: &std::io::Error) -> Error {
    use std::io::ErrorKind;
    let tls = e
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>());
    let code = match (tls, e.kind()) {
        (Some(tls), _) => tls_code(tls),
        (None, ErrorKind::NotFound) => Code::FileNotFound,
        (None, ErrorKind::ConnectionRefused) => Code::ConnectionRefused,
        (None, ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted) => Code::ConnectionReset,
        (None, ErrorKind::TimedOut) => Code::TimedOut,
        // std reports getaddrinfo failures with this message and no specific kind.
        _ if e.to_string().contains("failed to lookup address") => Code::NameNotResolved,
        _ => Code::Failed,
    };
    Error::new(code, e.to_string())
}

pub(crate) fn tls_code(e: &rustls::Error) -> Code {
    use rustls::CertificateError as C;
    match e {
        rustls::Error::InvalidCertificate(cert) => match cert {
            C::NotValidForName | C::NotValidForNameContext { .. } => Code::CertCommonNameInvalid,
            C::Expired
            | C::ExpiredContext { .. }
            | C::NotValidYet
            | C::NotValidYetContext { .. } => Code::CertDateInvalid,
            C::UnknownIssuer => Code::CertAuthorityInvalid,
            C::Revoked => Code::CertRevoked,
            _ => Code::CertInvalid,
        },
        _ => Code::SslProtocolError,
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, ErrorKind};

    use rustls::CertificateError as C;
    use rustls::pki_types::{ServerName, UnixTime};

    use super::{Code, io_error, tls_code};

    #[test]
    fn io_errors_get_chrome_codes() {
        let code = |e: io::Error| io_error(&e).code;
        assert_eq!(code(ErrorKind::TimedOut.into()), Code::TimedOut);
        assert_eq!(
            code(ErrorKind::ConnectionReset.into()),
            Code::ConnectionReset
        );
        assert_eq!(
            code(ErrorKind::ConnectionAborted.into()),
            Code::ConnectionReset
        );
        assert_eq!(
            code(ErrorKind::ConnectionRefused.into()),
            Code::ConnectionRefused
        );
        assert_eq!(code(ErrorKind::NotFound.into()), Code::FileNotFound);
        let dns =
            io::Error::other("failed to lookup address information: Name or service not known");
        assert_eq!(code(dns), Code::NameNotResolved);
        assert_eq!(code(io::Error::other("something else")), Code::Failed);
        // TLS failures arrive wrapped in an I/O error.
        let tls = rustls::Error::InvalidCertificate(C::UnknownIssuer);
        assert_eq!(
            code(io::Error::new(ErrorKind::InvalidData, tls)),
            Code::CertAuthorityInvalid
        );
    }

    #[test]
    fn certificate_errors_get_chrome_codes() {
        let code = |e: C| tls_code(&rustls::Error::InvalidCertificate(e));
        let (now, then) = (
            UnixTime::since_unix_epoch(std::time::Duration::from_secs(2)),
            UnixTime::since_unix_epoch(std::time::Duration::from_secs(1)),
        );
        let expected = ServerName::try_from("a.test").unwrap();
        let name = C::NotValidForNameContext {
            expected,
            presented: vec![],
        };
        assert_eq!(code(C::NotValidForName), Code::CertCommonNameInvalid);
        assert_eq!(code(name), Code::CertCommonNameInvalid);
        assert_eq!(code(C::Expired), Code::CertDateInvalid);
        assert_eq!(
            code(C::ExpiredContext {
                time: now,
                not_after: then
            }),
            Code::CertDateInvalid
        );
        assert_eq!(code(C::NotValidYet), Code::CertDateInvalid);
        let early = C::NotValidYetContext {
            time: then,
            not_before: now,
        };
        assert_eq!(code(early), Code::CertDateInvalid);
        assert_eq!(code(C::UnknownIssuer), Code::CertAuthorityInvalid);
        assert_eq!(code(C::Revoked), Code::CertRevoked);
        assert_eq!(code(C::BadSignature), Code::CertInvalid);
        assert_eq!(
            tls_code(&rustls::Error::HandshakeNotComplete),
            Code::SslProtocolError
        );
        assert!(Code::CertRevoked.is_cert() && !Code::SslProtocolError.is_cert());
    }
}
