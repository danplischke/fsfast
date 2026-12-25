//! What each frame of the server does.

use bytes::{Bytes, BytesMut};

use super::message::Received;
use super::types::{Event, Failure, FailureKind, Violation, limits};
use super::{Block, Connection, ConnectionError};
use crate::h2::frame::{
    ErrorCode, Frame, HEADER_LEN, MAX_WINDOW, Scope, Settings, StreamId, write_ping,
    write_rst_stream, write_settings_ack,
};
use crate::hpack::ListSize;

/// An error of the whole connection.
type Fatal = (ErrorCode, Violation);

/// The state of a stream as far as a frame for it cares.
#[derive(PartialEq)]
enum State {
    /// Never used: a frame for it is an error (RFC 9113, 5.1).
    Idle,
    /// Open or half-closed.
    Active,
    Closed,
}

const STATE: Fatal = (ErrorCode::PROTOCOL_ERROR, Violation::State);
const INTERLEAVED: Fatal = (ErrorCode::PROTOCOL_ERROR, Violation::FieldBlock);

impl Connection {
    /// Take the server's frames out of `buf`, which holds what arrived and is
    /// not taken yet; between calls the caller only appends to it.
    ///
    /// Reading stops while [`limits::MAX_CONTROL_QUEUE`] answers wait for
    /// [`Connection::take_output`]: `Ok(true)` says so, and frames may be
    /// left in `buf`. After an error every call returns it.
    pub fn receive(&mut self, buf: &mut BytesMut) -> Result<bool, ConnectionError> {
        loop {
            if let Some(error) = self.failed {
                return Err(error);
            }
            if self.control >= limits::MAX_CONTROL_QUEUE {
                return Ok(true);
            }
            if !self.got_settings && !self.check_preface(buf) {
                continue;
            }
            let step = match self.decoder.decode(buf) {
                Ok(None) => return Ok(false),
                Ok(Some(frame)) => self.frame(frame),
                Err(error) => match error.scope {
                    Scope::Connection => Err((error.code, Violation::Frame(error.fault))),
                    Scope::Stream(id) => {
                        self.stream_frame_error(id, error.code, Violation::Frame(error.fault))
                    }
                },
            };
            if let Err((code, violation)) = step {
                self.fail(code, violation);
            }
        }
    }

    /// The server's first frame must be its `SETTINGS`. A peer that sends
    /// something else does not speak HTTP/2 and gets no `GOAWAY` (RFC 9113,
    /// 3.4). `false` if the connection ended for it.
    fn check_preface(&mut self, buf: &BytesMut) -> bool {
        let Some(&[_, _, _, kind, flags, a, b, c, d]) = buf.first_chunk::<HEADER_LEN>() else {
            return true;
        };
        if kind == 4 && flags & 1 == 0 && u32::from_be_bytes([a, b, c, d]) & MAX_WINDOW == 0 {
            return true;
        }
        self.end(ConnectionError::Local {
            code: ErrorCode::PROTOCOL_ERROR,
            violation: Violation::Preface,
        });
        false
    }

    fn state(&self, id: StreamId) -> State {
        let n = id.get();
        if n.is_multiple_of(2) || n >= self.next_id || n < (self.config.first_stream_id | 1) {
            State::Idle
        } else if self.streams.get(&n).is_some_and(|s| !s.closed()) {
            State::Active
        } else {
            State::Closed
        }
    }

    fn frame(&mut self, frame: Frame) -> Result<(), Fatal> {
        if let Some(block) = &self.block {
            let continues =
                matches!(frame, Frame::Continuation { stream, .. } if stream == block.stream);
            if !continues {
                return Err(INTERLEAVED);
            }
        }
        match frame {
            Frame::Data {
                stream,
                end_stream,
                data,
                flow_len,
            } => self.data(stream, end_stream, data, flow_len),
            Frame::Headers {
                stream,
                end_stream,
                end_headers,
                fragment,
            } => self.headers(stream, end_stream, end_headers, fragment),
            Frame::Continuation {
                stream,
                end_headers,
                fragment,
            } => self.continuation(stream, end_headers, &fragment),
            Frame::Priority { .. } | Frame::Unknown { .. } => self.spend(),
            Frame::RstStream { stream, code } => {
                self.http1_required |= code == ErrorCode::HTTP_1_1_REQUIRED;
                self.reset_by_server(stream, code)
            }
            Frame::Settings(settings) => self.settings(&settings),
            Frame::SettingsAck => self.settings_ack(),
            Frame::Ping {
                ack: false,
                payload,
            } => {
                if self.ping_acks >= limits::MAX_UNWRITTEN_ACKS {
                    return Err(CALM_ACKS);
                }
                self.ping_acks += 1;
                self.control += 1;
                write_ping(true, payload, &mut self.out);
                Ok(())
            }
            Frame::Ping { ack: true, payload } => {
                if self.ping.is_some_and(|(sent, _)| sent == payload) {
                    self.ping = None;
                }
                Ok(())
            }
            Frame::GoAway {
                last_stream, code, ..
            } => {
                self.goaway(last_stream.map_or(0, StreamId::get), code);
                Ok(())
            }
            Frame::WindowUpdate { stream, increment } => self.window_update(stream, increment),
        }
    }

    /// One frame that does no work.
    fn spend(&mut self) -> Result<(), Fatal> {
        self.allowance = self
            .allowance
            .checked_sub(1)
            .ok_or((ErrorCode::ENHANCE_YOUR_CALM, Violation::Useless))?;
        Ok(())
    }

    /// Work was done.
    fn refill(&mut self, n: u32) {
        self.allowance = self.allowance.saturating_add(n).min(limits::ALLOWANCE);
    }

    /// A frame for a closed stream that a peer may send before it knows.
    fn late(&mut self, id: StreamId) -> Result<(), Fatal> {
        if let Some(reset) = self.resets.get_mut(id.get())
            && reset.free > 0
        {
            reset.free -= 1;
            return Ok(());
        }
        self.spend()
    }

    /// Send a `RST_STREAM` for the server's error, and count it.
    fn error_reset(&mut self, id: StreamId, code: ErrorCode) -> Result<(), Fatal> {
        if self.error_resets >= limits::MAX_ERROR_RESETS {
            return Err((ErrorCode::ENHANCE_YOUR_CALM, Violation::ResetFlood));
        }
        self.error_resets += 1;
        self.control += 1;
        write_rst_stream(id, code, &mut self.out);
        Ok(())
    }

    /// A stream error (RFC 9113, 5.4.2): reset the stream and fail its
    /// request.
    fn stream_error(
        &mut self,
        id: StreamId,
        code: ErrorCode,
        violation: Violation,
    ) -> Result<(), Fatal> {
        self.error_reset(id, code)?;
        let (window, answered) = self
            .streams
            .get(&id.get())
            .map_or((0, false), |s| (s.recv_window, s.remote_closed));
        self.resets.insert(id.get(), window);
        self.forget(id);
        // A response that is complete stays what it was.
        self.events.push_back(if answered {
            Event::StopSending { stream: id }
        } else {
            Event::Failed {
                stream: id,
                failure: Failure {
                    kind: FailureKind::Local { code, violation },
                    unprocessed: false,
                },
            }
        });
        Ok(())
    }

    fn stream_frame_error(
        &mut self,
        id: StreamId,
        code: ErrorCode,
        violation: Violation,
    ) -> Result<(), Fatal> {
        // Inside a field block no other frame may stand, and an idle stream
        // cannot be reset.
        if self.block.is_some() || self.state(id) == State::Idle {
            return Err((code, violation));
        }
        if self.state(id) == State::Active {
            self.stream_error(id, code, violation)
        } else {
            self.spend()
        }
    }

    fn data(
        &mut self,
        id: StreamId,
        end_stream: bool,
        data: Bytes,
        flow_len: u32,
    ) -> Result<(), Fatal> {
        let flow = i64::from(flow_len);
        if flow > self.recv_window {
            return Err((ErrorCode::FLOW_CONTROL_ERROR, Violation::FlowControl));
        }
        self.recv_window -= flow;
        match self.state(id) {
            State::Idle => return Err(STATE),
            State::Closed => {
                self.consumed += u64::from(flow_len);
                if let Some(reset) = self.resets.get_mut(id.get()) {
                    if flow <= reset.window {
                        reset.window -= flow;
                        return Ok(());
                    }
                    return self.spend();
                }
                self.spend()?;
                self.resets.insert(id.get(), 0);
                return self.error_reset(id, ErrorCode::STREAM_CLOSED);
            }
            State::Active => {}
        }
        let Some(stream) = self.streams.get_mut(&id.get()) else {
            return Ok(());
        };
        let len = data.len() as u64;
        stream.received = stream.received.saturating_add(len);
        let refused = if stream.remote_closed {
            Some((ErrorCode::STREAM_CLOSED, Violation::State))
        } else if !stream.response {
            Some(malformed("DATA before HEADERS"))
        } else if flow > stream.recv_window {
            Some((ErrorCode::FLOW_CONTROL_ERROR, Violation::FlowControl))
        } else if stream.expected.is_some_and(|n| stream.received > n) {
            Some(malformed("more content than content-length"))
        } else {
            None
        };
        if let Some((code, violation)) = refused {
            self.consumed += u64::from(flow_len);
            return self.stream_error(id, code, violation);
        }
        stream.recv_window -= flow;
        // Padding is never handed out, so it is taken at once.
        let padding = u64::from(flow_len).saturating_sub(len);
        stream.consumed += padding;
        self.consumed += padding;
        let small = !end_stream && !data.is_empty() && data.len() < limits::SMALL_DATA;
        // Below 256.
        let cost = if small {
            (limits::SMALL_DATA - data.len()) as u32
        } else {
            0
        };
        stream.deliver(len, cost);
        self.small_cost += u64::from(cost);
        let most = limits::SMALL_DATA_FLOOR.max(u64::from(self.config.connection_window / 2));
        if self.small_cost > most {
            return Err((ErrorCode::ENHANCE_YOUR_CALM, Violation::SmallData));
        }
        if !data.is_empty() {
            let data = if data.len() < limits::COPY_BELOW {
                Bytes::copy_from_slice(&data)
            } else {
                data
            };
            self.events.push_back(Event::Data { stream: id, data });
        } else if !end_stream {
            self.spend()?;
        }
        self.data_octets += len;
        let per = u64::from(limits::REFILL_DATA_OCTETS);
        let n = self.data_octets / per;
        self.data_octets %= per;
        self.refill(u32::try_from(n).unwrap_or(u32::MAX));
        if end_stream {
            self.remote_end(id)
        } else {
            self.stream_credit(id);
            Ok(())
        }
    }

    /// The server's `END_STREAM`.
    fn remote_end(&mut self, id: StreamId) -> Result<(), Fatal> {
        let Some(stream) = self.streams.get_mut(&id.get()) else {
            return Ok(());
        };
        if stream.expected.is_some_and(|n| stream.received != n) {
            let (code, violation) = malformed("less content than content-length");
            return self.stream_error(id, code, violation);
        }
        stream.remote_closed = true;
        if stream.local_closed {
            self.active -= 1;
            if stream.unconsumed == 0 {
                self.streams.remove(&id.get());
            }
        }
        self.events.push_back(Event::End { stream: id });
        self.refill(limits::REFILL_PER_RESPONSE);
        Ok(())
    }

    fn headers(
        &mut self,
        stream: StreamId,
        end_stream: bool,
        end_headers: bool,
        fragment: Bytes,
    ) -> Result<(), Fatal> {
        if self.state(stream) == State::Idle {
            return Err(STATE);
        }
        if end_headers {
            return self.field_block(stream, end_stream, fragment);
        }
        if fragment.is_empty() {
            self.spend()?;
        }
        self.block = Some(Block {
            stream,
            end_stream,
            octets: BytesMut::from(fragment.as_ref()),
            continuations: 0,
        });
        Ok(())
    }

    fn continuation(
        &mut self,
        stream: StreamId,
        end_headers: bool,
        fragment: &Bytes,
    ) -> Result<(), Fatal> {
        // One without a block, or for another stream.
        let Some(mut block) = self.block.take().filter(|b| b.stream == stream) else {
            return Err(INTERLEAVED);
        };
        block.continuations += 1;
        if block.continuations > limits::MAX_CONTINUATIONS
            || block.octets.len() + fragment.len() > limits::MAX_FIELD_BLOCK
        {
            return Err((ErrorCode::ENHANCE_YOUR_CALM, Violation::FieldBlockSize));
        }
        if fragment.is_empty() && !end_headers {
            self.spend()?;
        }
        block.octets.extend_from_slice(fragment);
        if end_headers {
            self.field_block(block.stream, block.end_stream, block.octets.freeze())
        } else {
            self.block = Some(block);
            Ok(())
        }
    }

    /// A complete field block. It is decoded whatever becomes of it, so that
    /// the two tables stay in step (RFC 9113, 4.3).
    fn field_block(&mut self, id: StreamId, end_stream: bool, block: Bytes) -> Result<(), Fatal> {
        let mut received = Received::default();
        let list = self
            .hpack_in
            .decode(&block, |field| received.field(field))
            .map_err(|e| (ErrorCode::COMPRESSION_ERROR, Violation::Compression(e)))?;
        if self.state(id) == State::Closed {
            if self.resets.get_mut(id.get()).is_some() {
                return self.late(id);
            }
            self.spend()?;
            self.resets.insert(id.get(), 0);
            return self.error_reset(id, ErrorCode::STREAM_CLOSED);
        }
        let Some(stream) = self.streams.get_mut(&id.get()) else {
            return Ok(());
        };
        if stream.remote_closed {
            return self.stream_error(id, ErrorCode::STREAM_CLOSED, Violation::State);
        }
        if list == ListSize::TooLarge {
            return self.stream_error(id, ErrorCode::PROTOCOL_ERROR, Violation::HeaderListSize);
        }
        if stream.response {
            // Trailers, which are dropped.
            let checked = if end_stream {
                received.trailers()
            } else {
                Err(Violation::Malformed("a second HEADERS without END_STREAM"))
            };
            return match checked {
                Ok(()) => self.remote_end(id),
                Err(violation) => self.stream_error(id, ErrorCode::PROTOCOL_ERROR, violation),
            };
        }
        let head_request = stream.head_request;
        let status = match received.head() {
            Ok(status) => status,
            Err(violation) => {
                return self.stream_error(id, ErrorCode::PROTOCOL_ERROR, violation);
            }
        };
        if status.is_informational() {
            return self.interim(id, end_stream);
        }
        let expected = match received.expected(status, head_request) {
            // A malformed response is not handed out (RFC 9113, 8.1.1).
            Ok(Some(n)) if end_stream && n != 0 => {
                Err(Violation::Malformed("less content than content-length"))
            }
            other => other,
        };
        match expected {
            Ok(expected) => {
                if let Some(stream) = self.streams.get_mut(&id.get()) {
                    stream.response = true;
                    stream.expected = expected;
                }
                self.events.push_back(Event::Response {
                    stream: id,
                    status,
                    headers: received.headers,
                });
                if end_stream {
                    self.remote_end(id)
                } else {
                    Ok(())
                }
            }
            Err(violation) => self.stream_error(id, ErrorCode::PROTOCOL_ERROR, violation),
        }
    }

    /// A 1xx response: read and dropped, a 101 too, as today (plan, O16
    /// line 12).
    fn interim(&mut self, id: StreamId, end: bool) -> Result<(), Fatal> {
        let Some(stream) = self.streams.get_mut(&id.get()) else {
            return Ok(());
        };
        stream.interims += 1;
        let violation = if end {
            Violation::Malformed("END_STREAM on a 1xx response")
        } else if stream.interims > limits::MAX_INTERIM {
            Violation::InterimResponses
        } else {
            return Ok(());
        };
        self.stream_error(id, ErrorCode::PROTOCOL_ERROR, violation)
    }

    fn reset_by_server(&mut self, id: StreamId, code: ErrorCode) -> Result<(), Fatal> {
        match self.state(id) {
            State::Idle => return Err(STATE),
            State::Closed => return self.late(id),
            State::Active => {}
        }
        let Some(stream) = self.streams.get_mut(&id.get()) else {
            return Ok(());
        };
        if stream.remote_closed {
            // The response is complete and stays (RFC 9113, 8.1).
            stream.local_closed = true;
            self.active -= 1;
            if stream.unconsumed == 0 {
                self.streams.remove(&id.get());
            }
            self.events.push_back(Event::StopSending { stream: id });
            return Ok(());
        }
        let unprocessed =
            code == ErrorCode::REFUSED_STREAM && !stream.response && stream.interims == 0;
        self.forget(id);
        self.events.push_back(Event::Failed {
            stream: id,
            failure: Failure {
                kind: FailureKind::Reset(code),
                unprocessed,
            },
        });
        Ok(())
    }

    fn goaway(&mut self, last: u32, code: ErrorCode) {
        self.http1_required |= code == ErrorCode::HTTP_1_1_REQUIRED;
        // A later GOAWAY may only name an earlier stream.
        let last = self.goaway.map_or(last, |(before, _)| before.min(last));
        self.goaway = Some((last, code));
        let mut above: Vec<u32> = self
            .streams
            .iter()
            .filter(|(id, s)| **id > last && !s.closed())
            .map(|(id, _)| *id)
            .collect();
        above.sort_unstable();
        for n in above {
            let (Some(id), Some(stream)) = (StreamId::new(n), self.streams.get_mut(&n)) else {
                continue;
            };
            if stream.remote_closed {
                stream.local_closed = true;
                self.active -= 1;
                if stream.unconsumed == 0 {
                    self.streams.remove(&n);
                }
                self.events.push_back(Event::StopSending { stream: id });
                continue;
            }
            let unprocessed = !stream.response && stream.interims == 0;
            self.resets.insert(n, stream.recv_window);
            self.forget(id);
            self.events.push_back(Event::Failed {
                stream: id,
                failure: Failure {
                    kind: FailureKind::GoAway(code),
                    unprocessed,
                },
            });
        }
    }

    fn settings(&mut self, settings: &Settings) -> Result<(), Fatal> {
        if self.settings_acks >= limits::MAX_UNWRITTEN_ACKS {
            return Err(CALM_ACKS);
        }
        if let Some(size) = settings.header_table_size {
            // The next block we encode says so, and it follows this
            // acknowledgement in the output.
            self.hpack_out.set_peer_max_table_size(size);
        }
        if let Some(window) = settings.initial_window_size {
            let delta = i64::from(window) - i64::from(self.peer_window);
            self.peer_window = window;
            for stream in self.streams.values_mut() {
                stream.send_window += delta;
                if !stream.local_closed && stream.send_window > i64::from(MAX_WINDOW) {
                    return Err((ErrorCode::FLOW_CONTROL_ERROR, Violation::WindowOverflow));
                }
            }
        }
        if let Some(size) = settings.max_frame_size {
            self.peer_frame = size;
        }
        if let Some(streams) = settings.max_concurrent_streams {
            self.peer_streams = Some(streams);
        }
        self.got_settings = true;
        self.settings_acks += 1;
        self.control += 1;
        write_settings_ack(&mut self.out);
        Ok(())
    }

    fn settings_ack(&mut self) -> Result<(), Fatal> {
        if !self.awaiting_ack {
            return Err(STATE);
        }
        self.awaiting_ack = false;
        self.settings_deadline = None;
        self.hpack_in
            .set_max_table_size(self.config.header_table_size);
        Ok(())
    }

    fn window_update(&mut self, stream: Option<StreamId>, increment: u32) -> Result<(), Fatal> {
        let max = i64::from(MAX_WINDOW);
        let Some(id) = stream else {
            self.send_window += i64::from(increment);
            return if self.send_window > max {
                Err((ErrorCode::FLOW_CONTROL_ERROR, Violation::WindowOverflow))
            } else {
                Ok(())
            };
        };
        match self.state(id) {
            State::Idle => Err(STATE),
            State::Closed => self.late(id),
            State::Active => {
                let Some(stream) = self.streams.get_mut(&id.get()) else {
                    return Ok(());
                };
                stream.send_window += i64::from(increment);
                if stream.send_window > max {
                    self.stream_error(id, ErrorCode::FLOW_CONTROL_ERROR, Violation::WindowOverflow)
                } else {
                    Ok(())
                }
            }
        }
    }
}

const CALM_ACKS: Fatal = (ErrorCode::ENHANCE_YOUR_CALM, Violation::Acknowledgements);

fn malformed(what: &'static str) -> Fatal {
    (ErrorCode::PROTOCOL_ERROR, Violation::Malformed(what))
}
