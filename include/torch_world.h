#ifndef TORCH_WORLD_H
#define TORCH_WORLD_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define TW_ABI_VERSION 4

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

typedef struct TwLocator TwLocator;

enum {
    TW_LOCATE_PENDING = 0,
    TW_LOCATE_FOUND = 1,
    TW_LOCATE_NOT_FOUND = 2,
    TW_LOCATE_IDLE = 3
};

enum {
    TW_DIMENSION_OVERWORLD = 0,
    TW_DIMENSION_NETHER = 1,
    TW_DIMENSION_END = 2
};

typedef struct {
    int32_t x;
    int32_t y;
    int32_t z;
    uint32_t chunks_checked;
} TwLocateResult;

TwLocator *tw_locator_new(const uint8_t *options_json, size_t len);

int32_t tw_locate_start(TwLocator *l, const uint8_t *query, size_t len,
                        uint32_t dimension, int32_t x, int32_t y, int32_t z);

int32_t tw_locate_poll(TwLocator *l, TwLocateResult *out);

void tw_locate_cancel(TwLocator *l);

size_t tw_locator_error(TwLocator *l, uint8_t *buf, size_t cap);

void tw_locator_free(TwLocator *l);

#ifdef __cplusplus
}
#endif

#endif
