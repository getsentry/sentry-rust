//! Sends a copy of every envelope to a local Spotlight server, such as `sentry local`.
//!
//! See <https://develop.sentry.dev/sdk/foundations/client/integrations/spotlight/>.
//!
//! Spotlight servers run on the developer's machine over plain HTTP, so this uses a small
//! HTTP/1.1 client on `std::net` instead of the HTTP transports, which live in the `sentry` crate
//! behind features.

use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use url::Url;

use crate::{Envelope, Transport};

/// How many envelopes can wait for the Spotlight thread before new ones are dropped.
const CHANNEL_CAPACITY: usize = 30;
/// How long to wait to connect to, write to, or read from the Spotlight server.
const IO_TIMEOUT: Duration = Duration::from_secs(5);
/// The first and the longest pause after a failed send, during which envelopes are dropped.
const MIN_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(60);

/// Where to post envelopes: an `http` URL, path and query kept as given.
///
/// A `sentry local` session URL, such as `http://localhost:8969/stream/<id>`, carries the
/// session in its path, so the path must not change.
#[derive(Clone, Debug)]
pub(crate) struct SpotlightEndpoint {
    url: String,
    host: String,
    port: u16,
    path_and_query: String,
}

impl SpotlightEndpoint {
    pub(crate) fn parse(url: &str) -> Result<Self, String> {
        let parsed = Url::parse(url).map_err(|err| err.to_string())?;
        if parsed.scheme() != "http" {
            return Err(format!(
                "only http URLs are supported, not {}",
                parsed.scheme()
            ));
        }
        let host = parsed
            .host_str()
            .ok_or_else(|| "the URL has no host".to_owned())?
            // `Url` keeps the brackets of an IPv6 host, which `ToSocketAddrs` doesn't accept.
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned();
        let port = parsed.port_or_known_default().unwrap_or(80);
        let mut path_and_query = parsed.path().to_owned();
        if let Some(query) = parsed.query() {
            path_and_query.push('?');
            path_and_query.push_str(query);
        }
        Ok(Self {
            url: url.to_owned(),
            host,
            port,
            path_and_query,
        })
    }

    /// Posts one serialized envelope and checks for a 2xx response.
    fn post(&self, body: &[u8]) -> io::Result<()> {
        let mut stream = self.connect()?;
        stream.set_read_timeout(Some(IO_TIMEOUT))?;
        stream.set_write_timeout(Some(IO_TIMEOUT))?;

        let host_header = if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        };
        let head = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/x-sentry-envelope\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.path_and_query,
            host_header,
            body.len()
        );
        stream.write_all(head.as_bytes())?;
        stream.write_all(body)?;
        stream.flush()?;

        // Only the status line matters, such as `HTTP/1.1 200 OK`.
        let mut response = [0u8; 64];
        let mut read = 0;
        while read < response.len() && !response[..read].contains(&b'\n') {
            match stream.read(&mut response[read..])? {
                0 => break,
                n => read = read.saturating_add(n),
            }
        }
        let status_line = String::from_utf8_lossy(&response[..read]);
        match status_line.split_whitespace().nth(1) {
            Some(status) if status.starts_with('2') => Ok(()),
            Some(status) => Err(io::Error::other(format!("HTTP {status}"))),
            None => Err(io::Error::other("no HTTP response")),
        }
    }

    /// Connects to the first address of the host that accepts, such as `127.0.0.1` when
    /// `localhost` also resolves to `::1` but the server listens only on IPv4.
    fn connect(&self) -> io::Result<TcpStream> {
        let mut last_err = None;
        for addr in (self.host.as_str(), self.port).to_socket_addrs()? {
            match TcpStream::connect_timeout(&addr, IO_TIMEOUT) {
                Ok(stream) => return Ok(stream),
                Err(err) => last_err = Some(err),
            }
        }
        Err(last_err.unwrap_or_else(|| io::Error::other("the host has no address")))
    }
}

enum Task {
    Send(Vec<u8>),
    Flush(SyncSender<()>),
    Shutdown,
}

/// A transport that sends every envelope to the upstream transport, if any, and a copy to
/// Spotlight.
///
/// Spotlight never blocks or changes what goes upstream: copies are posted from a background
/// thread, and dropped when its queue is full or the server is unreachable.
pub(crate) struct SpotlightTransport {
    upstream: Option<Arc<dyn Transport>>,
    sender: SyncSender<Task>,
}

impl SpotlightTransport {
    pub(crate) fn new(endpoint: SpotlightEndpoint, upstream: Option<Arc<dyn Transport>>) -> Self {
        let (sender, receiver) = sync_channel(CHANNEL_CAPACITY);
        // If the thread can't start, `send_envelope` finds the channel closed and drops copies.
        let _ = thread::Builder::new()
            .name("sentry-spotlight".into())
            .spawn(move || run(&endpoint, receiver));
        Self { upstream, sender }
    }

    /// Waits up to `timeout` for the copies queued so far to be posted.
    fn wait_for_spotlight(&self, timeout: Duration) -> bool {
        let (done_tx, done_rx) = sync_channel(1);
        if self.sender.send(Task::Flush(done_tx)).is_err() {
            return false;
        }
        done_rx.recv_timeout(timeout).is_ok()
    }
}

impl Transport for SpotlightTransport {
    fn send_envelope(&self, envelope: Envelope) {
        let mut body = Vec::new();
        if envelope.to_writer(&mut body).is_ok() {
            // A full queue or a stopped thread drops the copy, so Spotlight never blocks.
            let _ = self.sender.try_send(Task::Send(body));
        }
        if let Some(upstream) = &self.upstream {
            upstream.send_envelope(envelope);
        }
    }

    fn flush(&self, timeout: Duration) -> bool {
        let start = Instant::now();
        let upstream = self.upstream.as_ref().is_none_or(|t| t.flush(timeout));
        self.wait_for_spotlight(timeout.saturating_sub(start.elapsed())) && upstream
    }

    fn shutdown(&self, timeout: Duration) -> bool {
        let start = Instant::now();
        let upstream = self.upstream.as_ref().is_none_or(|t| t.shutdown(timeout));
        let spotlight = self.wait_for_spotlight(timeout.saturating_sub(start.elapsed()));
        let _ = self.sender.send(Task::Shutdown);
        spotlight && upstream
    }
}

impl Drop for SpotlightTransport {
    fn drop(&mut self) {
        let _ = self.sender.try_send(Task::Shutdown);
    }
}

/// The Spotlight thread: posts each copy, and after a failure drops copies for a while.
///
/// The first failure of an outage is logged; later ones aren't, so an app that runs without a
/// Spotlight server doesn't log once per envelope.
fn run(endpoint: &SpotlightEndpoint, receiver: Receiver<Task>) {
    let mut backoff = MIN_BACKOFF;
    let mut paused_until: Option<Instant> = None;
    let mut logged = false;

    for task in receiver {
        match task {
            Task::Send(body) => {
                if paused_until.is_some_and(|until| Instant::now() < until) {
                    continue;
                }
                match endpoint.post(&body) {
                    Ok(()) => {
                        backoff = MIN_BACKOFF;
                        paused_until = None;
                        logged = false;
                    }
                    Err(err) => {
                        if !logged {
                            eprintln!(
                                "[sentry] Could not send to Spotlight at {}: {err}",
                                endpoint.url
                            );
                            logged = true;
                        }
                        paused_until = Instant::now().checked_add(backoff);
                        backoff = backoff.saturating_mul(2).min(MAX_BACKOFF);
                    }
                }
            }
            Task::Flush(done) => {
                let _ = done.send(());
            }
            Task::Shutdown => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::Mutex;

    use super::*;
    use crate::protocol::{EnvelopeItem, Event};

    /// The request line and body of each request a test server got.
    type Requests = Arc<Mutex<Vec<(String, String)>>>;

    /// An HTTP server that answers `responses` requests with 200 and records them.
    fn spawn_server(responses: usize) -> (u16, Requests) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        thread::spawn(move || {
            for stream in listener.incoming().take(responses) {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                let mut content_length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        content_length = value.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; content_length];
                reader.read_exact(&mut body).unwrap();
                recorded.lock().unwrap().push((
                    request_line.trim_end().to_owned(),
                    String::from_utf8(body).unwrap(),
                ));
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                    .unwrap();
            }
        });
        (port, requests)
    }

    fn event_envelope(message: &str) -> Envelope {
        let mut envelope = Envelope::new();
        envelope.add_item(EnvelopeItem::Event(Box::new(Event {
            message: Some(message.to_owned()),
            ..Default::default()
        })));
        envelope
    }

    #[test]
    fn posts_to_the_url_path() {
        let (port, requests) = spawn_server(1);
        let endpoint =
            SpotlightEndpoint::parse(&format!("http://localhost:{port}/stream/abc123")).unwrap();
        let transport = SpotlightTransport::new(endpoint, None);

        transport.send_envelope(event_envelope("hello spotlight"));
        assert!(transport.flush(Duration::from_secs(5)));

        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].0, "POST /stream/abc123 HTTP/1.1");
        assert!(requests[0].1.contains("hello spotlight"));
    }

    #[test]
    fn forwards_to_upstream() {
        let (port, _requests) = spawn_server(1);
        let upstream = crate::test::TestTransport::new();
        let endpoint =
            SpotlightEndpoint::parse(&format!("http://127.0.0.1:{port}/stream")).unwrap();
        let transport = SpotlightTransport::new(endpoint, Some(upstream.clone()));

        transport.send_envelope(event_envelope("to both"));
        assert!(transport.flush(Duration::from_secs(5)));

        assert_eq!(upstream.fetch_and_clear_envelopes().len(), 1);
    }

    #[test]
    fn unreachable_server_does_not_block() {
        // Bind and drop a listener to get a port that refuses connections.
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let endpoint =
            SpotlightEndpoint::parse(&format!("http://127.0.0.1:{port}/stream")).unwrap();
        let transport = SpotlightTransport::new(endpoint, None);

        for _ in 0..100 {
            transport.send_envelope(event_envelope("dropped"));
        }
        assert!(transport.flush(Duration::from_secs(5)));
    }

    #[test]
    fn rejects_non_http_urls() {
        assert!(SpotlightEndpoint::parse("https://localhost:8969/stream").is_err());
        assert!(SpotlightEndpoint::parse("not a url").is_err());
    }

    #[test]
    fn keeps_path_and_query() {
        let endpoint = SpotlightEndpoint::parse("http://[::1]:9000/stream/abc?x=1").unwrap();
        assert_eq!(endpoint.host, "::1");
        assert_eq!(endpoint.port, 9000);
        assert_eq!(endpoint.path_and_query, "/stream/abc?x=1");

        let endpoint = SpotlightEndpoint::parse("http://localhost/stream").unwrap();
        assert_eq!(endpoint.port, 80);
    }
}
