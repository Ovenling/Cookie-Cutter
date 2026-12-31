use std::fmt;
use std::io::{self, Read, Write};
use std::str::Utf8Error;

use serde::Serialize;
use serde::de::DeserializeOwned;
use thiserror::Error;

/// Maximum JSON payload size, excluding the four-byte length prefix.
pub const MAX_PAYLOAD_LEN: usize = 64 * 1024;
const HEADER_LEN: usize = size_of::<u32>();

/// The I/O phase in which a frame operation failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IoStage {
    ReadHeader,
    ReadPayload,
    WriteHeader,
    WritePayload,
    Flush,
}

impl fmt::Display for IoStage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::ReadHeader => "reading frame header",
            Self::ReadPayload => "reading frame payload",
            Self::WriteHeader => "writing frame header",
            Self::WritePayload => "writing frame payload",
            Self::Flush => "flushing frame",
        };
        formatter.write_str(name)
    }
}

/// A bounded-frame encoding or decoding failure.
#[derive(Debug, Error)]
pub enum FrameError {
    #[error("peer closed the stream before another frame")]
    EndOfStream,
    #[error("truncated frame header: received {received} of 4 bytes")]
    TruncatedHeader { received: usize },
    #[error("truncated frame payload: received {received} of {expected} bytes")]
    TruncatedPayload { expected: usize, received: usize },
    #[error("frame payload is {length} bytes; maximum is {max}")]
    PayloadTooLarge { length: usize, max: usize },
    #[error("frame payload is not valid UTF-8")]
    InvalidUtf8(#[source] Utf8Error),
    #[error("frame payload is not valid JSON")]
    MalformedJson(#[source] serde_json::Error),
    #[error("could not encode JSON frame")]
    EncodeJson(#[source] serde_json::Error),
    #[error("I/O timed out while {stage}")]
    Timeout { stage: IoStage },
    #[error("I/O failed while {stage}")]
    Io {
        stage: IoStage,
        #[source]
        source: io::Error,
    },
    #[error("peer stopped accepting bytes while {stage}: wrote {written} of {expected}")]
    WriteZero {
        stage: IoStage,
        expected: usize,
        written: usize,
    },
}

/// Encodes one JSON value as a length-prefixed frame.
///
/// # Errors
///
/// Returns [`FrameError`] when JSON encoding fails, the payload exceeds the
/// protocol limit, or the underlying writer cannot accept the complete frame.
pub fn write_frame<W, T>(writer: &mut W, value: &T) -> Result<(), FrameError>
where
    W: Write,
    T: Serialize + ?Sized,
{
    let payload = serde_json::to_vec(value).map_err(FrameError::EncodeJson)?;
    if payload.len() > MAX_PAYLOAD_LEN {
        return Err(FrameError::PayloadTooLarge {
            length: payload.len(),
            max: MAX_PAYLOAD_LEN,
        });
    }

    let length = u32::try_from(payload.len()).map_err(|_| FrameError::PayloadTooLarge {
        length: payload.len(),
        max: MAX_PAYLOAD_LEN,
    })?;
    write_all(writer, &length.to_be_bytes(), IoStage::WriteHeader)?;
    write_all(writer, &payload, IoStage::WritePayload)?;
    writer
        .flush()
        .map_err(|source| map_io(IoStage::Flush, source))?;
    Ok(())
}

/// Reads and decodes one length-prefixed JSON value.
///
/// Socket deadlines are honored through the underlying [`Read`]
/// implementation and reported as [`FrameError::Timeout`].
///
/// # Errors
///
/// Returns [`FrameError`] for truncated, oversized, non-UTF-8, malformed JSON,
/// timed-out, or otherwise failed input.
pub fn read_frame<R, T>(reader: &mut R) -> Result<T, FrameError>
where
    R: Read,
    T: DeserializeOwned,
{
    let mut header = [0_u8; HEADER_LEN];
    read_exact(reader, &mut header, IoStage::ReadHeader)?;

    let raw_length = u32::from_be_bytes(header);
    let length = usize::try_from(raw_length).map_err(|_| FrameError::PayloadTooLarge {
        length: MAX_PAYLOAD_LEN.saturating_add(1),
        max: MAX_PAYLOAD_LEN,
    })?;
    if length > MAX_PAYLOAD_LEN {
        return Err(FrameError::PayloadTooLarge {
            length,
            max: MAX_PAYLOAD_LEN,
        });
    }

    let mut payload = vec![0_u8; length];
    read_exact(reader, &mut payload, IoStage::ReadPayload)?;
    let json = std::str::from_utf8(&payload).map_err(FrameError::InvalidUtf8)?;
    serde_json::from_str(json).map_err(FrameError::MalformedJson)
}

fn read_exact<R: Read>(
    reader: &mut R,
    destination: &mut [u8],
    stage: IoStage,
) -> Result<(), FrameError> {
    let mut received = 0;
    while received < destination.len() {
        match reader.read(&mut destination[received..]) {
            Ok(0) => {
                return match stage {
                    IoStage::ReadHeader if received == 0 => Err(FrameError::EndOfStream),
                    IoStage::ReadHeader => Err(FrameError::TruncatedHeader { received }),
                    IoStage::ReadPayload => Err(FrameError::TruncatedPayload {
                        expected: destination.len(),
                        received,
                    }),
                    _ => unreachable!("read_exact is used only for read stages"),
                };
            }
            Ok(count) => received += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(map_io(stage, error)),
        }
    }
    Ok(())
}

fn write_all<W: Write>(writer: &mut W, source: &[u8], stage: IoStage) -> Result<(), FrameError> {
    let mut written = 0;
    while written < source.len() {
        match writer.write(&source[written..]) {
            Ok(0) => {
                return Err(FrameError::WriteZero {
                    stage,
                    expected: source.len(),
                    written,
                });
            }
            Ok(count) => written += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(map_io(stage, error)),
        }
    }
    Ok(())
}

fn map_io(stage: IoStage, source: io::Error) -> FrameError {
    if matches!(
        source.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    ) {
        FrameError::Timeout { stage }
    } else {
        FrameError::Io { stage, source }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use serde::{Deserialize, Serialize};

    use super::*;

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct Message {
        value: String,
    }

    #[test]
    fn frame_round_trip_uses_a_big_endian_length() {
        let message = Message {
            value: "ready".into(),
        };
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &message).unwrap();

        let expected_length = serde_json::to_vec(&message).unwrap().len();
        assert_eq!(
            u32::from_be_bytes(bytes[..HEADER_LEN].try_into().unwrap()) as usize,
            expected_length
        );
        assert_eq!(
            read_frame::<_, Message>(&mut Cursor::new(bytes)).unwrap(),
            message
        );
    }

    #[test]
    fn exactly_64_kib_is_accepted() {
        let json = format!("\"{}\"", "x".repeat(MAX_PAYLOAD_LEN - 2));
        assert_eq!(json.len(), MAX_PAYLOAD_LEN);
        let mut frame = Vec::with_capacity(HEADER_LEN + json.len());
        frame.extend_from_slice(
            &u32::try_from(MAX_PAYLOAD_LEN)
                .expect("the protocol payload limit fits u32")
                .to_be_bytes(),
        );
        frame.extend_from_slice(json.as_bytes());

        let decoded: String = read_frame(&mut Cursor::new(frame)).unwrap();
        assert_eq!(decoded.len(), MAX_PAYLOAD_LEN - 2);
    }

    #[test]
    fn oversized_incoming_frame_is_rejected_before_payload_read() {
        let frame = u32::try_from(MAX_PAYLOAD_LEN + 1)
            .expect("the oversized test length fits u32")
            .to_be_bytes();
        let error = read_frame::<_, serde_json::Value>(&mut Cursor::new(frame)).unwrap_err();
        assert!(matches!(
            error,
            FrameError::PayloadTooLarge {
                length,
                max: MAX_PAYLOAD_LEN
            } if length == MAX_PAYLOAD_LEN + 1
        ));
    }

    #[test]
    fn oversized_outgoing_frame_is_rejected() {
        let value = "x".repeat(MAX_PAYLOAD_LEN);
        let error = write_frame(&mut Vec::new(), &value).unwrap_err();
        assert!(matches!(error, FrameError::PayloadTooLarge { .. }));
    }

    #[test]
    fn clean_eof_and_truncation_are_distinguished() {
        let clean = read_frame::<_, serde_json::Value>(&mut Cursor::new(Vec::new())).unwrap_err();
        assert!(matches!(clean, FrameError::EndOfStream));

        let header = read_frame::<_, serde_json::Value>(&mut Cursor::new(vec![0, 0])).unwrap_err();
        assert!(matches!(
            header,
            FrameError::TruncatedHeader { received: 2 }
        ));

        let mut payload = Vec::from(5_u32.to_be_bytes());
        payload.extend_from_slice(b"{}x");
        let payload_error =
            read_frame::<_, serde_json::Value>(&mut Cursor::new(payload)).unwrap_err();
        assert!(matches!(
            payload_error,
            FrameError::TruncatedPayload {
                expected: 5,
                received: 3
            }
        ));
    }

    #[test]
    fn invalid_utf8_and_malformed_json_are_distinguished() {
        let mut invalid_utf8 = Vec::from(1_u32.to_be_bytes());
        invalid_utf8.push(0xff);
        let utf8_error =
            read_frame::<_, serde_json::Value>(&mut Cursor::new(invalid_utf8)).unwrap_err();
        assert!(matches!(utf8_error, FrameError::InvalidUtf8(_)));

        let mut invalid_json = Vec::from(1_u32.to_be_bytes());
        invalid_json.push(b'{');
        let json_error =
            read_frame::<_, serde_json::Value>(&mut Cursor::new(invalid_json)).unwrap_err();
        assert!(matches!(json_error, FrameError::MalformedJson(_)));
    }

    #[test]
    fn timed_out_reads_have_a_stable_classification() {
        struct TimedOutReader;

        impl Read for TimedOutReader {
            fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::TimedOut, "test timeout"))
            }
        }

        let error = read_frame::<_, serde_json::Value>(&mut TimedOutReader).unwrap_err();
        assert!(matches!(
            error,
            FrameError::Timeout {
                stage: IoStage::ReadHeader
            }
        ));
    }

    #[test]
    fn interrupted_reads_are_retried() {
        struct InterruptedOnce {
            bytes: Cursor<Vec<u8>>,
            interrupted: bool,
        }

        impl Read for InterruptedOnce {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                if !self.interrupted {
                    self.interrupted = true;
                    return Err(io::Error::from(io::ErrorKind::Interrupted));
                }
                self.bytes.read(buffer)
            }
        }

        let mut frame = Vec::new();
        write_frame(&mut frame, &42_u32).unwrap();
        let mut reader = InterruptedOnce {
            bytes: Cursor::new(frame),
            interrupted: false,
        };
        assert_eq!(read_frame::<_, u32>(&mut reader).unwrap(), 42);
    }
}
