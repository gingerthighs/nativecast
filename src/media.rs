//! Media types exchanged between platform backends, network and UI.

use bytes::Bytes;
use std::sync::{Arc, Mutex};

/// One encoded H.264 access unit in Annex B format.
#[derive(Clone)]
pub struct VideoPacket {
    pub pts_us: u64,
    pub key: bool,
    pub data: Bytes,
}

/// One Opus packet (20 ms, 48 kHz stereo).
#[derive(Clone)]
pub struct AudioPacket {
    /// Which of the host's sounds it is, see `proto::SOUNDS`.
    pub sound: u8,
    pub pts_us: u64,
    pub data: Bytes,
}

/// A decoded NV12 picture. Both planes use `stride` bytes per row.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub pts_us: u64,
    /// Byte offset of the interleaved chroma plane inside `data`.
    pub uv_offset: usize,
    pub data: Vec<u8>,
    pub pool: Option<Arc<BufferPool>>,
}

impl Drop for Frame {
    fn drop(&mut self) {
        if let Some(pool) = self.pool.take() {
            pool.put(std::mem::take(&mut self.data));
        }
    }
}

/// Recycles picture buffers so playback does not allocate per frame.
#[derive(Default)]
pub struct BufferPool(Mutex<Vec<Vec<u8>>>);

impl BufferPool {
    pub fn get(&self) -> Vec<u8> {
        self.0.lock().unwrap().pop().unwrap_or_default()
    }

    fn put(&self, mut buf: Vec<u8>) {
        let mut free = self.0.lock().unwrap();
        if free.len() < 4 {
            buf.clear();
            free.push(buf);
        }
    }
}

/// Returns true if the Annex B stream contains a NAL unit of the given type.
pub fn annexb_has_nal(data: &[u8], nal_type: u8) -> bool {
    data.windows(4).any(|w| w[0] == 0 && w[1] == 0 && w[2] == 1 && w[3] & 0x1f == nal_type)
}

pub const NAL_SPS: u8 = 7;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_nal_types_behind_both_start_codes() {
        let data = [0, 0, 0, 1, 0x67, 9, 9, 0, 0, 1, 0x65, 1];
        assert!(annexb_has_nal(&data, 7));
        assert!(annexb_has_nal(&data, 5));
        assert!(!annexb_has_nal(&data, 1));
    }

    #[test]
    fn frames_return_their_buffer_to_the_pool() {
        let pool = Arc::new(BufferPool::default());
        let mut data = pool.get();
        data.resize(1000, 0);
        drop(Frame { width: 2, height: 2, stride: 2, pts_us: 0, uv_offset: 4, data, pool: Some(pool.clone()) });
        assert!(pool.get().capacity() >= 1000);
    }
}
