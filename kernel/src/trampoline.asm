; AP startup trampoline.
;
; Application processors begin executing here in 16-bit real mode after an
; INIT-SIPI-SIPI, at physical address TRAMP (SIPI vector << 12). We copy this
; blob there, patch CR3/entry/stack, then walk the CPU up through protected mode
; into 64-bit long mode on the kernel's page tables, and call the Rust AP entry.
;
; Fixed layout (patched by the BSP, linear addresses):
;   TRAMP+0x10 : u64 CR3
;   TRAMP+0x18 : u64 entry (64-bit Rust ap_main)
;   TRAMP+0x20 : u64 stack top
; Code begins at TRAMP+0x28.

bits 16
org 0
TRAMP equ 0x8000

ap16:
    jmp short start16
    times 0x10-($-$$) db 0
dd_cr3:    dq 0            ; 0x10
dd_entry:  dq 0            ; 0x18
dd_stack:  dq 0            ; 0x20

start16:                   ; 0x28
    cli
    cld
    xor ax, ax
    mov ds, ax
    mov es, ax
    mov ss, ax
    lgdt [TRAMP + gdt_ptr]
    mov eax, cr0
    or eax, 1              ; PE
    mov cr0, eax
    jmp 0x08:(TRAMP + start32)

bits 32
start32:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov fs, ax
    mov gs, ax
    mov eax, cr4
    or eax, (1 << 5)       ; PAE
    mov cr4, eax
    mov eax, [TRAMP + dd_cr3]
    mov cr3, eax
    mov ecx, 0xC0000080    ; IA32_EFER
    rdmsr
    or eax, (1 << 8) | (1 << 11) ; LME | NXE
    wrmsr
    mov eax, cr0
    or eax, (1 << 31)      ; PG
    mov cr0, eax
    jmp 0x18:(TRAMP + start64)

bits 64
start64:
    mov ax, 0x20
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov rsp, [TRAMP + dd_stack]
    mov rax, [TRAMP + dd_entry]
    call rax
.hang:
    hlt
    jmp .hang

align 16
gdt32:
    dq 0x0000000000000000  ; null
    dq 0x00CF9A000000FFFF  ; 0x08 32-bit code
    dq 0x00CF92000000FFFF  ; 0x10 32-bit data
    dq 0x00AF9A000000FFFF  ; 0x18 64-bit code (L=1)
    dq 0x00AF92000000FFFF  ; 0x20 64-bit data
gdt_ptr:
    dw gdt_ptr - gdt32 - 1
    dd TRAMP + gdt32
