use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use bytes::Bytes;
use reqwest::Client;
use tokio::runtime::Handle;

const FIRST_BLOCK_BYTES: u64 = 64 * 1024;
const BLOCK_BYTES: u64 = 256 * 1024;
const WORKER_COUNT: usize = 3;
const MAX_RETRIES: u32 = 4;
const BLOCK_TIMEOUT: Duration = Duration::from_secs(20);

fn block_start(idx: usize) -> u64 {
    if idx == 0 {
        0
    } else {
        FIRST_BLOCK_BYTES + (idx as u64 - 1) * BLOCK_BYTES
    }
}

fn block_len(idx: usize, total: u64) -> u64 {
    let start = block_start(idx);
    let nominal = if idx == 0 {
        FIRST_BLOCK_BYTES
    } else {
        BLOCK_BYTES
    };
    nominal.min(total.saturating_sub(start))
}

fn block_of(pos: u64) -> usize {
    if pos < FIRST_BLOCK_BYTES {
        0
    } else {
        1 + ((pos - FIRST_BLOCK_BYTES) / BLOCK_BYTES) as usize
    }
}

fn block_count(total: u64) -> usize {
    if total == 0 {
        0
    } else {
        block_of(total - 1) + 1
    }
}

struct StreamState {
    blocks: Vec<Option<Bytes>>,
    in_flight: Vec<bool>,
    want_block: usize,
    error: Option<String>,
    cancelled: bool,
}

struct StreamShared {
    total: u64,
    state: Mutex<StreamState>,
    ready: Condvar,
}

impl StreamShared {
    fn claim_next(&self) -> Option<usize> {
        let mut guard = self.state.lock().expect("stream state lock poisoned");
        if guard.cancelled || guard.error.is_some() {
            return None;
        }
        let n = guard.blocks.len();
        if n == 0 {
            return None;
        }
        let start = guard.want_block.min(n - 1);
        for offset in 0..n {
            let idx = (start + offset) % n;
            if guard.blocks[idx].is_none() && !guard.in_flight[idx] {
                guard.in_flight[idx] = true;
                return Some(idx);
            }
        }
        None
    }

    fn finish_block(&self, idx: usize, data: Bytes) {
        let mut guard = self.state.lock().expect("stream state lock poisoned");
        guard.in_flight[idx] = false;
        guard.blocks[idx] = Some(data);
        self.ready.notify_all();
    }

    fn fail(&self, idx: usize, err: String) {
        let mut guard = self.state.lock().expect("stream state lock poisoned");
        guard.in_flight[idx] = false;
        if guard.error.is_none() {
            guard.error = Some(err);
        }
        self.ready.notify_all();
    }

    fn cancel(&self) {
        let mut guard = self.state.lock().expect("stream state lock poisoned");
        guard.cancelled = true;
        self.ready.notify_all();
    }

    fn wait_block(&self, idx: usize) -> io::Result<Bytes> {
        let mut guard = self.state.lock().expect("stream state lock poisoned");
        if idx >= guard.blocks.len() {
            return Ok(Bytes::new());
        }
        guard.want_block = idx;
        loop {
            if let Some(data) = guard.blocks[idx].clone() {
                return Ok(data);
            }
            if guard.cancelled {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "audio stream cancelled",
                ));
            }
            if let Some(err) = guard.error.clone() {
                return Err(io::Error::other(err));
            }
            guard = self
                .ready
                .wait(guard)
                .expect("stream ready condvar poisoned");
        }
    }
}

pub struct BufferedHttpStream {
    shared: Arc<StreamShared>,
    pos: u64,
}

impl BufferedHttpStream {
    pub fn open(
        rt: &Handle,
        http: Client,
        url: String,
        total: u64,
        user_agent: String,
    ) -> Self {
        let count = block_count(total);
        let shared = Arc::new(StreamShared {
            total,
            state: Mutex::new(StreamState {
                blocks: vec![None; count],
                in_flight: vec![false; count],
                want_block: 0,
                error: None,
                cancelled: false,
            }),
            ready: Condvar::new(),
        });

        let workers = WORKER_COUNT.min(count.max(1));
        for _ in 0..workers {
            let shared = Arc::clone(&shared);
            let http = http.clone();
            let url = url.clone();
            let ua = user_agent.clone();
            rt.spawn(async move {
                while let Some(idx) = shared.claim_next() {
                    let start = block_start(idx);
                    let len = block_len(idx, total);
                    if len == 0 {
                        shared.finish_block(idx, Bytes::new());
                        continue;
                    }
                    let end = start + len - 1;
                    match fetch_range_with_retry(&http, &url, start, end, &ua)
                        .await
                    {
                        Ok(bytes) => shared.finish_block(idx, bytes),
                        Err(err) => {
                            shared.fail(idx, err);
                            break;
                        }
                    }
                }
            });
        }

        Self { shared, pos: 0 }
    }

    pub fn from_bytes(data: Vec<u8>) -> Self {
        let total = data.len() as u64;
        let count = block_count(total);
        let mut blocks = Vec::with_capacity(count);
        for idx in 0..count {
            let start = block_start(idx) as usize;
            let len = block_len(idx, total) as usize;
            blocks.push(Some(Bytes::copy_from_slice(&data[start..start + len])));
        }
        let shared = Arc::new(StreamShared {
            total,
            state: Mutex::new(StreamState {
                blocks,
                in_flight: vec![false; count],
                want_block: 0,
                error: None,
                cancelled: false,
            }),
            ready: Condvar::new(),
        });
        Self { shared, pos: 0 }
    }

    pub fn byte_len(&self) -> u64 {
        self.shared.total
    }

    /// lets another thread unblock a reader parked on a missing block
    pub fn cancel_handle(&self) -> StreamCancel {
        StreamCancel(Arc::clone(&self.shared))
    }
}

pub struct StreamCancel(Arc<StreamShared>);

impl StreamCancel {
    pub fn cancel(&self) {
        self.0.cancel();
    }
}

impl Drop for BufferedHttpStream {
    fn drop(&mut self) {
        self.shared.cancel();
    }
}

impl Read for BufferedHttpStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.pos >= self.shared.total {
            return Ok(0);
        }
        let idx = block_of(self.pos);
        let block = self.shared.wait_block(idx)?;
        let offset = (self.pos - block_start(idx)) as usize;
        if offset >= block.len() {
            return Ok(0);
        }
        let to_copy = buf.len().min(block.len() - offset);
        buf[..to_copy].copy_from_slice(&block[offset..offset + to_copy]);
        self.pos += to_copy as u64;
        Ok(to_copy)
    }
}

impl Seek for BufferedHttpStream {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target: i128 = match pos {
            SeekFrom::Start(n) => i128::from(n),
            SeekFrom::Current(d) => i128::from(self.pos) + i128::from(d),
            SeekFrom::End(d) => i128::from(self.shared.total) + i128::from(d),
        };
        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot seek before start of audio stream",
            ));
        }
        let clamped = (target as u64).min(self.shared.total);
        self.pos = clamped;
        if clamped < self.shared.total {
            let mut guard = self.shared.state.lock().expect("stream state lock poisoned");
            guard.want_block = block_of(clamped);
        }
        Ok(self.pos)
    }
}

async fn fetch_range_with_retry(
    http: &Client,
    url: &str,
    start: u64,
    end: u64,
    user_agent: &str,
) -> Result<Bytes, String> {
    let mut last_err = String::new();
    for attempt in 0..MAX_RETRIES {
        let req = http
            .get(url)
            .header(reqwest::header::USER_AGENT, user_agent)
            .header(reqwest::header::RANGE, format!("bytes={start}-{end}"))
            .timeout(BLOCK_TIMEOUT);
        match req.send().await {
            Ok(resp) if resp.status().is_success() => match resp.bytes().await {
                Ok(b) if !b.is_empty() => return Ok(b),
                Ok(_) => last_err = format!("empty response for range {start}-{end}"),
                Err(e) => last_err = format!("read range {start}-{end}: {e}"),
            },
            Ok(resp) => {
                last_err = format!("HTTP {} for range {start}-{end}", resp.status());
                if resp.status().as_u16() == 403 || resp.status().as_u16() == 404 {
                    break;
                }
            }
            Err(e) => {
                last_err = format!("fetch range {start}-{end}: {e}");
            }
        }
        if attempt + 1 < MAX_RETRIES {
            tokio::time::sleep(Duration::from_millis(250 * u64::from(attempt + 1))).await;
        }
    }
    Err(last_err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffered_stream_reads_and_seeks_across_blocks() {
        let data: Vec<u8> = (0..(FIRST_BLOCK_BYTES + BLOCK_BYTES + 1234))
            .map(|i| (i % 251) as u8)
            .collect();
        let mut stream = BufferedHttpStream::from_bytes(data.clone());
        assert_eq!(stream.byte_len(), data.len() as u64);

        let mut head = [0u8; 32];
        stream.read_exact(&mut head).unwrap();
        assert_eq!(&head[..], &data[..32]);

        let pos = stream.seek(SeekFrom::Start(FIRST_BLOCK_BYTES + 500)).unwrap();
        assert_eq!(pos, FIRST_BLOCK_BYTES + 500);
        let mut mid = [0u8; 64];
        stream.read_exact(&mut mid).unwrap();
        assert_eq!(&mid[..], &data[pos as usize..pos as usize + 64]);

        let tail_pos = stream.seek(SeekFrom::End(-16)).unwrap();
        let mut tail = [0u8; 16];
        stream.read_exact(&mut tail).unwrap();
        assert_eq!(&tail[..], &data[tail_pos as usize..]);
    }
}
