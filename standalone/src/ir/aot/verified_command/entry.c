/* Freestanding x86-64 Linux startup code. The compiler links the Amber body. */
typedef unsigned long u64;
typedef long i64;
#define CLOCK_EPOCH 1700000000UL

struct runtime;
typedef int (*checked_fn)(const i64 *, i64 *, struct runtime *);

static inline i64 io(i64 service, i64 fd, const char *bytes, u64 length) {
    i64 result;
    __asm__ volatile ("syscall" : "=a"(result)
                      : "0"(service), "D"(fd), "S"(bytes), "d"(length)
                      : "rcx", "r11", "memory");
    return result;
}

__attribute__((noreturn)) static void finish(int status) {
    __asm__ volatile ("syscall" :: "a"(60L), "D"((i64)status) : "rcx", "r11", "memory");
    __builtin_unreachable();
}

static int output(i64 fd, const char *bytes, u64 left) {
    while (left) {
        i64 length = io(1, fd, bytes, left);
        if (length == -4) continue; /* EINTR */
        if (length <= 0) return 0;
        bytes += length;
        left -= (u64)length;
    }
    return 1;
}

static void write_stdout(const char *bytes, u64 length) {
    if (!output(1, bytes, length)) finish(1);
}

#define PRINT(text) write_stdout(text, sizeof(text) - 1)

__attribute__((noreturn)) static void input_error(void) {
    static const char message[] = "amber: E_INPUT: expected the function name and its JSON integer arguments\n";
    output(2, message, sizeof(message) - 1);
    finish(1);
}

struct stream {
    char bytes[256];
    u64 position, length;
};

static int peek(struct stream *stream) {
    if (stream->position == stream->length) {
        i64 length;
        do {
            length = io(0, 0, stream->bytes, sizeof(stream->bytes));
        } while (length == -4);
        if (!length) return -1;
        if (length < 0) input_error();
        stream->position = 0;
        stream->length = (u64)length;
    }
    return (unsigned char)stream->bytes[stream->position];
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
    if (space(stream) != expected) input_error();
    take(stream);
}

static int hex(int value) {
    if (value >= '0' && value <= '9') return value - '0';
    if (value >= 'a' && value <= 'f') return 10 + value - 'a';
    if (value >= 'A' && value <= 'F') return 10 + value - 'A';
    input_error();
}

/* Return -1 at the closing quote. Only the expected ASCII names can match. */
static int character(struct stream *stream) {
    int value = take(stream);
    if (value == '"') return -1;
    if (value < 32 || value > 127) input_error();
    if (value != '\\') return value;
    value = take(stream);
    if (value == '"' || value == '\\' || value == '/') return value;
    if (value != 'u') input_error();
    int decoded = 0;
    for (int i = 0; i < 4; i++) decoded = decoded * 16 + hex(take(stream));
    return decoded;
}

static int equal(const char *actual, unsigned length, const char *expected) {
    unsigned i = 0;
    for (; i < length && expected[i]; i++) {
        if (actual[i] != expected[i]) return 0;
    }
    return i == length && !expected[i];
}

static int key(struct stream *stream) {
    expect(stream, '"');
    char name[8];
    unsigned length = 0;
    int value;
    while ((value = character(stream)) >= 0) {
        if (length == sizeof(name) || value > 127) input_error();
        name[length++] = (char)value;
    }
    if (equal(name, length, "function")) return 1;
    if (equal(name, length, "args")) return 2;
    if (equal(name, length, "seed")) return 4;
    if (equal(name, length, "trace")) return 8;
    input_error();
}

static void expect_name(struct stream *stream, const char *name) {
    expect(stream, '"');
    for (; *name; name++) {
        if (character(stream) != *name) input_error();
    }
    if (character(stream) != -1) input_error();
}

static int digit(int value) { return value >= '0' && value <= '9'; }

static i64 integer(struct stream *stream) {
    int negative = space(stream) == '-';
    if (negative) take(stream);
    if (!digit(peek(stream))) input_error();
    if (peek(stream) == '0') {
        take(stream);
        if (digit(peek(stream))) input_error();
        return 0;
    }
    u64 amount = 0, limit = 0x7fffffffffffffffUL + (u64)negative;
    while (digit(peek(stream))) {
        u64 value = (u64)(take(stream) - '0');
        if (amount > (limit - value) / 10) input_error();
        amount = amount * 10 + value;
    }
    return (i64)(negative ? 0 - amount : amount);
}

static void word(struct stream *stream, const char *expected) {
    while (*expected) {
        if (take(stream) != *expected++) input_error();
    }
}

struct request {
    u64 seed;
    int trace;
};

static void request(struct stream *stream, const char *name, i64 *inputs, u64 arity, struct request *call) {
    int seen = 0;
    call->seed = 1;
    call->trace = 0;
    expect(stream, '{');
    do {
        int field = key(stream);
        if (seen & field) input_error();
        seen |= field;
        expect(stream, ':');
        if (field == 1) {
            expect_name(stream, name);
        } else if (field == 2) {
            expect(stream, '[');
            for (u64 index = 0; index < arity; index++) {
                if (index) expect(stream, ',');
                inputs[index] = integer(stream);
            }
            expect(stream, ']');
        } else if (field == 4) {
            if (space(stream) == 'n') {
                word(stream, "null");
            } else {
                if (peek(stream) == '-') input_error();
                i64 seed = integer(stream);
                if (seed > 0xffffffffL) input_error();
                call->seed = (u64)seed;
            }
        } else {
            call->trace = space(stream) == 't';
            word(stream, call->trace ? "true" : "false");
        }
        if (space(stream) == '}') break;
        expect(stream, ',');
    } while (1);
    expect(stream, '}');
    if ((seen & 3) != 3 || space(stream) != -1) input_error();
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

static unsigned shape_count(const unsigned char **descriptor) {
    const unsigned char *p = *descriptor;
    *descriptor += 4;
    return (unsigned)p[0] | (unsigned)p[1] << 8 | (unsigned)p[2] << 16 | (unsigned)p[3] << 24;
}

static const unsigned char *print_value(const unsigned char *descriptor, const i64 *values,
                                         u64 *position, int active) {
    unsigned kind = *descriptor++;
    if (kind == 0 || kind == 1) {
        if (active) {
            if (kind == 0) print_integer(values[*position]);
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
            if (active) PRINT("\"Items\"");
            descriptor = print_value(descriptor, values, &stride, 0);
            *position += stride * count;
            return descriptor;
        }
        PRINT("{\"tag\":\"Items\",\"values\":[");
        const unsigned char *next = descriptor;
        for (unsigned i = 0; i < count; i++) {
            if (i) PRINT(",");
            next = print_value(descriptor, values, position, 1);
        }
        PRINT("]}");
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
        if (selected) {
            if (fields) PRINT("{\"tag\":");
            write_stdout(name, length);
            if (fields) PRINT(",\"values\":[");
        }
        for (unsigned field = 0; field < fields; field++) {
            if (selected && field) PRINT(",");
            descriptor = print_value(descriptor, values, position, selected);
        }
        if (selected && fields) PRINT("]}");
    }
    return descriptor;
}

enum effect { CLOCK, RANDOM };

struct event {
    enum effect effect;
    i64 value;
};

struct trace_page {
    struct trace_page *next;
    u64 length;
    struct event events[250];
};

struct runtime {
    /* The generated import trampolines read these two leading pointers. */
    i64 (*clock)(struct runtime *);
    i64 (*roll)(struct runtime *);
    struct trace_page *first, *last;
    u64 time;
    unsigned random;
    int trace;
};

static struct trace_page *trace_page(void) {
    _Static_assert(sizeof(struct trace_page) <= 4096, "trace page exceeds allocation");
    i64 result;
    register i64 flags __asm__("r10") = 0x22; /* private and anonymous */
    register i64 fd __asm__("r8") = -1;
    register i64 offset __asm__("r9") = 0;
    __asm__ volatile ("syscall" : "=a"(result)
                      : "0"(9L), "D"(0L), "S"(4096L), "d"(3L), "r"(flags), "r"(fd), "r"(offset)
                      : "rcx", "r11", "memory");
    if ((u64)result >= (u64)-4095L) {
        static const char message[] = "amber: E_TRACE: cannot allocate trace buffer\n";
        output(2, message, sizeof(message) - 1);
        finish(1);
    }
    return (struct trace_page *)result;
}

static i64 record(struct runtime *runtime, enum effect effect, i64 value) {
    if (!runtime->trace) return value;
    struct trace_page *last = runtime->last;
    if (!last || last->length == sizeof(last->events) / sizeof(last->events[0])) {
        struct trace_page *next = trace_page();
        if (last) last->next = next;
        else runtime->first = next;
        runtime->last = last = next;
    }
    last->events[last->length++] = (struct event){effect, value};
    return value;
}

static i64 simulated_clock(struct runtime *runtime) {
    if (runtime->time > 0x7fffffffffffffffUL) {
        static const char message[] = "amber: E_CLOCK: simulated clock exceeds signed 64 bits\n";
        output(2, message, sizeof(message) - 1);
        finish(1);
    }
    return record(runtime, CLOCK, (i64)runtime->time++);
}

static i64 simulated_random(struct runtime *runtime) {
    runtime->random = runtime->random * 1664525U + 1013904223U;
    return record(runtime, RANDOM, runtime->random % 100U);
}

static i64 wall_clock(struct runtime *runtime) {
    i64 timestamp[2];
    const i64 status = io(228, 0, (const char *)timestamp, 0); /* clock_gettime(CLOCK_REALTIME) */
    if (status || timestamp[0] < 0) {
        static const char message[] = "amber: E_CLOCK: cannot read the wall clock\n";
        output(2, message, sizeof(message) - 1);
        finish(1);
    }
    const i64 time = timestamp[0];
    return record(runtime, CLOCK, time < (i64)CLOCK_EPOCH ? (i64)CLOCK_EPOCH : time);
}

static unsigned random_word(void) {
    unsigned word;
    unsigned char *next = (unsigned char *)&word;
    u64 left = sizeof(word);
    while (left) {
        i64 length;
        __asm__ volatile ("syscall" : "=a"(length)
                          : "0"(318L), "D"(next), "S"(left), "d"(0L)
                          : "rcx", "r11", "memory");
        if (length == -4) continue; /* EINTR */
        if (length <= 0) {
            static const char message[] = "amber: E_RANDOM: cannot read system random bytes\n";
            output(2, message, sizeof(message) - 1);
            finish(1);
        }
        next += length;
        left -= (u64)length;
    }
    return word;
}

static i64 system_random(struct runtime *runtime) {
    unsigned draw;
    do {
        draw = random_word();
    } while (draw >= 0xffffffffU - 0xffffffffU % 100U);
    return record(runtime, RANDOM, draw % 100U);
}

static void print_trace(const struct runtime *runtime) {
    int comma = 0;
    for (const struct trace_page *page = runtime->first; page; page = page->next) {
        for (u64 i = 0; i < page->length; i++) {
            const struct event *event = &page->events[i];
            if (comma) PRINT(",");
            comma = 1;
            if (event->effect == CLOCK) PRINT("{\"call\":\"sim.now\",\"value\":");
            else PRINT("{\"call\":\"sim.roll\",\"value\":");
            print_integer(event->value);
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
        } else {
            static const char message[] = "amber: E_INPUT: unexpected runtime option\n";
            output(2, message, sizeof(message) - 1);
            finish(1);
        }
    }
    runtime->clock = wall ? wall_clock : simulated_clock;
    runtime->roll = system ? system_random : simulated_random;
}

__attribute__((noreturn, section(".text.amber_entry")))
void amber_entry(checked_fn checked, const char *name, u64 arity, const u64 *stack,
                 const unsigned char *layout, u64 words) {
    struct runtime runtime = {0};
    select_sources(&runtime, stack);
    runtime.time = CLOCK_EPOCH;
    struct stream stream;
    stream.position = stream.length = 0;
    i64 inputs[arity ? arity : 1];
    struct request call;
    request(&stream, name, inputs, arity, &call);
    runtime.random = (unsigned)call.seed;
    runtime.trace = call.trace;
    i64 result[words ? words : 1];
    if (!checked(inputs, result, &runtime)) {
        static const char message[] = "amber: E_PRECONDITION: arguments violate the verified input contract\n";
        output(2, message, sizeof(message) - 1);
        finish(1);
    }
    u64 position = 0;
    if (call.trace) PRINT("{\"result\":");
    print_value(layout, result, &position, 1);
    if (call.trace) {
        PRINT(",\"seed\":");
        print_integer((i64)call.seed);
        PRINT(",\"trace\":[");
        print_trace(&runtime);
        PRINT("]");
        if (runtime.clock == wall_clock) PRINT(",\"clock\":\"wall\"");
        if (runtime.roll == system_random) PRINT(",\"random\":\"system\"");
        PRINT("}");
    }
    PRINT("\n");
    finish(0);
}
