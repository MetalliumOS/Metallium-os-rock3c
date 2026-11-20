// SPDX-License-Identifier: GPL-2.0-only
// (GPL because the 64-byte header below follows Linux's documented arm64 Image header, which U-Boot's
// `booti` requires; see README.md. The code after the header is original.)
//
// Metallium-OS ROCK 3C boot test: prints on the debug UART (UART2, 0xFE660000, 32-bit registers, shift 2),
// dumps what U-Boot passed in, then echoes typed characters. Entered by `booti` at EL2 or EL1 with the
// DTB address in x0.

        .equ UART,  0xFE660000
        .equ LSR,   0x14            // reg 5, shifted by 2
        .equ LSR_THRE, 0x20
        .equ LSR_DR,   0x01

        .section .text.head, "ax"
        .global _start
_start:
        b       start_code                  // code0
        .word   0                           // code1
        .quad   0                           // text_offset: load anywhere
        .quad   _end - _start               // image size
        .quad   0xa                         // flags: little endian, 4K pages, placement anywhere
        .quad   0, 0, 0                     // reserved
        .word   0x644d5241                  // magic "ARM\x64"
        .word   0

start_code:
        mov     x19, x0                     // DTB pointer from U-Boot
        ldr     x20, =UART
        adr     x0, banner
        bl      puts

        adr     x0, s_el
        bl      puts
        mrs     x0, CurrentEL
        lsr     x0, x0, #2
        bl      puthex
        adr     x0, s_core
        bl      puts
        mrs     x0, mpidr_el1
        bl      puthex
        adr     x0, s_freq
        bl      puts
        mrs     x0, cntfrq_el0
        bl      puthex
        adr     x0, s_pc
        bl      puts
        adr     x0, _start
        bl      puthex
        adr     x0, s_dtb
        bl      puts
        mov     x0, x19
        bl      puthex
        adr     x0, s_magic
        bl      puts
        ldr     w0, [x19]
        rev     w0, w0                      // DTB is big endian
        bl      puthex
        adr     x0, s_size
        bl      puts
        ldr     w0, [x19, #4]
        rev     w0, w0
        bl      puthex
        adr     x0, s_echo
        bl      puts

echo:   ldr     w1, [x20, #LSR]
        tbz     w1, #0, echo                // wait for a received byte
        ldr     w0, [x20]
        and     w0, w0, #0xff
        cmp     w0, #'\r'
        b.ne    1f
        mov     w0, #'\n'
        bl      putc
        mov     w0, #'\r'
1:      bl      putc
        b       echo

// putc: w0 = byte
putc:   ldr     w1, [x20, #LSR]
        tbz     w1, #5, putc
        str     w0, [x20]
        ret

// puts: x0 = NUL-terminated string
puts:   mov     x9, x30
        mov     x10, x0
1:      ldrb    w0, [x10], #1
        cbz     w0, 2f
        cmp     w0, #'\n'
        b.ne    3f
        mov     w0, #'\r'
        bl      putc
        mov     w0, #'\n'
3:      bl      putc
        b       1b
2:      mov     x30, x9
        ret

// puthex: x0 = value, prints 0x................ and a newline
puthex: mov     x9, x30
        mov     x10, x0
        mov     w0, #'0'
        bl      putc
        mov     w0, #'x'
        bl      putc
        mov     x11, #60
1:      lsr     x12, x10, x11
        and     x12, x12, #0xf
        cmp     x12, #10
        b.lo    2f
        add     x12, x12, #('a' - '0' - 10)
2:      add     w0, w12, #'0'
        bl      putc
        subs    x11, x11, #4
        b.ge    1b
        mov     w0, #'\r'
        bl      putc
        mov     w0, #'\n'
        bl      putc
        mov     x30, x9
        ret

        .balign 8
banner: .asciz "\n*** Metallium-OS ROCK 3C boot test ***\n"
s_el:   .asciz "CurrentEL: "
s_core: .asciz "MPIDR:     "
s_freq: .asciz "CNTFRQ:    "
s_pc:   .asciz "loaded at: "
s_dtb:  .asciz "DTB addr:  "
s_magic:.asciz "DTB magic: "
s_size: .asciz "DTB size:  "
s_echo: .asciz "UART echo: type something\n"
        .balign 8
        .ltorg
_end:
