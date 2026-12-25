//! The parameters of a `SETTINGS` frame (RFC 9113, section 6.5).

use super::{ErrorCode, Fault, FrameError, MAX_WINDOW, MaxFrameSize, Scope};

const HEADER_TABLE_SIZE: u16 = 0x1;
const ENABLE_PUSH: u16 = 0x2;
const MAX_CONCURRENT_STREAMS: u16 = 0x3;
const INITIAL_WINDOW_SIZE: u16 = 0x4;
const MAX_FRAME_SIZE: u16 = 0x5;
const MAX_HEADER_LIST_SIZE: u16 = 0x6;

/// Octets of one parameter: identifier and value.
pub(super) const ENTRY_LEN: usize = 6;

/// The parameters of one `SETTINGS` frame; `None` for one it does not hold.
/// Of a parameter given twice the last value stands, and unknown identifiers
/// are not kept.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Settings {
    /// `SETTINGS_HEADER_TABLE_SIZE`
    pub header_table_size: Option<u32>,
    /// `SETTINGS_ENABLE_PUSH = 0`. The value 1 is refused from a server, and
    /// a client that refuses `PUSH_PROMISE` never sends it.
    pub push_disabled: bool,
    /// `SETTINGS_MAX_CONCURRENT_STREAMS`
    pub max_concurrent_streams: Option<u32>,
    /// `SETTINGS_INITIAL_WINDOW_SIZE`, at most 2^31-1.
    pub initial_window_size: Option<u32>,
    /// `SETTINGS_MAX_FRAME_SIZE`
    pub max_frame_size: Option<MaxFrameSize>,
    /// `SETTINGS_MAX_HEADER_LIST_SIZE`
    pub max_header_list_size: Option<u32>,
}

impl Settings {
    /// Take in one parameter as a server sent it.
    pub(super) fn apply(&mut self, id: u16, value: u32) -> Result<(), FrameError> {
        let refuse = |code| {
            Err(FrameError {
                scope: Scope::Connection,
                code,
                fault: Fault::SettingValue,
            })
        };
        match id {
            HEADER_TABLE_SIZE => self.header_table_size = Some(value),
            ENABLE_PUSH if value == 0 => self.push_disabled = true,
            ENABLE_PUSH => return refuse(ErrorCode::PROTOCOL_ERROR),
            MAX_CONCURRENT_STREAMS => self.max_concurrent_streams = Some(value),
            INITIAL_WINDOW_SIZE if value <= MAX_WINDOW => self.initial_window_size = Some(value),
            INITIAL_WINDOW_SIZE => return refuse(ErrorCode::FLOW_CONTROL_ERROR),
            MAX_FRAME_SIZE => match MaxFrameSize::new(value) {
                Some(size) => self.max_frame_size = Some(size),
                None => return refuse(ErrorCode::PROTOCOL_ERROR),
            },
            MAX_HEADER_LIST_SIZE => self.max_header_list_size = Some(value),
            _ => {}
        }
        Ok(())
    }

    /// The parameters that are set, in the order of their identifiers.
    pub(super) fn entries(&self) -> impl Iterator<Item = (u16, u32)> {
        [
            (HEADER_TABLE_SIZE, self.header_table_size),
            (ENABLE_PUSH, self.push_disabled.then_some(0)),
            (MAX_CONCURRENT_STREAMS, self.max_concurrent_streams),
            (INITIAL_WINDOW_SIZE, self.initial_window_size),
            (MAX_FRAME_SIZE, self.max_frame_size.map(MaxFrameSize::get)),
            (MAX_HEADER_LIST_SIZE, self.max_header_list_size),
        ]
        .into_iter()
        .filter_map(|(id, value)| Some((id, value?)))
    }
}
