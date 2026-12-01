/* Freestanding Linux startup code. The compiler links the Amber body. */
typedef unsigned long u64;
typedef long i64;
#define CLOCK_EPOCH 1700000000UL

#include "linux.inc"

#ifdef __clang__
/* Clang can lower aggregate initialization and copies to these functions. */
void *memset(void *destination, int byte, __SIZE_TYPE__ length) {
    volatile unsigned char *out = destination;
    while (length--) *out++ = (unsigned char)byte;
    return destination;
}

void *memcpy(void *destination, const void *source, __SIZE_TYPE__ length) {
    volatile unsigned char *out = destination;
    const unsigned char *in = source;
    while (length--) *out++ = *in++;
    return destination;
}
#endif

struct cell;
struct cell_page;
struct trace_page;
struct replay;
struct snapshot {
    char *bytes;
    u64 length;
    unsigned mode;
};

struct storage_file {
    const char *path, *marker, *pending, *temporary;
    i64 kernel_lock;
    int marker_owned, pending_owned, temporary_owned;
    struct snapshot original;
};

struct runtime {
    /* These leading pointers are read by the generated import trampolines. */
    i64 (*clock)(struct runtime *);
    i64 (*roll)(struct runtime *);
    i64 (*load)(struct runtime *, i64);
    i64 (*save)(struct runtime *, i64, i64);
    i64 (*state)(struct runtime *, i64);
    i64 (*require)(struct runtime *, i64);
    struct trace_page *first, *last;
    struct cell_page *arena;
    struct cell *cells, *failed_writes;
    const char *replay_path;
    struct replay *replay;
    struct storage_file storage;
    u64 time, writes, observed, changed;
    unsigned random;
    int trace;
};

typedef int (*checked_fn)(const i64 *, i64 *, struct runtime *);

/* Addresses are offsets from the start of the read-only table. */
struct command {
    u64 name, layout, arity, guard;
};

struct command_table {
    u64 inputs, results, count, dispatch, name_bytes;
    struct command entries[];
};

static inline i64 io(i64 service, i64 fd, const char *bytes, u64 length) {
    return syscall3(service, (u64)fd, (u64)bytes, length);
}

__attribute__((noreturn)) static void finish(int status) {
    syscall3(SYS_EXIT, (u64)status, 0, 0);
    __builtin_unreachable();
}

static int output(i64 fd, const char *bytes, u64 left) {
    while (left) {
        i64 length = io(SYS_WRITE, fd, bytes, left);
        if (length == -4) continue; /* EINTR */
        if (length <= 0) return 0;
        bytes += length;
        left -= (u64)length;
    }
    return 1;
}

static void storage_release(struct runtime *runtime);

__attribute__((noreturn)) static void runtime_error(struct runtime *runtime,
                                                   const char *message, u64 length) {
    storage_release(runtime);
    output(2, message, length);
    finish(1);
}

#define FAIL(runtime, message) runtime_error(runtime, message "\n", sizeof(message))

static void *allocate(struct runtime *runtime, u64 capacity) {
    const i64 result = syscall6(SYS_MMAP, 0, capacity, 3, 0x22, (u64)-1L, 0);
    if ((u64)result >= (u64)-4095L) FAIL(runtime, "amber: E_MEMORY: cannot allocate runtime memory");
    return (void *)result;
}

static void write_stdout(const char *bytes, u64 length) {
    if (!output(1, bytes, length)) finish(1);
}

#define PRINT(text) write_stdout(text, sizeof(text) - 1)

__attribute__((noreturn)) static void input_error(void) {
    static const char message[] = "amber: E_INPUT: expected the function name and JSON arguments matching its input types\n";
    output(2, message, sizeof(message) - 1);
    finish(1);
}

enum stream_mode { REQUEST, FAULT_PLAN, SNAPSHOT, REPLAY, REPLAY_RESULT };

struct stream {
    char bytes[256];
    const char *memory;
    u64 position, length;
    struct runtime *runtime;
    enum stream_mode mode;
};

__attribute__((noreturn)) static void stream_error(struct stream *stream) {
    if (stream->mode == SNAPSHOT) {
        FAIL(stream->runtime, "amber: E_STORAGE: expected an amber-storage-v1 snapshot with signed 64-bit entries");
    }
    if (stream->mode == FAULT_PLAN) {
        FAIL(stream->runtime, "amber: E_FAULT_PLAN: expected distinct positive 32-bit write numbers");
    }
    if (stream->mode == REPLAY) FAIL(stream->runtime, "amber: E_REPLAY: invalid or unsupported recording");
    if (stream->mode == REPLAY_RESULT) FAIL(stream->runtime, "amber: E_REPLAY_MISMATCH: result differs");
    input_error();
}

static int peek(struct stream *stream) {
    if (stream->position == stream->length) {
        if (stream->memory) return -1;
        i64 length;
        do {
            length = io(SYS_READ, 0, stream->bytes, sizeof(stream->bytes));
        } while (length == -4);
        if (!length) return -1;
        if (length < 0) stream_error(stream);
        stream->position = 0;
        stream->length = (u64)length;
    }
    return (unsigned char)(stream->memory ? stream->memory : stream->bytes)[stream->position];
}

static int take(struct stream *stream) {
    int value = peek(stream);
    if (value >= 0) stream->position++;
    return value;
}

static int space(struct stream *stream) {
    for (;;) {
        int value = peek(stream);
        if (value != ' ' && value != '\n' && value != '\t' && value != '\r') return value;
        stream->position++;
    }
}

static void expect(struct stream *stream, int expected) {
    if (space(stream) != expected) stream_error(stream);
    take(stream);
}

static int hex(struct stream *stream, int value) {
    if (value >= '0' && value <= '9') return value - '0';
    if (value >= 'a' && value <= 'f') return 10 + value - 'a';
    if (value >= 'A' && value <= 'F') return 10 + value - 'A';
    stream_error(stream);
}

/* Return -1 at the closing quote. Only the expected ASCII names can match. */
static int character(struct stream *stream) {
    int value = take(stream);
    if (value == '"') return -1;
    if (value < 32 || value > 127) stream_error(stream);
    if (value != '\\') return value;
    value = take(stream);
    if (value == '"' || value == '\\' || value == '/') return value;
    if (value != 'u') stream_error(stream);
    int decoded = 0;
    for (int i = 0; i < 4; i++) decoded = decoded * 16 + hex(stream, take(stream));
    return decoded;
}

static int equal(const char *actual, unsigned length, const char *expected) {
    unsigned i = 0;
    for (; i < length && expected[i]; i++) {
        if (actual[i] != expected[i]) return 0;
    }
    return i == length && !expected[i];
}

static unsigned name_token(struct stream *stream, char *name, unsigned capacity) {
    expect(stream, '"');
    unsigned length = 0;
    int value;
    while ((value = character(stream)) >= 0) {
        if (length == capacity || value > 127) stream_error(stream);
        name[length++] = (char)value;
    }
    return length;
}

static int key(struct stream *stream) {
    char name[8];
    unsigned length = name_token(stream, name, sizeof(name));
    if (equal(name, length, "function")) return 1;
    if (equal(name, length, "args")) return 2;
    if (equal(name, length, "seed")) return 4;
    if (equal(name, length, "trace")) return 8;
    if (equal(name, length, "faults")) return 16;
    stream_error(stream);
}

static void expect_name(struct stream *stream, const char *name) {
    expect(stream, '"');
    for (; *name; name++) {
        if (character(stream) != *name) stream_error(stream);
    }
    if (character(stream) != -1) stream_error(stream);
}

static int digit(int value) { return value >= '0' && value <= '9'; }

static i64 integer(struct stream *stream) {
    int negative = space(stream) == '-';
    if (negative) take(stream);
    if (!digit(peek(stream))) stream_error(stream);
    if (peek(stream) == '0') {
        take(stream);
        if (digit(peek(stream))) stream_error(stream);
        return 0;
    }
    u64 amount = 0, limit = 0x7fffffffffffffffUL + (u64)negative;
    while (digit(peek(stream))) {
        u64 value = (u64)(take(stream) - '0');
        if (amount > (limit - value) / 10) stream_error(stream);
        amount = amount * 10 + value;
    }
    return (i64)(negative ? 0 - amount : amount);
}

static void word(struct stream *stream, const char *expected) {
    while (*expected) {
        if (take(stream) != *expected++) stream_error(stream);
    }
}

static inline int boolean(struct stream *stream) {
    const int value = space(stream) == 't';
    word(stream, value ? "true" : "false");
    return value;
}

struct request {
    u64 seed;
    int trace, explicit_seed, explicit_faults;
};

static struct cell *read_faults(struct stream *stream);

static u64 select_command(struct stream *stream, const struct command_table *table) {
    const char *base = (const char *)table;
    if (!table->dispatch) {
        expect_name(stream, base + table->entries[0].name);
        return 0;
    }
    char name[table->name_bytes ? table->name_bytes : 1];
    const unsigned length = name_token(stream, name, sizeof(name));
    for (u64 index = 0; index < table->count; index++) {
        if (equal(name, length, base + table->entries[index].name)) return index;
    }
    stream_error(stream);
}

static const struct command *request(struct stream *stream, const struct command_table *table,
                                      i64 *inputs, struct request *call) {
    const u64 capacity = table->inputs - table->dispatch;
    unsigned char types[capacity ? capacity : 1];
    u64 count = 0, selection = 0;
    int seen = 0;
    *call = (struct request){.seed = 1};
    expect(stream, '{');
    do {
        int field = key(stream);
        if (seen & field) stream_error(stream);
        seen |= field;
        expect(stream, ':');
        if (field == 1) {
            selection = select_command(stream, table);
        } else if (field == 2) {
            if (table->dispatch && space(stream) == 'n') {
                word(stream, "null");
            } else {
                expect(stream, '[');
                if (space(stream) != ']') {
                    do {
                        if (count) expect(stream, ',');
                        if (count == capacity) stream_error(stream);
                        const int token = space(stream);
                        const int is_bool = token == 't' || token == 'f';
                        types[count] = (unsigned char)is_bool;
                        inputs[table->dispatch + count++] = is_bool ? boolean(stream) : integer(stream);
                    } while (space(stream) != ']');
                }
                expect(stream, ']');
            }
        } else if (field == 4) {
            if (space(stream) == 'n') {
                word(stream, "null");
            } else {
                if (peek(stream) == '-') stream_error(stream);
                i64 seed = integer(stream);
                if (seed > 0xffffffffL) stream_error(stream);
                call->seed = (u64)seed;
                call->explicit_seed = 1;
            }
        } else if (field == 8) {
            call->trace = boolean(stream);
        } else {
            call->explicit_faults = space(stream) != 'n';
            stream->runtime->failed_writes = read_faults(stream);
        }
        if (space(stream) == '}') break;
        expect(stream, ',');
    } while (1);
    expect(stream, '}');
    if (!(seen & 1) || (!table->dispatch && !(seen & 2)) || space(stream) != -1) stream_error(stream);
    const struct command *entry = &table->entries[selection];
    if (count != entry->arity) stream_error(stream);
    const unsigned char *layout = (const unsigned char *)table + entry->layout;
    for (u64 index = 0; index < count; index++) {
        if (types[index] != layout[1 + index]) stream_error(stream);
    }
    if (table->dispatch) inputs[0] = (i64)selection;
    for (u64 index = table->dispatch + count; index < table->inputs; index++) inputs[index] = 0;
    return entry;
}

static char *decimal(char *end, i64 number) {
    u64 magnitude = number < 0 ? 0 - (u64)number : (u64)number;
    do {
        *--end = (char)('0' + magnitude % 10);
        magnitude /= 10;
    } while (magnitude);
    if (number < 0) *--end = '-';
    return end;
}

static void print_integer(i64 number) {
    char bytes[21];
    char *end = bytes + sizeof(bytes);
    char *start = decimal(end, number);
    write_stdout(start, (u64)(end - start));
}

#include "storage.inc"
#include "replay_json.inc"

static unsigned shape_count(const unsigned char **descriptor) {
    const unsigned char *p = *descriptor;
    *descriptor += 4;
    return (unsigned)p[0] | (unsigned)p[1] << 8 | (unsigned)p[2] << 16 | (unsigned)p[3] << 24;
}

static const unsigned char *render_result(const unsigned char *descriptor, const i64 *values,
                                           u64 *position, int active, struct stream *expected) {
    unsigned kind = *descriptor++;
    if (kind == 0 || kind == 1) {
        if (active) {
            if (expected) {
                i64 value = kind == 0 ? integer(expected) : boolean(expected);
                if (value != values[*position]) stream_error(expected);
            } else if (kind == 0) print_integer(values[*position]);
            else if (values[*position]) PRINT("true");
            else PRINT("false");
        }
        (*position)++;
        return descriptor;
    }
    unsigned count = shape_count(&descriptor);
    if (kind == 2) {
        if (!active || count == 0) {
            u64 stride = 0;
            if (active) {
                if (expected) result_tag(expected, "\"Items\"", 7);
                else PRINT("\"Items\"");
            }
            descriptor = render_result(descriptor, values, &stride, 0, 0);
            *position += stride * count;
            return descriptor;
        }
        struct stream fields;
        if (expected) fields = result_fields(expected, "\"Items\"", 7);
        else PRINT("{\"tag\":\"Items\",\"values\":[");
        const unsigned char *next = descriptor;
        for (unsigned i = 0; i < count; i++) {
            if (i) {
                if (expected) expect(&fields, ','); else PRINT(",");
            }
            next = render_result(descriptor, values, position, 1, expected ? &fields : 0);
        }
        if (expected) {
            expect(&fields, ']');
            if (space(&fields) != -1) stream_error(&fields);
        } else PRINT("]}");
        return next;
    }
    i64 tag = active ? values[*position] : -1;
    if (active && (tag < 0 || (u64)tag >= count)) finish(1);
    (*position)++;
    for (unsigned i = 0; i < count; i++) {
        unsigned fields = shape_count(&descriptor);
        const char *name = (const char *)descriptor;
        u64 length = 0;
        while (*descriptor++) length++;
        int selected = active && tag == i;
        struct stream payload;
        if (selected) {
            if (expected) {
                if (fields) payload = result_fields(expected, name, length);
                else result_tag(expected, name, length);
            } else {
                if (fields) PRINT("{\"tag\":");
                write_stdout(name, length);
                if (fields) PRINT(",\"values\":[");
            }
        }
        for (unsigned field = 0; field < fields; field++) {
            if (selected && field) {
                if (expected) expect(&payload, ','); else PRINT(",");
            }
            descriptor = render_result(descriptor, values, position, selected,
                                       selected && expected ? &payload : 0);
        }
        if (selected && fields) {
            if (expected) {
                expect(&payload, ']');
                if (space(&payload) != -1) stream_error(&payload);
            } else PRINT("]}");
        }
    }
    return descriptor;
}

enum effect { CLOCK, RANDOM, LOAD, SAVE };

struct event {
    enum effect effect;
    i64 value, key, argument;
};

struct trace_page {
    struct trace_page *next;
    u64 length;
    struct event events[120];
};

#include "replay.inc"

static i64 append_event(struct runtime *runtime, struct event event) {
    _Static_assert(sizeof(struct trace_page) <= 4096, "trace page exceeds allocation");
    if (!runtime->trace) return event.value;
    struct trace_page *last = runtime->last;
    if (!last || last->length == sizeof(last->events) / sizeof(last->events[0])) {
        struct trace_page *next = allocate(runtime, 4096);
        if (last) last->next = next;
        else runtime->first = next;
        runtime->last = last = next;
    }
    last->events[last->length++] = event;
    return event.value;
}

static i64 record(struct runtime *runtime, enum effect effect, i64 value, i64 key, i64 argument) {
    if (runtime->replay) {
        const struct event expected = next_event(runtime);
        if (expected.effect != effect || expected.value != value ||
            expected.key != key || expected.argument != argument) replay_mismatch(runtime);
    }
    return append_event(runtime, (struct event){effect, value, key, argument});
}

static i64 simulated_clock(struct runtime *runtime) {
    if (runtime->time > 0x7fffffffffffffffUL) {
        FAIL(runtime, "amber: E_CLOCK: simulated clock exceeds signed 64 bits");
    }
    return record(runtime, CLOCK, (i64)runtime->time++, 0, 0);
}

static i64 simulated_random(struct runtime *runtime) {
    runtime->random = runtime->random * 1664525U + 1013904223U;
    return record(runtime, RANDOM, runtime->random % 100U, 0, 0);
}

static i64 wall_clock(struct runtime *runtime) {
    if (runtime->replay) {
        const struct event event = next_event(runtime);
        if (event.effect != CLOCK || event.value < (i64)CLOCK_EPOCH) {
            FAIL(runtime, "amber: E_REPLAY_CLOCK: missing or invalid wall-clock reading");
        }
        return append_event(runtime, event);
    }
    i64 timestamp[2];
    const i64 status = syscall3(SYS_CLOCK_GETTIME, 0, (u64)timestamp, 0); /* CLOCK_REALTIME */
    if (status || timestamp[0] < 0) {
        FAIL(runtime, "amber: E_CLOCK: cannot read the wall clock");
    }
    const i64 time = timestamp[0];
    return record(runtime, CLOCK, time < (i64)CLOCK_EPOCH ? (i64)CLOCK_EPOCH : time, 0, 0);
}

static unsigned random_word(struct runtime *runtime) {
    unsigned word;
    unsigned char *next = (unsigned char *)&word;
    u64 left = sizeof(word);
    while (left) {
        const i64 length = syscall3(SYS_GETRANDOM, (u64)next, left, 0);
        if (length == -4) continue; /* EINTR */
        if (length <= 0) {
            FAIL(runtime, "amber: E_RANDOM: cannot read system random bytes");
        }
        next += length;
        left -= (u64)length;
    }
    return word;
}

static i64 system_random(struct runtime *runtime) {
    if (runtime->replay) {
        const struct event event = next_event(runtime);
        if (event.effect != RANDOM || event.value < 0 || event.value >= 100) {
            FAIL(runtime, "amber: E_REPLAY_RANDOM: missing or invalid system random draw");
        }
        return append_event(runtime, event);
    }
    unsigned draw;
    do {
        draw = random_word(runtime);
    } while (draw >= 0xffffffffU - 0xffffffffU % 100U);
    return record(runtime, RANDOM, draw % 100U, 0, 0);
}

static i64 storage_value(struct runtime *runtime, i64 key) {
    struct cell *cell = find_cell(runtime->cells, key);
    if ((runtime->trace || runtime->replay) && cell && cell->initial && !cell->written && !cell->observed) {
        cell->observed = 1;
        runtime->observed++;
    }
    return cell ? cell->value : 0;
}

static i64 storage_load(struct runtime *runtime, i64 key) {
    return record(runtime, LOAD, storage_value(runtime, key), key, 0);
}

static i64 require_precondition(struct runtime *runtime, i64 condition) {
    if (!condition) FAIL(runtime, "amber: E_PRECONDITION: argument violates refinement or precondition");
    return condition;
}

static i64 storage_save(struct runtime *runtime, i64 key, i64 value) {
    u64 write = ++runtime->writes;
    int success = write > 0xffffffffUL || !find_cell(runtime->failed_writes, (i64)write);
    if (success) {
        struct cell *cell = find_cell(runtime->cells, key);
        if (!cell) runtime->cells = insert_cell(runtime, runtime->cells, key, &cell);
        const int before = cell->value != cell->initial, after = value != cell->initial;
        runtime->changed = runtime->changed + (u64)after - (u64)before;
        cell->written = 1;
        cell->value = value;
    }
    return record(runtime, SAVE, success, key, value);
}

static void print_trace(const struct runtime *runtime) {
    int comma = 0;
    for (const struct trace_page *page = runtime->first; page; page = page->next) {
        for (u64 i = 0; i < page->length; i++) {
            const struct event *event = &page->events[i];
            if (comma) PRINT(",");
            comma = 1;
            switch (event->effect) {
                case CLOCK:  PRINT("{\"call\":\"sim.now\",\"value\":"); break;
                case RANDOM: PRINT("{\"call\":\"sim.roll\",\"value\":"); break;
                case LOAD:   PRINT("{\"call\":\"sim.load\",\"arguments\":["); break;
                case SAVE:   PRINT("{\"call\":\"sim.save\",\"arguments\":["); break;
            }
            if (event->effect == LOAD || event->effect == SAVE) {
                print_integer(event->key);
                if (event->effect == SAVE) {
                    PRINT(",");
                    print_integer(event->argument);
                }
                PRINT("],\"value\":");
            }
            if (event->effect != SAVE) print_integer(event->value);
            else if (event->value) PRINT("true");
            else PRINT("false");
            PRINT("}");
        }
    }
}

static void select_sources(struct runtime *runtime, const u64 *stack) {
    const u64 argc = stack[0];
    int wall = 0, system = 0;
    for (u64 index = 1; index < argc; index++) {
        const char *option = (const char *)stack[index + 1];
        unsigned length = 0;
        while (option[length]) length++;
        if (!wall && equal(option, length, "--wall-clock")) {
            wall = 1;
        } else if (!system && equal(option, length, "--system-random")) {
            system = 1;
        } else if (!runtime->storage.path && equal(option, length, "--storage") && index + 1 < argc) {
            const char *path = (const char *)stack[++index + 1];
            const u64 size = string_length(path);
            if (!size || path[size - 1] == '/') FAIL(runtime, "amber: E_STORAGE: expected a state file path");
            runtime->storage.path = path;
        } else if (!runtime->replay_path && equal(option, length, "--replay") && index + 1 < argc) {
            runtime->replay_path = (const char *)stack[++index + 1];
        } else {
            static const char message[] = "amber: E_INPUT: unexpected runtime option\n";
            output(2, message, sizeof(message) - 1);
            finish(1);
        }
    }
    if (runtime->storage.path && runtime->replay_path) {
        FAIL(runtime, "amber: E_STORAGE: --storage and --replay cannot be combined");
    }
    runtime->clock = wall ? wall_clock : simulated_clock;
    runtime->roll = system ? system_random : simulated_random;
    runtime->load = storage_load;
    runtime->save = storage_save;
    runtime->state = storage_value;
    runtime->require = require_precondition;
}

static int accepts(const u64 *guard, const i64 *inputs) {
    const u64 branches = *guard++;
    for (u64 branch = 0; branch < branches; branch++) {
        const u64 rows = *guard++;
        int valid = 1;
        for (u64 row = 0; row < rows; row++) {
            const u64 terms = guard[0];
            const __int128 bound = (__int128)(i64)guard[2] * ((__int128)1 << 64) + guard[1];
            guard += 3;
            __int128 sum = 0;
            for (u64 term = 0; term < terms; term++) {
                sum += (__int128)inputs[guard[0]] * (i64)guard[1];
                guard += 2;
            }
            valid &= sum <= bound;
        }
        if (valid) return 1;
    }
    return 0;
}
__attribute__((noreturn, section(".text.amber_entry")))
void amber_entry(checked_fn checked, const struct command_table *table, const u64 *stack) {
    struct runtime runtime = {0};
    runtime.storage.kernel_lock = -1;
    select_sources(&runtime, stack);
    runtime.time = CLOCK_EPOCH;
    struct stream stream;
    stream.position = stream.length = 0;
    stream.memory = 0;
    stream.runtime = &runtime;
    stream.mode = REQUEST;
    i64 inputs[table->inputs ? table->inputs : 1];
    struct request call;
    const struct command *entry = request(&stream, table, inputs, &call);
    const unsigned char *base = (const unsigned char *)table;
    const unsigned char *layout = base + entry->layout;
    struct replay replay = {0};
    if (runtime.replay_path) {
        load_replay(&runtime, &replay, &call);
        runtime.clock = replay.wall ? wall_clock : simulated_clock;
        runtime.roll = replay.system ? system_random : simulated_random;
    }
    runtime.random = (unsigned)call.seed;
    runtime.trace = call.trace;
    if (runtime.failed_writes && !*layout) {
        FAIL(&runtime, "amber: E_FAULT_CONTRACT: storage write failures could violate a contract or call precondition");
    }
    if (runtime.storage.path) storage_open(&runtime);
    i64 result[table->results ? table->results : 1];
    if (!accepts((const u64 *)(base + entry->guard), inputs + table->dispatch)) {
        FAIL(&runtime, "amber: E_PRECONDITION: arguments violate the verified input contract");
    }
    if (!checked(inputs, result, &runtime)) {
        FAIL(&runtime, "amber: E_PRECONDITION: arguments violate the verified input contract");
    }
    const unsigned char *output_layout = layout + 1 + entry->arity;
    if (runtime.replay) validate_replay(&runtime, call.seed, output_layout, result);
    if (runtime.storage.path && runtime.changed) storage_commit(&runtime);
    storage_release(&runtime);
    u64 position = 0;
    if (call.trace) PRINT("{\"result\":");
    render_result(output_layout, result, &position, 1, 0);
    if (call.trace) {
        PRINT(",\"seed\":");
        print_integer((i64)call.seed);
        PRINT(",\"trace\":[");
        print_trace(&runtime);
        PRINT("]");
        if (runtime.failed_writes) {
            int comma = 0;
            PRINT(",\"faults\":{\"write\":[");
            if (!output_faults(runtime.failed_writes, &comma)) finish(1);
            PRINT("]}");
        }
        if (runtime.observed) {
            int comma = 0;
            PRINT(",\"initial_storage\":[");
            if (!output_cells(1, runtime.cells, 1, &comma)) finish(1);
            PRINT("]");
        }
        if (runtime.clock == wall_clock) PRINT(",\"clock\":\"wall\"");
        if (runtime.roll == system_random) PRINT(",\"random\":\"system\"");
        PRINT("}");
    }
    PRINT("\n");
    finish(0);
}
