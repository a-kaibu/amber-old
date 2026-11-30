/* Freestanding x86-64 Linux startup code. The compiler links the Amber body. */
typedef unsigned long u64;
typedef long i64;
typedef int (*checked_fn)(const i64 *, i64 *);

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

__attribute__((noreturn, section(".text.amber_entry")))
void amber_entry(checked_fn checked, const char *name, u64 arity, u64 argc) {
    if (argc != 1 || arity == 0) input_error();
    struct stream stream;
    stream.position = stream.length = 0;
    i64 inputs[arity];
    struct request call;
    request(&stream, name, inputs, arity, &call);
    i64 result;
    if (!checked(inputs, &result)) {
        static const char message[] = "amber: E_PRECONDITION: arguments violate the verified input contract\n";
        output(2, message, sizeof(message) - 1);
        finish(1);
    }
    char bytes[21];
    char *end = bytes + sizeof(bytes);
    char *start = decimal(end, result);
    if (!call.trace) {
        finish(output(1, start, (u64)(end - start)) && output(1, "\n", 1) ? 0 : 1);
    }
    if (!output(1, "{\"result\":", 10) || !output(1, start, (u64)(end - start)) ||
        !output(1, ",\"seed\":", 8)) finish(1);
    start = decimal(end, (i64)call.seed);
    finish(output(1, start, (u64)(end - start)) && output(1, ",\"trace\":[]}\n", 13) ? 0 : 1);
}
