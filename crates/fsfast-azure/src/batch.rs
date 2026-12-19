//! Deleting many blobs with the Blob Batch operation: up to 256 `Delete
//! Blob` requests in one.
//!
//! ```text
//! POST /container?restype=container&comp=batch
//! Content-Type: multipart/mixed; boundary=batch_...
//!
//! --batch_...
//! Content-Type: application/http
//! Content-Transfer-Encoding: binary
//! Content-ID: 0
//!
//! DELETE /container/blob0 HTTP/1.1
//! x-ms-date: ...
//! Authorization: ...
//! Content-Length: 0
//!
//! --batch_...--
//! ```
//!
//! Each part is authorized like a request of its own, except that it has no
//! `x-ms-version`. The reply is 202 with one HTTP response per part, matched
//! by `Content-ID`.
//!
//! * One batch per container, because a SAS of a container may only be used
//!   for a batch of that container.
//! * A batch needs the permission to *write*, which deleting does not. Where
//!   it is refused, the blobs are deleted one by one, then and later.
//! * Only "deleted" and "not found" are taken from the reply. Any other blob
//!   is deleted again with a request of its own, which retries what is worth
//!   retrying and has the complete error.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;

use fsfast_core::{Detail, Error, ErrorKind, Result};
use fsfast_engine::retry::retry_with_stats;
use fsfast_engine::stats::OpKind;
use fsfast_http_transport::Method;
use futures::{StreamExt, stream};

use crate::AzureBlobFileSystem;
use crate::auth::token::copy_error;
use crate::client::Query;
use crate::path::split_path;

/// The service's limit for one batch.
const MAX_PARTS: usize = 256;
/// The service's limit is 4 MB. Only very long names get there.
const MAX_BODY: usize = 4_000_000;
/// It needs not be unique: the parts are encoded and have no such line.
const BOUNDARY: &str = "batch_5d0c0a1e-6f5b-4c57-9b0e-0f2c8f6e7a11";

/// The answer for one blob: `None` if it is to be deleted on its own.
type Answer = Option<Result<()>>;

impl AzureBlobFileSystem {
    /// Delete files, in any order; one result for each path.
    pub(crate) async fn delete_files(&self, paths: &[&str]) -> Vec<Result<()>> {
        let conc = self.sh.cfg.max_concurrency.max(1);
        let mut answers: Vec<Answer> = paths.iter().map(|_| None).collect();

        let mut containers: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (i, path) in paths.iter().enumerate() {
            let p = split_path(path, self.sh.cfg.version_aware);
            if !p.blob.is_empty() {
                containers.entry(p.container).or_default().push(i);
            }
        }
        let mut batches = Vec::new();
        for (container, files) in containers {
            for chunk in files.chunks(MAX_PARTS) {
                // A batch of one is only a longer way to say the same.
                if chunk.len() > 1 {
                    let files: Vec<(usize, &str)> = chunk.iter().map(|&i| (i, paths[i])).collect();
                    batches.push(self.delete_batch(container, files));
                }
            }
        }
        let batches: Vec<_> = stream::iter(batches).buffer_unordered(conc).collect().await;
        for (i, answer) in batches.into_iter().flatten() {
            answers[i] = answer;
        }

        let mut left = Vec::new();
        for (i, path) in paths.iter().copied().enumerate() {
            if answers[i].is_none() {
                left.push(async move { (i, self.rm_file_impl(path).await) });
            }
        }
        let left: Vec<_> = stream::iter(left).buffer_unordered(conc).collect().await;
        for (i, result) in left {
            answers[i] = Some(result);
        }
        answers.into_iter().flatten().collect()
    }

    /// Delete up to [`MAX_PARTS`] files of one container with one request.
    /// The number of each file comes back with its answer.
    async fn delete_batch(
        &self,
        container: &str,
        files: Vec<(usize, &str)>,
    ) -> Vec<(usize, Answer)> {
        let none = || files.iter().map(|&(i, _)| (i, None)).collect();
        let client = &self.sh.client;
        if client.cred.is_anonymous() || client.no_batch.load(Ordering::Relaxed) {
            return none();
        }
        // Whether an earlier attempt may have deleted something.
        let mut repeated = false;
        let sent = &files;
        let attempt = || {
            let repeated = std::mem::replace(&mut repeated, true);
            async move { Ok((self.send_batch(container, sent).await?, repeated)) }
        };
        let replies = retry_with_stats(client.http.retry_policy(), client.http.stats(), attempt);
        let (replies, repeated) = match replies.await {
            Ok(replies) => replies,
            Err(e) => {
                let status = e.http_status();
                if matches!(status, Some(403 | 405 | 409 | 501)) {
                    tracing::debug!("no batches for this account or credential: {e}");
                    client.no_batch.store(true, Ordering::Relaxed);
                } else if !matches!(status, Some(400 | 404)) {
                    // The service cannot be reached or is failing; more
                    // requests do not help.
                    return files
                        .iter()
                        .map(|&(i, path)| (i, Some(Err(copy_error(&e).with_path(path)))))
                        .collect();
                }
                return none();
            }
        };
        let mut answers: Vec<(usize, Answer)> = none();
        for reply in replies {
            let Some((_, answer)) = answers.get_mut(reply.part) else {
                continue;
            };
            *answer = match reply.status {
                202 => Some(Ok(())),
                // Deleted by the attempt whose reply was lost.
                404 if repeated => Some(Ok(())),
                404 => {
                    let mut e =
                        Error::not_found(files[reply.part].1).with_detail(Detail::Http(404));
                    if let Some(code) = reply.code {
                        e = e.with_detail(Detail::Code(code));
                    }
                    Some(Err(e))
                }
                _ => None,
            };
        }
        answers
    }

    async fn send_batch(&self, container: &str, files: &[(usize, &str)]) -> Result<Vec<PartReply>> {
        let client = &self.sh.client;
        let mut body = String::new();
        for (i, (_, path)) in files.iter().enumerate() {
            let part = match self.delete_part(path).await {
                Ok(part) => part,
                // Its path cannot be sent: left out, so it gets no reply.
                Err(e) if e.kind() == ErrorKind::InvalidInput => continue,
                // No token: there would be none for the others either.
                Err(e) => return Err(e),
            };
            if body.len() + part.len() < MAX_BODY - 1000 {
                body.push_str(&format!(
                    "--{BOUNDARY}\r\nContent-Type: application/http\r\n\
                     Content-Transfer-Encoding: binary\r\nContent-ID: {i}\r\n\r\n{part}\r\n"
                ));
            }
        }
        if body.is_empty() {
            return Ok(Vec::new());
        }
        body.push_str(&format!("--{BOUNDARY}--\r\n"));
        let query = Query::new()
            .with("restype", "container")
            .with("comp", "batch");
        let req = client
            .request(Method::POST, &client.container_url(container), &query)?
            .op(OpKind::Delete)
            .path(container.to_owned())
            .body(bytes::Bytes::from(body))
            .try_header(
                "content-type",
                &format!("multipart/mixed; boundary={BOUNDARY}"),
            )?;
        let (head, body) = client.send_body(req).await?;
        Ok(part_replies(
            head.header("content-type").unwrap_or(""),
            &String::from_utf8_lossy(&body),
        ))
    }

    /// A `Delete Blob` request as a part of a batch.
    async fn delete_part(&self, path: &str) -> Result<String> {
        let client = &self.sh.client;
        let p = split_path(path, self.sh.cfg.version_aware);
        let query = Query::new().with_opt("versionid", p.version_id);
        let url = client.blob_url(p.container, p.blob);
        let mut req = client.request(Method::DELETE, &url, &query)?;
        client.cred.sign(&mut req, 0).await?;
        let mut part = format!("DELETE {}", req.url().path());
        if let Some(query) = req.url().query() {
            part.push('?');
            part.push_str(query);
        }
        part.push_str(" HTTP/1.1\r\n");
        for (name, value) in req.headers() {
            let value = value
                .to_str()
                .map_err(|_| Error::invalid_input("a header that is not text"))?;
            part.push_str(&format!("{name}: {value}\r\n"));
        }
        part.push_str("Content-Length: 0\r\n\r\n");
        Ok(part)
    }
}

/// The response to one part.
#[derive(Debug, PartialEq, Eq)]
struct PartReply {
    /// Its `Content-ID`.
    part: usize,
    status: u16,
    /// `x-ms-error-code`.
    code: Option<String>,
}

/// The responses in the body of a batch's reply. What is not understood is
/// left out.
fn part_replies(content_type: &str, body: &str) -> Vec<PartReply> {
    let Some((_, boundary)) = content_type.split_once("boundary=") else {
        return Vec::new();
    };
    let boundary = boundary.split(';').next().unwrap_or("").trim();
    let delimiter = format!("--{}", boundary.trim_matches('"'));
    let reply = |part: &str| {
        let (head, response) = part.split_once("HTTP/1.1 ")?;
        Some(PartReply {
            part: field(head, "content-id")?.parse().ok()?,
            status: response.get(..3)?.parse().ok()?,
            code: field(response, "x-ms-error-code").map(str::to_owned),
        })
    };
    body.split(&delimiter).filter_map(reply).collect()
}

fn field<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim().eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: none
    // The sample response of the Blob Batch documentation, with other ids
    // and in another order.
    #[test]
    fn the_documented_reply() {
        let body = "--batchresponse_66925647\r\nContent-Type: application/http\r\n\
            Content-ID: 2\r\n\r\nHTTP/1.1 404 The specified blob does not exist.\r\n\
            x-ms-error-code: BlobNotFound\r\nContent-Length: 10\r\n\r\n<?xml ?>..\r\n\
            --batchresponse_66925647\r\nContent-Type: application/http\r\n\
            content-id: 0\r\n\r\nHTTP/1.1 202 Accepted\r\n\
            x-ms-delete-type-permanent: true\r\n\r\n--batchresponse_66925647--\r\n0";
        let want = [(2, 404, Some("BlobNotFound".to_owned())), (0, 202, None)];
        let want = want.map(|(part, status, code)| PartReply { part, status, code });
        for quote in ["", "\""] {
            let head = format!("multipart/mixed; boundary={quote}batchresponse_66925647{quote}");
            assert_eq!(part_replies(&head, body), want);
        }
        // Without an id nothing is known about any blob.
        let refused = "--b\r\n\r\nHTTP/1.1 400 Bad\r\n\r\n--b--";
        assert_eq!(part_replies("multipart/mixed; boundary=b", refused), []);
        assert_eq!(part_replies("text/plain", body), []);
    }
}
