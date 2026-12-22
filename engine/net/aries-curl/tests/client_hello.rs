//! The TLS ClientHello and the HTTP/2 connection preface that libcurl sends
//! must match Chrome 156 on Linux. A local listener captures the bytes and the
//! test parses them. See `.agents/design/H6-tls.md`.

use std::{
    io::{self, Read},
    net::TcpListener,
    sync::Arc,
    thread,
    time::Duration,
};

use aries_curl::CurlTlsConfig;
use curl::easy::{Easy2, Handler, HttpVersion, List, WriteError};
use rcgen::generate_simple_self_signed;
use rustls::{
    ServerConfig, ServerConnection, StreamOwned,
    pki_types::{PrivatePkcs8KeyDer, CertificateDer},
};

struct Sink;

impl Handler for Sink {
    fn write(&mut self, data: &[u8]) -> Result<usize, WriteError> {
        Ok(data.len())
    }
}

fn is_grease(value: u16) -> bool {
    value & 0x0f0f == 0x0a0a && (value >> 8) == (value & 0xff)
}

#[derive(Debug)]
struct ClientHello {
    ciphers: Vec<u16>,
    /// (type, body) in wire order.
    extensions: Vec<(u16, Vec<u8>)>,
}

impl ClientHello {
    fn ext(&self, ty: u16) -> Option<&[u8]> {
        self.extensions
            .iter()
            .find(|(t, _)| *t == ty)
            .map(|(_, body)| body.as_slice())
    }

    fn order(&self) -> Vec<u16> {
        self.extensions.iter().map(|(t, _)| *t).collect()
    }
}

fn u16_at(data: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([data[at], data[at + 1]])
}

fn u16_list(data: &[u8]) -> Vec<u16> {
    data.chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect()
}

fn parse_client_hello(record: &[u8]) -> ClientHello {
    assert_eq!(record[0], 22, "not a handshake record");
    assert_eq!(record[5], 1, "not a ClientHello");
    let mut at = 9; // record header 5 + handshake header 4
    at += 2 + 32; // legacy_version, random
    at += 1 + record[at] as usize; // session id
    let cipher_len = u16_at(record, at) as usize;
    let ciphers = u16_list(&record[at + 2..at + 2 + cipher_len]);
    at += 2 + cipher_len;
    at += 1 + record[at] as usize; // compression methods
    let ext_len = u16_at(record, at) as usize;
    at += 2;
    let end = at + ext_len;
    let mut extensions = Vec::new();
    while at < end {
        let ty = u16_at(record, at);
        let len = u16_at(record, at + 2) as usize;
        extensions.push((ty, record[at + 4..at + 4 + len].to_vec()));
        at += 4 + len;
    }
    assert_eq!(at, end);
    ClientHello { ciphers, extensions }
}

fn read_record(stream: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut header = [0u8; 5];
    stream.read_exact(&mut header)?;
    let len = u16::from_be_bytes([header[3], header[4]]) as usize;
    let mut record = header.to_vec();
    record.resize(5 + len, 0);
    stream.read_exact(&mut record[5..])?;
    Ok(record)
}

fn client(port: u16, version: HttpVersion) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut easy = Easy2::new(Sink);
        CurlTlsConfig {
            verify: false,
            ..CurlTlsConfig::default()
        }
        .configure(&mut easy, false)
        .unwrap();
        let mut resolve = List::new();
        resolve.append(&format!("example.test:{port}:127.0.0.1")).unwrap();
        easy.resolve(resolve).unwrap();
        easy.url(&format!("https://example.test:{port}/")).unwrap();
        easy.http_version(version).unwrap();
        easy.timeout(Duration::from_secs(5)).unwrap();
        let _ = easy.perform(); // the listener never answers
    })
}

fn capture_hello(version: HttpVersion) -> ClientHello {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = client(port, version);
    let (mut stream, _) = listener.accept().unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let record = read_record(&mut stream).unwrap();
    drop(stream);
    handle.join().unwrap();
    parse_client_hello(&record)
}

#[test]
fn client_hello_matches_chrome_156() {
    let hello = capture_hello(HttpVersion::V2);

    // Cipher suites: GREASE, then Chrome's list in order.
    assert!(is_grease(hello.ciphers[0]), "{:04x?}", hello.ciphers);
    assert_eq!(
        hello.ciphers[1..],
        [
            0x1301, 0x1302, 0x1303, 0xc02b, 0xc02f, 0xc02c, 0xc030, 0xcca9, 0xcca8, 0xc013,
            0xc014, 0x009c, 0x009d, 0x002f, 0x0035
        ]
    );

    // GREASE extension first and last.
    let order = hello.order();
    assert!(is_grease(order[0]), "{order:04x?}");
    assert!(is_grease(*order.last().unwrap()), "{order:04x?}");

    // Extensions Chrome sends, with GREASE removed.
    let mut real: Vec<u16> = order.iter().copied().filter(|t| !is_grease(*t)).collect();
    real.sort_unstable();
    let mut expected = vec![
        0, 5, 10, 11, 13, 16, 18, 23, 27, 35, 43, 45, 51, 17613, 65037, 65281,
    ];
    expected.sort_unstable();
    // Chrome pads small hellos; with ECH GREASE the hello is large enough that
    // padding (21) is absent. Accept either.
    real.retain(|t| *t != 21);
    assert_eq!(real, expected, "extension set differs: {order:04x?}");

    // supported_groups: GREASE, X25519MLKEM768, X25519, P-256, P-384.
    let groups = u16_list(&hello.ext(10).unwrap()[2..]);
    assert!(is_grease(groups[0]));
    assert_eq!(groups[1..], [0x11ec, 0x001d, 0x0017, 0x0018]);

    // key_share: GREASE (1 byte), X25519MLKEM768, X25519.
    let shares = hello.ext(51).unwrap();
    let mut at = 2;
    let mut share_groups = Vec::new();
    while at < shares.len() {
        let group = u16_at(shares, at);
        let len = u16_at(shares, at + 2) as usize;
        share_groups.push((group, len));
        at += 4 + len;
    }
    assert!(is_grease(share_groups[0].0) && share_groups[0].1 == 1);
    assert_eq!(share_groups[1], (0x11ec, 1216));
    assert_eq!(share_groups[2], (0x001d, 32));
    assert_eq!(share_groups.len(), 3);

    // signature_algorithms.
    assert_eq!(
        u16_list(&hello.ext(13).unwrap()[2..]),
        [0x0403, 0x0804, 0x0401, 0x0503, 0x0805, 0x0501, 0x0806, 0x0601]
    );

    // ALPN h2, http/1.1; ALPS offers h2; brotli certificate compression.
    assert_eq!(hello.ext(16).unwrap(), b"\x00\x0c\x02h2\x08http/1.1");
    assert_eq!(hello.ext(17613).unwrap(), b"\x00\x03\x02h2");
    assert_eq!(hello.ext(27).unwrap(), [2, 0, 2]);

    // supported_versions: GREASE, TLS 1.3, TLS 1.2.
    let versions = u16_list(&hello.ext(43).unwrap()[1..]);
    assert!(is_grease(versions[0]));
    assert_eq!(versions[1..], [0x0304, 0x0303]);

    // Empty session_ticket, no record_size_limit (Chrome never sends 28).
    assert!(hello.ext(35).unwrap().is_empty());
    assert!(hello.ext(28).is_none());
    // ECH GREASE carries an outer ClientHello type (0).
    assert_eq!(hello.ext(65037).unwrap()[0], 0);
}

#[test]
fn extension_order_is_shuffled_per_connection() {
    let mut orders = std::collections::HashSet::new();
    for _ in 0..6 {
        let order: Vec<u16> = capture_hello(HttpVersion::V2)
            .order()
            .into_iter()
            .filter(|t| !is_grease(*t) && *t != 21)
            .collect();
        orders.insert(order);
    }
    assert!(orders.len() > 1, "extension order never changed: {orders:?}");
}

#[test]
fn http2_preface_matches_chrome_156() {
    let certified = generate_simple_self_signed(vec!["example.test".to_owned()]).unwrap();
    let mut config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(certified.cert.der().to_vec())],
            PrivatePkcs8KeyDer::from(certified.key_pair.serialize_der()).into(),
        )
        .unwrap();
    config.alpn_protocols = vec![b"h2".to_vec()];
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = client(port, HttpVersion::V2);
    let (stream, _) = listener.accept().unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut tls = StreamOwned::new(ServerConnection::new(Arc::new(config)).unwrap(), stream);

    let mut preface = [0u8; 24];
    tls.read_exact(&mut preface).unwrap();
    assert_eq!(&preface, b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");

    let mut frames: Vec<(u8, u8, u32, Vec<u8>)> = Vec::new();
    while frames.last().is_none_or(|frame| frame.0 != 1) {
        let mut header = [0u8; 9];
        tls.read_exact(&mut header).unwrap();
        let len = u32::from_be_bytes([0, header[0], header[1], header[2]]) as usize;
        let stream_id = u32::from_be_bytes([header[5], header[6], header[7], header[8]]);
        let mut payload = vec![0u8; len];
        tls.read_exact(&mut payload).unwrap();
        frames.push((header[3], header[4], stream_id, payload));
    }
    drop(tls);
    handle.join().unwrap();

    // SETTINGS: HEADER_TABLE_SIZE, ENABLE_PUSH, INITIAL_WINDOW_SIZE,
    // MAX_HEADER_LIST_SIZE.
    let (ty, _, _, settings) = &frames[0];
    assert_eq!(*ty, 4);
    let entries: Vec<(u16, u32)> = settings
        .chunks(6)
        .map(|c| {
            (
                u16::from_be_bytes([c[0], c[1]]),
                u32::from_be_bytes([c[2], c[3], c[4], c[5]]),
            )
        })
        .collect();
    assert_eq!(entries, [(1, 65536), (2, 0), (4, 6_291_456), (6, 262_144)]);

    // Connection WINDOW_UPDATE: 15663105 on top of the default 65535.
    let (ty, _, stream_id, update) = &frames[1];
    assert_eq!((*ty, *stream_id), (8, 0));
    assert_eq!(u32::from_be_bytes([update[0], update[1], update[2], update[3]]), 15_663_105);

    // HEADERS: END_STREAM | END_HEADERS. Chrome also sets PRIORITY
    // (exclusive, weight 256); the bundled nghttp2 ignores priority specs, so
    // that flag is a known difference (see H6-tls.md). Handle both.
    let (ty, flags, stream_id, headers) = frames.last().unwrap();
    assert_eq!((*ty, *stream_id), (1, 1));
    assert_eq!(flags & 0x05, 0x05, "flags {flags:#x}");
    let headers = if flags & 0x20 != 0 {
        assert_eq!(headers[0] & 0x80, 0x80, "priority not exclusive");
        assert_eq!(headers[4], 255, "weight");
        &headers[5..]
    } else {
        &headers[..]
    };

    // :method :authority :scheme :path. nghttp2 emits :method GET and :scheme
    // https as indexed fields and :authority as a literal on static name 1.
    let block = headers;
    assert_eq!(block[0], 0x82, ":method GET first");
    assert_eq!(block[1], 0x41, ":authority second (literal, name index 1)");
    let authority_len = (block[2] & 0x7f) as usize;
    assert_eq!(block[3 + authority_len], 0x87, ":scheme https third");
    assert_eq!(block[4 + authority_len], 0x84, ":path / fourth");
}
