// Component A: `get` lowered synchronously (--sync import:p2w:spike/net#get).
// The guest calls an async host function as a plain blocking call.
#include "gen-sync/hub.h"

void exports_hub_run(hub_string_t *ret) {
  hub_string_t url, body;
  uint32_t err;
  hub_string_set(&url, "http://hub.local/today.json");
  if (p2w_spike_net_get(&url, &body, &err)) {
    *ret = body;
  } else {
    hub_string_set(ret, "offline");
  }
}

// Unused by this test; present because the world exports it.
hub_callback_code_t exports_hub_run_async(void) {
  hub_string_t s;
  hub_string_set(&s, "unused");
  exports_hub_run_async_return(s);
  return HUB_CALLBACK_CODE_EXIT;
}
hub_callback_code_t exports_hub_run_async_callback(hub_event_t *event) {
  (void)event;
  return HUB_CALLBACK_CODE_EXIT;
}

// run_blocking: an ASYNC-lifted export (callback ABI) whose body is
// straight-line code calling the SYNC-lowered import. The p2w shape.
hub_callback_code_t exports_hub_run_blocking(void) {
  hub_string_t url, body, ret;
  uint32_t err;
  hub_string_set(&url, "http://hub.local/today.json");
  if (p2w_spike_net_get(&url, &body, &err)) ret = body;
  else hub_string_set(&ret, "offline");
  exports_hub_run_blocking_return(ret);
  return HUB_CALLBACK_CODE_EXIT;
}
hub_callback_code_t exports_hub_run_blocking_callback(hub_event_t *event) {
  (void)event;
  return HUB_CALLBACK_CODE_EXIT;
}
