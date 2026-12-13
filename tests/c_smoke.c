/* V-020 / SYS-R04.T6: a foreign client that uses only the public C header and the shared library.
 *
 * Resource ownership: the handle al_create allocates and al_destroy releases; every buffer the library allocates
 * (al_poll, al_query, al_snapshot) is released by the client with al_buffer_free, and an empty buffer is a no-op.
 * Buffer release: a call that refuses leaves its output buffer empty, so the client has nothing to free.
 * Error handling: each status the header names that an al_* call returns here is compared with the header's own
 * constant, and each refusal leaves the instance as it was (fail closed).
 * Lifecycle: create, register, start, receive, poll, step, query, snapshot, restore, pause, resume, drain, destroy.
 *
 * argv[1] names a snapshot whose schema version this library does not read, written with a valid checksum. The
 * client cannot compute the library's checksum itself, so the test harness writes that one fixture. */
#include "animus_sdk.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(expr) do { if (!(expr)) { fprintf(stderr, "line %d: %s\n", __LINE__, #expr); return 1; } } while (0)

/* The published numbers: the header is the contract a foreign client compiles against (spec 16: "Define the
 * following status codes in the public header"). */
#define PIN(name, value) CHECK((int)(name) == (value))

static al_view input(const char *json) {
    al_view v = {(const uint8_t *)json, strlen(json)};
    return v;
}

static int contains(al_buffer b, const char *text) {
    size_t n = strlen(text);
    if (b.data == NULL || n > b.len) return 0;
    for (size_t i = 0; i + n <= b.len; ++i)
        if (memcmp(b.data + i, text, n) == 0) return 1;
    return 0;
}

/* The string value of a field of a compact JSON object ("field":"value"): the library writes no spaces. */
static int string_field(al_buffer b, const char *field, char *out, size_t cap) {
    size_t flen = strlen(field), o = 0, j;
    if (b.data == NULL || flen == 0 || cap == 0) return 0;
    for (size_t i = 0; i + flen + 4 <= b.len; ++i) {
        if (b.data[i] != '"' || memcmp(b.data + i + 1, field, flen) != 0) continue;
        if (b.data[i + 1 + flen] != '"' || b.data[i + 2 + flen] != ':' || b.data[i + 3 + flen] != '"') continue;
        j = i + flen + 4;
        while (j < b.len && b.data[j] != '"') {
            if (o + 1 < cap) out[o++] = (char)b.data[j];
            j++;
        }
        out[o] = '\0';
        return o > 0;
    }
    return 0;
}

/* Reads a file into memory the caller frees. A view with no data means it could not be read. */
static al_view read_file(const char *path, al_buffer *owner) {
    FILE *f = fopen(path, "rb");
    long n;
    uint8_t *data;
    size_t got;
    owner->data = NULL;
    owner->len = 0;
    if (f == NULL) return (al_view){NULL, 0};
    n = -1;
    if (fseek(f, 0, SEEK_END) == 0) n = ftell(f);
    if (n <= 0 || fseek(f, 0, SEEK_SET) != 0) {
        fclose(f);
        return (al_view){NULL, 0};
    }
    data = malloc((size_t)n);
    if (data == NULL) {
        fclose(f);
        return (al_view){NULL, 0};
    }
    got = fread(data, 1, (size_t)n, f);
    fclose(f);
    if (got != (size_t)n) {
        free(data);
        return (al_view){NULL, 0};
    }
    owner->data = data;
    owner->len = (size_t)n;
    return (al_view){data, (size_t)n};
}

static void clear(al_buffer *b) {
    b->data = NULL;
    b->len = 0;
}

int main(int argc, char **argv) {
    al_instance *i = NULL;
    al_buffer out = {NULL, 0}, snapshot = {NULL, 0}, damaged = {NULL, 0}, fixture = {NULL, 0};
    al_view unsupported;
    char before[128], after[128];
    uint8_t marker = 42;
    size_t k;

    if (argc != 2) {
        fprintf(stderr, "usage: %s <snapshot with an unsupported schema version>\n", argv[0]);
        return 2;
    }

    /* The header's constants. */
    PIN(AL_ABI_VERSION, 1);
    PIN(AL_OK, 0);
    PIN(AL_EMPTY, 1);
    PIN(AL_PENDING, 2);
    PIN(AL_INVALID_ARGUMENT, 3);
    PIN(AL_INVALID_STATE, 4);
    PIN(AL_UNSUPPORTED, 5);
    PIN(AL_CONFLICT, 6);
    PIN(AL_NOT_FOUND, 7);
    PIN(AL_BUDGET_EXHAUSTED, 8);
    PIN(AL_BACKPRESSURE, 9);
    PIN(AL_INTERNAL_ERROR, 99);
    CHECK(al_abi_version() == AL_ABI_VERSION);

    /* No instance: every call that takes one refuses, and an output buffer is left untouched. */
    CHECK(al_register_provider(NULL, input("{}")) == AL_INVALID_ARGUMENT);
    CHECK(al_register_executor(NULL, input("{}")) == AL_INVALID_ARGUMENT);
    CHECK(al_start(NULL) == AL_INVALID_ARGUMENT);
    CHECK(al_step(NULL, 1, 2) == AL_INVALID_ARGUMENT);
    CHECK(al_receive(NULL, input("{}")) == AL_INVALID_ARGUMENT);
    CHECK(al_restore(NULL, input("{}")) == AL_INVALID_ARGUMENT);
    CHECK(al_pause(NULL) == AL_INVALID_ARGUMENT);
    CHECK(al_drain(NULL) == AL_INVALID_ARGUMENT);
    out.data = &marker;
    out.len = 7;
    CHECK(al_poll(NULL, &out) == AL_INVALID_ARGUMENT && out.data == &marker && out.len == 7);
    CHECK(al_query(NULL, input("{}"), &out) == AL_INVALID_ARGUMENT && out.data == &marker && out.len == 7);
    CHECK(al_snapshot(NULL, &out) == AL_INVALID_ARGUMENT && out.data == &marker && out.len == 7);
    CHECK(marker == 42);
    clear(&out);
    al_destroy(NULL);
    al_buffer_free(out);

    /* Resource ownership: the handle. A refused create leaves it null; no data with a length is an invalid view. */
    CHECK(al_create(input("{"), &i) == AL_INVALID_ARGUMENT && i == NULL);
    CHECK(al_create(input("not json"), &i) == AL_INVALID_ARGUMENT && i == NULL);
    CHECK(al_create(input("{\"id\":\"test:c\"}"), NULL) == AL_INVALID_ARGUMENT);
    CHECK(al_create((al_view){NULL, 3}, &i) == AL_INVALID_ARGUMENT && i == NULL);
    al_destroy(i);
    CHECK(al_create(input("{\"id\":\"test:c\",\"seed\":7}"), &i) == AL_OK && i != NULL);

    /* Registration: a descriptor without its id, or not JSON, is an invalid argument. A scope another provider
     * holds is a conflict that claims none of the scopes asked for (fail closed). */
    CHECK(al_register_provider(i, input("{}")) == AL_INVALID_ARGUMENT);
    CHECK(al_register_provider(i, input("not json")) == AL_INVALID_ARGUMENT);
    CHECK(al_register_executor(i, input("{}")) == AL_INVALID_ARGUMENT);
    CHECK(al_register_provider(i, input("{\"id\":\"test:world\",\"authority_scopes\":[\"belief:test\"]}")) == AL_OK);
    CHECK(al_register_provider(i, input("{\"id\":\"test:other\",\"authority_scopes\":[\"goal:test\",\"belief:test\"]}")) == AL_CONFLICT);
    CHECK(al_register_provider(i, input("{\"id\":\"test:other\",\"authority_scopes\":[\"goal:test\"]}")) == AL_OK);
    CHECK(al_register_executor(i, input("{\"id\":\"test:executor\"}")) == AL_OK);

    /* Lifecycle: before the start, pause, drain and step are not valid for the state (spec 5.2). */
    CHECK(al_pause(i) == AL_INVALID_STATE);
    CHECK(al_drain(i) == AL_INVALID_STATE);
    CHECK(al_step(i, 1, 2) == AL_INVALID_STATE);
    CHECK(al_start(i) == AL_OK);
    CHECK(al_start(i) == AL_INVALID_STATE);

    /* Receive: a type the kernel does not take is unsupported (nothing is accepted and dropped); text that is not
     * JSON, a message with no type, or a view with no data is an invalid argument; an observation for nobody is not
     * found; an observation missing what it must say is invalid; the same agent id twice conflicts (spec 7.2: "Do
     * not reuse an identifier within a simulation instance"). */
    CHECK(al_receive(i, input("{\"type\":\"weather.report\",\"rain\":true}")) == AL_UNSUPPORTED);
    CHECK(al_receive(i, input("not json")) == AL_INVALID_ARGUMENT);
    CHECK(al_receive(i, input("{}")) == AL_INVALID_ARGUMENT);
    CHECK(al_receive(i, (al_view){NULL, 3}) == AL_INVALID_ARGUMENT);
    CHECK(al_receive(i, input("{\"type\":\"observation\",\"recipient\":\"test:nobody\",\"subject\":\"ridge\",\"predicate\":\"reachable\",\"value\":true}")) == AL_NOT_FOUND);
    CHECK(al_receive(i, input("{\"type\":\"observation\",\"recipient\":\"test:actor\",\"subject\":\"ridge\"}")) == AL_INVALID_ARGUMENT);
    CHECK(al_receive(i, input("{\"type\":\"agent.create\",\"agent_id\":\"test:actor\"}")) == AL_OK);
    CHECK(al_receive(i, input("{\"type\":\"agent.create\",\"agent_id\":\"test:actor\"}")) == AL_CONFLICT);
    /* None of the refused messages left anything to poll but the one creation. */
    CHECK(al_poll(i, NULL) == AL_INVALID_ARGUMENT);
    CHECK(al_poll(i, &out) == AL_OK && contains(out, "\"type\":\"agent.created\"") && contains(out, "\"agent_id\":\"test:actor\""));
    al_buffer_free(out);
    clear(&out);
    CHECK(al_poll(i, &out) == AL_EMPTY && out.data == NULL && out.len == 0);
    al_buffer_free(out);

    /* Query: an empty view and an empty object both ask for the instance's state; an unknown kind is an invalid
     * argument that leaves the output empty; the actors are listed; no output buffer is an invalid argument. */
    CHECK(al_query(i, (al_view){NULL, 0}, &out) == AL_OK && contains(out, "\"tick\":0") && contains(out, "\"state\":\"RUNNING\"") && contains(out, "\"agents\":1"));
    al_buffer_free(out);
    clear(&out);
    CHECK(al_query(i, input("{\"kind\":\"absent\"}"), &out) == AL_INVALID_ARGUMENT && out.data == NULL && out.len == 0);
    CHECK(al_query(i, input("{\"kind\":\"agents\"}"), &out) == AL_OK && contains(out, "\"agent_id\":\"test:actor\""));
    al_buffer_free(out);
    clear(&out);
    CHECK(al_query(i, input("{}"), NULL) == AL_INVALID_ARGUMENT);

    /* Step: one tick with a budget; a target in the past is refused and the tick does not move. */
    CHECK(al_step(i, 1, 2) == AL_OK);
    CHECK(al_query(i, input("{}"), &out) == AL_OK && contains(out, "\"tick\":1"));
    al_buffer_free(out);
    clear(&out);
    CHECK(al_step(i, 0, 2) != AL_OK);
    CHECK(al_query(i, input("{}"), &out) == AL_OK && contains(out, "\"tick\":1"));
    al_buffer_free(out);
    clear(&out);

    /* Snapshot and restore: the snapshot carries its checksum and schema version; restoring it is accepted, and
     * nothing the replaced state had waited to say is polled afterwards. */
    CHECK(al_snapshot(i, NULL) == AL_INVALID_ARGUMENT);
    CHECK(al_snapshot(i, &snapshot) == AL_OK && contains(snapshot, "\"checksum\":\"") && contains(snapshot, "\"schema_version\":"));
    CHECK(al_step(i, 2, 2) == AL_OK);
    CHECK(al_query(i, input("{}"), &out) == AL_OK && contains(out, "\"tick\":2"));
    al_buffer_free(out);
    clear(&out);
    CHECK(al_restore(i, (al_view){snapshot.data, snapshot.len}) == AL_OK);
    CHECK(al_poll(i, &out) == AL_EMPTY && out.data == NULL && out.len == 0);
    CHECK(al_query(i, input("{}"), &out) == AL_OK && contains(out, "\"tick\":1") && string_field(out, "state_hash", before, sizeof before));
    al_buffer_free(out);
    clear(&out);

    /* Refused restores leave the instance exactly as it was (spec 17: "Reject incompatible state without changing
     * the source snapshot"; spec 16: "Reject incompatible major versions"). */
    CHECK(al_restore(i, input("not a snapshot")) == AL_INVALID_ARGUMENT);
    CHECK(al_restore(i, (al_view){NULL, 3}) == AL_INVALID_ARGUMENT);
    /* Damaged: a copy with one digit of the body changed is still JSON, but its checksum no longer matches. */
    damaged.data = malloc(snapshot.len);
    CHECK(damaged.data != NULL);
    damaged.len = snapshot.len;
    memcpy(damaged.data, snapshot.data, snapshot.len);
    for (k = 0; k < damaged.len && damaged.data[k] != ':'; ++k) {}
    for (++k; k < damaged.len && !(damaged.data[k] >= '0' && damaged.data[k] <= '9'); ++k) {}
    CHECK(k < damaged.len);
    damaged.data[k] = (uint8_t)('0' + (damaged.data[k] - '0' + 1) % 10);
    CHECK(damaged.data[k] != snapshot.data[k]);
    CHECK(al_restore(i, (al_view){damaged.data, damaged.len}) == AL_INVALID_ARGUMENT);
    free(damaged.data);
    clear(&damaged);
    /* Unsupported schema version: a snapshot from a newer library, with its checksum intact. */
    unsupported = read_file(argv[1], &fixture);
    CHECK(unsupported.data != NULL && unsupported.len > 0);
    CHECK(al_restore(i, unsupported) == AL_UNSUPPORTED);
    free(fixture.data);
    clear(&fixture);
    CHECK(al_query(i, input("{}"), &out) == AL_OK && contains(out, "\"tick\":1") && string_field(out, "state_hash", after, sizeof after));
    al_buffer_free(out);
    clear(&out);
    CHECK(strcmp(before, after) == 0);
    al_buffer_free(snapshot);
    clear(&snapshot);

    /* Pause, resume, drain: pause once; step is refused while paused; a drain may be asked again and is idempotent
     * (AN-R02.T5, fix-animus-r2: the state stays DRAINING); neither pause nor start is valid on a drained instance. */
    CHECK(al_pause(i) == AL_OK);
    CHECK(al_query(i, input("{}"), &out) == AL_OK && contains(out, "\"state\":\"PAUSED\""));
    al_buffer_free(out);
    clear(&out);
    CHECK(al_pause(i) == AL_INVALID_STATE);
    CHECK(al_step(i, 2, 2) == AL_INVALID_STATE);
    CHECK(al_start(i) == AL_OK);
    CHECK(al_drain(i) == AL_OK);
    CHECK(al_drain(i) == AL_OK);
    CHECK(al_pause(i) == AL_INVALID_STATE);
    CHECK(al_start(i) == AL_INVALID_STATE);
    CHECK(al_step(i, 2, 2) == AL_OK);
    CHECK(al_query(i, input("{}"), &out) == AL_OK && contains(out, "\"tick\":2") && contains(out, "\"state\":\"DRAINING\""));
    al_buffer_free(out);
    clear(&out);
    al_buffer_free(out);

    al_destroy(i);
    puts("V-020 C ABI: ownership, buffer release, error handling and lifecycle passed");
    return 0;
}
