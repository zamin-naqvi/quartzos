//! Global Descriptor Table and Task State Segment.
//!
//! Layout (fixed; the SYSCALL/SYSRET instructions depend on it):
//!
//! | selector | descriptor        |
//! |----------|-------------------|
//! | 0x00     | null              |
//! | 0x08     | kernel code (DPL0)|
//! | 0x10     | kernel data (DPL0)|
//! | 0x18     | user data   (DPL3)| -> user SS = 0x1B
//! | 0x20     | user code   (DPL3)| -> user CS = 0x23
//! | 0x28     | TSS (16 bytes)    |
//!
//! `SYSCALL` loads CS = STAR[47:32] = 0x08 and SS = 0x10. `SYSRET` (64-bit)
//! loads CS = STAR[63:48] + 16 = 0x20|3 and SS = STAR[63:48] + 8 = 0x18|3, so
//! STAR[63:48] is 0x10.
//!
//! The TSS carries two things:
//! * `RSP0`: the kernel stack the CPU switches to when an interrupt or
//!   exception arrives while running user code. The scheduler rewrites it on
//!   every switch to the current thread's kernel stack top.
//! * IST slot 0: a dedicated stack for the double-fault handler, so it runs
//!   even if the kernel stack overflowed.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicPtr, Ordering};

use crate::percpu::MAX_CPUS;

use spin::Lazy;
use x86_64::instructions::segmentation::{Segment, CS, DS, ES, SS};
use x86_64::instructions::tables::load_tss;
use x86_64::structures::gdt::{Descriptor, GlobalDescriptorTable, SegmentSelector};
use x86_64::structures::tss::TaskStateSegment;
use x86_64::VirtAddr;

/// IST slot used by the double-fault handler.
pub const DOUBLE_FAULT_IST_INDEX: u16 = 0;

pub const KERNEL_CS: u16 = 0x08;
pub const KERNEL_SS: u16 = 0x10;
pub const USER_SS: u16 = 0x18 | 3;
pub const USER_CS: u16 = 0x20 | 3;

const IST_STACK_SIZE: usize = 4096 * 5;
static mut DF_STACK: [u8; IST_STACK_SIZE] = [0; IST_STACK_SIZE];

/// The TSS lives in a cell because RSP0 changes at runtime. Only the
/// scheduler writes it, with interrupts disabled, on the BSP.
struct TssCell(UnsafeCell<TaskStateSegment>);
unsafe impl Sync for TssCell {}

static TSS: Lazy<TssCell> = Lazy::new(|| {
    let mut tss = TaskStateSegment::new();
    tss.interrupt_stack_table[DOUBLE_FAULT_IST_INDEX as usize] = {
        let start = VirtAddr::from_ptr(core::ptr::addr_of!(DF_STACK));
        start + IST_STACK_SIZE as u64 // stacks grow down: point at the top
    };
    TssCell(UnsafeCell::new(tss))
});

struct Selectors {
    kcode: SegmentSelector,
    kdata: SegmentSelector,
    tss: SegmentSelector,
}

static GDT: Lazy<(GlobalDescriptorTable, Selectors)> = Lazy::new(|| {
    let mut gdt = GlobalDescriptorTable::new();
    let kcode = gdt.append(Descriptor::kernel_code_segment());
    let kdata = gdt.append(Descriptor::kernel_data_segment());
    let udata = gdt.append(Descriptor::user_data_segment());
    let ucode = gdt.append(Descriptor::user_code_segment());
    // SAFETY: the TSS is a 'static that is never moved.
    let tss = gdt.append(Descriptor::tss_segment(unsafe { &*TSS.0.get() }));
    assert_eq!(kcode.0, KERNEL_CS);
    assert_eq!(kdata.0, KERNEL_SS);
    assert_eq!(udata.0, USER_SS);
    assert_eq!(ucode.0, USER_CS);
    (gdt, Selectors { kcode, kdata, tss })
});

/// Load the GDT, reload the segment registers, and install the TSS (BSP).
pub fn init() {
    GDT.0.load();
    unsafe {
        CS::set_reg(GDT.1.kcode);
        DS::set_reg(GDT.1.kdata);
        ES::set_reg(GDT.1.kdata);
        SS::set_reg(GDT.1.kdata);
        load_tss(GDT.1.tss);
    }
}

/// Each CPU's TSS (index 0 = the BSP's static one; APs get their own).
#[allow(clippy::declare_interior_mutable_const)]
const NO_TSS: AtomicPtr<TaskStateSegment> = AtomicPtr::new(core::ptr::null_mut());
static TSS_OF: [AtomicPtr<TaskStateSegment>; MAX_CPUS] = [NO_TSS; MAX_CPUS];

/// Load the shared GDT and segments on an application processor, without a
/// TSS (for a parked AP that will never run threads).
pub fn load_on_ap() {
    GDT.0.load();
    unsafe {
        CS::set_reg(GDT.1.kcode);
        DS::set_reg(GDT.1.kdata);
        ES::set_reg(GDT.1.kdata);
        SS::set_reg(GDT.1.kdata);
    }
}

/// Give AP `cpu` its own GDT and TSS (with its own double-fault stack) and
/// load them. Same selectors as the BSP's, so SYSCALL/SYSRET work unchanged.
/// A TSS can only be loaded by one CPU at a time (`ltr` marks it busy).
pub fn init_ap(cpu: usize) {
    use alloc::boxed::Box;
    let df_stack: &'static mut [u8] = Box::leak(alloc::vec![0u8; IST_STACK_SIZE].into_boxed_slice());
    let mut tss = TaskStateSegment::new();
    tss.interrupt_stack_table[DOUBLE_FAULT_IST_INDEX as usize] = VirtAddr::from_ptr(df_stack.as_ptr()) + IST_STACK_SIZE as u64;
    let tss: &'static mut TaskStateSegment = Box::leak(Box::new(tss));
    let tss_ptr: *mut TaskStateSegment = tss;
    let gdt: &'static mut GlobalDescriptorTable = Box::leak(Box::new(GlobalDescriptorTable::new()));
    let kcode = gdt.append(Descriptor::kernel_code_segment());
    let kdata = gdt.append(Descriptor::kernel_data_segment());
    gdt.append(Descriptor::user_data_segment());
    gdt.append(Descriptor::user_code_segment());
    // SAFETY: leaked, so it lives (and stays put) forever.
    let tss_sel = gdt.append(Descriptor::tss_segment(unsafe { &*tss_ptr }));
    gdt.load();
    unsafe {
        CS::set_reg(kcode);
        DS::set_reg(kdata);
        ES::set_reg(kdata);
        SS::set_reg(kdata);
        load_tss(tss_sel);
    }
    TSS_OF[cpu].store(tss_ptr, Ordering::SeqCst);
}

/// Set the stack CPU `cpu` loads on an interrupt from ring 3.
/// Must be called on that CPU with interrupts disabled.
pub fn set_kernel_stack(cpu: usize, top: u64) {
    let p = if cpu == 0 { TSS.0.get() } else { TSS_OF[cpu].load(Ordering::Relaxed) };
    if !p.is_null() {
        unsafe { (*p).privilege_stack_table[0] = VirtAddr::new(top) };
    }
}
