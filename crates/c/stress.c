#define _POSIX_C_SOURCE 200809L
#include <terminal-engine-interop.h>
#include <dirent.h>
#include <errno.h>
#include <inttypes.h>
#include <pthread.h>
#include <semaphore.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

/* Every sample follows owner shutdown, handle release and buffer release.
 * Worker threads persist so thread allocator caches have a stable baseline. */
static const char ready[] = "stress-ready";
static const char script[] = "printf 'stress-ready\\n'; exec /bin/cat";
static size_t cycle;

static void require_at(bool condition, int line, const char *detail) {
  if (!condition) {
    fprintf(stderr, "C stress cycle %zu, line %d: %s\n", cycle, line, detail);
    exit(EXIT_FAILURE);
  }
}
#define REQUIRE(condition) require_at((condition), __LINE__, #condition)

static void status_at(uint32_t actual, uint32_t expected,
                      te_interop_buffer error, int line) {
  if (actual != expected || (actual == TE_INTEROP_OK && error.len)) {
    fprintf(stderr, "C stress cycle %zu, line %d: status %" PRIu32
                    ", expected %" PRIu32 "\n", cycle, line, actual, expected);
    if (error.len)
      fwrite(error.data, 1, error.len, stderr);
    fputc('\n', stderr);
    exit(EXIT_FAILURE);
  }
  te_interop_buffer_free(error);
}
#define EXPECT(expected, call)                                                  \
  do {                                                                         \
    uint32_t status_ = (call);                                                   \
    status_at(status_, (expected), error, __LINE__);                              \
  } while (0)
#define OK(call) EXPECT(TE_INTEROP_OK, call)

static void barrier(pthread_barrier_t *value) {
  int rc = pthread_barrier_wait(value);
  REQUIRE(rc == 0 || rc == PTHREAD_BARRIER_SERIAL_THREAD);
}

static void acquire(sem_t *value) {
  int rc;
  do {
    rc = sem_wait(value);
  } while (rc == -1 && errno == EINTR);
  REQUIRE(rc == 0);
}

static bool contains(te_interop_buffer text, const char *expected) {
  size_t len = strlen(expected);
  for (size_t i = 0; len <= text.len && i <= text.len - len; ++i)
    if (!memcmp(text.data + i, expected, len))
      return true;
  return false;
}

typedef struct {
  pthread_barrier_t start, mutate, finish;
  sem_t collected;
  te_interop_session *session;
  const te_interop_wait *wait;
  uint32_t results[2];
  bool stop;
} race_state;

typedef struct {
  race_state *state;
  unsigned role;
} worker;

static void *race_worker(void *argument) {
  worker *self = argument;
  race_state *state = self->state;
  for (;;) {
    barrier(&state->start);
    if (state->stop)
      return NULL;
    te_interop_buffer error = {0};
    if (self->role < 2) {
      te_interop_observation observation;
      uint32_t status = te_interop_wait_result(state->wait, &observation, &error);
      state->results[self->role] = status;
      if (status == TE_INTEROP_OK)
        te_interop_buffer_free(observation.text);
      te_interop_buffer_free(error);
      REQUIRE(sem_post(&state->collected) == 0);
    } else {
      barrier(&state->mutate);
      if (self->role == 2)
        OK(te_interop_wait_cancel(state->wait, &error));
      else
        OK(te_interop_shutdown(state->session, &error));
    }
    barrier(&state->finish);
  }
}

/* The rejected collector proves that the other collector has claimed result()
 * before cancellation and shutdown race. Free never races with a borrowed call. */
static void race(race_state *state, te_interop_session *session,
                 const te_interop_wait *wait) {
  state->session = session;
  state->wait = wait;
  barrier(&state->start);
  acquire(&state->collected);
  barrier(&state->mutate);
  barrier(&state->finish);
  acquire(&state->collected);
  uint32_t a = state->results[0], b = state->results[1];
  REQUIRE((a == TE_INTEROP_ALREADY_COMPLETED &&
           (b == TE_INTEROP_CANCELLED || b == TE_INTEROP_CLOSED)) ||
          (b == TE_INTEROP_ALREADY_COMPLETED &&
           (a == TE_INTEROP_CANCELLED || a == TE_INTEROP_CLOSED)));
}

static void direct_cycle(race_state *state, bool concurrent, bool abandon) {
  te_interop_session *session = NULL;
  te_interop_buffer error = {0};
  const char *arguments[] = {"-c", script};
  OK(te_interop_spawn("/bin/sh", arguments, 2, 80, 24, &session, &error));
  te_interop_observation saved;
  OK(te_interop_wait_text(session, ready, 5000, &saved, &error));
  REQUIRE(contains(saved.text, ready));
  const te_interop_wait *wait = NULL;
  OK(te_interop_wait_text_start(session, "stress-never-sent", 30000, &wait,
                                &error));
  if (concurrent) {
    race(state, session, wait);
    OK(te_interop_shutdown(session, &error));
  } else if (abandon) {
    OK(te_interop_wait_free(wait, &error));
  }
  OK(te_interop_session_free(session, &error));
  /* Saved text and any still-owned wait outlive session destruction. */
  REQUIRE(contains(saved.text, ready));
  te_interop_buffer_free(saved.text);
  if (!abandon) {
    te_interop_observation unused;
    if (!concurrent)
      EXPECT(TE_INTEROP_CLOSED,
             te_interop_wait_result(wait, &unused, &error));
    EXPECT(TE_INTEROP_ALREADY_COMPLETED,
           te_interop_wait_result(wait, &unused, &error));
    OK(te_interop_wait_cancel(wait, &error));
    OK(te_interop_wait_cancel(wait, &error));
    OK(te_interop_wait_free(wait, &error));
  }
}

/* This small encoder uses only the stable Session.spawn/wait_text wire fields.
 * All storage stays live through the call; no returned object is borrowed. */
typedef struct {
  uint8_t bytes[256];
  size_t len;
} arguments;

static void number(arguments *out, uint64_t value, size_t width) {
  REQUIRE(width <= sizeof(value) && width <= sizeof(out->bytes) - out->len);
  for (size_t i = 0; i < width; ++i)
    out->bytes[out->len++] = (uint8_t)(value >> (8 * i));
}

static void string(arguments *out, const char *text) {
  size_t len = strlen(text);
  REQUIRE(len <= UINT32_MAX);
  number(out, len, 4);
  REQUIRE(len <= sizeof(out->bytes) - out->len);
  memcpy(out->bytes + out->len, text, len);
  out->len += len;
}

static uint64_t object(te_interop_buffer out) {
  REQUIRE(out.len == 8);
  uint64_t handle = 0;
  for (size_t i = 0; i < 8; ++i)
    handle |= (uint64_t)out.data[i] << (8 * i);
  REQUIRE(handle != 0);
  te_interop_buffer_free(out);
  return handle;
}

static te_interop_buffer sdk_call(const char *method, const arguments *args) {
  te_interop_buffer out = {0};
  uint32_t status = te_sdk_call(method, args->bytes, args->len, 0, NULL, &out);
  if (status != TE_INTEROP_OK)
    status_at(status, TE_INTEROP_OK, out, __LINE__);
  return out;
}

static void sdk_unit(const char *method, uint64_t handle) {
  arguments args = {0};
  number(&args, handle, 8);
  te_interop_buffer out = sdk_call(method, &args);
  REQUIRE(out.len == 0);
  te_interop_buffer_free(out);
}

typedef struct {
  pthread_t caller;
  atomic_uint released, events;
  uint64_t sequence;
  bool started;
} callback_state;

static void on_event(uint64_t context, uint64_t sequence, const uint8_t *event,
                     size_t len) {
  callback_state *state = (callback_state *)(uintptr_t)context;
  REQUIRE(atomic_load(&state->released) == 0);
  if (!event) {
    REQUIRE(len == 0);
    atomic_fetch_add(&state->released, 1);
    return;
  }
  REQUIRE(len >= 4);
  REQUIRE(!pthread_equal(pthread_self(), state->caller));
  REQUIRE(!state->started || sequence > state->sequence);
  state->started = true;
  state->sequence = sequence;
  atomic_fetch_add(&state->events, 1);
}

static void callback_cycle(bool shutdown_first) {
  callback_state events = {.caller = pthread_self()};
  atomic_init(&events.released, 0);
  atomic_init(&events.events, 0);
  arguments args = {0};
  string(&args, "/bin/sh");
  number(&args, 2, 4);
  string(&args, "-c");
  string(&args, script);
  number(&args, 80, 4);
  number(&args, 24, 4);
  te_interop_buffer out = {0};
  uint32_t status = te_sdk_call("Session.spawn", args.bytes, args.len,
                                (uint64_t)(uintptr_t)&events, on_event, &out);
  if (status != TE_INTEROP_OK)
    status_at(status, TE_INTEROP_OK, out, __LINE__);
  uint64_t session = object(out);
  args.len = 0;
  number(&args, session, 8);
  string(&args, ready);
  number(&args, 5000, 4);
  uint64_t wait = object(sdk_call("Session.wait_text", &args));
  args.len = 0;
  number(&args, wait, 8);
  out = sdk_call("WaitOperation.result", &args);
  te_interop_buffer_free(out);
  REQUIRE(te_sdk_release(wait) == TE_INTEROP_OK);
  if (shutdown_first) {
    sdk_unit("Session.shutdown", session);
    REQUIRE(atomic_load(&events.released) == 1);
    sdk_unit("Session.shutdown", session);
    REQUIRE(atomic_load(&events.released) == 1);
  }
  REQUIRE(te_sdk_release(session) == TE_INTEROP_OK);
  REQUIRE(atomic_load(&events.released) == 1);
  REQUIRE(atomic_load(&events.events) != 0);

  /* A valid but unsuccessful spawn also transfers and releases the context. */
  callback_state rejected = {.caller = pthread_self()};
  atomic_init(&rejected.released, 0);
  atomic_init(&rejected.events, 0);
  args.len = 0;
  string(&args, "/dev/null/terminal-engine-stress-missing");
  number(&args, 0, 4);
  number(&args, 80, 4);
  number(&args, 24, 4);
  status = te_sdk_call("Session.spawn", args.bytes, args.len,
                        (uint64_t)(uintptr_t)&rejected, on_event, &out);
  status_at(status, TE_INTEROP_ENGINE_ERROR, out, __LINE__);
  REQUIRE(atomic_load(&rejected.released) == 1);
}

typedef struct {
  size_t descriptors;
  uint64_t rss_kib;
} resources;

static resources sample(void) {
  resources result = {0};
  DIR *directory = opendir("/proc/self/fd");
  REQUIRE(directory != NULL);
  struct dirent *entry;
  errno = 0;
  while ((entry = readdir(directory)))
    if (strcmp(entry->d_name, ".") && strcmp(entry->d_name, ".."))
      ++result.descriptors;
  REQUIRE(errno == 0);
  REQUIRE(closedir(directory) == 0);
  FILE *file = fopen("/proc/self/statm", "r");
  REQUIRE(file != NULL);
  uint64_t pages, resident;
  REQUIRE(fscanf(file, "%" SCNu64 " %" SCNu64, &pages, &resident) == 2);
  REQUIRE(fclose(file) == 0);
  long page_size = sysconf(_SC_PAGESIZE);
  REQUIRE(page_size > 0);
  result.rss_kib = resident * (uint64_t)page_size / 1024;
  return result;
}

static uint64_t positive(const char *text) {
  REQUIRE(text && *text);
  for (const char *p = text; *p; ++p)
    REQUIRE(*p >= '0' && *p <= '9');
  errno = 0;
  char *end;
  unsigned long long value = strtoull(text, &end, 10);
  REQUIRE(errno == 0 && !*end && value > 0 && value < SIZE_MAX);
  return (uint64_t)value;
}

static void lifecycle(race_state *state, size_t index) {
  switch (index % 4) {
  case 0: direct_cycle(state, true, false); break;
  case 1: direct_cycle(state, false, (index & 4) != 0); break;
  case 2: callback_cycle(true); break;
  case 3: callback_cycle(false); break;
  }
}

int main(int argc, char **argv) {
  REQUIRE(argc == 2);
  size_t cycles = (size_t)positive(argv[1]);
  const char *limit = getenv("TE_STRESS_RSS_LIMIT_KIB");
  uint64_t rss_limit = limit ? positive(limit) : UINT64_C(16384);
  uint32_t abi = te_interop_abi_version();
  REQUIRE(te_interop_abi_compatible(abi));
  REQUIRE(te_sdk_abi_compatible(abi));
  REQUIRE(setvbuf(stdout, NULL, _IOLBF, 0) == 0);

  race_state state = {0};
  REQUIRE(pthread_barrier_init(&state.start, NULL, 5) == 0);
  REQUIRE(pthread_barrier_init(&state.mutate, NULL, 3) == 0);
  REQUIRE(pthread_barrier_init(&state.finish, NULL, 5) == 0);
  REQUIRE(sem_init(&state.collected, 0, 0) == 0);
  pthread_t threads[4];
  worker workers[4];
  for (unsigned i = 0; i < 4; ++i) {
    workers[i] = (worker){&state, i};
    REQUIRE(pthread_create(&threads[i], NULL, race_worker, &workers[i]) == 0);
  }
  for (size_t i = 0; i < 8; ++i)
    lifecycle(&state, i);
  resources baseline = sample(), last = baseline;
  uint64_t peak_rss = baseline.rss_kib;
  printf("C stress: %zu lifecycles; baseline %zu descriptors, %" PRIu64
         " KiB RSS; growth limit %" PRIu64 " KiB\n",
         cycles, baseline.descriptors, baseline.rss_kib, rss_limit);
  for (cycle = 1; cycle <= cycles; ++cycle) {
    lifecycle(&state, cycle - 1);
    if (cycle % 64 == 0 || cycle == cycles) {
      last = sample();
      if (last.rss_kib > peak_rss)
        peak_rss = last.rss_kib;
      if (last.descriptors != baseline.descriptors ||
          (last.rss_kib > baseline.rss_kib &&
           last.rss_kib - baseline.rss_kib > rss_limit)) {
        fprintf(stderr, "C stress cycle %zu: released-owner resources changed: "
                        "descriptors %zu -> %zu; RSS %" PRIu64 " -> %" PRIu64
                        " KiB (limit +%" PRIu64 ")\n",
                cycle, baseline.descriptors, last.descriptors,
                baseline.rss_kib, last.rss_kib, rss_limit);
        return EXIT_FAILURE;
      }
    }
  }
  state.stop = true;
  barrier(&state.start);
  for (unsigned i = 0; i < 4; ++i)
    REQUIRE(pthread_join(threads[i], NULL) == 0);
  REQUIRE(sem_destroy(&state.collected) == 0);
  REQUIRE(pthread_barrier_destroy(&state.start) == 0);
  REQUIRE(pthread_barrier_destroy(&state.mutate) == 0);
  REQUIRE(pthread_barrier_destroy(&state.finish) == 0);
  printf("C stress passed: %zu lifecycles; cancellation/shutdown races, "
         "wait/buffer ownership, callback release; descriptors %zu; "
         "RSS final %" PRIu64 ", peak %" PRIu64 " KiB\n",
         cycles, last.descriptors, last.rss_kib, peak_rss);
  return EXIT_SUCCESS;
}
