/* Real local PTYs, owner-thread callbacks and every local method. */
#include "proof.h"
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
  pthread_t caller;
  uint64_t sequence;
  size_t events[4], released;
  int32_t exit_code;
  bool started;
} listener;

/* Runs on the session owner. The proof reads the state only after shutdown joins. */
static void on_event(uint64_t context, uint64_t sequence, const uint8_t *event,
                     size_t len) {
  listener *self = (listener *)(uintptr_t)context;
  CHECK(!self->released);
  if (!event) {
    CHECK(!len);
    ++self->released;
    return;
  }
  CHECK(!pthread_equal(pthread_self(), self->caller));
  CHECK(!self->started || sequence > self->sequence);
  self->started = true;
  self->sequence = sequence;
  sdk_reader r = {event, len, 0, false};
  sdk_walk_Event(&r);
  CHECK(r.at == len);
  r.at = 0;
  uint64_t tag = sdk_number(&r, 4);
  CHECK(tag < 4);
  ++self->events[tag];
  if (tag == SDK_Event_Exit)
    self->exit_code = (int32_t)sdk_number(&r, 4);
}

static uint64_t spawn(listener *events, const char *script) {
  sdk_reply reply =
      sdk_listen((uintptr_t)events, on_event, "Session.spawn", "s uss uu",
                 "/bin/sh", 2, "-c", script, 80, 24);
  CHECK(reply.status == TE_INTEROP_OK);
  sdk_reader r = sdk_read(&reply);
  uint64_t session = sdk_number(&r, 8);
  sdk_free(&reply);
  return session;
}

/* Consumes the wait. The observation starts with its session ID and text. */
static void collect(uint64_t wait, const char *expected) {
  sdk_reply reply = sdk_ok("WaitOperation.result", "h", wait);
  sdk_reader r = sdk_read(&reply);
  sdk_blob(&r);
  char *text = sdk_string(&r);
  CHECK(strstr(text, expected));
  free(text);
  sdk_discard(&reply);
  sdk_rejects(SDK_BindingError_AlreadyCompleted, "WaitOperation.result", "h",
              wait);
  sdk_release(wait);
}

static void wait_text(uint64_t session, const char *expected) {
  collect(sdk_object("Session.wait_text", "hsu", session, expected, 5000),
          expected);
}

/* Returns the object in an InteractionResult whose effect carries one. */
static uint64_t effect_object(sdk_reply reply, uint32_t effect) {
  CHECK(reply.status == TE_INTEROP_OK);
  sdk_reader r = sdk_read(&reply);
  CHECK(sdk_number(&r, 4) == effect);
  uint64_t object = sdk_number(&r, 8);
  sdk_free(&reply);
  return object;
}

static void effect(sdk_reply reply, uint32_t expected) {
  CHECK(reply.status == TE_INTEROP_OK);
  sdk_reader r = sdk_read(&reply);
  CHECK(sdk_number(&r, 4) == expected);
  sdk_discard(&reply);
}

static void configured_session(void) {
#define OPTIONS "s uss uu +s uss b +uubbbhbnbbb +hhhh +hhh +h"
#define VALUES(limit)                                                          \
  "/bin/sh", 2, "-c",                                                          \
      "stty -echo; printf 'env:%s dir:%s\\n' \"$TE_PROOF\" \"$PWD\"; cat", 80, \
      24, "/", 1, "TE_PROOF", "contract", 1, SDK_SemanticCapture_Metadata,     \
      SDK_ReplyPolicy_HostManaged, 1, 0, 0, UINT64_C(1024), 0, 0, 0, 0,        \
      UINT64_C(8), UINT64_C(8), UINT64_C(8), UINT64_C(8), UINT64_C(64),        \
      UINT64_C(8), UINT64_C(1), UINT64_C(limit)
  /* A failed operation also consumes the callback context. */
  listener rejected = {.caller = pthread_self()};
  sdk_reply reply = sdk_listen((uintptr_t)&rejected, on_event,
                               "Session.spawn_with_options", OPTIONS, VALUES(0));
  CHECK(reply.status == TE_INTEROP_ENGINE_ERROR && rejected.released == 1);
  sdk_discard(&reply);

  uint64_t session =
      sdk_object("Session.spawn_with_options", OPTIONS, VALUES(2));
#undef OPTIONS
#undef VALUES
  wait_text(session, "env:contract dir:/");
  reply = sdk_ok("Session.effective_configuration", "h", session);
  sdk_reader r = sdk_read(&reply);
  sdk_walk_TerminalSettings(&r);
  sdk_walk_RetentionSettings(&r);
  sdk_walk_OwnerSettings(&r);
  CHECK(sdk_number(&r, 8) == 2); /* pending_operation_limit */
  sdk_discard(&reply);
  sdk_run("Session.submit_host_reply", "hy", session, "host-reply\r",
          (size_t)11);
  wait_text(session, "host-reply");
  sdk_run("Session.shutdown", "h", session);
  sdk_release(session);
}

static void input(uint64_t session) {
  uint64_t receipt =
      sdk_object("Session.send", "hyn", session, "alpha\r", (size_t)6);
  CHECK(sdk_value("InputReceipt.end", "h", receipt) -
            sdk_value("InputReceipt.start", "h", receipt) ==
        6);
  free(sdk_text("InputReceipt.session_id", "h", receipt));
  sdk_run("Session.input_delivery", "hh", session, receipt);
  sdk_release(receipt);
  wait_text(session, "end:alpha");

  sdk_run("Session.key", "h" SDK_KEY "n", session,
          SDK_PRESS(Unidentified, "beta"));
  sdk_run("Session.key", "h" SDK_KEY "n", session, SDK_PRESS(Enter, ""));
  wait_text(session, "end:beta");
  sdk_run("Session.paste", "hyn", session, "gamma", (size_t)5);
  sdk_run("Session.send", "hyn", session, "\r", (size_t)1);
  wait_text(session, "end:gamma");

  sdk_rejects(SDK_BindingError_InvalidCondition, "Condition.from_json", "s",
              "{");
  uint64_t condition = sdk_object("Condition.from_json", "s",
                                  "{\"visible_text\":\"end:delta\"}");
  char *json = sdk_text("Condition.to_json", "h", condition);
  CHECK(strstr(json, "end:delta"));
  free(json);
  uint64_t wait =
      sdk_object("Session.wait", "hhu", session, condition, 60000);
  sdk_run("WaitOperation.cancel", "h", wait);
  sdk_rejects(SDK_BindingError_Cancelled, "WaitOperation.result", "h", wait);
  sdk_release(wait);
  wait = sdk_object("Session.interact", "hyhun", session, "delta\r", (size_t)6,
                    condition, 5000);
  sdk_release(condition);
  sdk_reply receipts = sdk_ok("WaitOperation.input_receipts", "h", wait);
  sdk_discard(&receipts);
  collect(wait, "end:delta");
}

static void inspection(uint64_t session) {
  uint64_t revision = sdk_value("Session.revision", "h", session);
  sdk_reply timing = sdk_ok("Session.benchmark_revision", "hu", session, 4);
  sdk_reader r = sdk_read(&timing);
  CHECK(sdk_number(&r, 4) == 4);
  sdk_discard(&timing);
  sdk_run("Session.resize", "huu", session, 100, 31);
  sdk_reply observed = sdk_ok("Session.observe", "h", session);
  r = sdk_read(&observed);
  sdk_blob(&r);
  sdk_blob(&r);
  CHECK(sdk_number(&r, 8) >= revision);
  CHECK(sdk_number(&r, 4) == 100 && sdk_number(&r, 4) == 31);
  sdk_discard(&observed);
  char *text = sdk_text("Session.read", "hss", session, "viewport", "plain");
  CHECK(strstr(text, "got:alpha"));
  free(text);
  sdk_run("Session.focus", "hb", session, 1);
  free(sdk_text("Session.diagnostics_json", "h", session));
  free(sdk_text("Session.semantic_timeline_json", "hh", session, UINT64_C(0)));
  CHECK(sdk_value("Session.set_semantic_timeline_capacity", "hu", session,
                  64) == 64);

  sdk_reply history = sdk_ok("Session.command_history", "h", session);
  r = sdk_read(&history);
  CHECK(sdk_number(&r, 4) == 4); /* alpha, beta, gamma, delta */
  uint64_t command = sdk_number(&r, 8);
  sdk_discard(&history);
  sdk_run("Session.scroll_to_command", "hh", session, command);
}

static void documents(uint64_t session) {
#define QUERY " nununnu "
#define ANY                                                                    \
  SDK_DocumentExitFilter_Any, SDK_DocumentAvailability_Any,                    \
      SDK_DocumentOrder_OldestFirst
  sdk_reply page =
      sdk_ok("Session.document_page", "h" QUERY "nu", session, ANY, 1);
  sdk_reader r = sdk_read(&page);
  CHECK(sdk_flag(&r) && sdk_number(&r, 4) == 1);
  size_t start = r.at;
  sdk_walk_DocumentReference(&r);
  sdk_reply resolved = sdk_ok("Session.resolve_document", "hr", session,
                              r.data + start, r.at - start);
  sdk_discard(&page);
  r = sdk_read(&resolved);
  CHECK(sdk_flag(&r));
  char *text = sdk_string(&r);
  CHECK(strstr(text, "got:alpha"));
  free(text);
  sdk_discard(&resolved);
  sdk_reply matches =
      sdk_ok("Session.search_document", "hsu", session, "alpha", 8);
  r = sdk_read(&matches);
  CHECK(sdk_number(&r, 4) == 1);
  sdk_discard(&matches);
  sdk_reply exported = sdk_ok("Session.export_document", "h" QUERY "bbh",
                              session, ANY, 1, 0, UINT64_C(65536));
  r = sdk_read(&exported);
  CHECK(sdk_flag(&r));
  sdk_discard(&exported);
#undef QUERY
#undef ANY
  sdk_run("Session.set_document_capture", "hb", session, 0);
  sdk_run("Session.stop_document", "h", session);
  sdk_reply document = sdk_ok("Session.document_json", "h", session);
  r = sdk_read(&document);
  CHECK(sdk_flag(&r));
  sdk_discard(&document);
  sdk_run("Session.clear_document", "h", session);
  document = sdk_ok("Session.document_json", "h", session);
  r = sdk_read(&document);
  CHECK(!sdk_flag(&r));
  sdk_discard(&document);
}

static void interaction(uint64_t session) {
  uint64_t writer = sdk_object("Session.interactive_controller", "h", session);
  effect(sdk_invoke("InteractiveController.commit_text", "hs", writer, "denied"),
         SDK_InteractionEffect_Ignored);
  sdk_run("InteractiveController.set_input_owned", "hb", writer, 1);
  effect(sdk_invoke("InteractiveController.focus", "hb", writer, 1),
         SDK_InteractionEffect_FocusChanged);
  sdk_run("InteractiveController.preedit", "hs", writer, "draft");
  effect(sdk_invoke("InteractiveController.commit_text", "hs", writer, "epsilon"),
         SDK_InteractionEffect_InputSent);
  sdk_run("InteractiveController.key", "h" SDK_KEY, writer,
          SDK_PRESS(Enter, ""));
  wait_text(session, "end:epsilon");

  /* Each paste token is an owned object nested in the returned record. */
  uint64_t request = effect_object(
      sdk_invoke("InteractiveController.request_paste", "h", writer),
      SDK_InteractionEffect_ReadClipboard);
  uint64_t review = effect_object(
      sdk_invoke("InteractiveController.provide_paste", "hhy", writer, request,
                 "rejected\n", (size_t)9),
      SDK_InteractionEffect_ReviewPaste);
  sdk_release(request);
  sdk_run("InteractiveController.decide_paste", "hhb", writer, review, 0);
  effect(sdk_invoke("InteractiveController.decide_paste", "hhb", writer, review,
                    1),
         SDK_InteractionEffect_Ignored);
  sdk_release(review);

  uint64_t view = sdk_object("Session.observer_view", "h", session);
  uint64_t observer = sdk_object("ObserverView.controller", "h", view);
  sdk_rejects(SDK_BindingError_Engine, "InteractiveController.set_input_owned",
              "hb", observer, 1);
  effect(sdk_invoke("InteractiveController.commit_text", "hs", observer,
                    "denied"),
         SDK_InteractionEffect_Ignored);
  effect(sdk_invoke("InteractiveController.search", "hs", observer, "alpha"),
         SDK_InteractionEffect_SearchChanged);
  sdk_run("InteractiveController.search_next", "hb", observer, 0);
#define POINTER "h uuiiddubb"
#define AT_FIRST_CELL SDK_PointerButton_Left, 0, 0, 0.1, 0.5, 0, 2, 1
  sdk_run("InteractiveController.pointer", POINTER, observer,
          SDK_PointerAction_Press, AT_FIRST_CELL);
  sdk_run("InteractiveController.pointer", POINTER, observer,
          SDK_PointerAction_Release, AT_FIRST_CELL);
#undef POINTER
#undef AT_FIRST_CELL
  sdk_run("InteractiveController.copy", "h", observer);
  sdk_run("InteractiveController.clear_selection", "h", observer);
  sdk_run("InteractiveController.scroll", "h iuuub", observer, -1, 0, 0, 0, 1);
  sdk_run("InteractiveController.scroll_axes", "h dduuub", observer, 0.0, -1.0,
          0, 0, 0, 1);
  sdk_run("InteractiveController.activate_link", "huu", observer, 0, 0);
  sdk_run("InteractiveController.deadline", "h", observer);
  sdk_run("InteractiveController.cancel", "h", observer);
  sdk_run("ObserverView.revision", "h", view);
  free(sdk_text("ObserverView.read", "hss", view, "viewport", "plain"));
  sdk_release(observer);
  sdk_release(view);
  sdk_release(writer);
}

void prove_local(void) {
  char *build = sdk_text("native_build_info", "");
  CHECK(*build);
  free(build);
  configured_session();

  listener events = {.caller = pthread_self()};
  uint64_t session = spawn(
      &events,
      "stty -echo; printf 'ready\\n'; while IFS= read -r line; do "
      "[ \"$line\" = quit ] && exit 7; "
      "printf '\\033]133;C\\007got:%s\\n\\033]133;D;0\\007end:%s\\n' "
      "\"$line\" \"$line\"; done");
  wait_text(session, "ready");
  sdk_run("Session.start_document", "h uhhb", session, 8, UINT64_C(8192),
          UINT64_C(4096), 0);
  input(session);
  inspection(session);
  documents(session);
  interaction(session);

  sdk_run("Session.send", "hyn", session, "quit\r", (size_t)5);
  uint64_t exit_wait = sdk_object("Session.wait_exit", "hu", session, 5000);
  sdk_run("WaitOperation.result", "h", exit_wait);
  sdk_release(exit_wait);
  sdk_run("Session.shutdown", "h", session);
  /* Shutdown joins the owner, which has released the context by now. */
  CHECK(events.released == 1 && events.exit_code == 7);
  CHECK(events.events[SDK_Event_Output] && events.events[SDK_Event_Resize] &&
        events.events[SDK_Event_Exit] == 1 &&
        events.events[SDK_Event_Drained] == 1);
  sdk_rejects(SDK_BindingError_Closed, "Session.revision", "h", session);
  sdk_release(session);
  CHECK(events.released == 1);
  puts("C contract: local PTY, typed errors, nested handles and callback "
       "ownership passed");
}
