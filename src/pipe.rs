use std::collections::VecDeque;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

#[derive(Default)]
struct Queue {
    bytes: VecDeque<u8>,
    closed: bool,

    reader: Option<Waker>,
}

impl Queue {
    fn close(&mut self) {
        self.closed = true;
        if let Some(waker) = self.reader.take() {
            waker.wake();
        }
    }
}

#[derive(Default)]
pub struct Pipe {
    c2s: Mutex<Queue>,
    s2c: Mutex<Queue>,
    s2c_ready: Condvar,
}

fn lock(queue: &Mutex<Queue>) -> MutexGuard<'_, Queue> {
    queue.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Pipe {
    pub fn server_halves(self: &Arc<Self>) -> (ServerRead, ServerWrite) {
        (ServerRead(Arc::clone(self)), ServerWrite(Arc::clone(self)))
    }

    pub fn write_from_client(&self, data: &[u8]) -> bool {
        let mut queue = lock(&self.c2s);
        if queue.closed {
            return false;
        }
        queue.bytes.extend(data);
        if let Some(waker) = queue.reader.take() {
            waker.wake();
        }
        true
    }

    pub fn read_to_client(&self, out: &mut [u8], timeout: Duration) -> Option<usize> {
        let deadline = Instant::now().checked_add(timeout);
        let mut queue = lock(&self.s2c);
        loop {
            if !queue.bytes.is_empty() {
                let count = out.len().min(queue.bytes.len());
                for (slot, byte) in out.iter_mut().zip(queue.bytes.drain(..count)) {
                    *slot = byte;
                }
                return Some(count);
            }
            if queue.closed {
                return None;
            }
            let now = Instant::now();
            let remaining = match deadline {
                Some(deadline) if deadline > now => deadline - now,
                Some(_) => return Some(0),

                None => Duration::from_secs(3600),
            };
            queue = self
                .s2c_ready
                .wait_timeout(queue, remaining)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    pub fn close_input(&self) {
        lock(&self.c2s).close();
    }

    pub fn close_all(&self) {
        lock(&self.c2s).close();
        lock(&self.s2c).close();
        self.s2c_ready.notify_all();
    }
}

pub struct ServerRead(Arc<Pipe>);

impl AsyncRead for ServerRead {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let mut queue = lock(&self.0.c2s);
        if !queue.bytes.is_empty() {
            let count = buf.remaining().min(queue.bytes.len());
            let (front, back) = queue.bytes.as_slices();
            let from_front = count.min(front.len());
            buf.put_slice(&front[..from_front]);
            buf.put_slice(&back[..count - from_front]);
            queue.bytes.drain(..count);
            return Poll::Ready(Ok(()));
        }
        if queue.closed {
            return Poll::Ready(Ok(()));
        }
        match &mut queue.reader {
            Some(waker) if waker.will_wake(cx.waker()) => {}
            slot => *slot = Some(cx.waker().clone()),
        }
        Poll::Pending
    }
}

impl Drop for ServerRead {
    fn drop(&mut self) {
        self.0.close_input();
    }
}

pub struct ServerWrite(Arc<Pipe>);

impl AsyncWrite for ServerWrite {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let mut queue = lock(&self.0.s2c);
        if queue.closed {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        queue.bytes.extend(data);
        drop(queue);
        self.0.s2c_ready.notify_all();
        Poll::Ready(Ok(data.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        lock(&self.0.s2c).close();
        self.0.s2c_ready.notify_all();
        Poll::Ready(Ok(()))
    }
}

impl Drop for ServerWrite {
    fn drop(&mut self) {
        self.0.close_all();
    }
}
