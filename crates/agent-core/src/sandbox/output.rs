//! The threads that read a command's output, and stopping them. A pipe reaches its end only
//! once every process holding it has exited, and a process that detached itself from the
//! command's tree can hold one for as long as it likes, so [`Readers`] can end a read that is
//! still waiting for output (#112).

use std::io::Read;
use std::sync::Arc;
use std::thread::JoinHandle;

use tokio::sync::oneshot;

/// A stream of a command's output. On Unix a pipe's read end, not any `Read`: waiting for
/// output and for the stop at once needs the descriptor.
#[cfg(unix)]
pub type Output = std::os::fd::OwnedFd;
/// A stream of a command's output. Its `read` must block in synchronous I/O on the calling
/// thread (`ReadFile` on an anonymous pipe), which is what the stop cancels.
#[cfg(windows)]
pub type Output = Box<dyn Read + Send>;

/// One `command-output` thread per stream. Dropping it stops them, whoever still holds the
/// streams open, and closes the read ends: a process writing to one then gets a broken pipe.
/// On Windows the stop is bounded: a read that can't be cancelled within a second is logged,
/// and its thread and read end stay until the stream ends.
pub(super) struct Readers {
    threads: Vec<JoinHandle<()>>,
    ended: Vec<oneshot::Receiver<()>>,
    stop: imp::Stop,
}

impl Readers {
    /// Runs `read` on each stream, on a thread of its own. The reader it gets ends with the
    /// stream or at the stop.
    pub(super) fn spawn(
        outputs: Vec<Output>,
        read: impl Fn(&mut dyn Read) + Send + Sync + 'static,
    ) -> std::io::Result<Self> {
        let mut readers = Self {
            threads: Vec::with_capacity(outputs.len()),
            ended: Vec::with_capacity(outputs.len()),
            stop: imp::Stop::new()?,
        };
        let read = Arc::new(read);
        for output in outputs {
            let mut output = readers.stop.stoppable(output);
            let read = read.clone();
            let (tx, rx) = oneshot::channel();
            let thread = std::thread::Builder::new()
                .name("command-output".into())
                .spawn(move || {
                    read(&mut output);
                    let _ = tx.send(());
                })?;
            readers.threads.push(thread);
            readers.ended.push(rx);
        }
        Ok(readers)
    }

    /// Resolves once every stream has reached its end.
    pub(super) async fn ended(&mut self) {
        for ended in self.ended.drain(..) {
            let _ = ended.await;
        }
    }
}

impl Drop for Readers {
    /// Waits for the threads, which end as soon as they are told to (on Windows for a second
    /// at most).
    fn drop(&mut self) {
        self.stop.stop(std::mem::take(&mut self.threads));
    }
}

#[cfg(unix)]
mod imp {
    use std::fs::File;
    use std::io::{PipeReader, PipeWriter, Read, Write as _};
    use std::os::fd::AsRawFd as _;
    use std::sync::Arc;
    use std::thread::JoinHandle;

    use super::Output;

    /// A pipe every reader watches next to its stream. The stop writes a byte that nobody
    /// reads, so it wakes them all, now or at their next read. (Closing the write end alone
    /// wouldn't do: a process started elsewhere in the app at the wrong moment can inherit a
    /// copy.)
    pub(super) struct Stop {
        wake: PipeWriter,
        woken: Arc<PipeReader>,
    }

    impl Stop {
        pub(super) fn new() -> std::io::Result<Self> {
            let (woken, wake) = std::io::pipe()?;
            Ok(Self {
                wake,
                woken: Arc::new(woken),
            })
        }

        pub(super) fn stoppable(&self, output: Output) -> Stoppable {
            Stoppable {
                output: File::from(output),
                woken: self.woken.clone(),
            }
        }

        pub(super) fn stop(&mut self, threads: Vec<JoinHandle<()>>) {
            if let Err(e) = self.wake.write_all(&[0]) {
                // Not seen in practice: the pipe is empty and its read end is held here.
                tracing::warn!(error = %e, "command: the output readers couldn't be stopped");
                return;
            }
            for thread in threads {
                let _ = thread.join();
            }
        }
    }

    pub(super) struct Stoppable {
        output: File,
        woken: Arc<PipeReader>,
    }

    impl Read for Stoppable {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let watch = |fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let mut fds = [
                watch(self.woken.as_raw_fd()),
                watch(self.output.as_raw_fd()),
            ];
            loop {
                // SAFETY: `fds` is an array of two `pollfd`s, and `self` keeps both
                // descriptors open during the call.
                if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } >= 0 {
                    break;
                }
                let e = std::io::Error::last_os_error();
                if e.kind() != std::io::ErrorKind::Interrupted {
                    return Err(e);
                }
            }
            // The stop first, or a process that never stops writing would keep it unseen.
            if fds[0].revents != 0 {
                return Ok(0);
            }
            // Output, the end or an error: this is the stream's only reader, so `read`
            // doesn't block.
            self.output.read(buf)
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::io::Read;
    use std::os::windows::io::AsRawHandle as _;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::IO::CancelSynchronousIo;

    use super::Output;

    /// How long the stop keeps trying. A cancelled read returns at once; this only bounds
    /// the wait if one can't be cancelled, whose thread then stays until its stream ends.
    const STOP_WITHIN: Duration = Duration::from_secs(1);

    /// A flag looked at before every read, and a cancel for the read already waiting.
    pub(super) struct Stop(Arc<AtomicBool>);

    impl Stop {
        pub(super) fn new() -> std::io::Result<Self> {
            Ok(Self(Arc::default()))
        }

        pub(super) fn stoppable(&self, output: Output) -> Stoppable {
            Stoppable {
                output,
                stopped: self.0.clone(),
            }
        }

        pub(super) fn stop(&mut self, mut threads: Vec<JoinHandle<()>>) {
            self.0.store(true, Ordering::SeqCst);
            let deadline = Instant::now() + STOP_WITHIN;
            // Again until the threads are done: a cancel does nothing for a thread that has
            // looked at the flag but isn't in its read yet. All of them on every pass, so one
            // that can't be cancelled doesn't use up the others' time.
            loop {
                threads.retain(|thread| !thread.is_finished());
                if threads.is_empty() {
                    return;
                }
                if Instant::now() >= deadline {
                    tracing::warn!(
                        readers = threads.len(),
                        "command: output readers couldn't be stopped"
                    );
                    return;
                }
                for thread in &threads {
                    // SAFETY: `thread` owns the thread's handle, which is open during the call.
                    let _ = unsafe { CancelSynchronousIo(HANDLE(thread.as_raw_handle())) };
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    pub(super) struct Stoppable {
        output: Output,
        stopped: Arc<AtomicBool>,
    }

    impl Read for Stoppable {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.stopped.load(Ordering::SeqCst) {
                return Ok(0);
            }
            self.output.read(buf)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{PipeWriter, Write as _};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use super::*;

    /// Far longer than any of these waits takes, so a broken reader fails its test instead of
    /// hanging it.
    const WAIT: Duration = Duration::from_secs(10);

    fn pipe() -> (Output, PipeWriter) {
        let (reader, writer) = std::io::pipe().unwrap();
        #[cfg(unix)]
        let reader = reader.into();
        #[cfg(windows)]
        let reader = Box::new(reader);
        (reader, writer)
    }

    /// Readers that count the bytes they read.
    fn counting(outputs: Vec<Output>) -> (Readers, Arc<AtomicUsize>) {
        let count = Arc::new(AtomicUsize::new(0));
        let total = count.clone();
        let readers = Readers::spawn(outputs, move |output| {
            let mut buf = [0; 1024];
            while let Ok(n @ 1..) = output.read(&mut buf) {
                total.fetch_add(n, Ordering::SeqCst);
            }
        })
        .unwrap();
        (readers, count)
    }

    /// Waits until the readers have read `bytes` bytes.
    fn wait_for(count: &AtomicUsize, bytes: usize) {
        let deadline = Instant::now() + WAIT;
        loop {
            let read = count.load(Ordering::SeqCst);
            if read >= bytes {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "only {read} of {bytes} bytes were read in {WAIT:?}"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Every thread holds a reference to the count until it ends. (Not checked by writing to
    /// the pipe: a process another test is starting can hold a copy of its read end briefly.)
    fn assert_gone(count: &Arc<AtomicUsize>) {
        assert_eq!(Arc::strong_count(count), 1, "a reader thread is left");
    }

    #[test]
    fn dropping_the_readers_ends_reads_that_are_waiting() {
        let ((a, mut a_in), (b, b_in)) = (pipe(), pipe());
        let (readers, count) = counting(vec![a, b]);
        a_in.write_all(b"out").unwrap();
        wait_for(&count, 3);
        drop(readers);
        assert_gone(&count);
        drop((a_in, b_in));
    }

    /// Dropped right away, the threads may not have reached their first read yet.
    #[test]
    fn dropping_the_readers_at_once_ends_them_too() {
        for _ in 0..200 {
            let (output, writer) = pipe();
            let (readers, count) = counting(vec![output]);
            drop(readers);
            assert_gone(&count);
            drop(writer);
        }
    }

    /// Output that never pauses doesn't hide the stop.
    #[test]
    fn dropping_the_readers_ends_them_under_constant_output() {
        let (output, mut writer) = pipe();
        let (readers, count) = counting(vec![output]);
        let flood = std::thread::spawn(move || while writer.write_all(&[b'x'; 4096]).is_ok() {});
        wait_for(&count, 100_000);
        drop(readers);
        assert_gone(&count);
        flood.join().unwrap();
    }

    #[tokio::test]
    async fn everything_is_read_once_the_writers_are_gone() {
        let ((a, mut a_in), (b, mut b_in)) = (pipe(), pipe());
        let (mut readers, count) = counting(vec![a, b]);
        a_in.write_all(b"out").unwrap();
        b_in.write_all(b"error").unwrap();
        drop((a_in, b_in));
        let ended = tokio::time::timeout(WAIT, readers.ended()).await;
        let read = count.load(Ordering::SeqCst);
        assert!(ended.is_ok(), "no end after {WAIT:?}, {read} bytes read");
        assert_eq!(read, 8);
    }
}
