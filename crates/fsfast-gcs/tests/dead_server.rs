//! Uploads to a server that takes everything and never answers.

use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, Response};
use bytes::Bytes;
use fsfast_core::{ErrorKind, FileSystem, Options, Value, WriteOptions};
use fsfast_gcs::{GCSFileSystem, GcsEnv};

const MIB: usize = 1 << 20;

/// Only the start of an upload session is answered.
async fn dead_server() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let session = format!("{base}/session");
    let app = Router::new().fallback(move |req: Request<Body>| {
        let session = session.clone();
        async move {
            let starts = req.uri().query().unwrap_or("").contains("resumable");
            let _ = to_bytes(req.into_body(), usize::MAX).await;
            if !starts {
                std::future::pending::<()>().await;
            }
            Response::builder()
                .header("location", session)
                .body(Body::empty())
                .unwrap()
        }
    });
    tokio::spawn(async move { axum::serve(listener, app).await });
    base
}

// spec: none
// Found by the chaos tests: an upload of 8 MiB had not failed after 150 s
// with a read timeout of 10 s, because the timeout was extended by 1 s for
// each 64 KiB of the body.
#[tokio::test]
async fn uploads_give_up_after_the_read_timeout() {
    let mut options = Options::new();
    options.insert("endpoint_url".into(), dead_server().await.as_str().into());
    options.insert("token".into(), "anon".into());
    options.insert("upload_chunk_size".into(), Value::Int(8 * MIB as i64));
    options.insert("read_timeout".into(), Value::Int(1));
    options.insert("max_retries".into(), Value::Int(1));
    options.insert("retry_base_delay".into(), Value::Float(0.01));
    let fs = GCSFileSystem::from_options_with_env(options, GcsEnv::default()).unwrap();

    let write = WriteOptions::default();
    let whole = fs.pipe_file("b/whole", Bytes::from(vec![1; 8 * MIB]), &write);
    let stream = async {
        let mut file = fs.open_write("b/stream", &write).await?;
        file.write(Bytes::from(vec![1; 20 * MIB])).await?;
        file.close().await
    };
    // Two attempts of 1 s each, and questions about the session's state; the
    // allowance was 128 s for each attempt.
    let both = async { tokio::join!(whole, stream) };
    let (whole, stream) = tokio::time::timeout(Duration::from_secs(40), both)
        .await
        .expect("the read timeout applies");
    assert_eq!(whole.unwrap_err().kind(), ErrorKind::Timeout);
    assert_eq!(stream.unwrap_err().kind(), ErrorKind::Timeout);
}
