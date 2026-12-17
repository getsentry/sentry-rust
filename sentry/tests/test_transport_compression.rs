//! Checks the request bodies and `Content-Encoding` headers that the HTTP transports send.
#![cfg(any(feature = "reqwest", feature = "curl", feature = "ureq"))]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::thread;
use std::time::Duration;

use flate2::read::GzDecoder;
use sentry::protocol::Event;
use sentry::{ClientOptions, Envelope, Transport, TransportOptions};

/// A request received by [`send_envelope`].
struct Request {
    content_encoding: Option<String>,
    body: Vec<u8>,
    /// The uncompressed envelope that was sent.
    expected: Vec<u8>,
}

/// Sends one envelope through the transport that `build` creates, and returns the request
/// that the server received.
fn send_envelope<T: Transport>(build: impl FnOnce(TransportOptions) -> T) -> Request {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let dsn = format!("http://public@{}/1", listener.local_addr().unwrap());

    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        let mut content_encoding = None;
        let mut content_length = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-encoding") {
                    content_encoding = Some(value.trim().to_owned());
                } else if name.eq_ignore_ascii_case("content-length") {
                    content_length = value.trim().parse().unwrap();
                }
            }
        }
        let mut body = vec![0; content_length];
        reader.read_exact(&mut body).unwrap();
        reader
            .get_mut()
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
        (content_encoding, body)
    });

    let options =
        TransportOptions::try_from_client_options(&ClientOptions::new().dsn(dsn.as_str())).unwrap();
    let envelope = Envelope::from(Event {
        message: Some("compressed".into()),
        ..Default::default()
    });
    let mut expected = Vec::new();
    envelope.to_writer(&mut expected).unwrap();

    let transport = build(options);
    transport.send_envelope(envelope);
    assert!(transport.flush(Duration::from_secs(5)));
    let (content_encoding, body) = server.join().unwrap();
    Request {
        content_encoding,
        body,
        expected,
    }
}

fn assert_request(request: Request) {
    let body = if cfg!(feature = "compression") {
        assert_eq!(request.content_encoding.as_deref(), Some("gzip"));
        let mut body = Vec::new();
        GzDecoder::new(request.body.as_slice())
            .read_to_end(&mut body)
            .unwrap();
        body
    } else {
        assert_eq!(request.content_encoding, None);
        request.body
    };
    assert_eq!(body, request.expected);
}

#[cfg(feature = "reqwest")]
#[test]
fn reqwest_body() {
    use sentry::transports::ReqwestHttpTransportOptions;
    assert_request(send_envelope(|options| {
        ReqwestHttpTransportOptions::from(options).build()
    }));
}

#[cfg(feature = "curl")]
#[test]
fn curl_body() {
    use sentry::transports::CurlHttpTransportOptions;
    assert_request(send_envelope(|options| {
        CurlHttpTransportOptions::from(options).build()
    }));
}

#[cfg(feature = "ureq")]
#[test]
fn ureq_body() {
    use sentry::transports::UreqHttpTransportOptions;
    assert_request(send_envelope(|options| {
        UreqHttpTransportOptions::from(options).build()
    }));
}
