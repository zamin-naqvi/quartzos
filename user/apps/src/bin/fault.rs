//! fault: deliberately misbehaves so isolation can be tested. Each mode must
//! get this process terminated by the kernel while everything else keeps
//! running.
//!
//!   fault null     read address 0                 -> #PF (14)
//!   fault kread    read kernel memory             -> #PF (14)
//!   fault kwrite   write kernel memory            -> #PF (14)
//!   fault wx       write to its own code page     -> #PF (14)
//!   fault priv     execute `cli` (ring 0 only)    -> #GP (13)
//!   fault cr3      write CR3                      -> #GP (13)
//!   fault int      `int 0x80` (gate is DPL 0)     -> #GP (13)
//!   fault ud       `ud2`                          -> #UD (6)
//!   fault div      divide by zero                 -> #DE (0)
//!   fault stack    unbounded recursion            -> #PF (14) on the guard page
//!   fault io       `in` from an I/O port          -> #GP (13)

#![no_std]
#![no_main]

use core::arch::asm;
use libquartz::prelude::*;

libquartz::entry!(main);

#[inline(never)]
#[allow(unconditional_recursion)] // the point: overflow the stack
fn recurse(n: u64) -> u64 {
    let pad = [n; 64];
    core::hint::black_box(&pad);
    recurse(n + 1) + pad[3]
}

fn main(args: Args) -> i32 {
    let mode = args.get(1).unwrap_or("");
    println!("fault: attempting '{mode}' (the kernel should terminate this process)");
    unsafe {
        match mode {
            "null" => {
                let v = core::ptr::read_volatile(core::ptr::null::<u64>());
                core::hint::black_box(v);
            }
            "kread" => {
                let v = core::ptr::read_volatile(0xffff_ffff_8000_0000 as *const u64);
                core::hint::black_box(v);
            }
            "kwrite" => core::ptr::write_volatile(0xffff_8000_0010_0000 as *mut u64, 0xdead),
            "wx" => core::ptr::write_volatile(main as *const () as *mut u8, 0xC3),
            "priv" => asm!("cli"),
            "cr3" => asm!("mov cr3, {}", in(reg) 0u64),
            "int" => asm!("int 0x80"),
            "ud" => asm!("ud2"),
            "div" => {
                // A raw `div`: Rust's `/` would check for zero and panic
                // before the CPU ever executes the instruction.
                asm!("xor edx, edx", "div rcx", in("rcx") 0u64, inout("rax") 10u64 => _, out("rdx") _);
            }
            "stack" => {
                core::hint::black_box(recurse(0));
            }
            "io" => {
                let v: u8;
                asm!("in al, dx", out("al") v, in("dx") 0x60u16);
                core::hint::black_box(v);
            }
            _ => {
                println!("usage: fault null|kread|kwrite|wx|priv|cr3|int|ud|div|stack|io");
                return 2;
            }
        }
    }
    println!("fault: '{mode}' did NOT fault - isolation failure");
    1
}
