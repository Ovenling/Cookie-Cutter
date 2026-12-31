//! Descriptor transfer on the private editor control socket, never public IPC.

use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
};
use std::{
    collections::VecDeque,
    io::{self, IoSlice, IoSliceMut, Read, Write},
    mem::MaybeUninit,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
};

const MAX_PENDING_FDS: usize = 64;

/// Sends metadata and one sealed frame descriptor, without sending image bytes.
///
/// # Errors
/// Returns a socket error; callers must abandon the session on partial failure.
pub fn send_frame<S: AsFd + Write>(
    socket: &mut S,
    header: &[u8],
    fd: BorrowedFd<'_>,
) -> io::Result<()> {
    if header.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "empty frame header",
        ));
    }
    let fds = [fd];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ancillary = SendAncillaryBuffer::new(&mut space);
    if !ancillary.push(SendAncillaryMessage::ScmRights(&fds)) {
        return Err(io::Error::other("frame descriptor buffer is too small"));
    }
    let count = loop {
        match sendmsg(
            &*socket,
            &[IoSlice::new(header)],
            &mut ancillary,
            SendFlags::NOSIGNAL,
        ) {
            Err(rustix::io::Errno::INTR) => {}
            result => break result?,
        }
    };
    if count == 0 {
        return Err(io::ErrorKind::WriteZero.into());
    }
    socket.write_all(&header[count..])
}

/// A buffered control reader must retain descriptors delivered with prefetched
/// bytes, including those read alongside the session bootstrap.
#[derive(Debug)]
pub struct FrameReader<F> {
    source: F,
    pending: VecDeque<OwnedFd>,
}

impl<F> FrameReader<F> {
    pub fn new(source: F) -> Self {
        Self {
            source,
            pending: VecDeque::new(),
        }
    }

    /// Takes the descriptor associated with the next shared-frame header.
    ///
    /// # Errors
    /// Rejects missing descriptors instead of waiting for unrelated control data.
    pub fn take_frame(&mut self) -> io::Result<OwnedFd> {
        self.pending
            .pop_front()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing frame descriptor"))
    }
}

impl<F: AsFd> Read for FrameReader<F> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_PENDING_FDS))];
        let mut ancillary = RecvAncillaryBuffer::new(&mut space);
        let result = loop {
            match recvmsg(
                &self.source,
                &mut [IoSliceMut::new(bytes)],
                &mut ancillary,
                RecvFlags::CMSG_CLOEXEC,
            ) {
                Err(rustix::io::Errno::INTR) => {}
                result => break result?,
            }
        };
        for message in ancillary.drain() {
            if let RecvAncillaryMessage::ScmRights(fds) = message {
                self.pending.extend(fds);
            }
        }
        if result.flags.contains(ReturnFlags::CTRUNC) || self.pending.len() > MAX_PENDING_FDS {
            self.pending.clear();
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "too many frame descriptors",
            ));
        }
        Ok(result.bytes)
    }
}

/// Validates RGBA dimensions and the sender's declared payload size before mapping.
///
/// # Errors
/// Rejects zero/overflowing dimensions, mismatched lengths, and resource excess.
pub fn validate_frame(width: u32, height: u32, byte_len: usize, maximum: u64) -> io::Result<()> {
    let expected = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|n| n.checked_mul(4));
    if width == 0
        || height == 0
        || i32::try_from(width).is_err()
        || i32::try_from(height).is_err()
        || expected != u64::try_from(byte_len).ok()
        || u64::try_from(byte_len).unwrap_or(u64::MAX) > maximum
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid frame dimensions or length",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cookie_cutter_shared_memory::{SharedPixels, seal_pixels};
    use std::{
        io::{BufRead, BufReader},
        os::unix::net::UnixStream,
    };

    fn descriptor_references(fd: &OwnedFd) -> usize {
        use std::os::unix::fs::MetadataExt;
        let stat = rustix::fs::fstat(fd).unwrap();
        std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(Result::ok)
            .filter_map(|entry| std::fs::metadata(entry.path()).ok())
            .filter(|metadata| metadata.ino() == stat.st_ino && metadata.dev() == stat.st_dev)
            .count()
    }

    #[test]
    fn cancelling_a_reader_closes_its_prefetched_frame() {
        let frame = seal_pixels(&[1, 2, 3, 4]).unwrap();
        let (mut sender, receiver) = UnixStream::pair().unwrap();
        send_frame(&mut sender, b"frame\n", frame.as_fd()).unwrap();
        let mut input = BufReader::new(FrameReader::new(receiver));
        input.read_line(&mut String::new()).unwrap();
        assert_eq!(descriptor_references(&frame), 2);
        drop(input);
        assert_eq!(descriptor_references(&frame), 1);
    }

    #[test]
    fn truncated_ancillary_data_drops_all_received_descriptors() {
        let frame = seal_pixels(&[1, 2, 3, 4]).unwrap();
        let (sender, receiver) = UnixStream::pair().unwrap();
        let fds = [frame.as_fd(); MAX_PENDING_FDS + 1];
        let mut space =
            [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_PENDING_FDS + 1))];
        let mut ancillary = SendAncillaryBuffer::new(&mut space);
        assert!(ancillary.push(SendAncillaryMessage::ScmRights(&fds)));
        sendmsg(
            &sender,
            &[IoSlice::new(b"frame\n")],
            &mut ancillary,
            SendFlags::NOSIGNAL,
        )
        .unwrap();
        let mut input = FrameReader::new(receiver);
        assert_eq!(
            input.read(&mut [0; 32]).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(descriptor_references(&frame), 1);
    }

    #[test]
    fn prefetched_bootstrap_and_frame_descriptors_keep_their_order() {
        let (mut sender, receiver) = UnixStream::pair().unwrap();
        sender.write_all(b"bootstrap\n").unwrap();
        for (header, pixels) in [(b"one\n", [1, 2, 3, 4]), (b"two\n", [5, 6, 7, 8])] {
            let frame = seal_pixels(&pixels).unwrap();
            send_frame(&mut sender, header, frame.as_fd()).unwrap();
        }
        drop(sender);
        let mut input = BufReader::new(FrameReader::new(receiver));
        for (header, expected) in [
            ("bootstrap\n", None),
            ("one\n", Some([1, 2, 3, 4])),
            ("two\n", Some([5, 6, 7, 8])),
        ] {
            let mut line = String::new();
            input.read_line(&mut line).unwrap();
            assert_eq!(line, header);
            if let Some(expected) = expected {
                let fd = input.get_mut().take_frame().unwrap();
                assert!(
                    rustix::io::fcntl_getfd(&fd)
                        .unwrap()
                        .contains(rustix::io::FdFlags::CLOEXEC)
                );
                assert_eq!(SharedPixels::from_fd(fd, 4, 4).unwrap().as_ref(), expected);
            }
        }
        assert!(input.get_mut().take_frame().is_err());
        assert_eq!(input.read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn missing_descriptor_and_invalid_dimensions_fail_without_waiting() {
        let (mut sender, receiver) = UnixStream::pair().unwrap();
        sender.write_all(b"frame\n").unwrap();
        let mut input = BufReader::new(FrameReader::new(receiver));
        input.read_line(&mut String::new()).unwrap();
        assert!(input.get_mut().take_frame().is_err());
        for (width, height, bytes, limit) in [
            (0, 1, 0, 4),
            (1, 1, 3, 4),
            (1, 1, 4, 3),
            (u32::MAX, u32::MAX, 4, 4),
        ] {
            assert!(validate_frame(width, height, bytes, limit).is_err());
        }
        assert!(validate_frame(1, 1, 4, 4).is_ok());
    }
}
