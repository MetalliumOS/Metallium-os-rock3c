/* SPDX-License-Identifier: GPL-2.0-only */
ENTRY(_start)
SECTIONS { . = 0; .text : { *(.text.head) *(.text .text.*) *(.rodata*) *(.data*) } _end = .; }
