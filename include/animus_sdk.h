#ifndef ANIMUS_SDK_H
#define ANIMUS_SDK_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define AL_ABI_VERSION      1u

#define AL_OK               0
#define AL_EMPTY            1
#define AL_PENDING          2
#define AL_INVALID_ARGUMENT 3
#define AL_INVALID_STATE    4
#define AL_UNSUPPORTED      5
#define AL_CONFLICT         6
#define AL_NOT_FOUND        7
#define AL_BUDGET_EXHAUSTED 8
#define AL_BACKPRESSURE     9
#define AL_INTERNAL_ERROR   99

typedef struct al_instance al_instance;
typedef struct { const uint8_t *data; size_t len; } al_view;
typedef struct { uint8_t *data; size_t len; } al_buffer;
typedef int32_t al_status;

uint32_t  al_abi_version(void);
al_status al_create(al_view config, al_instance **out);
al_status al_register_provider(al_instance *i, al_view descriptor);
al_status al_register_executor(al_instance *i, al_view descriptor);
al_status al_start(al_instance *i);
al_status al_step(al_instance *i, int64_t target_tick, uint32_t work_budget);
al_status al_receive(al_instance *i, al_view message);
al_status al_poll(al_instance *i, al_buffer *out);
al_status al_query(al_instance *i, al_view query, al_buffer *out);
al_status al_snapshot(al_instance *i, al_buffer *out);
al_status al_restore(al_instance *i, al_view snapshot);
al_status al_pause(al_instance *i);
al_status al_drain(al_instance *i);
void      al_destroy(al_instance *i);
void      al_buffer_free(al_buffer buffer);

#ifdef __cplusplus
}
#endif

#endif /* ANIMUS_SDK_H */
