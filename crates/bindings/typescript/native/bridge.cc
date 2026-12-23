#include <node_api.h>
#include <dlfcn.h>
#include <condition_variable>
#include <cstdlib>
#include <cstring>
#include <deque>
#include <map>
#include <memory>
#include <mutex>
#include <stdexcept>
#include <string>
#include <system_error>
#include <thread>
#include <unordered_map>
#include <vector>
#include "terminal-engine-interop.h"

namespace {
// The native owner must not block, so a listener that falls behind loses events.
// One queued gap reports each contiguous loss in stream order.
constexpr size_t kMaxQueuedEvents = 4096;
constexpr size_t kMaxQueuedBytes = 8 * 1024 * 1024;
// Calls use dedicated threads. Reserve eight slots for cancellation and shutdown.
constexpr size_t kMaxCalls = 56;
constexpr size_t kMaxControlCalls = 64;
// Frozen positional tags of the SDK Event type.
constexpr uint32_t kOutput = 0, kExit = 2, kDrained = 3;

struct Call;
struct Listener;
// Owned handles, with the method that stops each one ("" if it needs none).
// IDs increase, so iteration visits a client before the objects made from it.
using Handles = std::map<uint64_t, std::string>;
struct Api {
  decltype(&te_sdk_schema) schema;
  decltype(&te_sdk_call) call;
  decltype(&te_sdk_release) release;
  decltype(&te_interop_buffer_free) free_buffer;
  size_t pending = 0;  // Unsettled promises. JavaScript thread only.
  bool held = false;   // Whether this environment keeps its event loop alive. JavaScript thread only.
  // The mutex guards everything below.
  std::mutex mutex;
  std::condition_variable work_ready;
  bool closing = false;
  napi_threadsafe_function complete = nullptr;
  size_t active = 0;  // Native calls on dedicated threads.
  size_t queued = 0;  // Undelivered events and gaps of all listeners.
  std::deque<std::unique_ptr<Call>> jobs;  // Releases and teardown calls for the worker.
  Handles handles;
  std::unordered_map<Listener*, std::shared_ptr<Listener>> listeners;
};
using ApiOwner = std::shared_ptr<Api>;
struct Event {
  uint64_t sequence = 0;
  std::vector<uint8_t> bytes;
  // A gap has a nonzero count and grows until JavaScript receives it.
  uint64_t last = 0, dropped = 0, output_bytes = 0;
};
// The SDK callback context and the thread-safe function each own a share.
struct Listener {
  ApiOwner api;
  // Guarded by api->mutex, as is all queue accounting.
  napi_threadsafe_function function = nullptr;
  size_t events = 0, bytes = 0, gaps = 0;
  Event* gap = nullptr;  // The queue tail, if it is a gap.
};
struct Call {
  ApiOwner api;
  napi_deferred deferred = nullptr;  // Null for teardown calls.
  std::string method;                // Empty for a release.
  std::vector<uint8_t> bytes;
  std::string layout;
  std::unique_ptr<std::shared_ptr<Listener>> listener;
  uint64_t handle = 0;
  bool threaded = false;
  uint32_t status = 0;
  te_interop_buffer out{};
  Handles handles;
  ~Call() { api->free_buffer(out); }
};

// Finds the handles in an encoded result without JavaScript, which can be gone by then.
// Layout grammar, produced by runtime.ts: h<stop method>; is a handle, 1 2 4 8 are scalars,
// b is a string or byte vector, ?T an option, *T a vector, (T...) a record and <(T...)...> an enum.
class HandleReader {
 public:
  HandleReader(const std::string& layout, const te_interop_buffer& data, Handles& handles)
      : layout_(layout.c_str()), data_(data.data), left_(data.len), handles_(handles) {}
  void read(bool present = true) {
    const char kind = *layout_++;
    switch (kind) {
      case 'h': {
        const char* end = std::strchr(layout_, ';');
        if (!end) throw std::runtime_error("Invalid result layout");
        if (present) handles_.emplace(number<uint64_t>(), std::string(layout_, end));
        layout_ = end + 1;
        break;
      }
      case '1': case '2': case '4': case '8':
        if (present) take(kind - '0');
        break;
      case 'b':
        if (present) take(number<uint32_t>());
        break;
      case '?':
        read(present && number<uint8_t>());
        break;
      case '*': {
        const uint32_t count = present ? number<uint32_t>() : 0;
        const char* item = layout_;
        read(false);
        const char* end = layout_;
        for (uint32_t i = 0; i < count; ++i) { layout_ = item; read(); }
        layout_ = end;
        break;
      }
      case '(':
        while (*layout_ != ')') read(present);
        ++layout_;
        break;
      case '<': {
        const uint32_t tag = present ? number<uint32_t>() : 0;
        for (uint32_t i = 0; *layout_ != '>'; ++i) read(present && i == tag);
        ++layout_;
        break;
      }
      default: throw std::runtime_error("Invalid result layout");
    }
  }

 private:
  const uint8_t* take(size_t size) {
    if (size > left_) throw std::runtime_error("Truncated SDK buffer");
    const auto* result = data_;
    data_ += size;
    left_ -= size;
    return result;
  }
  // The package requires x64, so wire numbers have the host byte order.
  template <typename T> T number() {
    T value;
    std::memcpy(&value, take(sizeof value), sizeof value);
    return value;
  }
  const char* layout_;
  const uint8_t* data_;
  size_t left_;
  Handles& handles_;
};

napi_value fail(napi_env env, const char* message) {
  napi_throw_error(env, nullptr, message);
  return nullptr;
}
bool check(napi_env env, napi_status status) {
  if (status == napi_ok) return true;
  const napi_extended_error_info* info = nullptr;
  napi_get_last_error_info(env, &info);
  napi_throw_error(env, nullptr, info && info->error_message ? info->error_message : "N-API failure");
  return false;
}
// Call on the JavaScript thread with the mutex held. Listeners alone do not keep Node
// alive, but unsettled calls and events already queued do. Exit must not discard them.
void update_hold(napi_env env, Api& api) {
  const bool hold = api.pending || api.queued;
  if (hold == api.held) return;
  api.held = hold;
  if (hold) napi_ref_threadsafe_function(env, api.complete);
  else napi_unref_threadsafe_function(env, api.complete);
}

// The listener functions below require the mutex.
void stop_events(Listener& listener, napi_threadsafe_function_release_mode mode) {
  if (listener.function) napi_release_threadsafe_function(listener.function, mode);
  listener.function = nullptr;
}
bool push_event(Listener& listener, std::unique_ptr<Event> event) {
  if (napi_call_threadsafe_function(listener.function, event.get(), napi_tsfn_nonblocking) != napi_ok) {
    // Only a closing environment refuses. That consumes our reference, so never use it again.
    listener.function = nullptr;
    return false;
  }
  event.release();
  ++listener.api->queued;
  return true;
}
// noexcept: an allocation failure must terminate, not unwind through C or lose events.
void on_event(uint64_t context, uint64_t sequence, const uint8_t* bytes, size_t len) noexcept {
  auto* owner = reinterpret_cast<std::shared_ptr<Listener>*>(static_cast<uintptr_t>(context));
  const auto listener = *owner;
  const auto api = listener->api;
  std::lock_guard<std::mutex> lock(api->mutex);
  if (!bytes) {
    stop_events(*listener, napi_tsfn_release);
    delete owner;
    return;
  }
  if (!listener->function) return;
  uint32_t tag;
  std::memcpy(&tag, bytes, sizeof tag);
  // Exit and Drained occur at most once each. Always keep them so consumers can finish.
  const bool terminal = tag == kExit || tag == kDrained;
  if (!terminal && (listener->gaps || listener->events >= kMaxQueuedEvents || listener->bytes + len > kMaxQueuedBytes)) {
    if (!listener->gap) {
      auto gap = std::make_unique<Event>();
      gap->sequence = sequence;
      auto* tail = gap.get();
      if (!push_event(*listener, std::move(gap))) return;
      listener->gap = tail;
      ++listener->gaps;
    }
    listener->gap->last = sequence;
    ++listener->gap->dropped;
    // An encoded Output has a tag and a length before its bytes.
    if (tag == kOutput) listener->gap->output_bytes += len - 2 * sizeof(uint32_t);
    return;
  }
  auto event = std::make_unique<Event>();
  event->sequence = sequence;
  event->bytes.assign(bytes, bytes + len);
  if (!push_event(*listener, std::move(event))) return;
  listener->gap = nullptr;
  ++listener->events;
  listener->bytes += len;
}
void deliver_event(napi_env env, napi_value callback, void* context, void* payload) {
  std::unique_ptr<Event> event(static_cast<Event*>(payload));
  // Without an environment, Node has already finalized the listener context.
  if (!env) return;
  auto& listener = *static_cast<Listener*>(context);
  {
    std::lock_guard<std::mutex> lock(listener.api->mutex);
    --listener.api->queued;
    if (event->dropped) {
      --listener.gaps;
      if (listener.gap == event.get()) listener.gap = nullptr;
    } else {
      --listener.events;
      listener.bytes -= event->bytes.size();
    }
    update_hold(env, *listener.api);
  }
  napi_value args[5], receiver, result;
  if (!check(env, napi_get_undefined(env, &receiver)) ||
      !check(env, napi_create_bigint_uint64(env, event->sequence, &args[0]))) return;
  size_t count = 2;
  if (event->dropped) {
    count = 5;
    args[1] = receiver;
    if (!check(env, napi_create_bigint_uint64(env, event->last, &args[2])) ||
        !check(env, napi_create_bigint_uint64(env, event->dropped, &args[3])) ||
        !check(env, napi_create_bigint_uint64(env, event->output_bytes, &args[4]))) return;
  } else if (!check(env, napi_create_buffer_copy(env, event->bytes.size(), event->bytes.data(), nullptr, &args[1]))) return;
  napi_call_function(env, receiver, callback, count, args, &result);
}
void finalize_listener(napi_env, void* data, void*) {
  auto* listener = static_cast<Listener*>(data);
  const auto api = listener->api;
  std::shared_ptr<Listener> share;
  std::lock_guard<std::mutex> lock(api->mutex);
  listener->function = nullptr;
  const auto entry = api->listeners.find(listener);
  share = std::move(entry->second);
  api->listeners.erase(entry);
}

// Stop an object whose environment is gone. Its release waits until no call can borrow it.
// Requires the mutex.
void queue_stop(const ApiOwner& api, uint64_t handle, const std::string& method) {
  if (method.empty()) return;
  auto call = std::make_unique<Call>();
  call->api = api;
  call->method = method;
  const auto* bytes = reinterpret_cast<const uint8_t*>(&handle);
  call->bytes.assign(bytes, bytes + sizeof handle);
  api->jobs.push_back(std::move(call));
}
void run(Call& call) {
  if (call.method.empty()) {
    call.status = call.api->release(call.handle);
    return;
  }
  // The SDK owns the listener context from entry, even if the call fails.
  auto* context = call.listener.release();
  call.status = call.api->call(call.method.c_str(), call.bytes.data(), call.bytes.size(),
      static_cast<uint64_t>(reinterpret_cast<uintptr_t>(context)), context ? on_event : nullptr, &call.out);
  if (call.status || call.layout.empty()) return;
  try { HandleReader(call.layout, call.out, call.handles).read(); }
  catch (const std::runtime_error&) {}  // The JavaScript decoder reports malformed results.
}
// Record result handles before JavaScript can see them. The environment then owns them
// whether it receives the result, discards it or has already terminated.
void finish(std::unique_ptr<Call> call) noexcept {
  const auto api = call->api;
  std::lock_guard<std::mutex> lock(api->mutex);
  if (call->threaded) --api->active;
  if (api->closing) {
    for (const auto& [handle, stop] : call->handles) queue_stop(api, handle, stop);
    api->work_ready.notify_one();
  }
  api->handles.merge(call->handles);
  if (call->deferred && api->complete &&
      napi_call_threadsafe_function(api->complete, call.get(), napi_tsfn_nonblocking) == napi_ok) call.release();
}
// One thread per environment runs every release. Release needs no call slot and cannot be refused.
void work(ApiOwner api) {
  std::unique_lock<std::mutex> lock(api->mutex);
  for (;;) {
    api->work_ready.wait(lock, [&] { return !api->jobs.empty() || (api->closing && !api->active); });
    if (api->jobs.empty()) break;
    auto call = std::move(api->jobs.front());
    api->jobs.pop_front();
    lock.unlock();
    run(*call);
    finish(std::move(call));
    lock.lock();
  }
  // The environment is gone and all calls have returned. Nothing else can borrow these handles.
  const auto handles = std::move(api->handles);
  lock.unlock();
  for (const auto& entry : handles) api->release(entry.first);
}
void complete_call(napi_env env, napi_value, void*, void* payload) {
  std::unique_ptr<Call> call(static_cast<Call*>(payload));
  if (!env) return;
  {
    std::lock_guard<std::mutex> lock(call->api->mutex);
    --call->api->pending;
    update_hold(env, *call->api);
  }
  napi_value result, status, data;
  if (!check(env, napi_create_object(env, &result)) ||
      !check(env, napi_create_uint32(env, call->status, &status)) ||
      !check(env, napi_create_buffer_copy(env, call->out.len, call->out.data, nullptr, &data)) ||
      !check(env, napi_set_named_property(env, result, "status", status)) ||
      !check(env, napi_set_named_property(env, result, "data", data))) {
    napi_value error;
    if (napi_get_and_clear_last_exception(env, &error) == napi_ok) napi_reject_deferred(env, call->deferred, error);
    return;
  }
  napi_resolve_deferred(env, call->deferred, result);
}
void cleanup(void* data) {
  const std::unique_ptr<ApiOwner> owner(static_cast<ApiOwner*>(data));
  const auto api = *owner;
  std::lock_guard<std::mutex> lock(api->mutex);
  // Stop every route into this environment before its handles disappear. Active calls own
  // their input and can finish later. The worker releases what the environment owned.
  api->closing = true;
  napi_release_threadsafe_function(api->complete, napi_tsfn_abort);
  api->complete = nullptr;
  for (const auto& entry : api->listeners) stop_events(*entry.first, napi_tsfn_abort);
  for (const auto& [handle, stop] : api->handles) queue_stop(api, handle, stop);
  api->work_ready.notify_one();
}

struct PreparedCall {
  std::unique_ptr<Call> call = std::make_unique<Call>();
  ~PreparedCall() {
    if (!call || !call->listener) return;
    std::lock_guard<std::mutex> lock(call->api->mutex);
    stop_events(**call->listener, napi_tsfn_abort);
  }
};
bool read_string(napi_env env, napi_value value, std::string& out) {
  size_t length;
  if (!check(env, napi_get_value_string_utf8(env, value, nullptr, 0, &length))) return false;
  out.resize(length + 1);
  if (!check(env, napi_get_value_string_utf8(env, value, out.data(), length + 1, &length))) return false;
  out.resize(length);
  if (out.find('\0') == std::string::npos) return true;
  fail(env, "SDK strings cannot contain NUL");
  return false;
}
bool listen(napi_env env, napi_value callback, Call& call) {
  auto listener = std::make_shared<Listener>();
  listener->api = call.api;
  call.listener = std::make_unique<std::shared_ptr<Listener>>(listener);
  napi_value name;
  if (!check(env, napi_create_string_utf8(env, "TerminalEngineEvent", NAPI_AUTO_LENGTH, &name))) return false;
  std::lock_guard<std::mutex> lock(call.api->mutex);
  call.api->listeners.emplace(listener.get(), listener);
  if (!check(env, napi_create_threadsafe_function(env, callback, nullptr, name, 0, 1, listener.get(),
      finalize_listener, listener.get(), deliver_event, &listener->function))) {
    listener->function = nullptr;
    call.api->listeners.erase(listener.get());
    return false;
  }
  napi_unref_threadsafe_function(env, listener->function);
  return true;
}
napi_value sdk_call(napi_env env, napi_callback_info info) {
  size_t count = 4;
  napi_value args[4], promise;
  void* instance = nullptr;
  if (!check(env, napi_get_cb_info(env, info, &count, args, nullptr, &instance))) return nullptr;
  if (count < 2) return fail(env, "call expects a method and encoded Buffer");
  const auto api = *static_cast<ApiOwner*>(instance);
  PreparedCall prepared;
  auto& call = prepared.call;
  call->api = api;
  call->threaded = true;
  if (!read_string(env, args[0], call->method)) return nullptr;
  if (call->method.empty()) return fail(env, "Invalid method name");
  bool buffer = false;
  if (!check(env, napi_is_buffer(env, args[1], &buffer))) return nullptr;
  if (!buffer) return fail(env, "Expected encoded Buffer");
  void* bytes;
  size_t length;
  if (!check(env, napi_get_buffer_info(env, args[1], &bytes, &length))) return nullptr;
  // Copy once: terminating a Node Worker must not invalidate an in-flight native borrow.
  if (length) call->bytes.assign(static_cast<uint8_t*>(bytes), static_cast<uint8_t*>(bytes) + length);
  // Node fills omitted arguments with undefined.
  napi_valuetype layout_type, listener_type;
  if (!check(env, napi_typeof(env, args[2], &layout_type)) || !check(env, napi_typeof(env, args[3], &listener_type))) return nullptr;
  if (layout_type != napi_undefined && !read_string(env, args[2], call->layout)) return nullptr;
  if (listener_type != napi_undefined && listener_type != napi_function) return fail(env, "Expected listener function");
  {
    const bool control = call->method.find(".cancel") != std::string::npos || call->method.find(".shutdown") != std::string::npos;
    std::lock_guard<std::mutex> lock(api->mutex);
    // Only this thread adds active calls, so the slot stays available until use.
    if (api->active >= (control ? kMaxControlCalls : kMaxCalls)) return fail(env, "Native SDK concurrent call limit exceeded");
  }
  if (listener_type == napi_function && !listen(env, args[3], *call)) return nullptr;
  if (!check(env, napi_create_promise(env, &call->deferred, &promise))) return nullptr;
  {
    std::lock_guard<std::mutex> lock(api->mutex);
    ++api->active;
    ++api->pending;
    update_hold(env, *api);
  }
  try {
    // Dedicated threads keep cancellation usable when blocking calls fill the libuv pool.
    std::thread([owned = call.get()] {
      std::unique_ptr<Call> call(owned);
      run(*call);
      finish(std::move(call));
    }).detach();
  } catch (const std::system_error& failure) {
    std::lock_guard<std::mutex> lock(api->mutex);
    --api->active;
    --api->pending;
    update_hold(env, *api);
    napi_value message, error;
    if (check(env, napi_create_string_utf8(env, failure.what(), NAPI_AUTO_LENGTH, &message)) &&
        check(env, napi_create_error(env, nullptr, message, &error))) napi_reject_deferred(env, call->deferred, error);
    return promise;
  }
  call.release();
  return promise;
}
napi_value sdk_release(napi_env env, napi_callback_info info) {
  size_t count = 1;
  napi_value handle, promise;
  void* instance = nullptr;
  bool lossless = false;
  if (!check(env, napi_get_cb_info(env, info, &count, &handle, nullptr, &instance))) return nullptr;
  const auto api = *static_cast<ApiOwner*>(instance);
  auto call = std::make_unique<Call>();
  call->api = api;
  if (!check(env, napi_get_value_bigint_uint64(env, handle, &call->handle, &lossless))) return nullptr;
  if (!lossless || !call->handle) return fail(env, "Invalid SDK handle");
  if (!check(env, napi_create_promise(env, &call->deferred, &promise))) return nullptr;
  std::lock_guard<std::mutex> lock(api->mutex);
  const auto released = call->handle;
  // The queue cannot exceed the number of live handles, because each is released once.
  api->jobs.push_back(std::move(call));
  api->handles.erase(released);
  ++api->pending;
  update_hold(env, *api);
  api->work_ready.notify_one();
  return promise;
}
napi_value sdk_schema(napi_env env, napi_callback_info info) {
  void* instance = nullptr;
  size_t count = 0;
  if (!check(env, napi_get_cb_info(env, info, &count, nullptr, nullptr, &instance))) return nullptr;
  auto api = *static_cast<ApiOwner*>(instance);
  te_interop_buffer out{};
  const auto status = api->schema(&out);
  napi_value result = nullptr;
  if (status) fail(env, "Cannot read native SDK schema");
  else check(env, napi_create_buffer_copy(env, out.len, out.data, nullptr, &result));
  api->free_buffer(out);
  return result;
}
// C++ exceptions, such as allocation failure, must not unwind into Node.
template <napi_value (*function)(napi_env, napi_callback_info)>
napi_value guarded(napi_env env, napi_callback_info info) {
  try { return function(env, info); }
  catch (const std::exception& error) { return fail(env, error.what()); }
}
napi_value init(napi_env env, napi_value exports) {
  const char* file = std::getenv("TERMINAL_ENGINE_LIBRARY");
  std::string path;
  if (file) path = file;
  else {
    const char* prefix = std::getenv("TERMINAL_ENGINE_SDK_PREFIX");
    if (prefix) path = std::string(prefix) + "/lib/libterminal_engine_interop.so.1";
    else {
      Dl_info module{};
      if (!dladdr(reinterpret_cast<void*>(&init), &module) || !module.dli_fname)
        return fail(env, "Cannot locate the bundled Terminal Engine library");
      path = module.dli_fname;
      path.resize(path.find_last_of('/') + 1);
      path += "libterminal_engine_interop.so.1";
    }
  }
  // Never unload: native calls and the release worker can outlast a Node environment.
  void* library = dlopen(path.c_str(), RTLD_NOW | RTLD_LOCAL);
  if (!library) return fail(env, dlerror());
  auto version = reinterpret_cast<decltype(&te_interop_abi_version)>(dlsym(library, "te_interop_abi_version"));
  if (!version || !te_sdk_abi_compatible(version())) return fail(env, "Terminal Engine SDK requires ABI 1.2 or newer in family 1");
  auto api = std::make_shared<Api>();
  api->schema = reinterpret_cast<decltype(api->schema)>(dlsym(library, "te_sdk_schema"));
  api->call = reinterpret_cast<decltype(api->call)>(dlsym(library, "te_sdk_call"));
  api->release = reinterpret_cast<decltype(api->release)>(dlsym(library, "te_sdk_release"));
  api->free_buffer = reinterpret_cast<decltype(api->free_buffer)>(dlsym(library, "te_interop_buffer_free"));
  if (!api->schema || !api->call || !api->release || !api->free_buffer) return fail(env, "Missing shared C SDK symbols");
  auto owner = std::make_unique<ApiOwner>(api);
  const napi_property_descriptor properties[] = {
    {"schema", nullptr, guarded<sdk_schema>, nullptr, nullptr, nullptr, napi_default, owner.get()},
    {"call", nullptr, guarded<sdk_call>, nullptr, nullptr, nullptr, napi_default, owner.get()},
    {"release", nullptr, guarded<sdk_release>, nullptr, nullptr, nullptr, napi_default, owner.get()},
  };
  napi_value name;
  if (!check(env, napi_define_properties(env, exports, 3, properties)) ||
      !check(env, napi_create_string_utf8(env, "TerminalEngineCall", NAPI_AUTO_LENGTH, &name)) ||
      !check(env, napi_create_threadsafe_function(env, nullptr, nullptr, name, 0, 1, nullptr, nullptr, nullptr, complete_call, &api->complete)) ||
      !check(env, napi_unref_threadsafe_function(env, api->complete)) ||
      // Cleanup hooks run in reverse order, so this runs before Node closes the function above.
      !check(env, napi_add_env_cleanup_hook(env, cleanup, owner.get()))) return nullptr;
  owner.release();
  std::thread(work, api).detach();
  return exports;
}
napi_value guarded_init(napi_env env, napi_value exports) {
  try { return init(env, exports); }
  catch (const std::exception& error) { return fail(env, error.what()); }
}
}
NAPI_MODULE(NODE_GYP_MODULE_NAME, guarded_init)
