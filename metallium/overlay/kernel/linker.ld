/* SPDX-License-Identifier: GPL-2.0-only */
/* The kernel is a position-independent executable (ET_DYN) linked at the address QEMU loads it at, 0x40080000 (boot.S
   has the same number). boot.S applies the R_AARCH64_RELATIVE relocations and, in kaslr.rs / boot.S, moves the image to a
   random place in RAM. The image is in three page-aligned parts, which mmu.rs maps with different permissions: code up to __text_end (read +
   execute), read-only data up to __ro_end, the rest (read + write). */
ENTRY(_start)
SECTIONS
{
    . = 0x20080000;
    __kernel_start = .;
    ASSERT(__kernel_start == 0x20080000, "boot.S assumes the link address 0x20080000")
    .text : { KEEP(*(.text.boot0)) KEEP(*(.text.boot)) *(.text .text.*) }
    . = ALIGN(4096);
    __text_end = .;
    .dynsym : { *(.dynsym) }
    .dynstr : { *(.dynstr) }
    .gnu.hash : { *(.gnu.hash) }
    .hash : { *(.hash) }
    .rela.dyn : ALIGN(8) { __rela_start = .; *(.rela.dyn) __rela_end = .; }
    .rodata : ALIGN(8) { *(.rodata .rodata.*) }
    .data.rel.ro : { *(.data.rel.ro .data.rel.ro.*) }
    .dynamic : { *(.dynamic) }
    .got : { *(.got .got.plt) }
    . = ALIGN(4096);
    __ro_end = .;
    .data : ALIGN(8) { *(.data .data.*) }
    .bss : ALIGN(4096) {
        __bss_start = .;
        *(.bss .bss.*) *(COMMON)
        . = ALIGN(8);
        __bss_end = .;
    }
    . = ALIGN(4096);
    __stack_bottom = .;
    . += 0x14000; /* the boot core's stack: 64 KiB and the 16 KiB guard below it (mmu::KSTACK_*); the other cores' stacks are made from RAM (smp.rs) */
    __stack_top = .;
    __kernel_end = .;
    __image_size = ABSOLUTE(__kernel_end - __kernel_start);
    /DISCARD/ : { *(.eh_frame*) *(.comment) }
}
