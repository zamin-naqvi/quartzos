//! Inter-process communication objects: channels, service ports, shared memory.
//!
//! All three are kernel objects that processes reach through handles (see
//! `process::HandleTable`). Handles are the capabilities of QuartzOS: a
//! process can only talk to an object it holds a handle to.
//!
//! * **Channel**: a bidirectional pair of endpoints. Each direction is a
//!   bounded queue of messages (`MAX_MESSAGE` bytes, `CHANNEL_QUEUE_DEPTH`
//!   deep). A message may carry one handle, which is *moved* to the receiver;
//!   this is how capabilities (other channels, shared memory) travel between
//!   processes. When every handle to one end is closed, the other end sees
//!   `PeerClosed` once its queue drains.
//! * **Port**: a named rendezvous point. A server creates `"name"`; clients
//!   `connect("name")` and get one end of a fresh channel, the server
//!   `accept()`s the other. The name is released when the port's last handle
//!   closes.
//! * **Shm**: physical pages that several processes can map at once (the
//!   foundation for a userspace compositor sharing window buffers).
//!
//! Blocking: a receiver that finds its queue empty registers its thread id and
//! blocks; a sender wakes all registered receivers. The state check and the
//! transition to `Blocked` happen under the object lock with interrupts off, so
//! a wakeup can never be lost.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

use quartz_abi::{Error, CHANNEL_QUEUE_DEPTH, MAX_MESSAGE};

use crate::sched::{self, Tid};
use crate::sync::IrqMutex;
use crate::{pmm, vmm};

/// Anything a handle can refer to.
#[derive(Clone)]
pub enum Object {
    Channel(Arc<Endpoint>),
    Port(Arc<Port>),
    Shm(Arc<Shm>),
}

// ---------------------------------------------------------------- channels

pub struct Message {
    pub data: Vec<u8>,
    pub handle: Option<Object>,
}

struct ChanState {
    /// `q[s]` holds messages waiting to be received by side `s`.
    q: [VecDeque<Message>; 2],
    /// Threads blocked receiving on side `s`.
    waiters: [Vec<Tid>; 2],
    /// Side `s` has no open handles left.
    closed: [bool; 2],
}

pub struct Channel {
    st: IrqMutex<ChanState>,
}

/// One side of a channel. Handles hold `Arc<Endpoint>`; duplicated handles
/// share the same `Endpoint`, so the side closes when the last one drops.
pub struct Endpoint {
    chan: Arc<Channel>,
    side: usize,
    /// For the server end of a port connection: the pid that connected.
    peer_pid: u64,
}

pub fn channel_pair() -> (Arc<Endpoint>, Arc<Endpoint>) {
    make_pair(0)
}

/// A pair whose side-1 endpoint records server_peer_pid (port connections).
fn make_pair(server_peer_pid: u64) -> (Arc<Endpoint>, Arc<Endpoint>) {
    let chan = Arc::new(Channel {
        st: IrqMutex::new(ChanState {
            q: [VecDeque::new(), VecDeque::new()],
            waiters: [Vec::new(), Vec::new()],
            closed: [false, false],
        }),
    });
    (
        Arc::new(Endpoint { chan: chan.clone(), side: 0, peer_pid: 0 }),
        Arc::new(Endpoint { chan, side: 1, peer_pid: server_peer_pid }),
    )
}

fn connected_pair(client_pid: u64) -> (Arc<Endpoint>, Arc<Endpoint>) {
    make_pair(client_pid)
}

fn wake_all(list: &mut Vec<Tid>) {
    for t in list.drain(..) {
        sched::wake(t);
    }
}

/// Why a receive did not return a message.
pub enum RecvError {
    WouldBlock,
    PeerClosed,
    /// The next message is longer than the buffer; it stays queued.
    TooSmall(usize),
    Interrupted,
}

impl Endpoint {
    fn same_channel(&self, other: &Object) -> bool {
        matches!(other, Object::Channel(e) if Arc::ptr_eq(&e.chan, &self.chan))
    }

    /// Queue a message for the peer. On failure the attached handle is given
    /// back so the caller can keep it.
    pub fn send(&self, data: Vec<u8>, handle: Option<Object>) -> Result<(), (Error, Option<Object>)> {
        if data.len() > MAX_MESSAGE {
            return Err((Error::TooLarge, handle));
        }
        // Sending an endpoint through its own channel would create a
        // reference cycle that keeps the channel alive forever.
        if handle.as_ref().is_some_and(|h| self.same_channel(h)) {
            return Err((Error::InvalidArgument, handle));
        }
        let peer = 1 - self.side;
        let mut st = self.chan.st.lock();
        if st.closed[peer] {
            return Err((Error::PeerClosed, handle));
        }
        if st.q[peer].len() >= CHANNEL_QUEUE_DEPTH {
            return Err((Error::QueueFull, handle));
        }
        st.q[peer].push_back(Message { data, handle });
        let mut w = core::mem::take(&mut st.waiters[peer]);
        drop(st);
        wake_all(&mut w);
        Ok(())
    }

    /// Receive the next message whose length is at most `cap`.
    pub fn recv(&self, cap: usize, blocking: bool) -> Result<Message, RecvError> {
        let me = self.side;
        loop {
            {
                let mut st = self.chan.st.lock();
                if let Some(front) = st.q[me].front() {
                    if front.data.len() > cap {
                        return Err(RecvError::TooSmall(front.data.len()));
                    }
                    return Ok(st.q[me].pop_front().unwrap());
                }
                if st.closed[1 - me] {
                    return Err(RecvError::PeerClosed);
                }
                if !blocking {
                    return Err(RecvError::WouldBlock);
                }
                if sched::kill_pending() {
                    return Err(RecvError::Interrupted);
                }
                let tid = sched::current_tid();
                if !st.waiters[me].contains(&tid) {
                    st.waiters[me].push(tid);
                }
                sched::prepare_block();
            }
            sched::block();
        }
    }

    /// For OBJECT_WAIT: true if a receive would not block (a message is queued
    /// or the peer closed); otherwise register `tid` to be woken.
    pub fn ready_or_register(&self, tid: Tid) -> bool {
        let me = self.side;
        let mut st = self.chan.st.lock();
        if !st.q[me].is_empty() || st.closed[1 - me] {
            return true;
        }
        if !st.waiters[me].contains(&tid) {
            st.waiters[me].push(tid);
        }
        false
    }

    /// Pid of the process that connected (server ends from a port), else 0.
    pub fn peer_pid(&self) -> u64 {
        self.peer_pid
    }

    /// Messages waiting to be received on this side.
    pub fn pending(&self) -> usize {
        self.chan.st.lock().q[self.side].len()
    }

    pub fn peer_closed(&self) -> bool {
        self.chan.st.lock().closed[1 - self.side]
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        let me = self.side;
        let mut st = self.chan.st.lock();
        st.closed[me] = true;
        // Nobody can ever receive these; drop them (and any handles they
        // carry) now rather than keeping them until the peer closes too.
        let orphaned: VecDeque<Message> = core::mem::take(&mut st.q[me]);
        let mut w = core::mem::take(&mut st.waiters[1 - me]);
        drop(st);
        drop(orphaned);
        wake_all(&mut w);
    }
}

// ------------------------------------------------------------------- ports

struct PortState {
    pending: VecDeque<Arc<Endpoint>>,
    waiters: Vec<Tid>,
}

pub struct Port {
    name: String,
    st: IrqMutex<PortState>,
}

static REGISTRY: IrqMutex<BTreeMap<String, Weak<Port>>> = IrqMutex::new(BTreeMap::new());

/// Pending connections a port queues before `connect` fails with `QueueFull`.
const PORT_BACKLOG: usize = 32;

pub fn valid_port_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= quartz_abi::MAX_PORT_NAME
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
}

impl Port {
    pub fn create(name: &str) -> Result<Arc<Port>, Error> {
        if !valid_port_name(name) {
            return Err(Error::InvalidArgument);
        }
        let port = Arc::new(Port {
            name: String::from(name),
            st: IrqMutex::new(PortState { pending: VecDeque::new(), waiters: Vec::new() }),
        });
        let mut reg = REGISTRY.lock();
        if let Some(existing) = reg.get(name) {
            if existing.strong_count() > 0 {
                return Err(Error::AlreadyExists);
            }
        }
        reg.insert(String::from(name), Arc::downgrade(&port));
        Ok(port)
    }

    /// Connect to a named port; returns the client end of a new channel.
    pub fn connect(name: &str) -> Result<Arc<Endpoint>, Error> {
        let port = {
            let reg = REGISTRY.lock();
            reg.get(name).and_then(Weak::upgrade)
        }
        .ok_or(Error::NotFound)?;
        // `port` is dropped after the registry lock is released (its Drop may
        // need that lock).
        let (client, server) = connected_pair(sched::current_pid());
        let mut st = port.st.lock();
        if st.pending.len() >= PORT_BACKLOG {
            return Err(Error::QueueFull);
        }
        st.pending.push_back(server);
        let mut w = core::mem::take(&mut st.waiters);
        drop(st);
        wake_all(&mut w);
        Ok(client)
    }

    /// For OBJECT_WAIT: true if a connection is pending; otherwise register.
    pub fn ready_or_register(&self, tid: Tid) -> bool {
        let mut st = self.st.lock();
        if !st.pending.is_empty() {
            return true;
        }
        if !st.waiters.contains(&tid) {
            st.waiters.push(tid);
        }
        false
    }

    pub fn accept(&self, blocking: bool) -> Result<Arc<Endpoint>, Error> {
        loop {
            {
                let mut st = self.st.lock();
                if let Some(e) = st.pending.pop_front() {
                    return Ok(e);
                }
                if !blocking {
                    return Err(Error::WouldBlock);
                }
                if sched::kill_pending() {
                    return Err(Error::Interrupted);
                }
                let tid = sched::current_tid();
                if !st.waiters.contains(&tid) {
                    st.waiters.push(tid);
                }
                sched::prepare_block();
            }
            sched::block();
        }
    }
}

impl Drop for Port {
    fn drop(&mut self) {
        let mut reg = REGISTRY.lock();
        if let Some(w) = reg.get(&self.name) {
            if w.strong_count() == 0 {
                reg.remove(&self.name);
            }
        }
    }
}

// ----------------------------------------------------------- shared memory

/// Largest shared-memory object (64 MiB).
pub const MAX_SHM: u64 = 64 * 1024 * 1024;

pub struct Shm {
    frames: Vec<u64>,
}

impl Shm {
    pub fn create(size: u64) -> Result<Arc<Shm>, Error> {
        if size == 0 || size > MAX_SHM {
            return Err(Error::InvalidArgument);
        }
        let pages = size.div_ceil(4096) as usize;
        let mut frames = Vec::with_capacity(pages);
        for _ in 0..pages {
            match pmm::alloc_frame() {
                Some(f) => {
                    unsafe { core::ptr::write_bytes(vmm::phys_to_virt(f) as *mut u8, 0, 4096) };
                    frames.push(f);
                }
                None => {
                    for f in frames {
                        pmm::free_frame(f);
                    }
                    return Err(Error::NoMemory);
                }
            }
        }
        Ok(Arc::new(Shm { frames }))
    }

    pub fn frames(&self) -> &[u64] {
        &self.frames
    }

    pub fn size(&self) -> u64 {
        self.frames.len() as u64 * 4096
    }
}

impl Drop for Shm {
    fn drop(&mut self) {
        for &f in &self.frames {
            pmm::free_frame(f);
        }
    }
}

// ------------------------------------------------------------- self-test

/// Boot-time checks of channel semantics, run from the boot thread.
pub fn self_test() -> Result<(), &'static str> {
    let (a, b) = channel_pair();
    a.send(b"ping".to_vec(), None).map_err(|_| "send failed")?;
    let m = b.recv(16, false).map_err(|_| "recv failed")?;
    if m.data != b"ping" {
        return Err("payload mismatch");
    }
    if !matches!(b.recv(16, false), Err(RecvError::WouldBlock)) {
        return Err("empty queue did not report WouldBlock");
    }
    a.send(alloc::vec![0u8; 100], None).map_err(|_| "send 100 failed")?;
    if !matches!(b.recv(10, false), Err(RecvError::TooSmall(100))) {
        return Err("short buffer not reported");
    }
    let _ = b.recv(100, false);
    for _ in 0..CHANNEL_QUEUE_DEPTH {
        a.send(Vec::new(), None).map_err(|_| "fill failed")?;
    }
    if !matches!(a.send(Vec::new(), None), Err((Error::QueueFull, _))) {
        return Err("full queue accepted a message");
    }
    if !matches!(a.send(alloc::vec![0u8; MAX_MESSAGE + 1], None), Err((Error::TooLarge, _))) {
        return Err("oversized message accepted");
    }
    let a2 = Object::Channel(a.clone());
    if !matches!(b.send(Vec::new(), Some(a2)), Err((Error::InvalidArgument, _))) {
        return Err("allowed sending an endpoint over its own channel");
    }
    drop(a);
    // queued messages remain readable after the sender closes...
    for _ in 0..CHANNEL_QUEUE_DEPTH {
        b.recv(0, false).map_err(|_| "drain failed")?;
    }
    // ...then the closure is visible.
    if !matches!(b.recv(16, false), Err(RecvError::PeerClosed)) {
        return Err("peer close not reported");
    }
    let p = Port::create("kernel.selftest").map_err(|_| "port create")?;
    if Port::create("kernel.selftest").is_ok() {
        return Err("duplicate port name accepted");
    }
    let c = Port::connect("kernel.selftest").map_err(|_| "connect")?;
    let s = p.accept(false).map_err(|_| "accept")?;
    c.send(b"x".to_vec(), None).map_err(|_| "port channel send")?;
    if s.recv(1, false).map(|m| m.data).ok() != Some(b"x".to_vec()) {
        return Err("port channel recv");
    }
    drop(p);
    if Port::connect("kernel.selftest").is_ok() {
        return Err("name still registered after close");
    }
    let free0 = pmm::stats().0;
    let shm = Shm::create(3 * 4096 + 1).map_err(|_| "shm create")?;
    if shm.frames().len() != 4 {
        return Err("shm size rounding");
    }
    drop(shm);
    if pmm::stats().0 != free0 {
        return Err("shm leaked frames");
    }
    Ok(())
}
