/* Kernel ABI constants for the two freestanding ELF command runners. */
#if defined(__aarch64__)
enum {
    SYS_READ = 63, SYS_WRITE = 64, SYS_EXIT = 93, SYS_CLOCK_GETTIME = 113,
    SYS_GETRANDOM = 278, SYS_MMAP = 222, SYS_MUNMAP = 215,
    SYS_OPENAT = 56, SYS_CLOSE = 57, SYS_FSTAT = 80, SYS_FLOCK = 32,
    SYS_FSYNC = 82, SYS_FCHMOD = 52, SYS_UNLINKAT = 35, SYS_LINKAT = 37,
    SYS_RENAMEAT2 = 276, AT_FDCWD = -100, STAT_MODE_WORD = 2, O_NOFOLLOW = 0100000
};

static inline i64 syscall3(i64 service, u64 first, u64 second, u64 third) {
    register u64 x0 __asm__("x0") = first;
    register u64 x1 __asm__("x1") = second;
    register u64 x2 __asm__("x2") = third;
    register i64 x8 __asm__("x8") = service;
    __asm__ volatile ("svc #0" : "+r"(x0) : "r"(x1), "r"(x2), "r"(x8) : "memory");
    return (i64)x0;
}

static inline i64 syscall6(i64 service, u64 first, u64 second, u64 third,
                           u64 fourth, u64 fifth, u64 sixth) {
    register u64 x0 __asm__("x0") = first;
    register u64 x1 __asm__("x1") = second;
    register u64 x2 __asm__("x2") = third;
    register u64 x3 __asm__("x3") = fourth;
    register u64 x4 __asm__("x4") = fifth;
    register u64 x5 __asm__("x5") = sixth;
    register i64 x8 __asm__("x8") = service;
    __asm__ volatile ("svc #0" : "+r"(x0)
                      : "r"(x1), "r"(x2), "r"(x3), "r"(x4), "r"(x5), "r"(x8) : "memory");
    return (i64)x0;
}

static inline i64 kernel_open(const char *path, unsigned flags, unsigned mode) {
    return syscall6(SYS_OPENAT, (u64)AT_FDCWD, (u64)path, flags, mode, 0, 0);
}

static inline i64 kernel_unlink(const char *path) {
    return syscall3(SYS_UNLINKAT, (u64)AT_FDCWD, (u64)path, 0);
}

static inline i64 kernel_link(const char *from, const char *to) {
    return syscall6(SYS_LINKAT, (u64)AT_FDCWD, (u64)from, (u64)AT_FDCWD, (u64)to, 0, 0);
}

static inline i64 kernel_rename(const char *from, const char *to) {
    return syscall6(SYS_RENAMEAT2, (u64)AT_FDCWD, (u64)from, (u64)AT_FDCWD, (u64)to, 0, 0);
}
#elif defined(__x86_64__)
enum {
    SYS_READ = 0, SYS_WRITE = 1, SYS_EXIT = 60, SYS_CLOCK_GETTIME = 228,
    SYS_GETRANDOM = 318, SYS_MMAP = 9, SYS_MUNMAP = 11,
    SYS_OPEN = 2, SYS_CLOSE = 3, SYS_FSTAT = 5, SYS_FLOCK = 73, SYS_FSYNC = 74,
    SYS_RENAME = 82, SYS_LINK = 86, SYS_UNLINK = 87, SYS_FCHMOD = 91,
    STAT_MODE_WORD = 3, O_NOFOLLOW = 0400000
};

static inline i64 syscall3(i64 service, u64 first, u64 second, u64 third) {
    i64 result;
    __asm__ volatile ("syscall" : "=a"(result)
                      : "0"(service), "D"(first), "S"(second), "d"(third)
                      : "rcx", "r11", "memory");
    return result;
}

static inline i64 syscall6(i64 service, u64 first, u64 second, u64 third,
                           u64 fourth, u64 fifth, u64 sixth) {
    i64 result;
    register u64 r10 __asm__("r10") = fourth;
    register u64 r8 __asm__("r8") = fifth;
    register u64 r9 __asm__("r9") = sixth;
    __asm__ volatile ("syscall" : "=a"(result)
                      : "0"(service), "D"(first), "S"(second), "d"(third),
                        "r"(r10), "r"(r8), "r"(r9)
                      : "rcx", "r11", "memory");
    return result;
}

static inline i64 kernel_open(const char *path, unsigned flags, unsigned mode) {
    return syscall3(SYS_OPEN, (u64)path, flags, mode);
}

static inline i64 kernel_unlink(const char *path) { return syscall3(SYS_UNLINK, (u64)path, 0, 0); }
static inline i64 kernel_link(const char *from, const char *to) {
    return syscall3(SYS_LINK, (u64)from, (u64)to, 0);
}

static inline i64 kernel_rename(const char *from, const char *to) {
    return syscall3(SYS_RENAME, (u64)from, (u64)to, 0);
}
#else
#error "unsupported freestanding Linux command architecture"
#endif
