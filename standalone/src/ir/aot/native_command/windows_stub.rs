#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    r#"
.text
.p2align 4
.globl amber_invoke
amber_invoke:
    ret
    .ascii "amber-command-invoke-v1"

.p2align 4
.globl amber_metadata
amber_metadata:
    xor eax,eax
    ret
    .ascii "amber-command-metadata-v1"
    .space 64-(.-amber_metadata),0x90

.p2align 4
.globl amber_dispatch
amber_dispatch:
    .byte 0xeb
    .byte 1f - . - 1
    .ascii "amber-command-dispatch-v1"
1:  jmp amber_command_effect
"#
);

#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(
    r#"
.text
.p2align 4
.globl amber_invoke
amber_invoke:
    ret
    .ascii "amber-command-invoke-v1"

.p2align 4
.globl amber_metadata
amber_metadata:
    mov w0,#0
    ret
    .ascii "amber-command-metadata-v1"
    .space 64-(.-amber_metadata)

.p2align 4
.globl amber_dispatch
amber_dispatch:
    b 1f
    .ascii "amber-command-dispatch-v1"
    .p2align 2
1:  b amber_command_effect
"#
);
