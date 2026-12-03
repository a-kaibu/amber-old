#ifndef AMBER_UP_DLOPEN_H
#define AMBER_UP_DLOPEN_H

#include "amber_up.h"
#include <dlfcn.h>
#include <stddef.h>

typedef struct {
  void *handle;
  uint32_t (*requirements)(void);
  uint32_t (*init)(void *, uint32_t, uint64_t);
  uint32_t (*step)(void *, const uint8_t *, uint32_t, uint8_t *, uint32_t, uint32_t);
  uint32_t (*reset)(void *);
} amber_up_api;

static inline int amber_up_open(amber_up_api *api, const char *file) {
  api->handle = dlopen(file, RTLD_NOW | RTLD_LOCAL);
  if (!api->handle) return 0;
  api->requirements = (uint32_t (*)(void))dlsym(api->handle, "amber_up_requirements");
  api->init = (uint32_t (*)(void *, uint32_t, uint64_t))dlsym(api->handle, "amber_up_init");
  api->step = (uint32_t (*)(void *, const uint8_t *, uint32_t, uint8_t *, uint32_t, uint32_t))
    dlsym(api->handle, "amber_up_step");
  api->reset = (uint32_t (*)(void *))dlsym(api->handle, "amber_up_reset");
  if (api->requirements && api->init && api->step && api->reset) return 1;
  dlclose(api->handle);
  api->handle = NULL;
  return 0;
}

#endif
