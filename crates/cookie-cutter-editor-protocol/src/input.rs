//! Bounded, ordered input for an on-demand presentation helper.

use crate::{
    EditorBootstrap, EditorControl,
    frame_transport::{FrameReader, validate_frame},
};
use cookie_cutter_shared_memory::SharedPixels;
use std::{
    collections::HashSet,
    io::{self, BufRead, BufReader, Read},
    os::fd::AsFd,
};

// Scene updates can contain long freehand paths. Bound the JSON itself as well
// as raw image payloads; read_line alone permits unbounded allocation.
const MAX_HEADER_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug)]
pub struct SourceFrame {
    pub output_name: String,
    pub width: u32,
    pub height: u32,
    pub pixels: SharedPixels,
    pub known_opaque: bool,
}

#[derive(Debug)]
pub enum Input {
    Control(EditorControl),
    Frame(SourceFrame),
    ClipboardPng { request_id: u64, bytes: Vec<u8> },
}

/// Keeps the same buffered reader across bootstrap and descriptor handoff.
#[derive(Debug)]
pub struct SessionReader<F> {
    reader: BufReader<FrameReader<F>>,
    maximum_bytes: u64,
    received_bytes: u64,
    expected: Option<HashSet<String>>,
    loaded: HashSet<String>,
    clipboard_received: bool,
}

impl<F: AsFd> SessionReader<F> {
    pub fn new(source: F) -> Self {
        Self {
            reader: BufReader::new(FrameReader::new(source)),
            maximum_bytes: 0,
            received_bytes: 0,
            expected: None,
            loaded: HashSet::new(),
            clipboard_received: false,
        }
    }

    /// Validates the sole session before accepting any frame allocations.
    ///
    /// # Errors
    /// Rejects duplicate sessions, inconsistent output names, and invalid geometry.
    pub fn begin(&mut self, bootstrap: &EditorBootstrap) -> io::Result<()> {
        let names: HashSet<_> = bootstrap.output_names.iter().cloned().collect();
        let canvas_names: HashSet<_> = bootstrap
            .canvas_outputs
            .iter()
            .map(|output| output.output_name.clone())
            .collect();
        if self.expected.is_some()
            || names.is_empty()
            || names.len() != bootstrap.output_names.len()
            || canvas_names.len() != bootstrap.canvas_outputs.len()
            || canvas_names != names
            || bootstrap.maximum_frame_bytes == 0
            || bootstrap.canvas_outputs.iter().any(|output| {
                !valid_rect(output.logical_rect)
                    || output.document_rect.is_some_and(|rect| !valid_rect(rect))
            })
        {
            return Err(invalid("invalid or repeated editor bootstrap"));
        }
        // Toolbar-only outputs have no source frame.
        self.expected = Some(
            bootstrap
                .canvas_outputs
                .iter()
                .filter(|output| output.document_rect.is_some())
                .map(|output| output.output_name.clone())
                .collect(),
        );
        self.maximum_bytes = bootstrap.maximum_frame_bytes;
        Ok(())
    }

    /// Reads one complete validated message, mapping sealed descriptors directly.
    ///
    /// # Errors
    /// Rejects malformed/truncated messages, excess resources, and invalid frames.
    pub fn read(&mut self) -> io::Result<Option<Input>> {
        let mut header = String::new();
        let count = self
            .reader
            .by_ref()
            .take(MAX_HEADER_BYTES + 1)
            .read_line(&mut header)?;
        if count == 0 {
            return Ok(None);
        }
        if count as u64 > MAX_HEADER_BYTES || !header.ends_with('\n') {
            return Err(invalid("oversized or truncated editor control header"));
        }
        let control: EditorControl = serde_json::from_str(&header).map_err(invalid)?;
        if let EditorControl::BeginSession { bootstrap } = &control {
            self.begin(bootstrap)?;
            return Ok(Some(Input::Control(control)));
        }
        if self.expected.is_none() {
            return Err(invalid("control precedes bootstrap"));
        }
        if let EditorControl::ClipboardPng {
            request_id,
            byte_len,
        } = control
        {
            if self.clipboard_received || byte_len == 0 || byte_len as u64 > self.maximum_bytes {
                return Err(invalid(
                    "invalid clipboard payload length or repeated claim",
                ));
            }
            self.clipboard_received = true;
            let mut bytes = vec![0; byte_len];
            self.reader.read_exact(&mut bytes)?;
            return Ok(Some(Input::ClipboardPng { request_id, bytes }));
        }
        let EditorControl::CanvasSharedFrame {
            output_name: name,
            width,
            height,
            byte_len: length,
            known_opaque,
        } = control
        else {
            return Ok(Some(Input::Control(control)));
        };
        validate_frame(width, height, length, self.maximum_bytes)?;
        let next = self
            .received_bytes
            .checked_add(length as u64)
            .filter(|n| *n <= self.maximum_bytes)
            .ok_or_else(|| invalid("aggregate frame budget exceeded"))?;
        if !self
            .expected
            .as_ref()
            .is_some_and(|names| names.contains(&name))
            || !self.loaded.insert(name.clone())
        {
            return Err(invalid("unknown or duplicate source frame"));
        }
        let fd = self.reader.get_mut().take_frame()?;
        let pixels = SharedPixels::from_fd(fd, length, length)?;
        self.received_bytes = next;
        Ok(Some(Input::Frame(SourceFrame {
            output_name: name,
            width,
            height,
            pixels,
            known_opaque,
        })))
    }
}

fn valid_rect(rect: cookie_cutter_core::Rect<cookie_cutter_core::GlobalLogical>) -> bool {
    [
        rect.min.x,
        rect.min.y,
        rect.max.x,
        rect.max.y,
        rect.width(),
        rect.height(),
    ]
    .iter()
    .all(|value| value.is_finite())
        && rect.width() > 0.0
        && rect.height() > 0.0
}

fn invalid(reason: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CanvasOutput, frame_transport::send_frame};
    use cookie_cutter_core::{Rect, ToolKind, config::ToolDefaults};
    use std::{
        io::Write,
        os::{fd::AsFd, unix::net::UnixStream},
    };

    fn bootstrap() -> EditorBootstrap {
        let rect = Rect::from_xywh(0.0, 0.0, 1.0, 1.0).unwrap();
        EditorBootstrap {
            editor: cookie_cutter_core::config::EditorConfig::default(),
            pantry: cookie_cutter_core::config::PantryConfig::default(),
            rolling_pin: cookie_cutter_core::config::RollingPinConfig::default(),
            region_targets: vec![],
            output_names: vec!["one".into(), "two".into()],
            canvas_outputs: ["one", "two"]
                .map(|name| CanvasOutput {
                    output_name: name.into(),
                    logical_rect: rect,
                    document_rect: Some(rect),
                })
                .to_vec(),
            active_tool: ToolKind::Region,
            tool_defaults: ToolDefaults::default(),
            profiles: cookie_cutter_core::config::ToolProfiles::default().tools(),
            save_as: false,
            maximum_frame_bytes: 4,
        }
    }

    fn send(sender: &mut UnixStream, control: &EditorControl) {
        let mut bytes = serde_json::to_vec(control).unwrap();
        bytes.push(b'\n');
        sender.write_all(&bytes).unwrap();
    }

    #[test]
    fn clipboard_payload_is_exact_and_single_use() {
        let (mut tx, rx) = UnixStream::pair().unwrap();
        let mut reader = SessionReader::new(rx);
        reader.begin(&bootstrap()).unwrap();
        send(
            &mut tx,
            &EditorControl::ClipboardPng {
                request_id: 42,
                byte_len: 4,
            },
        );
        tx.write_all(b"png!").unwrap();
        send(
            &mut tx,
            &EditorControl::ClipboardPng {
                request_id: 43,
                byte_len: 4,
            },
        );
        assert!(
            matches!(reader.read().unwrap(), Some(Input::ClipboardPng { request_id: 42, bytes }) if bytes == b"png!")
        );
        // Reject a repeated claim before trying to read its absent payload.
        assert!(reader.read().is_err());
    }

    #[test]
    fn clipboard_rejects_invalid_lengths_and_truncation() {
        for size in [0, 5, usize::MAX] {
            let (mut tx, rx) = UnixStream::pair().unwrap();
            let mut reader = SessionReader::new(rx);
            reader.begin(&bootstrap()).unwrap();
            send(
                &mut tx,
                &EditorControl::ClipboardPng {
                    request_id: 42,
                    byte_len: size,
                },
            );
            assert!(reader.read().is_err());
        }
        let (mut tx, rx) = UnixStream::pair().unwrap();
        let mut reader = SessionReader::new(rx);
        reader.begin(&bootstrap()).unwrap();
        send(
            &mut tx,
            &EditorControl::ClipboardPng {
                request_id: 42,
                byte_len: 4,
            },
        );
        tx.write_all(b"png").unwrap();
        drop(tx);
        assert!(reader.read().is_err());
    }

    #[test]
    fn frame_headers_require_shared_memory_and_explicit_opacity() {
        let mut header = serde_json::json!({
            "kind": "canvas-shared-frame", "output_name": "one", "width": 1, "height": 1, "byte_len": 4
        });
        assert!(serde_json::from_value::<EditorControl>(header.clone()).is_err());
        header["known_opaque"] = false.into();
        assert!(serde_json::from_value::<EditorControl>(header.clone()).is_ok());
        header["kind"] = "canvas-frame".into();
        assert!(serde_json::from_value::<EditorControl>(header).is_err());
    }

    fn send_pixel(sender: &mut UnixStream, name: &str) {
        let frame = cookie_cutter_shared_memory::seal_pixels(&[1, 2, 3, 255]).unwrap();
        let mut header = serde_json::to_vec(&EditorControl::CanvasSharedFrame {
            output_name: name.into(),
            width: 1,
            height: 1,
            byte_len: 4,
            known_opaque: false,
        })
        .unwrap();
        header.push(b'\n');
        send_frame(sender, &header, frame.as_fd()).unwrap();
    }

    #[test]
    fn prefetched_shared_frame_is_mapped_after_bootstrap_without_copy() {
        let (mut tx, rx) = UnixStream::pair().unwrap();
        send(
            &mut tx,
            &EditorControl::BeginSession {
                bootstrap: Box::new(bootstrap()),
            },
        );
        let frame = cookie_cutter_shared_memory::seal_pixels(&[10, 20, 30, 255]).unwrap();
        let mut header = serde_json::to_vec(&EditorControl::CanvasSharedFrame {
            output_name: "one".into(),
            width: 1,
            height: 1,
            byte_len: 4,
            known_opaque: true,
        })
        .unwrap();
        header.push(b'\n');
        send_frame(&mut tx, &header, frame.as_fd()).unwrap();
        drop(tx);
        let mut reader = SessionReader::new(rx);
        assert!(matches!(
            reader.read().unwrap(),
            Some(Input::Control(EditorControl::BeginSession { .. }))
        ));
        let Some(Input::Frame(source)) = reader.read().unwrap() else {
            panic!("missing frame")
        };
        assert_eq!(source.pixels.as_ref(), &[10, 20, 30, 255]);
        assert!(source.known_opaque);
        assert!(reader.read().unwrap().is_none());
    }

    #[test]
    fn duplicate_unknown_and_over_budget_frames_are_rejected() {
        for second in ["one", "two", "unknown"] {
            let (mut tx, rx) = UnixStream::pair().unwrap();
            let mut reader = SessionReader::new(rx);
            let mut setup = bootstrap();
            if second != "two" {
                setup.maximum_frame_bytes = 8;
            }
            reader.begin(&setup).unwrap();
            send_pixel(&mut tx, "one");
            assert!(matches!(reader.read().unwrap(), Some(Input::Frame(_))));
            send_pixel(&mut tx, second);
            assert!(reader.read().is_err());
        }
    }

    #[test]
    fn truncated_header_missing_descriptor_and_repeated_bootstrap_are_rejected() {
        let (mut tx, rx) = UnixStream::pair().unwrap();
        tx.write_all(b"{\"kind\":\"canvas-state\"").unwrap();
        drop(tx);
        assert!(SessionReader::new(rx).read().is_err());
        let (mut tx, rx) = UnixStream::pair().unwrap();
        let mut reader = SessionReader::new(rx);
        reader.begin(&bootstrap()).unwrap();
        assert!(reader.begin(&bootstrap()).is_err());
        send(
            &mut tx,
            &EditorControl::CanvasSharedFrame {
                output_name: "one".into(),
                width: 1,
                height: 1,
                byte_len: 4,
                known_opaque: false,
            },
        );
        drop(tx);
        assert!(reader.read().is_err());
    }
}
