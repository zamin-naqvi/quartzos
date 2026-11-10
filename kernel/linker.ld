/* Higher-half kernel link script.
 *
 * The kernel is linked to run at -2 GiB (0xffffffff80000000). Our bootloader
 * loads each PT_LOAD segment to physical frames it allocates, then maps them at
 * these virtual addresses before jumping to _start. Segments are page-aligned
 * and split by permission so the bootloader can map them W^X. */

ENTRY(_start)

KERNEL_VIRT_BASE = 0xffffffff80000000;

PHDRS
{
    text    PT_LOAD FLAGS(0x5); /* R-X */
    rodata  PT_LOAD FLAGS(0x4); /* R-- */
    data    PT_LOAD FLAGS(0x6); /* RW- */
}

SECTIONS
{
    . = KERNEL_VIRT_BASE;
    __kernel_start = .;

    .text : ALIGN(4K) {
        *(.text .text.*)
    } :text

    . = ALIGN(4K);
    .rodata : ALIGN(4K) {
        *(.rodata .rodata.*)
        *(.srodata .srodata.*)
    } :rodata

    . = ALIGN(4K);
    .data : ALIGN(4K) {
        *(.data .data.*)
        *(.sdata .sdata.*)
        *(.got .got.*)
    } :data

    .bss : ALIGN(4K) {
        __bss_start = .;
        *(.bss .bss.*)
        *(.sbss .sbss.*)
        *(COMMON)
        __bss_end = .;
    } :data

    . = ALIGN(4K);
    __kernel_end = .;

    /DISCARD/ : {
        *(.eh_frame .eh_frame_hdr)
        *(.note .note.*)
        *(.comment)
    }
}
