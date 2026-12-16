//! Handles and IPC: channels, named service ports, shared memory.

use quartz_abi::{RecvInfo, NONBLOCK};

use crate::sys::{self, nr, Error, Result};

/// An owned kernel handle. Closed on drop.
#[derive(Debug)]
pub struct Handle(u64);

impl Handle {
    /// # Safety
    /// `raw` must be a handle this process owns and nothing else will close.
    pub unsafe fn from_raw(raw: u64) -> Handle {
        Handle(raw)
    }
    pub fn raw(&self) -> u64 {
        self.0
    }
    pub fn into_raw(self) -> u64 {
        let r = self.0;
        core::mem::forget(self);
        r
    }
    /// A second handle to the same object.
    pub fn dup(&self) -> Result<Handle> {
        sys::check(unsafe { sys::syscall1(nr::HANDLE_DUP, self.0) }).map(Handle)
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { sys::syscall1(nr::HANDLE_CLOSE, self.0) };
    }
}

/// One end of a bidirectional message channel.
#[derive(Debug)]
pub struct Channel(pub Handle);

/// A received message's metadata.
pub struct Received {
    pub len: usize,
    pub handle: Option<Handle>,
}

impl Channel {
    pub fn pair() -> Result<(Channel, Channel)> {
        let mut hs = [0u64; 2];
        sys::check(unsafe { sys::syscall1(nr::CHANNEL_CREATE, hs.as_mut_ptr() as u64) })?;
        Ok(unsafe { (Channel(Handle::from_raw(hs[0])), Channel(Handle::from_raw(hs[1]))) })
    }

    pub fn send(&self, data: &[u8]) -> Result<()> {
        sys::check(unsafe { sys::syscall4(nr::CHANNEL_SEND, self.0 .0, data.as_ptr() as u64, data.len() as u64, 0) })
            .map(|_| ())
    }

    /// Send, moving `h` to the receiver. On error the handle is closed.
    pub fn send_with(&self, data: &[u8], h: Handle) -> Result<()> {
        let raw = h.into_raw();
        let r = unsafe { sys::syscall4(nr::CHANNEL_SEND, self.0 .0, data.as_ptr() as u64, data.len() as u64, raw) };
        match sys::check(r) {
            Ok(_) => Ok(()),
            Err(e) => {
                drop(unsafe { Handle::from_raw(raw) });
                Err(e)
            }
        }
    }

    /// Send, retrying while the peer's queue is full.
    pub fn send_all(&self, data: &[u8]) -> Result<()> {
        loop {
            match self.send(data) {
                Err(Error::QueueFull) => crate::process::sleep_ms(1),
                other => return other,
            }
        }
    }

    fn recv_raw(&self, buf: &mut [u8], flags: u64) -> Result<Received> {
        let mut info = RecvInfo::default();
        let r = unsafe {
            sys::syscall5(
                nr::CHANNEL_RECV,
                self.0 .0,
                buf.as_mut_ptr() as u64,
                buf.len() as u64,
                &mut info as *mut _ as u64,
                flags,
            )
        };
        sys::check(r)?;
        let handle = if info.handle != 0 { Some(unsafe { Handle::from_raw(info.handle) }) } else { None };
        Ok(Received { len: info.len as usize, handle })
    }

    /// Block until a message arrives.
    pub fn recv(&self, buf: &mut [u8]) -> Result<Received> {
        self.recv_raw(buf, 0)
    }

    /// `Err(WouldBlock)` if nothing is queued.
    pub fn try_recv(&self, buf: &mut [u8]) -> Result<Received> {
        self.recv_raw(buf, NONBLOCK)
    }
}

/// A named service endpoint that clients connect to.
pub struct Port(pub Handle);

impl Port {
    pub fn create(name: &str) -> Result<Port> {
        sys::check(unsafe { sys::syscall2(nr::PORT_CREATE, name.as_ptr() as u64, name.len() as u64) })
            .map(|h| Port(unsafe { Handle::from_raw(h) }))
    }

    pub fn accept(&self) -> Result<Channel> {
        sys::check(unsafe { sys::syscall2(nr::PORT_ACCEPT, self.0 .0, 0) }).map(|h| Channel(unsafe { Handle::from_raw(h) }))
    }

    pub fn try_accept(&self) -> Result<Channel> {
        sys::check(unsafe { sys::syscall2(nr::PORT_ACCEPT, self.0 .0, NONBLOCK) })
            .map(|h| Channel(unsafe { Handle::from_raw(h) }))
    }
}

/// Block until one of `handles` (channels or ports) is ready, or `timeout_ms`
/// passes (`WouldBlock`). Returns the index of a ready handle.
pub fn wait(handles: &[u64], timeout_ms: u64) -> Result<usize> {
    sys::check(unsafe { sys::syscall3(nr::OBJECT_WAIT, handles.as_ptr() as u64, handles.len() as u64, timeout_ms) })
        .map(|i| i as usize)
}

/// Connect to a named service.
pub fn connect(name: &str) -> Result<Channel> {
    sys::check(unsafe { sys::syscall2(nr::PORT_CONNECT, name.as_ptr() as u64, name.len() as u64) })
        .map(|h| Channel(unsafe { Handle::from_raw(h) }))
}

/// Shared memory that can be mapped by every process holding a handle to it.
pub struct Shm(pub Handle);

impl Shm {
    pub fn create(size: usize) -> Result<Shm> {
        sys::check(unsafe { sys::syscall1(nr::SHM_CREATE, size as u64) }).map(|h| Shm(unsafe { Handle::from_raw(h) }))
    }

    /// Map the whole object into this process. The mapping lives until the
    /// process exits or calls [`crate::mem::unmap`].
    pub fn map(&self) -> Result<&'static mut [u8]> {
        let mut size = 0u64;
        let va = sys::check(unsafe { sys::syscall2(nr::SHM_MAP, self.0 .0, &mut size as *mut _ as u64) })?;
        Ok(unsafe { core::slice::from_raw_parts_mut(va as *mut u8, size as usize) })
    }
}
