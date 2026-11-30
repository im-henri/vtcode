use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use crossterm_winapi::{Handle, Semaphore};
use winapi::{
    shared::winerror::WAIT_TIMEOUT,
    um::{
        synchapi::WaitForMultipleObjects,
        winbase::{INFINITE, WAIT_ABANDONED_0, WAIT_FAILED, WAIT_OBJECT_0},
    },
};

#[cfg(feature = "event-stream")]
pub(crate) use super::waker::Waker;

/// Set once, when this process hands its console to another one.
static RELEASED: AtomicBool = AtomicBool::new(false);

fn release_signal() -> io::Result<&'static Semaphore> {
    static SIGNAL: OnceLock<Semaphore> = OnceLock::new();
    if SIGNAL.get().is_none() {
        // A concurrent caller may win; both then use the stored one.
        let _ = SIGNAL.set(Semaphore::new()?);
    }
    Ok(SIGNAL.get().expect("the signal was just stored"))
}

/// Wake a blocked wait and fail every later one.
pub(crate) fn release() -> io::Result<()> {
    RELEASED.store(true, Ordering::Release);
    release_signal()?.release()
}

fn released() -> io::Error {
    io::Error::new(io::ErrorKind::Other, "Console input was released")
}

#[derive(Debug)]
pub(crate) struct WinApiPoll {
    console_handle: Handle,
    #[cfg(feature = "event-stream")]
    waker: Waker,
}

impl WinApiPoll {
    pub(crate) fn new(console_handle: Handle) -> std::io::Result<WinApiPoll> {
        Ok(WinApiPoll {
            console_handle,
            #[cfg(feature = "event-stream")]
            waker: Waker::new()?,
        })
    }
}

impl WinApiPoll {
    pub fn poll(&mut self, timeout: Option<Duration>) -> std::io::Result<Option<bool>> {
        let dw_millis = if let Some(duration) = timeout {
            duration.as_millis() as u32
        } else {
            INFINITE
        };

        let signal = release_signal()?;
        // Checking after the signal exists leaves no gap: a later release
        // also signals the wait below.
        if RELEASED.load(Ordering::Acquire) {
            return Err(released());
        }
        #[cfg(feature = "event-stream")]
        let semaphore = self.waker.semaphore();
        #[cfg(feature = "event-stream")]
        let handles = &[**signal.handle(), *self.console_handle, **semaphore.handle()];
        #[cfg(not(feature = "event-stream"))]
        let handles = &[**signal.handle(), *self.console_handle];

        let output =
            unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, dw_millis) };

        match output {
            // The lowest signaled index wins, so pending input is left alone.
            output if output == WAIT_OBJECT_0 => Err(released()),
            output if output == WAIT_OBJECT_0 + 1 => {
                // input handle triggered
                Ok(Some(true))
            }
            #[cfg(feature = "event-stream")]
            output if output == WAIT_OBJECT_0 + 2 => {
                // semaphore handle triggered
                let _ = self.waker.reset();
                Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Poll operation was woken up by `Waker::wake`",
                ))
            }
            WAIT_TIMEOUT | WAIT_ABANDONED_0 => {
                // timeout elapsed
                Ok(None)
            }
            WAIT_FAILED => Err(io::Error::last_os_error()),
            _ => Err(io::Error::new(
                io::ErrorKind::Other,
                "WaitForMultipleObjects returned unexpected result.",
            )),
        }
    }

    #[cfg(feature = "event-stream")]
    pub fn waker(&self) -> Waker {
        self.waker.clone()
    }
}
