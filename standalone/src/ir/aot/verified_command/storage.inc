/* The native runtime shares snapshot and lock formats with standalone/src/storage.rs. */
#define O_WRONLY 01
#define O_RDWR 02
#define O_CREAT 0100
#define O_EXCL 0200
#define O_NONBLOCK 04000
#define O_NOFOLLOW 0400000
#define O_CLOEXEC 02000000

enum {
    SYS_OPEN = 2, SYS_CLOSE = 3, SYS_FSTAT = 5, SYS_MUNMAP = 11,
    SYS_FLOCK = 73, SYS_FSYNC = 74, SYS_RENAME = 82, SYS_LINK = 86,
    SYS_UNLINK = 87, SYS_FCHMOD = 91
};
enum { LOCK_EX = 2, LOCK_NB = 4 };

struct cell {
    struct cell *child[2];
    i64 key, value, initial;
    unsigned height;
    int written, observed;
};

struct cell_page {
    u64 used;
    struct cell cells[72];
};

static struct cell *new_cell(struct runtime *runtime, i64 key) {
    _Static_assert(sizeof(struct cell_page) <= 4096, "cell page exceeds allocation");
    struct cell_page *arena = runtime->arena;
    if (!arena || arena->used == sizeof(arena->cells) / sizeof(arena->cells[0])) {
        runtime->arena = arena = allocate(runtime, 4096);
    }
    struct cell *cell = &arena->cells[arena->used++];
    cell->key = key;
    cell->height = 1;
    return cell;
}

static struct cell *find_cell(struct cell *root, i64 key) {
    while (root && root->key != key) root = root->child[key > root->key];
    return root;
}

static unsigned height(const struct cell *cell) { return cell ? cell->height : 0; }

static void measure_cell(struct cell *root) {
    unsigned left = height(root->child[0]), right = height(root->child[1]);
    root->height = 1 + (left > right ? left : right);
}

static struct cell *rotate_cell(struct cell *root, int direction) {
    struct cell *pivot = root->child[direction];
    root->child[direction] = pivot->child[!direction];
    pivot->child[!direction] = root;
    measure_cell(root);
    measure_cell(pivot);
    return pivot;
}

static struct cell *insert_cell(struct runtime *runtime, struct cell *root, i64 key, struct cell **cell) {
    if (!root) return *cell = new_cell(runtime, key);
    int direction = key > root->key;
    root->child[direction] = insert_cell(runtime, root->child[direction], key, cell);
    measure_cell(root);
    struct cell *child = root->child[direction];
    if (height(child) <= height(root->child[!direction]) + 1) return root;
    if (height(child->child[!direction]) > height(child->child[direction])) {
        root->child[direction] = rotate_cell(child, !direction);
    }
    return rotate_cell(root, direction);
}

static struct cell *read_faults(struct stream *stream) {
    struct cell *faults = 0;
    const enum stream_mode mode = stream->mode;
    if (mode == REQUEST) stream->mode = FAULT_PLAN;
    const int first = space(stream);
    if (first == 'n') {
        word(stream, "null");
    } else {
        const int object = first == '{';
        if (object) expect(stream, '{');
        if (!object || space(stream) != '}') {
            if (object) {
                expect_name(stream, "write");
                expect(stream, ':');
            }
            expect(stream, '[');
            struct runtime *runtime = stream->runtime;
            if (space(stream) != ']') {
                for (;;) {
                    if (!digit(space(stream))) stream_error(stream);
                    const i64 number = integer(stream);
                    if (number <= 0 || number > 0xffffffffL || find_cell(faults, number)) {
                        stream_error(stream);
                    }
                    struct cell *cell;
                    faults = insert_cell(runtime, faults, number, &cell);
                    if (space(stream) == ']') break;
                    expect(stream, ',');
                }
            }
            expect(stream, ']');
        }
        if (object) expect(stream, '}');
    }
    stream->mode = mode;
    return faults;
}

static i64 open_file(const char *path, unsigned flags, unsigned mode) {
    i64 fd;
    do { fd = syscall3(SYS_OPEN, (u64)path, flags | O_CLOEXEC, mode); } while (fd == -4);
    return fd;
}

static void close_file(i64 fd) { syscall3(SYS_CLOSE, (u64)fd, 0, 0); }
static i64 remove_file(const char *path) { return syscall3(SYS_UNLINK, (u64)path, 0, 0); }

static u64 string_length(const char *text) {
    u64 length = 0;
    while (text[length]) length++;
    return length;
}

static char *with_suffix(struct runtime *runtime, const char *prefix, u64 length, const char *suffix) {
    u64 extra = string_length(suffix);
    char *path = allocate(runtime, length + extra + 1);
    for (u64 i = 0; i < length; i++) path[i] = prefix[i];
    for (u64 i = 0; i <= extra; i++) path[length + i] = suffix[i];
    return path;
}

static const char native_owner[] = "amber-lock-v2 native\n";

static int native_marker(const char *path) {
    i64 fd = open_file(path, O_NONBLOCK | O_NOFOLLOW, 0);
    if (fd < 0) return 0;
    char bytes[sizeof(native_owner)];
    u64 used = 0;
    while (used < sizeof(bytes)) {
        i64 read = io(0, fd, bytes + used, sizeof(bytes) - used);
        if (read == -4) continue;
        if (read < 0) { used = 0; break; }
        if (read == 0) break;
        used += (u64)read;
    }
    close_file(fd);
    return equal(bytes, (unsigned)used, native_owner);
}

static void storage_release(struct runtime *runtime) {
    struct storage_file *file = &runtime->storage;
    if (file->temporary_owned) remove_file(file->temporary);
    if (file->pending_owned) remove_file(file->pending);
    if (file->marker_owned && native_marker(file->marker)) remove_file(file->marker);
    if (file->kernel_lock >= 0) close_file(file->kernel_lock);
    file->kernel_lock = -1;
    file->temporary_owned = file->pending_owned = file->marker_owned = 0;
}

static void storage_lock(struct runtime *runtime) {
    struct storage_file *file = &runtime->storage;
    file->marker = with_suffix(runtime, file->path, string_length(file->path), ".amber-lock");
    const char *kernel = with_suffix(runtime, file->marker, string_length(file->marker), ".native");
    file->pending = with_suffix(runtime, kernel, string_length(kernel), ".pending");
    file->kernel_lock = open_file(kernel, O_RDWR | O_CREAT | O_NOFOLLOW | O_NONBLOCK, 0666);
    if (file->kernel_lock < 0) FAIL(runtime, "amber: E_STORAGE: cannot open storage lock");
    i64 locked;
    do { locked = syscall3(SYS_FLOCK, (u64)file->kernel_lock, LOCK_EX | LOCK_NB, 0); } while (locked == -4);
    if (locked == -11) FAIL(runtime, "amber: E_CONCURRENT: storage write lock already exists");
    if (locked < 0) FAIL(runtime, "amber: E_STORAGE: cannot acquire storage lock");
    if (native_marker(file->marker) && remove_file(file->marker) < 0) {
        FAIL(runtime, "amber: E_STORAGE: cannot remove a stale native lock marker");
    }
    const i64 stale = remove_file(file->pending);
    if (stale != 0 && stale != -2) FAIL(runtime, "amber: E_STORAGE: cannot clear pending storage lock");
    i64 pending = open_file(file->pending, O_WRONLY | O_CREAT | O_EXCL, 0600);
    if (pending < 0) FAIL(runtime, "amber: E_STORAGE: cannot create storage lock marker");
    file->pending_owned = 1;
    const int wrote = output(pending, native_owner, sizeof(native_owner) - 1);
    close_file(pending);
    if (!wrote) FAIL(runtime, "amber: E_STORAGE: cannot initialize storage lock marker");
    const i64 linked = syscall3(SYS_LINK, (u64)file->pending, (u64)file->marker, 0);
    if (linked == -17) FAIL(runtime, "amber: E_CONCURRENT: storage write lock already exists");
    if (linked < 0) FAIL(runtime, "amber: E_STORAGE: cannot publish storage lock marker");
    file->marker_owned = 1;
    if (remove_file(file->pending) < 0) FAIL(runtime, "amber: E_STORAGE: cannot clean pending storage lock");
    file->pending_owned = 0;
}

__attribute__((noreturn)) static void file_error(struct runtime *runtime, int recording) {
    if (recording) FAIL(runtime, "amber: E_REPLAY: cannot read a regular recording file");
    FAIL(runtime, "amber: E_STORAGE: cannot read a regular snapshot file");
}

static unsigned file_mode(struct runtime *runtime, i64 fd, int recording) {
    /* x86-64 Linux fstat returns st_mode in the low half of the fourth word. */
    u64 status[18];
    if (syscall3(SYS_FSTAT, (u64)fd, (u64)status, 0) < 0) file_error(runtime, recording);
    const unsigned mode = (unsigned)status[3];
    if ((mode & 0170000) != 0100000) file_error(runtime, recording);
    return mode & 07777;
}

static struct snapshot read_regular(struct runtime *runtime, const char *path, int recording) {
    const i64 fd = open_file(path, (recording ? 0 : O_NOFOLLOW) | O_NONBLOCK, 0);
    if (fd == -2 && !recording) return (struct snapshot){0};
    if (fd < 0) file_error(runtime, recording);
    const unsigned mode = file_mode(runtime, fd, recording);
    u64 used = 0, capacity = 4096;
    char *bytes = allocate(runtime, capacity);
    for (;;) {
        if (used == capacity) {
            if (capacity > (~0UL >> 1)) file_error(runtime, recording);
            char *more = allocate(runtime, capacity * 2);
            for (u64 i = 0; i < used; i++) more[i] = bytes[i];
            syscall3(SYS_MUNMAP, (u64)bytes, capacity, 0);
            bytes = more;
            capacity *= 2;
        }
        const i64 read = io(0, fd, bytes + used, capacity - used);
        if (read == -4) continue;
        if (read < 0) file_error(runtime, recording);
        if (read == 0) break;
        used += (u64)read;
    }
    close_file(fd);
    return (struct snapshot){bytes, used, mode};
}

static i64 snapshot_integer(struct stream *stream) {
    char digits[20];
    const unsigned length = name_token(stream, digits, sizeof(digits));
    struct stream number = {.memory = digits, .length = length, .runtime = stream->runtime,
                            .mode = stream->mode};
    const i64 value = integer(&number);
    char canonical[21];
    char *end = canonical + sizeof(canonical);
    const char *start = decimal(end, value);
    if ((u64)(end - start) != length) stream_error(stream);
    for (unsigned i = 0; i < length; i++) {
        if (start[i] != digits[i]) stream_error(stream);
    }
    return value;
}

static u64 parse_entries(struct stream *stream) {
    struct runtime *runtime = stream->runtime;
    u64 nonzero = 0;
    expect(stream, '[');
    if (space(stream) != ']') {
        for (;;) {
            expect(stream, '[');
            const i64 key = snapshot_integer(stream);
            expect(stream, ',');
            const i64 value = snapshot_integer(stream);
            expect(stream, ']');
            if (find_cell(runtime->cells, key)) stream_error(stream);
            struct cell *cell;
            runtime->cells = insert_cell(runtime, runtime->cells, key, &cell);
            cell->initial = cell->value = value;
            nonzero += value != 0;
            if (space(stream) == ']') break;
            expect(stream, ',');
        }
    }
    expect(stream, ']');
    return nonzero;
}

static void storage_open(struct runtime *runtime) {
    storage_lock(runtime);
    struct snapshot contents = read_regular(runtime, runtime->storage.path, 0);
    runtime->storage.original = contents;
    if (!contents.bytes) return;
    struct stream source = {.memory = contents.bytes, .length = contents.length, .runtime = runtime,
                            .mode = SNAPSHOT};
    int seen = 0;
    expect(&source, '{');
    for (;;) {
        char name[7];
        unsigned length = name_token(&source, name, sizeof(name));
        expect(&source, ':');
        if (!(seen & 1) && equal(name, length, "format")) {
            seen |= 1;
            expect_name(&source, "amber-storage-v1");
        } else if (!(seen & 2) && equal(name, length, "entries")) {
            seen |= 2;
            parse_entries(&source);
        } else {
            stream_error(&source);
        }
        if (space(&source) == '}') break;
        expect(&source, ',');
    }
    expect(&source, '}');
    if (seen != 3 || space(&source) != -1) stream_error(&source);
}

static int output_integer(i64 fd, i64 value) {
    char number[21];
    char *end = number + sizeof(number);
    const char *start = decimal(end, value);
    return output(fd, start, (u64)(end - start));
}

#define OUT(fd, literal) output(fd, literal, sizeof(literal) - 1)

static int output_cells(i64 fd, const struct cell *cell, int observed, int *comma) {
    if (!cell) return 1;
    if (!output_cells(fd, cell->child[0], observed, comma)) return 0;
    const i64 value = observed ? cell->initial : cell->value;
    if (observed ? cell->observed : value != 0) {
        if ((*comma && !OUT(fd, ",")) || !OUT(fd, "[\"") || !output_integer(fd, cell->key) ||
            !OUT(fd, "\",\"") || !output_integer(fd, value) || !OUT(fd, "\"]")) return 0;
        *comma = 1;
    }
    return output_cells(fd, cell->child[1], observed, comma);
}

static int output_faults(const struct cell *cell, int *comma) {
    if (!cell) return 1;
    if (!output_faults(cell->child[0], comma) || (*comma && !OUT(1, ",")) ||
        !output_integer(1, cell->key)) return 0;
    *comma = 1;
    return output_faults(cell->child[1], comma);
}

static int snapshots_match(struct snapshot original, struct snapshot latest) {
    if ((!original.bytes != !latest.bytes) || original.length != latest.length) return 0;
    for (u64 i = 0; i < original.length; i++) {
        if (original.bytes[i] != latest.bytes[i]) return 0;
    }
    return 1;
}

static i64 open_temporary(struct runtime *runtime) {
    const char *path = runtime->storage.path;
    u64 parent = 0;
    for (u64 i = 0; path[i]; i++) if (path[i] == '/') parent = i + 1;
    char *temporary = with_suffix(runtime, path, parent, ".amber-write-000.tmp");
    for (unsigned attempt = 0; attempt < 128; attempt++) {
        u64 start = parent + sizeof(".amber-write-") - 1;
        temporary[start] = (char)('0' + attempt / 100);
        temporary[start + 1] = (char)('0' + (attempt / 10) % 10);
        temporary[start + 2] = (char)('0' + attempt % 10);
        i64 fd = open_file(temporary, O_CREAT | O_EXCL | O_WRONLY, 0600);
        if (fd >= 0) {
            runtime->storage.temporary = temporary;
            runtime->storage.temporary_owned = 1;
            return fd;
        }
        if (fd != -17) break;
    }
    FAIL(runtime, "amber: E_STORAGE: cannot reserve a storage temporary file");
}

static void storage_commit(struct runtime *runtime) {
    struct storage_file *file = &runtime->storage;
    const i64 fd = open_temporary(runtime);
    int comma = 0;
    if (!OUT(fd, "{\"format\":\"amber-storage-v1\",\"entries\":[") ||
        !output_cells(fd, runtime->cells, 0, &comma) || !OUT(fd, "]}\n")) {
        FAIL(runtime, "amber: E_STORAGE: cannot write snapshot");
    }
    if (file->original.bytes && syscall3(SYS_FCHMOD, (u64)fd, file->original.mode, 0) < 0) {
        FAIL(runtime, "amber: E_STORAGE: cannot preserve snapshot permissions");
    }
    i64 synced;
    do { synced = syscall3(SYS_FSYNC, (u64)fd, 0, 0); } while (synced == -4);
    if (synced < 0) FAIL(runtime, "amber: E_STORAGE: cannot sync snapshot");
    close_file(fd);
    const struct snapshot latest = read_regular(runtime, file->path, 0);
    if (!snapshots_match(file->original, latest)) FAIL(runtime, "amber: E_CONCURRENT: storage changed during execution");
    if (syscall3(SYS_RENAME, (u64)file->temporary, (u64)file->path, 0) < 0) {
        FAIL(runtime, "amber: E_STORAGE: cannot replace snapshot");
    }
    file->temporary_owned = 0;
}
