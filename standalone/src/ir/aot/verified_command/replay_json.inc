struct span {
    const char *bytes;
    u64 length;
};

static struct stream span_stream(struct runtime *runtime, struct span span, enum stream_mode mode) {
    return (struct stream){.memory = span.bytes, .length = span.length, .runtime = runtime,
                           .mode = mode};
}

static void skip_string(struct stream *stream) {
    expect(stream, '"');
    while (character(stream) >= 0) {}
}

static inline int boolean(struct stream *stream) {
    const int value = space(stream) == 't';
    word(stream, value ? "true" : "false");
    return value;
}

/* Supported command results and traces contain signed integers, booleans and
   named constructors. Capture their wire spans so fields can appear in any order. */
static void skip_json(struct stream *stream, unsigned depth) {
    if (depth >= 192) stream_error(stream);
    const int first = space(stream);
    switch (first) {
        case '"': skip_string(stream); return;
        case 't': case 'f': boolean(stream); return;
        case 'n': word(stream, "null"); return;
        case '{': case '[': {
            const int last = first == '{' ? '}' : ']';
            take(stream);
            if (space(stream) != last) {
                for (;;) {
                    if (first == '{') {
                        skip_string(stream);
                        expect(stream, ':');
                    }
                    skip_json(stream, depth + 1);
                    if (space(stream) == last) break;
                    expect(stream, ',');
                }
            }
            expect(stream, last);
            return;
        }
        default: integer(stream);
    }
}

static struct span take_json(struct stream *stream) {
    space(stream);
    const u64 start = stream->position;
    skip_json(stream, 0);
    return (struct span){stream->memory + start, stream->position - start};
}

static void result_tag(struct stream *stream, const char *quoted, u64 length) {
    struct stream spelling = span_stream(stream->runtime, (struct span){quoted, length}, REPLAY_RESULT);
    expect(&spelling, '"');
    expect(stream, '"');
    for (;;) {
        const int value = character(&spelling);
        if (character(stream) != value) stream_error(stream);
        if (value < 0) break;
    }
}

static struct stream result_fields(struct stream *stream, const char *quoted, u64 length) {
    struct span values = {0};
    int tag = 0;
    expect(stream, '{');
    for (;;) {
        char name[6];
        const unsigned count = name_token(stream, name, sizeof(name));
        expect(stream, ':');
        if (!tag && equal(name, count, "tag")) {
            result_tag(stream, quoted, length);
            tag = 1;
        } else if (!values.bytes && equal(name, count, "values")) {
            values = take_json(stream);
        } else {
            stream_error(stream);
        }
        if (space(stream) == '}') break;
        expect(stream, ',');
    }
    expect(stream, '}');
    if (!tag || !values.bytes) stream_error(stream);
    struct stream fields = span_stream(stream->runtime, values, REPLAY_RESULT);
    expect(&fields, '[');
    return fields;
}
