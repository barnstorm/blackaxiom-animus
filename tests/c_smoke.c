/* V-020: a foreign client using only the public C header and the shared library. */
#include "animus_sdk.h"
#include <stdio.h>
#include <string.h>

#define CHECK(expr) do { if (!(expr)) { fprintf(stderr, "line %d: %s\n", __LINE__, #expr); return 1; } } while (0)

static al_view input(const char *json) {
    al_view v = {(const uint8_t *)json, strlen(json)};
    return v;
}

static int contains(al_buffer b, const char *text) {
    size_t n = strlen(text);
    if (b.data == NULL || n > b.len) return 0;
    for (size_t i = 0; i <= b.len - n; ++i)
        if (memcmp(b.data + i, text, n) == 0) return 1;
    return 0;
}

int main(void) {
    al_instance *i = NULL;
    al_buffer out = {NULL, 0};
    al_buffer snapshot = {NULL, 0};
    CHECK(al_abi_version() == AL_ABI_VERSION);
    CHECK(al_create(input("{"), &i) == AL_INVALID_ARGUMENT && i == NULL);
    al_destroy(i);
    al_buffer_free(out);
    CHECK(al_create(input("{\"id\":\"test:c\"}"), &i) == AL_OK && i != NULL);
    CHECK(al_register_provider(i, input("{\"id\":\"test:world\"}")) == AL_OK);
    CHECK(al_register_executor(i, input("{\"id\":\"test:executor\"}")) == AL_OK);
    CHECK(al_pause(i) == AL_INVALID_STATE);
    CHECK(al_drain(i) == AL_INVALID_STATE);
    CHECK(al_start(i) == AL_OK);
    CHECK(al_receive(i, input("{\"type\":\"agent.create\",\"agent_id\":\"test:actor\"}")) == AL_OK);
    CHECK(al_poll(i, &out) == AL_OK && contains(out, "agent.created") && contains(out, "test:actor"));
    al_buffer_free(out);
    CHECK(al_poll(i, &out) == AL_EMPTY && out.data == NULL && out.len == 0);
    CHECK(al_step(i, 1, 2) == AL_OK);
    CHECK(al_snapshot(i, &snapshot) == AL_OK && contains(snapshot, "checksum"));
    CHECK(al_step(i, 2, 2) == AL_OK);
    CHECK(al_restore(i, (al_view){snapshot.data, snapshot.len}) == AL_OK);
    al_buffer_free(snapshot);
    CHECK(al_query(i, input("{}"), &out) == AL_OK && contains(out, "\"tick\":1") && contains(out, "\"agents\":1"));
    al_buffer_free(out);
    CHECK(al_pause(i) == AL_OK && al_step(i, 2, 2) == AL_INVALID_STATE);
    CHECK(al_start(i) == AL_OK && al_drain(i) == AL_OK);
    CHECK(al_step(i, 2, 2) == AL_OK);
    CHECK(al_query(i, input("{}"), &out) == AL_OK && contains(out, "\"state\":\"DRAINING\""));
    al_buffer_free(out);
    al_destroy(i);
    puts("V-020 C ABI lifecycle: 1 passed");
    return 0;
}
