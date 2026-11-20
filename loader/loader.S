// SPDX-License-Identifier: GPL-2.0-only
// (GPL because of the arm64 Image header U-Boot's `booti` requires; the code is original.)
//
// Serial chain loader for the ROCK 3C. It stays on the SD card; new kernels are sent to it over the debug
// UART by scripts/metallium-load.py, so testing does not need the card to be moved. Protocol (host -> board):
//   "MLDR" size(u32 LE) checksum(u32 LE: sum of all payload bytes) payload...   board answers 'K' after every
//   512 bytes, then "OK" or "BAD". "MRST" makes the board reset through PSCI.
// The payload is an arm64 Image; it is copied to LOAD and entered at EL2 with the MMU off and x0 = the DTB,
// exactly as U-Boot's `booti` does.

        .equ UART,  0xFE660000
        .equ LSR,   0x14
        .equ LOAD,  0x04000000          // 64 MiB: above this loader (0x400000), below the DTB (0x8300000)
        .equ CHUNK, 512

        .section .text.head, "ax"
        .global _start
_start:
        b       start_code
        .word   0
        .quad   0
        .quad   _end - _start
        .quad   0xa
        .quad   0, 0, 0
        .word   0x644d5241
        .word   0

start_code:
        mov     x19, x0                     // DTB pointer
        ldr     x20, =UART
        adr     x0, s_banner
        bl      puts
restart:
        mrs     x21, cntpct_el0
        mrs     x9, cntfrq_el0
        add     x21, x21, x9                // next "READY" print: one second from now
        mov     x22, #0                     // last four bytes received
wait:   ldr     w1, [x20, #LSR]
        tbnz    w1, #0, 1f
        mrs     x9, cntpct_el0
        cmp     x9, x21
        b.lo    wait
        mrs     x10, cntfrq_el0
        add     x21, x9, x10
        adr     x0, s_ready
        bl      puts
        b       wait
1:      ldr     w0, [x20]
        and     w0, w0, #0xff
        lsl     x22, x22, #8
        orr     x22, x22, x0
        mov     x9, #0xffffffff
        and     x22, x22, x9
        ldr     x9, =0x4d4c4452             // "MLDR"
        cmp     x22, x9
        b.eq    receive
        ldr     x9, =0x4d525354             // "MRST"
        cmp     x22, x9
        b.ne    wait
        // PSCI SYSTEM_RESET through BL31
        ldr     w0, =0x84000009
        smc     #0
        b       wait

receive:
        bl      getc32                      // size
        mov     x23, x0
        bl      getc32                      // expected checksum
        mov     x24, x0
        ldr     x25, =LOAD
        mov     x26, #0                     // received
        mov     x27, #0                     // running checksum
1:      cmp     x26, x23
        b.hs    done
        bl      getc
        strb    w0, [x25, x26]
        add     x27, x27, x0
        add     x26, x26, #1
        and     x9, x26, #(CHUNK - 1)
        cbnz    x9, 1b
        mov     w0, #'K'
        bl      putc
        b       1b
done:   mov     x9, #0xffffffff
        and     x27, x27, x9
        cmp     x27, x24
        b.eq    2f
        adr     x0, s_bad
        bl      puts
        b       restart
2:      mov     w0, #'K'                    // ack the last (partial) chunk too
        bl      putc
        adr     x0, s_ok
        bl      puts
        // wait until the transmit FIFO is empty so the message is out before the kernel takes over the UART
3:      ldr     w1, [x20, #LSR]
        tbz     w1, #6, 3b                  // TEMT
        mov     x0, x19
        mov     x1, xzr
        mov     x2, xzr
        mov     x3, xzr
        dsb     sy
        ic      iallu
        dsb     sy
        isb
        ldr     x4, =LOAD
        br      x4

getc:   ldr     w1, [x20, #LSR]
        tbz     w1, #0, getc
        ldr     w0, [x20]
        and     w0, w0, #0xff
        ret

getc32: mov     x9, x30
        mov     x10, #0
        mov     x11, #0
1:      bl      getc
        lsl     x0, x0, x11
        orr     x10, x10, x0
        add     x11, x11, #8
        cmp     x11, #32
        b.lo    1b
        mov     x0, x10
        mov     x30, x9
        ret

putc:   ldr     w1, [x20, #LSR]
        tbz     w1, #5, putc
        str     w0, [x20]
        ret

puts:   mov     x9, x30
        mov     x10, x0
1:      ldrb    w0, [x10], #1
        cbz     w0, 2f
        bl      putc
        b       1b
2:      mov     x30, x9
        ret

        .balign 8
s_banner: .asciz "\r\n*** Metal chain loader (ROCK 3C) ***\r\n"
s_ready:  .asciz "LOADER READY\r\n"
s_ok:     .asciz "OK\r\n"
s_bad:    .asciz "BAD\r\n"
        .balign 8
        .ltorg
_end:
