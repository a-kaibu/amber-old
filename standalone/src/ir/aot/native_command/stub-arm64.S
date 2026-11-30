.text
.p2align 4
.globl amber_invoke
.type amber_invoke,%function
amber_invoke:
    ret
    .ascii "amber-command-invoke-v1"
.size amber_invoke, .-amber_invoke

.p2align 4
.globl amber_metadata
.type amber_metadata,%function
amber_metadata:
    mov w0,#0
    ret
    .ascii "amber-command-metadata-v1"
    .space 64-(.-amber_metadata)
.size amber_metadata, .-amber_metadata

.p2align 4
.globl amber_dispatch
.type amber_dispatch,%function
amber_dispatch:
    b 1f
    .ascii "amber-command-dispatch-v1"
    .p2align 2
1:  b amber_command_effect
.size amber_dispatch, .-amber_dispatch

.section .note.GNU-stack,"",%progbits
