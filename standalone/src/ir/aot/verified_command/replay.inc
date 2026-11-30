struct replay {
    struct stream trace;
    struct span result;
    struct cell *faults;
    u64 seed, initial;
    int started, wall, system;
};

__attribute__((noreturn)) static void replay_mismatch(struct runtime *runtime) {
    FAIL(runtime, "amber: E_REPLAY_MISMATCH: seed, storage, faults or effect trace differs");
}

static int read_source(struct stream *stream, const char *alternative) {
    char mode[9];
    const unsigned size = name_token(stream, mode, sizeof(mode));
    if (equal(mode, size, "simulated")) return 0;
    if (equal(mode, size, alternative)) return 1;
    stream_error(stream);
}

static unsigned replay_field(struct stream *stream) {
    char name[15];
    const unsigned size = name_token(stream, name, sizeof(name));
    if (equal(name, size, "result")) return 1;
    if (equal(name, size, "seed")) return 2;
    if (equal(name, size, "trace")) return 4;
    if (equal(name, size, "faults")) return 8;
    if (equal(name, size, "initial_storage")) return 16;
    if (equal(name, size, "clock")) return 32;
    if (equal(name, size, "random")) return 64;
    if (equal(name, size, "network")) return 128;
    stream_error(stream);
}

static void load_replay(struct runtime *runtime, struct replay *replay, struct request *request) {
    const struct snapshot data = read_regular(runtime, runtime->replay_path, 1);
    struct stream stream = span_stream(runtime, (struct span){data.bytes, data.length}, REPLAY);
    struct span trace = {0};
    unsigned seen = 0;
    expect(&stream, '{');
    for (;;) {
        const unsigned field = replay_field(&stream);
        if (seen & field) stream_error(&stream);
        seen |= field;
        expect(&stream, ':');
        switch (field) {
            case 1: replay->result = take_json(&stream); break;
            case 2:
                if (space(&stream) == '-') stream_error(&stream);
                replay->seed = (u64)integer(&stream);
                if (replay->seed > 0xffffffffUL) stream_error(&stream);
                break;
            case 4: trace = take_json(&stream); break;
            case 8:
                if (space(&stream) == 'n') stream_error(&stream);
                replay->faults = read_faults(&stream);
                break;
            case 16: replay->initial = parse_entries(&stream); break;
            case 32: replay->wall = read_source(&stream, "wall"); break;
            case 64: replay->system = read_source(&stream, "system"); break;
            case 128: expect_name(&stream, "simulated"); break;
        }
        if (space(&stream) == '}') break;
        expect(&stream, ',');
    }
    expect(&stream, '}');
    if ((seen & 7U) != 7 || space(&stream) != -1) stream_error(&stream);
    replay->trace = span_stream(runtime, trace, REPLAY);
    expect(&replay->trace, '[');
    runtime->replay = replay;
    if (!request->explicit_seed) request->seed = replay->seed;
    if (!request->explicit_faults) runtime->failed_writes = replay->faults;
}

static enum effect read_effect(struct stream *stream) {
    char call[8];
    const unsigned size = name_token(stream, call, sizeof(call));
    if (equal(call, size, "sim.now")) return CLOCK;
    if (equal(call, size, "sim.roll")) return RANDOM;
    if (equal(call, size, "sim.load")) return LOAD;
    if (equal(call, size, "sim.save")) return SAVE;
    stream_error(stream);
}

static struct event next_event(struct runtime *runtime) {
    struct replay *replay = runtime->replay;
    struct stream *stream = &replay->trace;
    if (space(stream) == ']') replay_mismatch(runtime);
    if (replay->started) expect(stream, ',');
    replay->started = 1;
    struct event event = {0};
    unsigned seen = 0, arguments = 0;
    int is_bool = 0;
    expect(stream, '{');
    for (;;) {
        char name[9];
        const unsigned size = name_token(stream, name, sizeof(name));
        unsigned field;
        if (equal(name, size, "call")) field = 1;
        else if (equal(name, size, "arguments")) field = 2;
        else if (equal(name, size, "value")) field = 4;
        else stream_error(stream);
        if (seen & field) stream_error(stream);
        seen |= field;
        expect(stream, ':');
        if (field == 1) {
            event.effect = read_effect(stream);
        } else if (field == 2) {
            expect(stream, '[');
            if (space(stream) != ']') {
                event.key = integer(stream);
                arguments = 1;
                if (space(stream) == ',') {
                    take(stream);
                    event.argument = integer(stream);
                    arguments = 2;
                }
            }
            expect(stream, ']');
        } else {
            const int kind = space(stream);
            is_bool = kind == 't' || kind == 'f';
            event.value = is_bool ? boolean(stream) : integer(stream);
        }
        if (space(stream) == '}') break;
        expect(stream, ',');
    }
    expect(stream, '}');
    unsigned arity = event.effect == SAVE ? 2 : (event.effect == LOAD ? 1 : 0);
    if ((seen & 5U) != 5 || arguments != arity || is_bool != (event.effect == SAVE)) stream_error(stream);
    return event;
}

static int subset(struct cell *left, struct cell *right) {
    if (left == right || !left) return 1;
    return find_cell(right, left->key)
        && subset(left->child[0], right) && subset(left->child[1], right);
}

static void validate_replay(struct runtime *runtime, u64 seed, const unsigned char *layout, const i64 *result) {
    struct replay *replay = runtime->replay;
    if (seed != replay->seed || runtime->observed != replay->initial ||
        !subset(runtime->failed_writes, replay->faults) || !subset(replay->faults, runtime->failed_writes) ||
        space(&replay->trace) != ']') replay_mismatch(runtime);
    struct stream expected = span_stream(runtime, replay->result, REPLAY_RESULT);
    u64 position = 0;
    render_result(layout, result, &position, 1, &expected);
    if (space(&expected) != -1) stream_error(&expected);
}
