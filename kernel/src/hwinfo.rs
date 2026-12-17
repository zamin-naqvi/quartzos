//! The hardware report behind `HW_INFO`: what the Task Manager and About
//! show. Plain `key=value` lines so any app (and the C SDK) can parse it.

use alloc::format;
use alloc::string::String;

pub fn report() -> String {
    let mut s = crate::smbios::text();
    // processor
    let f = crate::cpu::detect();
    s.push_str(&format!("cpu_vendor={}\n", f.vendor_str()));
    s.push_str(&format!("cpu_brand={}\n", crate::cpu::brand()));
    s.push_str(&format!("cpu_tsc_khz={}\n", crate::apic::tsc_khz()));
    for (i, (t, idle)) in crate::sched::cpu_ticks().iter().enumerate() {
        s.push_str(&format!("core={i}|{t}|{idle}\n"));
    }
    // memory
    let (free, _used, total) = crate::pmm::stats();
    s.push_str(&format!("mem_total={}\nmem_free={}\n", total as u64 * 4096, free as u64 * 4096));
    let (hu, hf) = crate::heap::stats();
    s.push_str(&format!("kernel_heap={}|{}\n", hu, hu + hf));
    let (bytes, files) = crate::memfs::usage();
    s.push_str(&format!("home={}|{}|{}\n", bytes, files, crate::memfs::MAX_TOTAL));
    s.push_str(&format!("home_store={}\n", crate::homestore::location()));
    for d in crate::usbstore::disks() {
        s.push_str(&format!("disk=usb{}|{}|{}|USB\n", d.id, d.name, d.blocks * d.block as u64));
    }
    // display / GPU
    let (w, h) = crate::mouse::bounds();
    s.push_str(&format!("display={w}x{h}\n"));
    for d in crate::pci::devices() {
        let line = format!("{:02x}:{:02x}.{}|{:04x}:{:04x}|{:02x}.{:02x}.{:02x}|{}", d.bus, d.dev, d.func, d.vendor, d.device, d.class, d.subclass, d.prog_if, crate::pci::kind(&d));
        if d.class == 0x03 {
            s.push_str(&format!("gpu={}|{}\n", crate::pci::vendor_name(d.vendor), line));
        }
        s.push_str(&format!("pci={line}\n"));
    }
    // storage
    for d in crate::ahci::disks() {
        s.push_str(&format!("disk={}|{}|{}|SATA\n", d.name, d.model, d.sectors * 512));
    }
    for d in crate::pci::find(0x01, 0x08, 0x02) {
        s.push_str(&format!("disk=nvme {:02x}:{:02x}.{}|NVMe SSD ({}) - no driver yet|0|NVMe\n", d.bus, d.dev, d.func, crate::pci::vendor_name(d.vendor)));
    }
    // drivers
    s.push_str(&format!("audio={}\n", if crate::hda::present() { crate::hda::name() } else { String::from("none") }));
    for l in crate::hda::diag().lines() {
        s.push_str(&format!("audio_diag={l}\n"));
    }
    let cam = crate::uvc::NAME.lock().clone();
    s.push_str(&format!("camera={}\n", if crate::uvc::PRESENT.load(core::sync::atomic::Ordering::Relaxed) { cam } else { String::from("none") }));
    s.push_str(&format!("touch={}\n", crate::inputlog::touchpad()));
    s.push_str(&format!("uptime_ms={}\n", crate::apic::now_ms()));
    s
}
