//! Windows frames use process-local storage. The builder is the only mutable
//! owner. Once published, a frame can only be read or shared with another reader.

use std::{fmt, io, sync::Arc};

struct Bytes {
    pixels: Vec<u8>,
}

impl Drop for Bytes {
    fn drop(&mut self) {
        self.pixels.fill(0);
        std::hint::black_box(self.pixels.as_slice());
    }
}

/// Immutable image bytes, wiped on a best-effort basis on last release.
#[derive(Clone)]
pub struct SharedPixels(Arc<Bytes>);

impl SharedPixels {
    /// Takes ownership without copying the frame.
    ///
    /// # Errors
    /// Rejects empty frames. The caller validates the dimensions and byte budget.
    pub fn from_vec(pixels: Vec<u8>) -> io::Result<Self> {
        Self::publish(Bytes { pixels })
    }

    fn publish(bytes: Bytes) -> io::Result<Self> {
        if bytes.pixels.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty frame"));
        }
        Ok(Self(Arc::new(bytes)))
    }

    /// Retained buffer capacity, including any unused input capacity.
    pub fn allocation_bytes(&self) -> usize {
        self.0.pixels.capacity()
    }

    #[allow(
        clippy::unused_self,
        reason = "mirrors the per-frame Linux protection query"
    )]
    pub const fn dump_excluded(&self) -> bool {
        false
    }
}

impl fmt::Debug for SharedPixels {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedPixels")
            .field("byte_len", &self.as_ref().len())
            .finish_non_exhaustive()
    }
}

impl AsRef<[u8]> for SharedPixels {
    fn as_ref(&self) -> &[u8] {
        &self.0.pixels
    }
}

/// Writable storage which can be frozen without copying. Cancelling by
/// dropping an unfinished builder also wipes the initialized bytes.
pub struct FrameBuilder(Bytes);

impl fmt::Debug for FrameBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrameBuilder")
            .field("byte_len", &self.0.pixels.len())
            .finish_non_exhaustive()
    }
}

impl FrameBuilder {
    /// # Errors
    /// Returns an error for empty or unallocatable buffers.
    pub fn new(length: usize) -> io::Result<Self> {
        if length == 0 || length > isize::MAX as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid frame length",
            ));
        }
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(length).map_err(io::Error::other)?;
        pixels.resize(length, 0);
        Ok(Self(Bytes { pixels }))
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.0.pixels
    }

    /// Publishes the buffer with the same fallible interface as the Linux builder.
    ///
    /// # Errors
    /// Refuses empty frames.
    pub fn finish(self) -> io::Result<SharedPixels> {
        SharedPixels::publish(self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_frame_is_immutable_and_never_prints_pixels() {
        fn send_sync<T: Send + Sync>() {}
        send_sync::<SharedPixels>();
        let mut bytes = Vec::with_capacity(20);
        bytes.extend([42, 43, 44, 45]);
        let original = bytes.as_ptr();
        let pixels = SharedPixels::from_vec(bytes).unwrap();
        assert_eq!(pixels.as_ref().as_ptr(), original);
        assert!(pixels.allocation_bytes() >= 20);
        assert!(!pixels.dump_excluded());
        let reader = pixels.clone();
        drop(pixels);
        assert_eq!(reader.as_ref().as_ptr(), original);
        assert_eq!(reader.as_ref(), &[42, 43, 44, 45]);
        assert!(!format!("{reader:?}").contains("42"));
        assert!(SharedPixels::from_vec(vec![]).is_err());
    }

    #[test]
    fn builder_publishes_without_copying_and_rejects_invalid_sizes() {
        let mut builder = FrameBuilder::new(4).unwrap();
        let original = builder.as_mut_slice().as_ptr();
        builder.as_mut_slice().copy_from_slice(&[8, 7, 6, 5]);
        let pixels = builder.finish().unwrap();
        assert_eq!(pixels.as_ref().as_ptr(), original);
        assert_eq!(pixels.as_ref(), &[8, 7, 6, 5]);
        assert!(FrameBuilder::new(0).is_err());
        assert!(FrameBuilder::new(usize::MAX).is_err());
    }
}
