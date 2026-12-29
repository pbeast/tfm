//! Describes certificates and related files, for the preview.

use crate::highlight::Style;
use sha2::{Digest, Sha256};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;
use x509_parser::asn1_rs::{Any, Class, FromDer, Oid};
use x509_parser::certification_request::X509CertificationRequest;
use x509_parser::extensions::{GeneralName, ParsedExtension, SubjectAlternativeName};
use x509_parser::pem::parse_x509_pem;
use x509_parser::prelude::{CertificateRevocationList, X509Certificate};
use x509_parser::public_key::PublicKey;
use x509_parser::time::ASN1Time;
use x509_parser::x509::{SubjectPublicKeyInfo, X509Name};

/// Files with these extensions are looked into. Others only if they start like a PEM file, so that
/// source code containing a certificate stays source code.
const EXTENSIONS: &[&str] = &[
    "pem", "cer", "crt", "cert", "der", "csr", "req", "p10", "crl", "p7b", "p7c", "p12", "pfx",
    "key",
];
const BEGIN: &str = "-----BEGIN ";
/// Certificates that end sooner than this are marked.
const SOON: i64 = 30;

const PLAIN: Style =
    Style { colour: None, bold: false, italic: false, underline: false, strike: false };
const BOLD: Style = Style { bold: true, ..PLAIN };
const RED: Style = Style { colour: Some(1), ..PLAIN };
const GREEN: Style = Style { colour: Some(2), ..PLAIN };
const YELLOW: Style = Style { colour: Some(3), ..PLAIN };
const DIM: Style = Style { colour: Some(8), ..PLAIN };

pub type Line = Vec<(Style, String)>;

/// What a file contains, such as "2 certificates", and a description of it.
pub struct Description {
    pub kind: String,
    pub lines: Vec<Line>,
}

/// `None` if the file isn't of this kind. `now` is in seconds since 1970.
pub fn describe(path: &Path, bytes: &[u8], now: i64) -> Option<Description> {
    let extension = path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    let known = EXTENSIONS.contains(&extension.as_str());
    let mut out = Output { now, items: Vec::new() };
    let is_pem = bytes.windows(BEGIN.len()).any(|w| w == BEGIN.as_bytes());
    if is_pem && (known || bytes.trim_ascii_start().starts_with(BEGIN.as_bytes())) {
        let text = String::from_utf8_lossy(bytes);
        for (start, _) in text.match_indices(BEGIN) {
            let block = &text[start..];
            let Some((label, _)) = block[BEGIN.len()..].split_once("-----") else { continue };
            // Fails for the kinds that aren't plain data; then the label has to do.
            let data = parse_x509_pem(block.as_bytes()).map(|(_, pem)| pem.contents);
            out.pem(label, &data.unwrap_or_default());
        }
    } else if known && bytes.first() == Some(&0x30) {
        out.der(bytes, matches!(extension.as_str(), "p12" | "pfx"));
    }
    out.finish()
}

struct Output {
    now: i64,
    items: Vec<(&'static str, Vec<Line>)>,
}

impl Output {
    fn finish(self) -> Option<Description> {
        let first = self.items.first()?.0;
        let kind = match self.items.len() {
            1 => first.to_string(),
            n if self.items.iter().all(|i| i.0 == first) => format!("{n} {first}s"),
            n => format!("{n} items"),
        };
        let mut lines = Vec::new();
        for (_, item) in self.items {
            if !lines.is_empty() {
                lines.push(Vec::new());
            }
            lines.extend(item);
        }
        Some(Description { kind, lines })
    }

    fn pem(&mut self, label: &str, data: &[u8]) {
        let understood = match label {
            "CERTIFICATE" | "X509 CERTIFICATE" | "TRUSTED CERTIFICATE" => self.certificate(data),
            "CERTIFICATE REQUEST" | "NEW CERTIFICATE REQUEST" => self.request(data),
            "X509 CRL" => self.revocations(data),
            "PKCS7" | "CMS" => self.pkcs7(data),
            "PUBLIC KEY" => self.public_key(data),
            l if l.ends_with("PRIVATE KEY") => {
                let kind = match l.strip_suffix("PRIVATE KEY").unwrap_or_default().trim() {
                    "" => pkcs8_algorithm(data).unwrap_or_default(),
                    "ENCRYPTED" => "encrypted".into(),
                    "OPENSSH" => "OpenSSH".into(),
                    other => other.into(),
                };
                self.private_key(&kind);
                true
            }
            // Signatures and messages, such as PGP's, are better shown as they are.
            _ => return,
        };
        if !understood {
            let text = format!("Can't read this {}.", label.to_lowercase());
            self.items.push(("unreadable item", vec![vec![(RED, text)]]));
        }
    }

    fn der(&mut self, data: &[u8], is_pkcs12: bool) {
        if is_pkcs12 {
            // Version 3, then the contents.
            if children(data).is_some_and(|c| c.len() >= 2 && c[0].data == [3]) {
                let text = "Certificates and private keys, protected by a password.";
                let heading = vec![(BOLD, "PKCS #12 archive".into())];
                self.items.push(("PKCS #12 archive", vec![heading, vec![(PLAIN, text.into())]]));
            }
            return;
        }
        let _ = self.certificate(data)
            || self.request(data)
            || self.revocations(data)
            || self.pkcs7(data)
            || self.public_key(data)
            || pkcs8_algorithm(data).map(|kind| self.private_key(&kind)).is_some();
    }

    fn certificate(&mut self, data: &[u8]) -> bool {
        let Ok((rest, c)) = X509Certificate::from_der(data) else { return false };
        let own = &data[..data.len() - rest.len()];
        let (from, to) = (c.validity().not_before, c.validity().not_after);
        let mut lines = vec![vec![(BOLD, title(c.subject()))], self.validity(from, to)];
        lines.push(detail("Subject", name(c.subject())));
        let self_signed = c.subject().as_raw() == c.issuer().as_raw();
        lines.push(detail("Issuer", if self_signed { "itself".into() } else { name(c.issuer()) }));
        lines.push(detail("Valid from", date(from)));
        lines.push(detail("Valid to", date(to)));
        if let Ok(Some(names)) = c.subject_alternative_name() {
            lines.extend(alternative_names(names.value));
        }
        if c.is_ca() {
            lines.push(detail("Usage", "certificate authority".into()));
        } else if let Ok(Some(usage)) = c.extended_key_usage() {
            let u = usage.value;
            let all = [
                (u.any, "anything"),
                (u.server_auth, "server"),
                (u.client_auth, "client"),
                (u.code_signing, "code signing"),
                (u.email_protection, "email"),
                (u.time_stamping, "time stamping"),
                (u.ocsp_signing, "OCSP signing"),
            ];
            let used: Vec<_> = all.iter().filter(|u| u.0).map(|u| u.1).collect();
            if !used.is_empty() {
                lines.push(detail("Usage", used.join(", ")));
            }
        }
        lines.push(detail("Key", key(c.public_key())));
        lines.push(detail("Signature", algorithm(&c.signature_algorithm.algorithm)));
        lines.extend(hex("Serial", c.raw_serial()));
        lines.extend(hex("SHA-256", &Sha256::digest(own)));
        self.items.push(("certificate", lines));
        true
    }

    fn request(&mut self, data: &[u8]) -> bool {
        let Ok((_, r)) = X509CertificationRequest::from_der(data) else { return false };
        let info = &r.certification_request_info;
        let mut lines = vec![vec![(BOLD, title(&info.subject))]];
        lines.push(vec![(DIM, "Request for a certificate".into())]);
        lines.push(detail("Subject", name(&info.subject)));
        for extension in r.requested_extensions().into_iter().flatten() {
            if let ParsedExtension::SubjectAlternativeName(names) = extension {
                lines.extend(alternative_names(names));
            }
        }
        lines.push(detail("Key", key(&info.subject_pki)));
        lines.push(detail("Signature", algorithm(&r.signature_algorithm.algorithm)));
        self.items.push(("certificate request", lines));
        true
    }

    fn revocations(&mut self, data: &[u8]) -> bool {
        let Ok((_, list)) = CertificateRevocationList::from_der(data) else { return false };
        let mut lines = vec![vec![(BOLD, "Revoked certificates".into())]];
        lines.push(detail("Issuer", name(list.issuer())));
        lines.push(detail("Updated", date(list.last_update())));
        if let Some(next) = list.next_update() {
            lines.push(detail("Next", date(next)));
        }
        lines.push(detail("Revoked", list.iter_revoked_certificates().count().to_string()));
        self.items.push(("revocation list", lines));
        true
    }

    /// The certificates in a PKCS #7 file (.p7b).
    fn pkcs7(&mut self, data: &[u8]) -> bool {
        let before = self.items.len();
        let certificates = (|| {
            let outer = children(data)?;
            // Signed data: version, algorithms, content, certificates, …
            let signed = children(outer.get(1)?.data)?;
            signed.into_iter().find(|c| c.class() == Class::ContextSpecific && c.tag().0 == 0)
        })();
        let mut rest = certificates.map_or(&[][..], |c| c.data);
        while let Ok((next, _)) = Any::from_der(rest) {
            self.certificate(&rest[..rest.len() - next.len()]);
            rest = next;
        }
        self.items.len() > before
    }

    fn public_key(&mut self, data: &[u8]) -> bool {
        let Ok((_, info)) = SubjectPublicKeyInfo::from_der(data) else { return false };
        let lines = vec![vec![(BOLD, "Public key".into())], detail("Key", key(&info))];
        self.items.push(("public key", lines));
        true
    }

    /// Only says that there is one: a secret shouldn't appear by moving the cursor over it.
    fn private_key(&mut self, kind: &str) {
        let mut lines = vec![vec![(BOLD, "Private key".into())]];
        if !kind.is_empty() {
            lines.push(detail("Kind", kind.into()));
        }
        lines.push(vec![(DIM, "Not shown here. F3 shows the file.".into())]);
        self.items.push(("private key", lines));
    }

    /// Only about the dates: this doesn't check whether the certificate can be trusted.
    fn validity(&self, from: ASN1Time, to: ASN1Time) -> Line {
        const DAY: i64 = 24 * 60 * 60;
        let days = |seconds: i64| match seconds / DAY {
            0 => "less than a day".to_string(),
            1 => "1 day".into(),
            n => format!("{n} days"),
        };
        let left = to.timestamp() - self.now;
        vec![if left < 0 {
            (RED, format!("Expired {} ago", days(-left)))
        } else if from.timestamp() > self.now {
            (YELLOW, format!("Not valid yet, starts in {}", days(from.timestamp() - self.now)))
        } else {
            let style = if left < SOON * DAY { YELLOW } else { GREEN };
            (style, format!("Expires in {}", days(left)))
        }]
    }
}

fn detail(name: &str, value: String) -> Line {
    vec![(DIM, format!("{name:<11}")), (PLAIN, value)]
}

/// The items directly inside a sequence.
fn children(data: &[u8]) -> Option<Vec<Any<'_>>> {
    let (_, outer) = Any::from_der(data).ok()?;
    let (mut rest, mut items) = (outer.data, Vec::new());
    while !rest.is_empty() {
        let (next, item) = Any::from_der(rest).ok()?;
        items.push(item);
        rest = next;
    }
    Some(items)
}

/// The algorithm of an unencrypted private key: version, algorithm, key.
fn pkcs8_algorithm(data: &[u8]) -> Option<String> {
    let items = children(data)?;
    let [version, id, _key, ..] = items.as_slice() else { return None };
    if version.tag().0 != 2 || id.tag().0 != 16 {
        return None;
    }
    let (_, oid) = Oid::from_der(id.data).ok()?;
    Some(algorithm(&oid))
}

/// The most telling part of a name.
fn title(name: &X509Name) -> String {
    let mut parts = name
        .iter_common_name()
        .chain(name.iter_organizational_unit())
        .chain(name.iter_organization());
    parts.find_map(|a| a.as_str().ok()).unwrap_or("(no name)").to_string()
}

fn name(name: &X509Name) -> String {
    let text = name.to_string();
    if text.is_empty() { "(empty)".into() } else { text }
}

fn alternative_names(names: &SubjectAlternativeName) -> Vec<Line> {
    let text = |n: &GeneralName| match n {
        GeneralName::DNSName(s) | GeneralName::RFC822Name(s) | GeneralName::URI(s) => {
            Some(s.to_string())
        }
        GeneralName::IPAddress(ip) => match ip.len() {
            4 => <[u8; 4]>::try_from(*ip).ok().map(|b| Ipv4Addr::from(b).to_string()),
            _ => <[u8; 16]>::try_from(*ip).ok().map(|b| Ipv6Addr::from(b).to_string()),
        },
        _ => None,
    };
    let names = names.general_names.iter().filter_map(text);
    names.enumerate().map(|(i, n)| detail(if i == 0 { "Names" } else { "" }, n)).collect()
}

fn key(info: &SubjectPublicKeyInfo) -> String {
    let kind = algorithm(&info.algorithm.algorithm);
    match info.parsed() {
        Ok(PublicKey::RSA(k)) => format!("RSA, {} bits", k.key_size()),
        Ok(PublicKey::EC(_)) => {
            let curve = info.algorithm.parameters.as_ref().and_then(|p| p.as_oid().ok());
            curve.map_or(kind, |c| algorithm(&c))
        }
        _ => kind,
    }
}

fn algorithm(oid: &Oid) -> String {
    let id = oid.to_id_string();
    let name = match id.as_str() {
        "1.2.840.113549.1.1.1" => "RSA",
        "1.2.840.113549.1.1.5" => "RSA with SHA-1",
        "1.2.840.113549.1.1.10" => "RSA-PSS",
        "1.2.840.113549.1.1.11" => "RSA with SHA-256",
        "1.2.840.113549.1.1.12" => "RSA with SHA-384",
        "1.2.840.113549.1.1.13" => "RSA with SHA-512",
        "1.2.840.10045.2.1" => "Elliptic curve",
        "1.2.840.10045.3.1.7" => "Elliptic curve P-256",
        "1.3.132.0.34" => "Elliptic curve P-384",
        "1.3.132.0.35" => "Elliptic curve P-521",
        "1.3.132.0.10" => "Elliptic curve secp256k1",
        "1.2.840.10045.4.3.2" => "ECDSA with SHA-256",
        "1.2.840.10045.4.3.3" => "ECDSA with SHA-384",
        "1.2.840.10045.4.3.4" => "ECDSA with SHA-512",
        "1.3.101.110" => "X25519",
        "1.3.101.112" => "Ed25519",
        "1.3.101.113" => "Ed448",
        _ => return id,
    };
    name.into()
}

fn date(time: ASN1Time) -> String {
    let t = time.to_datetime();
    let (year, month, day) = (t.year(), u8::from(t.month()), t.day());
    format!("{year}-{month:02}-{day:02} {:02}:{:02} UTC", t.hour(), t.minute())
}

/// Bytes in short lines, which stay aligned in a narrow panel.
fn hex(name: &str, bytes: &[u8]) -> Vec<Line> {
    let rows = bytes.len().div_ceil(8);
    let row = |(i, row): (usize, &[u8])| {
        let pairs: Vec<_> = row.iter().map(|b| format!("{b:02X}")).collect();
        let more = if i + 1 < rows { ":" } else { "" };
        detail(if i == 0 { name } else { "" }, pairs.join(":") + more)
    };
    bytes.chunks(8).enumerate().map(row).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHAIN: &[u8] = include_bytes!("../tests/certs/chain.pem");
    const DAY: i64 = 24 * 60 * 60;

    /// The description as text, some days after the first certificate starts.
    fn text(file: &str, bytes: &[u8], day: i64) -> Option<(String, String)> {
        let (_, pem) = parse_x509_pem(CHAIN).unwrap();
        let start = pem.parse_x509().unwrap().validity().not_before.timestamp();
        let d = describe(Path::new(file), bytes, start + day * DAY + 1)?;
        let line = |l: &Line| l.iter().map(|p| p.1.as_str()).collect::<String>();
        Some((d.kind, d.lines.iter().map(line).collect::<Vec<_>>().join("\n")))
    }

    #[test]
    fn describes_a_chain() {
        let (kind, text) = text("chain.pem", CHAIN, 10).unwrap();
        assert_eq!(kind, "2 certificates");
        for expected in [
            "example.test\nExpires in 79 days\n",
            "Issuer     O=tfm tests, CN=tfm test CA\n",
            "Names      example.test\n           *.example.test\n           192.0.2.7\n           2001:db8::1\n",
            "Usage      server, client\n",
            "Key        Elliptic curve P-256\n",
            "Signature  RSA with SHA-256\n",
            "Serial     12:34:AB:CD\n",
            "SHA-256    4E:8E:1C:D2:A2:F7:76:9C:\n           52:E3:C9:4E:02:E6:1A:F6:\n           B7:6D:63:AC:FF:70:96:16:\n           E8:54:C3:08:B6:D8:6D:EC\n",
            "Issuer     itself\n",
            "Usage      certificate authority\nKey        RSA, 2048 bits\n",
        ] {
            assert!(text.contains(expected), "no {expected:?} in:\n{text}");
        }
    }

    #[test]
    fn tells_when_it_expires() {
        let line = |day| {
            let (_, text) = text("a.pem", CHAIN, day).unwrap();
            text.lines().nth(1).unwrap().to_string()
        };
        assert_eq!(line(-3), "Not valid yet, starts in 2 days");
        assert_eq!(line(88), "Expires in 1 day");
        assert_eq!(line(95), "Expired 5 days ago");
    }

    #[test]
    fn binary_certificates_requests_and_lists() {
        let (_, pem) = parse_x509_pem(CHAIN).unwrap();
        let (kind, der) = text("a.cer", &pem.contents, 0).unwrap();
        assert_eq!(kind, "certificate");
        assert!(der.starts_with("example.test\n"));
        // Without a telling extension it stays what it is.
        assert!(text("a.bin", &pem.contents, 0).is_none());

        let (kind, csr) = text("a.csr", include_bytes!("../tests/certs/leaf.csr"), 0).unwrap();
        assert_eq!(kind, "certificate request");
        assert!(csr.contains("*.example.test") && csr.contains("P-256"), "{csr}");
        let (kind, p7b) = text("a.p7b", include_bytes!("../tests/certs/chain.p7b"), 0).unwrap();
        assert_eq!(kind, "2 certificates");
        assert!(p7b.contains("tfm test CA\n"));
        let (kind, crl) = text("a.crl", include_bytes!("../tests/certs/ca.crl"), 0).unwrap();
        assert_eq!(kind, "revocation list");
        assert!(crl.contains("Revoked    0"), "{crl}");
    }

    #[test]
    fn never_shows_private_keys() {
        let secret = "c2VjcmV0";
        for (label, kind) in [("RSA ", "RSA"), ("OPENSSH ", "OpenSSH"), ("ENCRYPTED ", "encrypted")]
        {
            let dashes = "-----";
            let file = format!(
                "{dashes}BEGIN {label}PRIVATE KEY{dashes}\n{secret}\n{dashes}END {label}PRIVATE KEY{dashes}\n"
            );
            // Recognized by its content, as for ~/.ssh/id_rsa.
            let (what, text) = text("id_rsa", file.as_bytes(), 0).unwrap();
            assert_eq!(what, "private key");
            assert!(text.contains(kind) && !text.contains(secret), "{text}");
        }
    }

    #[test]
    fn damaged_and_other_files() {
        let mut damaged = CHAIN.to_vec();
        damaged[60] = b'!';
        let (kind, text_) = text("a.pem", &damaged, 0).unwrap();
        assert_eq!(kind, "2 items");
        assert!(text_.starts_with("Can't read this certificate."));
        let source = [b"const CERT: &str = \"\n".as_slice(), CHAIN].concat();
        assert!(text("a.rs", &source, 0).is_none());
        assert!(text("a.asc", b"-----BEGIN PGP MESSAGE-----\n", 0).is_none());
        // Keynote documents are also called .key.
        assert!(text("a.key", b"PK\x03\x04\0\0", 0).is_none());
        assert!(text("a.der", &[0x30, 0x84, 0xff, 0xff, 0xff, 0xff], 0).is_none());
    }
}
