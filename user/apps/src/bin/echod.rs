//! echod: a named IPC service. Registers the port `echo`, serves any number
//! of clients at once, and replies to each message with the same bytes. A
//! client sending `quit` stops the server.
//!
//!   echod [name]   (default port name: echo)

#![no_std]
#![no_main]

use libquartz::abi::{Error, MAX_MESSAGE};
use libquartz::prelude::*;

libquartz::entry!(main);

fn main(args: Args) -> i32 {
    let name = args.get(1).unwrap_or("echo");
    let port = match Port::create(name) {
        Ok(p) => p,
        Err(e) => {
            println!("echod: cannot register '{name}': {}", e.name());
            return 1;
        }
    };
    println!("echod: serving port '{name}' as pid {}", process::getpid());
    let mut clients: Vec<Channel> = Vec::new();
    let mut buf = vec![0u8; MAX_MESSAGE];
    let mut served = 0u64;
    loop {
        let mut idle = true;
        while let Ok(c) = port.try_accept() {
            clients.push(c);
            idle = false;
        }
        let mut i = 0;
        while i < clients.len() {
            match clients[i].try_recv(&mut buf) {
                Ok(r) => {
                    idle = false;
                    if &buf[..r.len] == b"quit" {
                        let _ = clients[i].send(b"bye");
                        println!("echod: quit after {served} messages");
                        return 0;
                    }
                    let _ = clients[i].send_all(&buf[..r.len]);
                    served += 1;
                    i += 1;
                }
                Err(Error::PeerClosed) => {
                    clients.swap_remove(i);
                }
                Err(_) => i += 1,
            }
        }
        if idle {
            // Sleep until a client connects or sends (up to 31 clients watched).
            let mut hs: Vec<u64> = vec![port.0.raw()];
            hs.extend(clients.iter().take(31).map(|c| c.0.raw()));
            let _ = libquartz::ipc::wait(&hs, 1000);
        }
    }
}
