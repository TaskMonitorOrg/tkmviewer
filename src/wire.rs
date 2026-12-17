// SPDX-License-Identifier: GPL-3.0-or-later

//! Envelope framing used by LibTaskMonitor's EnvelopeWriter / EnvelopeReader.
//!
//! A frame is `varint32(N) | N bytes of Envelope | padding`, and is exactly
//! `N + 8` bytes long: the writer reserves 8 bytes for the header but only
//! writes the varint into it, so the body follows the varint directly and the
//! tail is padding. Readers must skip to `N + 8` and never parse the padding.
//!
//! Every message travels inside an [`Envelope`] whose `mesg` is a
//! `google.protobuf.Any`; [`pack`] and [`unpack`] convert between typed
//! messages and `Any`.
//!
//! # See also
//! - LibTaskMonitor `EnvelopeWriter` / `EnvelopeReader`:
//!   <https://github.com/TaskMonitorOrg/libtaskmonitor>
//! - Protobuf varint encoding:
//!   <https://protobuf.dev/programming-guides/encoding/#varints>
//! - `Any` type URLs: <https://protobuf.dev/programming-guides/proto3/#any>

use prost::Message;
use prost_types::Any;

use crate::proto::{Envelope, Recipient, collector, logger, monitor};

/// Bytes reserved for the frame header (`sizeof(uint64_t)` in C++).
pub const HEADER_RESERVED: usize = 8;
/// LibTaskMonitor's `GAsyncBufferSize`; larger envelopes are refused.
pub const MAX_ENVELOPE: usize = 524_288;

/// Type URL prefix [`pack`] writes, as the C++ `Any::PackFrom` does.
const TYPE_URL_PREFIX: &str = "type.googleapis.com/";

/// Errors from framing and from packing or unpacking messages.
#[derive(Debug)]
pub enum WireError {
    /// The envelope is larger than [`MAX_ENVELOPE`] bytes (size given).
    TooLarge(usize),
    /// The frame length varint is longer than 5 bytes.
    BadVarint,
    /// The bytes don't decode as the expected protobuf message.
    Decode(prost::DecodeError),
    /// An `Any` holds a different message type than requested.
    UnexpectedType {
        /// Fully-qualified name that was asked for.
        expected: &'static str,
        /// Type URL found in the `Any`.
        got: String,
    },
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WireError::TooLarge(n) => write!(f, "envelope of {n} bytes exceeds {MAX_ENVELOPE}"),
            WireError::BadVarint => write!(f, "malformed frame length"),
            WireError::Decode(e) => write!(f, "protobuf decode error: {e}"),
            WireError::UnexpectedType { expected, got } => {
                write!(f, "expected Any of {expected}, got {got}")
            }
        }
    }
}

impl std::error::Error for WireError {}

impl From<prost::DecodeError> for WireError {
    fn from(e: prost::DecodeError) -> Self {
        WireError::Decode(e)
    }
}

/// Fully-qualified protobuf name for each message we pack or unpack.
///
/// prost doesn't generate these names, so [`pack`] and [`unpack`] get them
/// from this trait; the `type_names!` macro below implements it for every
/// message the viewer or the mock device exchanges.
pub trait TypeName {
    /// Name as in the .proto file, e.g. `"tkm.msg.monitor.Data"`.
    const NAME: &'static str;
}

/// Implements [`TypeName`] for a list of `type => "proto.name"` pairs.
macro_rules! type_names {
    ($($t:ty => $n:literal),* $(,)?) => { $(impl TypeName for $t { const NAME: &'static str = $n; })* };
}

type_names! {
    collector::Descriptor => "tkm.msg.collector.Descriptor",
    collector::Request => "tkm.msg.collector.Request",
    collector::Message => "tkm.msg.collector.Message",
    monitor::Message => "tkm.msg.monitor.Message",
    monitor::SessionInfo => "tkm.msg.monitor.SessionInfo",
    monitor::Status => "tkm.msg.monitor.Status",
    monitor::Data => "tkm.msg.monitor.Data",
    monitor::ProcAcct => "tkm.msg.monitor.ProcAcct",
    monitor::ProcInfo => "tkm.msg.monitor.ProcInfo",
    monitor::ProcEvent => "tkm.msg.monitor.ProcEvent",
    monitor::ContextInfo => "tkm.msg.monitor.ContextInfo",
    monitor::SysProcStat => "tkm.msg.monitor.SysProcStat",
    monitor::SysProcPressure => "tkm.msg.monitor.SysProcPressure",
    monitor::SysProcMemInfo => "tkm.msg.monitor.SysProcMemInfo",
    monitor::SysProcDiskStats => "tkm.msg.monitor.SysProcDiskStats",
    monitor::SysProcBuddyInfo => "tkm.msg.monitor.SysProcBuddyInfo",
    monitor::SysProcWireless => "tkm.msg.monitor.SysProcWireless",
    monitor::SysProcVmStat => "tkm.msg.monitor.SysProcVMStat",
    monitor::LogPackage => "tkm.msg.monitor.LogPackage",
    collector::Status => "tkm.msg.collector.Status",
    logger::LogPackage => "tkm.msg.logger.LogPackage",
    logger::LogEntry => "tkm.msg.logger.LogEntry",
}

/// Packs a message into an `Any`.
///
/// # Arguments
/// * `m` - The message to encode.
///
/// # Returns
/// An `Any` with type URL `type.googleapis.com/<NAME>` and the encoded bytes.
pub fn pack<M: Message + TypeName>(m: &M) -> Any {
    Any {
        type_url: format!("{TYPE_URL_PREFIX}{}", M::NAME),
        value: m.encode_to_vec(),
    }
}

/// Unpacks an `Any` into the message type `M`.
///
/// Only the part of the type URL after the last `/` is compared, so any
/// prefix is accepted.
///
/// # Arguments
/// * `any` - The packed message.
///
/// # Returns
/// The decoded message.
///
/// # Errors
/// [`WireError::UnexpectedType`] when the `Any` holds another type,
/// [`WireError::Decode`] when the bytes don't decode.
pub fn unpack<M: Message + TypeName + Default>(any: &Any) -> Result<M, WireError> {
    // Accept any prefix, match on the fully-qualified name after the last '/'.
    let name = any.type_url.rsplit('/').next().unwrap_or("");
    if name != M::NAME {
        return Err(WireError::UnexpectedType {
            expected: M::NAME,
            got: any.type_url.clone(),
        });
    }
    Ok(M::decode(any.value.as_slice())?)
}

/// Envelope from this viewer (a Collector) to the device (Monitor).
///
/// # Arguments
/// * `m` - Message to send, usually a `collector::Request`.
///
/// # Returns
/// The envelope with origin `Collector`, target `Monitor` and `m` packed.
pub fn to_monitor<M: Message + TypeName>(m: &M) -> Envelope {
    Envelope {
        origin: Recipient::Collector as i32,
        target: Recipient::Monitor as i32,
        mesg: Some(pack(m)),
    }
}

/// Envelope from a device (Monitor) to a collector; used by the mock device.
///
/// # Arguments
/// * `m` - Message to send, usually a `monitor::Message`.
///
/// # Returns
/// The envelope with origin `Monitor`, target `Collector` and `m` packed.
pub fn to_collector<M: Message + TypeName>(m: &M) -> Envelope {
    Envelope {
        origin: Recipient::Monitor as i32,
        target: Recipient::Collector as i32,
        mesg: Some(pack(m)),
    }
}

/// Encodes one envelope as a complete `N + 8` byte frame.
///
/// # Arguments
/// * `env` - The envelope to send.
///
/// # Returns
/// The frame: varint length, envelope bytes, zero padding up to `N + 8`.
///
/// # Errors
/// [`WireError::TooLarge`] when the envelope exceeds [`MAX_ENVELOPE`].
pub fn encode_frame(env: &Envelope) -> Result<Vec<u8>, WireError> {
    let n = env.encoded_len();
    if n > MAX_ENVELOPE || n > u32::MAX as usize {
        return Err(WireError::TooLarge(n));
    }
    let mut buf = Vec::with_capacity(n + HEADER_RESERVED);
    prost::encoding::encode_varint(n as u64, &mut buf);
    env.encode(&mut buf).expect("Vec has capacity");
    buf.resize(n + HEADER_RESERVED, 0);
    Ok(buf)
}

/// Incremental frame decoder for a TCP byte stream.
///
/// Feed received bytes with [`push`](Self::push), then call
/// [`next_envelope`](Self::next_envelope) until it returns `Ok(None)`.
#[derive(Default)]
pub struct FrameDecoder {
    /// Received bytes not yet consumed by a complete frame.
    buf: Vec<u8>,
}

impl FrameDecoder {
    /// Creates an empty decoder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends bytes read from the socket.
    ///
    /// # Arguments
    /// * `data` - Bytes in stream order; frames may be split or coalesced
    ///   in any way.
    pub fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    /// Bytes currently buffered and not yet consumed.
    pub fn pending(&self) -> usize {
        self.buf.len()
    }

    /// Takes the next complete envelope from the buffer.
    ///
    /// # Returns
    /// `Ok(Some(envelope))`, or `Ok(None)` if more bytes are needed.
    ///
    /// # Errors
    /// [`WireError::BadVarint`] or [`WireError::TooLarge`] for a bad header,
    /// [`WireError::Decode`] for a bad body. The stream can't be resynced
    /// after an error, so the caller should drop the connection.
    pub fn next_envelope(&mut self) -> Result<Option<Envelope>, WireError> {
        let Some((n, varint_len)) = read_varint32(&self.buf)? else {
            return Ok(None);
        };
        if n > MAX_ENVELOPE {
            return Err(WireError::TooLarge(n));
        }
        let frame_len = n + HEADER_RESERVED;
        if self.buf.len() < frame_len.max(varint_len + n) {
            return Ok(None);
        }
        let env = Envelope::decode(&self.buf[varint_len..varint_len + n])?;
        self.buf.drain(..frame_len.max(varint_len + n));
        Ok(Some(env))
    }
}

/// Parses a protobuf varint32 at the start of `b`.
///
/// # Arguments
/// * `b` - Buffered stream bytes.
///
/// # Returns
/// `Ok(Some((value, bytes_used)))`, or `Ok(None)` if `b` ends inside the
/// varint.
///
/// # Errors
/// [`WireError::BadVarint`] if no terminating byte appears in 5 bytes.
fn read_varint32(b: &[u8]) -> Result<Option<(usize, usize)>, WireError> {
    let mut value: u64 = 0;
    for (i, byte) in b.iter().enumerate().take(5) {
        value |= ((byte & 0x7f) as u64) << (7 * i);
        if byte & 0x80 == 0 {
            return Ok(Some((value as u32 as usize, i + 1)));
        }
    }
    if b.len() >= 5 {
        Err(WireError::BadVarint)
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(t: collector::request::Type) -> Envelope {
        to_monitor(&collector::Request {
            id: format!("{t:?}"),
            r#type: t as i32,
            data: None,
        })
    }

    #[test]
    fn frame_is_n_plus_8() {
        let env = request(collector::request::Type::StartCollecting);
        let f = encode_frame(&env).unwrap();
        assert_eq!(f.len(), env.encoded_len() + 8);
        assert_eq!(f[0] as usize, env.encoded_len());
    }

    #[test]
    fn roundtrip_split_and_coalesced() {
        let a = request(collector::request::Type::CreateSession);
        let b = request(collector::request::Type::KeepAlive);
        let mut bytes = encode_frame(&a).unwrap();
        bytes.extend(encode_frame(&b).unwrap());
        // Feed one byte at a time.
        let mut d = FrameDecoder::new();
        let mut out = vec![];
        for byte in &bytes {
            d.push(std::slice::from_ref(byte));
            while let Some(e) = d.next_envelope().unwrap() {
                out.push(e);
            }
        }
        assert_eq!(out, vec![a, b]);
        assert_eq!(d.pending(), 0);
    }

    #[test]
    fn large_frame_uses_multibyte_varint() {
        let info = monitor::ProcInfo {
            entry: (0..2000)
                .map(|i| monitor::ProcInfoEntry {
                    comm: format!("proc{i}"),
                    pid: i,
                    ..Default::default()
                })
                .collect(),
        };
        let env = to_collector(&info);
        let f = encode_frame(&env).unwrap();
        let mut d = FrameDecoder::new();
        d.push(&f);
        let got = d.next_envelope().unwrap().unwrap();
        let back: monitor::ProcInfo = unpack(got.mesg.as_ref().unwrap()).unwrap();
        assert_eq!(back.entry.len(), 2000);
    }

    #[test]
    fn unpack_checks_type() {
        let any = pack(&monitor::Status::default());
        assert!(unpack::<monitor::Data>(&any).is_err());
        assert!(unpack::<monitor::Status>(&any).is_ok());
    }
}
