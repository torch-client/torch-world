#ifndef TORCH_WORLD_H
#define TORCH_WORLD_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define TW_ABI_VERSION 3

uint32_t tw_abi_version(void);

typedef struct TwWorld TwWorld;

TwWorld *tw_start(const uint8_t *config_json, size_t len);

enum {
    TW_STARTING = 0,
    TW_GENERATING = 1,
    TW_READY = 2,
    TW_STOPPING = 3,
    TW_STOPPED = 4,
    TW_FAILED = 5
};

typedef struct {
    uint32_t state;
    uint32_t chunks_done;
    uint32_t chunks_total;
} TwStatus;

int32_t tw_poll(TwWorld *w, TwStatus *out);

intptr_t tw_write(TwWorld *w, const uint8_t *buf, size_t len);

intptr_t tw_read(TwWorld *w, uint8_t *buf, size_t cap, uint32_t timeout_ms);

void tw_set_paused(TwWorld *w, bool paused);

void tw_save(TwWorld *w);

void tw_stop(TwWorld *w);

size_t tw_error(TwWorld *w, uint8_t *buf, size_t cap);

void tw_free(TwWorld *w);

#ifdef __cplusplus
}
#endif

#endif
