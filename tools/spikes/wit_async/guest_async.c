// Component B: `get` and `body` lowered async.
//  - run():       a SYNC export that starts the async import and blocks on
//                 waitable_set_wait (the shape p2w's synchronous code needs).
//  - run_async(): an ASYNC export using the callback ABI; then reads a stream.
#include "gen-async/hub.h"
#include <stdlib.h>
#include <string.h>

static char out[512];
static size_t outn = 0;
static void put(const char *s, size_t n) {
  while (n-- && outn < sizeof out) out[outn++] = *s++;
}
static void puts_(const char *s) { put(s, strlen(s)); }


static hub_string_t url;
static p2w_spike_net_result_string_u32_t res;

static void put_result(void) {
  if (res.is_err) puts_("err");
  else put((const char *)res.val.ok.ptr, res.val.ok.len);
}

// ---- run(): sync export, async-lowered import, blocking wait ----
void exports_hub_run(hub_string_t *ret) {
  outn = 0;
  hub_string_set(&url, "http://hub.local/today.json");
  hub_subtask_status_t st = p2w_spike_net_get(url, &res);
  if (HUB_SUBTASK_STATE(st) != HUB_SUBTASK_RETURNED) {
    puts_("[waited] ");
    hub_subtask_t task = HUB_SUBTASK_HANDLE(st);
    hub_waitable_set_t set = hub_waitable_set_new();
    hub_waitable_join(task, set);
    hub_event_t ev;
    do {
      hub_waitable_set_wait(set, &ev);
    } while (!(ev.event == HUB_EVENT_SUBTASK && ev.code == HUB_SUBTASK_RETURNED));
    hub_waitable_join(task, 0);
    hub_subtask_drop(task);
    hub_waitable_set_drop(set);
  }
  put_result();
  hub_string_dup_n(ret, out, outn);
}

// ---- run_async(): async export, callback ABI, then a stream ----
static hub_waitable_set_t aset;
static hub_subtask_t atask;
static p2w_spike_net_stream_u8_t body;
static uint8_t buf[64];
static int phase = 0;

static hub_callback_code_t read_stream(void);
static hub_callback_code_t start_stream(void) {
  phase = 2;
  put(" | body: ", 9);
  hub_subtask_status_t st = p2w_spike_net_body(&body);
  if (HUB_SUBTASK_STATE(st) != HUB_SUBTASK_RETURNED) {
    atask = HUB_SUBTASK_HANDLE(st);
    hub_waitable_join(atask, aset);
    return HUB_CALLBACK_CODE_WAIT(aset);  // resumes in phase 2 on SUBTASK
  }
  return read_stream();
}

static hub_callback_code_t read_stream(void) {
  phase = 3;
  hub_waitable_join(body, aset);
  for (;;) {
    hub_waitable_status_t r = p2w_spike_net_stream_u8_read(body, buf, sizeof buf);
    if (r == HUB_WAITABLE_STATUS_BLOCKED) return HUB_CALLBACK_CODE_WAIT(aset);
    put((const char *)buf, HUB_WAITABLE_COUNT(r));
    if (HUB_WAITABLE_STATE(r) == HUB_WAITABLE_DROPPED) break;
  }
  return 0xffffffff;  // finished synchronously
}

static hub_callback_code_t finish(void) {
  hub_waitable_join(body, 0);
  p2w_spike_net_stream_u8_drop_readable(body);
  hub_waitable_set_drop(aset);
  hub_string_t s;
  hub_string_dup_n(&s, out, outn);
  exports_hub_run_async_return(s);
  return HUB_CALLBACK_CODE_EXIT;
}

hub_callback_code_t exports_hub_run_async(void) {
  outn = 0;
  phase = 1;
  aset = hub_waitable_set_new();
  hub_string_set(&url, "http://hub.local/today.json");
  hub_subtask_status_t st = p2w_spike_net_get(url, &res);
  if (HUB_SUBTASK_STATE(st) == HUB_SUBTASK_RETURNED) {
    put_result();
    hub_callback_code_t c = start_stream();
    return c == 0xffffffff ? finish() : c;
  }
  puts_("[callback] ");
  atask = HUB_SUBTASK_HANDLE(st);
  hub_waitable_join(atask, aset);
  return HUB_CALLBACK_CODE_WAIT(aset);
}

hub_callback_code_t exports_hub_run_async_callback(hub_event_t *ev) {
  if (phase == 1) {
    if (!(ev->event == HUB_EVENT_SUBTASK && ev->code == HUB_SUBTASK_RETURNED))
      return HUB_CALLBACK_CODE_WAIT(aset);
    hub_waitable_join(atask, 0);
    hub_subtask_drop(atask);
    put_result();
    hub_callback_code_t c = start_stream();
    return c == 0xffffffff ? finish() : c;
  }
  if (phase == 2) {
    if (!(ev->event == HUB_EVENT_SUBTASK && ev->code == HUB_SUBTASK_RETURNED))
      return HUB_CALLBACK_CODE_WAIT(aset);
    hub_waitable_join(atask, 0);
    hub_subtask_drop(atask);
    hub_callback_code_t c = read_stream();
    return c == 0xffffffff ? finish() : c;
  }
  // phase 3: a stream read completed
  if (ev->event != HUB_EVENT_STREAM_READ) return HUB_CALLBACK_CODE_WAIT(aset);
  put((const char *)buf, HUB_WAITABLE_COUNT(ev->code));
  if (HUB_WAITABLE_STATE(ev->code) == HUB_WAITABLE_DROPPED) return finish();
  for (;;) {
    hub_waitable_status_t r = p2w_spike_net_stream_u8_read(body, buf, sizeof buf);
    if (r == HUB_WAITABLE_STATUS_BLOCKED) return HUB_CALLBACK_CODE_WAIT(aset);
    put((const char *)buf, HUB_WAITABLE_COUNT(r));
    if (HUB_WAITABLE_STATE(r) == HUB_WAITABLE_DROPPED) return finish();
  }
}

// run_blocking: an ASYNC-lifted export (callback ABI) whose body is
// straight-line code: async-lowered import + waitable_set_wait.
hub_callback_code_t exports_hub_run_blocking(void) {
  hub_string_t ret;
  exports_hub_run(&ret);  // same body as the sync export above
  exports_hub_run_blocking_return(ret);
  return HUB_CALLBACK_CODE_EXIT;
}
hub_callback_code_t exports_hub_run_blocking_callback(hub_event_t *event) {
  (void)event;
  return HUB_CALLBACK_CODE_EXIT;
}
