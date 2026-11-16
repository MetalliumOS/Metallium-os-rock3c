ENTRY(_start)
SECTIONS { . = 0; .text : { *(.text.head) *(.text .text.*) *(.rodata*) *(.data*) } _end = .; }
