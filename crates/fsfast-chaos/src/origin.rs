//! An in-process HTTP origin for the HTTP backend: GET and HEAD with single
//! `Range` support, PUT that stores a body only once it arrived complete
//! (atomic, like a real origin writing to a temp file and renaming), and
//! `If-None-Match: *` for create-only uploads. It runs behind the proxy
//! like the emulators do.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use parking_lot::Mutex;

/// A running origin; stops when dropped.
pub struct Origin {
    /// Where it listens.
    pub addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Origin {
    fn drop(&mut self) {
        self.task.abort();
    }
}

type Store = Arc<Mutex<HashMap<String, Bytes>>>;

impl Origin {
    /// Start an origin on an ephemeral loopback port.
    pub async fn start() -> std::io::Result<Origin> {
        let store: Store = Arc::default();
        let app = Router::new().fallback(move |req: Request| {
            let store = store.clone();
            async move { serve(&store, req).await }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Origin { addr, task })
    }
}

async fn serve(store: &Store, req: Request) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_owned();
    let headers = req.headers().clone();
    match method {
        Method::PUT | Method::POST => {
            // A body cut off by the network is not stored.
            let Ok(body) = axum::body::to_bytes(req.into_body(), 1 << 30).await else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            let mut st = store.lock();
            if headers
                .get(header::IF_NONE_MATCH)
                .is_some_and(|v| v == "*")
                && st.contains_key(&path)
            {
                return StatusCode::PRECONDITION_FAILED.into_response();
            }
            let created = st.insert(path, body).is_none();
            if created {
                StatusCode::CREATED.into_response()
            } else {
                StatusCode::NO_CONTENT.into_response()
            }
        }
        Method::DELETE => match store.lock().remove(&path) {
            Some(_) => StatusCode::NO_CONTENT.into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        },
        Method::GET | Method::HEAD => {
            let Some(data) = store.lock().get(&path).cloned() else {
                return StatusCode::NOT_FOUND.into_response();
            };
            let len = data.len() as u64;
            let range = headers
                .get(header::RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("bytes="))
                .and_then(|v| v.split_once('-'))
                .map(|(a, b)| (a.to_owned(), b.to_owned()));
            let (status, body, extra) = match range {
                None => (StatusCode::OK, data, None),
                Some((a, b)) => {
                    let (start, end) = if a.is_empty() {
                        let n: u64 = b.parse().unwrap_or(0);
                        (len.saturating_sub(n), len.saturating_sub(1))
                    } else {
                        let start: u64 = a.parse().unwrap_or(0);
                        let end = if b.is_empty() {
                            len.saturating_sub(1)
                        } else {
                            b.parse::<u64>().unwrap_or(0).min(len.saturating_sub(1))
                        };
                        (start, end)
                    };
                    if start >= len || end < start {
                        let mut r = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
                        r.headers_mut().insert(
                            header::CONTENT_RANGE,
                            format!("bytes */{len}").parse().unwrap(),
                        );
                        return r;
                    }
                    (
                        StatusCode::PARTIAL_CONTENT,
                        data.slice(start as usize..=end as usize),
                        Some(format!("bytes {start}-{end}/{len}")),
                    )
                }
            };
            let n = body.len();
            let mut r = Response::new(if method == Method::HEAD {
                Body::empty()
            } else {
                Body::from(body)
            });
            *r.status_mut() = status;
            let h = r.headers_mut();
            h.insert(header::CONTENT_LENGTH, n.into());
            h.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
            h.insert(
                header::CONTENT_TYPE,
                "application/octet-stream".parse().unwrap(),
            );
            if let Some(cr) = extra {
                h.insert(header::CONTENT_RANGE, cr.parse().unwrap());
            }
            r
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}
