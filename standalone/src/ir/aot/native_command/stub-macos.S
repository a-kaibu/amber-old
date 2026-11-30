.text
.p2align 4
.globl _amber_invoke
_amber_invoke:
    ret
    .ascii "amber-command-invoke-v1"

.p2align 4
.globl _amber_metadata
_amber_metadata:
    mov w0,#0
    ret
    .ascii "amber-command-metadata-v1"
    .space 64-(.-_amber_metadata)

.p2align 4
.globl _amber_dispatch
_amber_dispatch:
    b 1f
    .ascii "amber-command-dispatch-v1"
    .p2align 2
1:  b _amber_command_effect

// Keep the segment index stable when the Amber linker replaces the blank page.
.section __AMBER,__code,regular,pure_instructions
.p2align 14
.globl _amber_code_space
_amber_code_space:
.space 16384
