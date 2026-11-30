ENTRY(amber_entry)
SECTIONS {
    . = 0;
    .amber : { *(.text.amber_entry) *(.text .text.*) *(.rodata .rodata.*) }
    .state : { *(.data .data.* .bss .bss.* .got .got.* .plt .plt.*) *(COMMON) }
    ASSERT(SIZEOF(.state) == 0, "verified command must use only position-independent code and constants")
    /DISCARD/ : { *(.comment .note.* .eh_frame .eh_frame.*) }
}
