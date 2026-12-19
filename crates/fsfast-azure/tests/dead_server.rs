//! Uploads to a server that takes everything and never answers.

use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use bytes::Bytes;
use fsfast_azure::AzureBlobFileSystem;
use fsfast_azure::connstr::DEVSTORE_ACCOUNT_KEY;
use fsfast_core::{ErrorKind, FileSystem, Options, Value, WriteOptions};

const MIB: usize = 1 << 20;

async fn dead_server() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().fallback(async |req: Request<Body>| {
        let _ = to_bytes(req.into_body(), usize::MAX).await;
        std::future::pending::<()>().await;
    });
    tokio::spawn(async move { axum::serve(listener, app).await });
    base
}

// spec: none
// Found by the chaos tests of GCS: the read timeout was extended by 1 s for
// each 64 KiB of an upload's body.
#[tokio::test]
async fn uploads_give_up_after_the_read_timeout() {
    let host = format!("{}/devstoreaccount1", dead_server().await);
    let mut options = Options::new();
    options.insert("account_name".into(), "devstoreaccount1".into());
    options.insert("account_key".into(), DEVSTORE_ACCOUNT_KEY.into());
    options.insert("account_host".into(), host.as_str().into());
    options.insert("blocksize".into(), Value::Int(8 * MIB as i64));
    options.insert("read_timeout".into(), Value::Int(1));
    options.insert("max_retries".into(), Value::Int(1));
    let fs = AzureBlobFileSystem::from_options(options).unwrap();

    let write = WriteOptions::default();
    let whole = fs.pipe_file("c/whole", Bytes::from(vec![1; 8 * MIB]), &write);
    let stream = async {
        let mut file = fs.open_write("c/stream", &write).await?;
        file.write(Bytes::from(vec![1; 20 * MIB])).await?;
        file.close().await
    };
    // The allowance was 128 s for each attempt.
    let both = async { tokio::join!(whole, stream) };
    let (whole, stream) = tokio::time::timeout(Duration::from_secs(40), both)
        .await
        .expect("the read timeout applies");
    assert_eq!(whole.unwrap_err().kind(), ErrorKind::Timeout);
    assert_eq!(stream.unwrap_err().kind(), ErrorKind::Timeout);
}
