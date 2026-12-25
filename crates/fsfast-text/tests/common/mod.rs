//! Shared by the JSON tests.

use std::fmt::Write as _;

/// The body of a `GET b/{bucket}/o` answer with `n` objects, about 1 KiB
/// each, indented as the service does by default. The fields are those the
/// `fsfast-gcs` backend documents for the object resource (`info.rs`); the
/// page is made here, not recorded from the service.
pub fn gcs_page(n: u64) -> String {
    let mut out = String::from(
        "{\n  \"kind\": \"storage#objects\",\n  \"nextPageToken\": \"CjN3YXJlaG91c2UvZXZlbnRzL3BhcnQtMDA5OTkucGFycXVldA==\",\n  \"items\": [",
    );
    for i in 0..n {
        let sep = if i == 0 { "" } else { "," };
        let bucket = "analytics-prod-eu";
        let generation = 1_780_272_123_000_000 + i * 7_919;
        let name = format!("warehouse/events/year=2026/month=12/part-{i:05}.snappy.parquet");
        let path = name.replace('/', "%2F").replace('=', "%3D");
        let (size, hash) = (
            (1 << 20) | (i * 104_729),
            i.wrapping_mul(0x9E37_79B9_7F4A_7C15),
        );
        write!(
            out,
            r#"{sep}
    {{
      "kind": "storage#object",
      "id": "{bucket}/{name}/{generation}",
      "selfLink": "https://www.googleapis.com/storage/v1/b/{bucket}/o/{path}",
      "mediaLink": "https://storage.googleapis.com/download/storage/v1/b/{bucket}/o/{path}?generation={generation}&alt=media",
      "name": "{name}",
      "bucket": "{bucket}",
      "generation": "{generation}",
      "metageneration": "1",
      "contentType": "application/octet-stream",
      "storageClass": "STANDARD",
      "size": "{size}",
      "md5Hash": "{hash:022x}==",
      "crc32c": "{:06x}==",
      "etag": "CJ{:010x}EAE=",
      "timeCreated": "2026-11-24T19:16:54.877Z",
      "updated": "2026-11-24T19:16:54.877Z",
      "timeStorageClassUpdated": "2026-11-24T19:16:54.877Z",
      "metadata": {{
        "writer": "spark-3.5",
        "note": "stage \"final\""
      }}
    }}"#,
            hash >> 40,
            hash >> 24,
        )
        .unwrap();
    }
    out.push_str("\n  ]\n}\n");
    out
}
