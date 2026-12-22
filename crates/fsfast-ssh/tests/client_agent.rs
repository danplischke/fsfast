//! [`AgentClient`] against a scripted agent over `tokio::io::duplex`: what
//! a real agent does not do on demand. The protocol has no request
//! numbers, so a connection whose last answer was not read must not be
//! used again.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::future::Future;
use std::task::{Context, Waker};

use fsfast_ssh::agent::{MAX_REPLY_LEN, msg};
use fsfast_ssh::client::{AgentClient, AgentError};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

fn framed(body: &[u8]) -> Vec<u8> {
    let mut out = (body.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(body);
    out
}

/// `SSH_AGENT_SIGN_RESPONSE` with `signature`.
fn sign_response(signature: &[u8]) -> Vec<u8> {
    let mut body = vec![msg::SIGN_RESPONSE];
    body.extend_from_slice(&(signature.len() as u32).to_be_bytes());
    body.extend_from_slice(signature);
    framed(&body)
}

/// Reads one request of the client; its body.
async fn request(agent: &mut DuplexStream) -> Vec<u8> {
    let mut header = [0u8; 4];
    agent.read_exact(&mut header).await.unwrap();
    let mut body = vec![0; u32::from_be_bytes(header) as usize];
    agent.read_exact(&mut body).await.unwrap();
    body
}

// spec: none
// Code review 2026-12-22, item H. A signature request whose future is
// dropped after the request was written (a timeout around the
// authentication) leaves its answer on the stream; the next request on
// the same `AgentClient` read it as its own: the signature of another
// request, over other data. The draft has no request numbers
// (draft-ietf-sshm-ssh-agent, section 3: replies come in the order of the
// requests), so the connection is not used again.
#[tokio::test]
async fn a_cancelled_request_poisons_the_connection() {
    let (ours, mut agent) = tokio::io::duplex(1 << 16);
    let mut client = AgentClient::from_stream(ours);
    assert!(!client.is_poisoned());
    {
        // Polled once: the request is written, the answer is not there.
        let mut cx = Context::from_waker(Waker::noop());
        let first = std::pin::pin!(client.sign(b"key one", b"data one", 0));
        assert!(first.poll(&mut cx).is_pending());
    }
    // The agent answers the request it got.
    let got = request(&mut agent).await;
    assert_eq!(got[0], msg::SIGN_REQUEST);
    agent
        .write_all(&sign_response(b"signature over data one"))
        .await
        .unwrap();

    // The next request does not get that answer, and is not even sent.
    assert!(client.is_poisoned());
    let second = client.sign(b"key two", b"data two", 0).await;
    assert!(matches!(second, Err(AgentError::Poisoned)), "{second:?}");
    let listing = client.identities().await;
    assert!(matches!(listing, Err(AgentError::Poisoned)), "{listing:?}");
    drop(client);
    let mut rest = Vec::new();
    agent.read_to_end(&mut rest).await.unwrap();
    assert_eq!(rest, b"", "a request was written to a poisoned connection");
}

// spec: none
// Code review 2026-12-22, item H: an answer that is longer than
// `MAX_REPLY_LEN` is not read, so the stream stands in the middle of it;
// an answer of another type may belong to another request. Both end the
// use of the connection.
#[tokio::test]
async fn an_answer_that_cannot_be_the_requests_poisons_the_connection() {
    // Too long.
    let (ours, mut agent) = tokio::io::duplex(1 << 16);
    let mut client = AgentClient::from_stream(ours);
    let serve = tokio::spawn(async move {
        request(&mut agent).await;
        let mut reply = ((MAX_REPLY_LEN + 1) as u32).to_be_bytes().to_vec();
        reply.push(msg::SIGN_RESPONSE);
        agent.write_all(&reply).await.unwrap();
        agent
    });
    let first = client.sign(b"key", b"data", 0).await;
    assert!(matches!(first, Err(AgentError::Protocol(_))), "{first:?}");
    assert!(client.is_poisoned());
    let second = client.sign(b"key", b"data", 0).await;
    assert!(matches!(second, Err(AgentError::Poisoned)), "{second:?}");
    drop(serve.await.unwrap());

    // A list of keys where a signature was asked for.
    let (ours, mut agent) = tokio::io::duplex(1 << 16);
    let mut client = AgentClient::from_stream(ours);
    let serve = tokio::spawn(async move {
        request(&mut agent).await;
        let reply = framed(&[msg::IDENTITIES_ANSWER, 0, 0, 0, 0]);
        agent.write_all(&reply).await.unwrap();
        agent
    });
    let first = client.sign(b"key", b"data", 0).await;
    assert!(matches!(first, Err(AgentError::Protocol(_))), "{first:?}");
    let second = client.identities().await;
    assert!(matches!(second, Err(AgentError::Poisoned)), "{second:?}");
    drop(serve.await.unwrap());
}

// spec: none
// Code review 2026-12-22, item H, the other side: a request that was
// answered, also with SSH_AGENT_FAILURE, leaves the connection usable
// ("clients of the agent SHOULD be prepared to fail gracefully if any
// operation is refused", tested with a real agent in agent_openssh.rs).
#[tokio::test]
async fn answered_requests_leave_the_connection_usable() {
    let (ours, mut agent) = tokio::io::duplex(1 << 16);
    let mut client = AgentClient::from_stream(ours);
    let serve = tokio::spawn(async move {
        request(&mut agent).await;
        agent.write_all(&framed(&[msg::FAILURE])).await.unwrap();
        request(&mut agent).await;
        agent.write_all(&sign_response(b"second")).await.unwrap();
        request(&mut agent).await;
        let reply = framed(&[msg::IDENTITIES_ANSWER, 0, 0, 0, 0]);
        agent.write_all(&reply).await.unwrap();
    });
    let refused = client.sign(b"key one", b"data", 0).await;
    assert!(matches!(refused, Err(AgentError::Refused)), "{refused:?}");
    assert!(!client.is_poisoned());
    assert_eq!(
        client.sign(b"key two", b"data", 0).await.unwrap(),
        b"second"
    );
    assert_eq!(client.identities().await.unwrap(), []);
    assert!(!client.is_poisoned());
    serve.await.unwrap();
}
