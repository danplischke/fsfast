//! G7, H12, H16 and I13 against `h2::server`: our connection over an
//! in-memory stream to an HTTP/2 implementation that is not ours.

use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use fsfast_http_proto::Method;
use fsfast_http_proto::h2::conn::{Config, Connection, Event};
use fsfast_http_proto::h2::frame::StreamId;
use fsfast_http_proto::header::{HeaderMap, HeaderName, HeaderValue};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

use crate::support::request;

/// What the server saw of a request.
#[derive(Debug)]
struct Seen {
    method: String,
    uri: String,
    headers: Vec<(String, Vec<u8>)>,
    body: usize,
}

/// Echo every request: its fields back as response fields, `x-status` as a
/// trailer, the content's length as content.
async fn server(io: DuplexStream, seen: tokio::sync::mpsc::UnboundedSender<Seen>) {
    let mut connection = h2::server::Builder::new()
        .max_header_list_size(1 << 20)
        .handshake::<_, Bytes>(io)
        .await
        .unwrap();
    while let Some(accepted) = connection.accept().await {
        let (request, mut respond) = accepted.unwrap();
        let seen = seen.clone();
        tokio::spawn(async move {
            let (parts, mut body) = request.into_parts();
            let mut len = 0;
            while let Some(chunk) = body.data().await {
                let chunk = chunk.unwrap();
                len += chunk.len();
                body.flow_control().release_capacity(chunk.len()).unwrap();
            }
            let mut response = http::Response::new(());
            for (name, value) in &parts.headers {
                response.headers_mut().append(name, value.clone());
            }
            let fields = parts
                .headers
                .iter()
                .map(|(n, v)| (n.to_string(), v.as_bytes().to_vec()))
                .collect();
            seen.send(Seen {
                method: parts.method.to_string(),
                uri: parts.uri.to_string(),
                headers: fields,
                body: len,
            })
            .unwrap();
            let mut send = respond.send_response(response, false).unwrap();
            send.send_data(Bytes::from(len.to_string()), false).unwrap();
            let mut trailers = http::HeaderMap::new();
            trailers.insert("x-end", "1".parse().unwrap());
            send.send_trailers(trailers).unwrap();
        });
    }
}

#[derive(Default, Debug)]
struct Answer {
    status: u16,
    headers: Vec<(String, Vec<u8>)>,
    body: Vec<u8>,
    ended: bool,
}

struct Client {
    conn: Connection,
    io: DuplexStream,
    buf: BytesMut,
    answers: std::collections::HashMap<StreamId, Answer>,
    uploads: Vec<(StreamId, Bytes)>,
}

impl Client {
    async fn write(&mut self) {
        let mut out = BytesMut::new();
        self.conn.take_output(&mut out);
        for (id, content) in &mut self.uploads {
            if content.is_empty() {
                continue;
            }
            while let Some((header, payload)) = self.conn.send_data(*id, content, true).unwrap() {
                out.extend_from_slice(&header);
                out.extend_from_slice(&payload);
                if content.is_empty() {
                    break;
                }
            }
        }
        self.io.write_all(&out).await.unwrap();
    }

    /// Run until every stream of `ids` has ended.
    async fn finish(&mut self, ids: &[StreamId]) {
        while !ids
            .iter()
            .all(|id| self.answers.get(id).is_some_and(|a| a.ended))
        {
            self.write().await;
            let read =
                tokio::time::timeout(Duration::from_secs(5), self.io.read_buf(&mut self.buf));
            let n = read.await.expect("the server went quiet").unwrap();
            assert!(n > 0, "the server closed");
            self.conn.receive(&mut self.buf).unwrap();
            while let Some(event) = self.conn.poll_event() {
                match event {
                    Event::Response {
                        stream,
                        status,
                        headers,
                    } => {
                        let answer = self.answers.entry(stream).or_default();
                        answer.status = status.as_u16();
                        answer.headers = headers
                            .iter()
                            .map(|(n, v)| (n.as_str().to_owned(), v.as_bytes().to_vec()))
                            .collect();
                    }
                    Event::Data { stream, data } => {
                        self.conn.consume(stream, data.len());
                        self.answers
                            .entry(stream)
                            .or_default()
                            .body
                            .extend_from_slice(&data);
                    }
                    Event::End { stream } => {
                        self.answers.entry(stream).or_default().ended = true;
                    }
                    other => panic!("{other:?}"),
                }
            }
        }
    }
}

fn run<F: Future<Output = ()>>(test: F) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            tokio::time::pause();
            test.await;
        });
}

async fn connect() -> (Client, tokio::sync::mpsc::UnboundedReceiver<Seen>) {
    let (io, theirs) = tokio::io::duplex(1 << 24);
    let (seen, received) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(server(theirs, seen));
    let client = Client {
        conn: Connection::new(Config::default(), Instant::now()),
        io,
        buf: BytesMut::new(),
        answers: Default::default(),
        uploads: Vec::new(),
    };
    (client, received)
}

/// A small generator: the same lists on every run.
struct Random(u64);

impl Random {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// Names that repeat, sensitive ones, empty values and long ones.
fn fields(random: &mut Random) -> HeaderMap {
    const NAMES: [&str; 8] = [
        "x-a",
        "x-b",
        "authorization",
        "cookie",
        "user-agent",
        "range",
        "x-amz-date",
        "content-type",
    ];
    let mut map = HeaderMap::new();
    for _ in 0..random.below(8) {
        let name = NAMES[random.below(8) as usize];
        let len = match random.below(10) {
            0 => 0,
            1 => 3000,
            n => n as usize * 4,
        };
        let value: String = (0..len)
            .map(|_| char::from(b'!' + random.below(90) as u8))
            .collect();
        let mut value = HeaderValue::from_str(&value).unwrap();
        value.set_sensitive(random.below(5) == 0);
        map.append(HeaderName::from_bytes(name.as_bytes()).unwrap(), value);
    }
    map
}

/// The values of each name, in their order.
fn by_name(
    fields: impl IntoIterator<Item = (String, Vec<u8>)>,
) -> std::collections::BTreeMap<String, Vec<Vec<u8>>> {
    let mut out: std::collections::BTreeMap<String, Vec<Vec<u8>>> = Default::default();
    for (name, value) in fields {
        out.entry(name).or_default().push(value);
    }
    out
}

// spec: RFC9113:8.2:1
// Plan G7 and H12: h2 decodes what our encoder writes and we what h2's writes,
// over 400 requests on one connection.
#[test]
fn g7_fields_to_h2_and_back() {
    run(async {
        let (mut client, mut seen) = connect().await;
        let mut random = Random(0x9e37_79b9_7f4a_7c15);
        for round in 0..400 {
            let headers = fields(&mut random);
            let id = client
                .conn
                .open(&request(&Method::GET, &headers, true))
                .unwrap();
            client.finish(&[id]).await;
            let want = by_name(
                headers
                    .iter()
                    .map(|(n, v)| (n.as_str().to_owned(), v.as_bytes().to_vec())),
            );
            let got = seen.recv().await.unwrap();
            assert_eq!(got.method, "GET");
            assert_eq!(got.uri, "https://example.com/x");
            assert_eq!(by_name(got.headers), want, "request {round}");
            let answer = client.answers.remove(&id).unwrap();
            assert_eq!(answer.status, 200);
            assert_eq!(by_name(answer.headers), want, "response {round}");
            assert_eq!(answer.body, b"0", "the trailers are dropped");
        }
    });
}

// spec: none
// Plan H12, H16: content beyond every initial window, on several streams at
// once, against h2's own flow control.
#[test]
fn h12_uploads_beyond_the_windows() {
    run(async {
        let (mut client, mut seen) = connect().await;
        let headers = HeaderMap::new();
        let mut ids = Vec::new();
        for i in 1..=4 {
            let id = client
                .conn
                .open(&request(&Method::PUT, &headers, false))
                .unwrap();
            client.uploads.push((id, Bytes::from(vec![7; i * 300_000])));
            ids.push(id);
        }
        client.finish(&ids).await;
        for _ in 0..4 {
            let got = seen.recv().await.unwrap();
            assert_eq!(got.body % 300_000, 0);
        }
        for (i, id) in ids.iter().enumerate() {
            let answer = &client.answers[id];
            assert_eq!(answer.body, ((i + 1) * 300_000).to_string().as_bytes());
        }
    });
}
