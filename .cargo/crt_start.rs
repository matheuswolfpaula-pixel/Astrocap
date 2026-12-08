#![no_std]

// Minimal x86_64 Linux glibc CRT entry point for environments without gcc/Scrt1.o.
core::arch::global_asm!(
    ".global _start",
    "_start:",
    "xor ebp, ebp",
    "mov r9, rdx",
    "pop rsi",
    "mov rdx, rsp",
    "and rsp, -16",
    "push rax",
    "push rsp",
    "xor r8d, r8d",
    "xor ecx, ecx",
    "mov rdi, qword ptr [rip + main@GOTPCREL]",
    "call __libc_start_main@PLT",
    "hlt",
);
