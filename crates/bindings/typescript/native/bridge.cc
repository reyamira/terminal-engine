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
#include <vector>
#include "terminal-engine-interop.h"

#if !defined(__BYTE_ORDER__) || __BYTE_ORDER__ != __ORDER_LITTLE_ENDIAN__
#error "The SDK wire format requires a little-endian target"
#endif
#if defined(__x86_64__)
#define TE_ARCH "x64"
#elif defined(__aarch64__)
#define TE_ARCH "arm64"
#else
#error "Terminal Engine supports x64 and arm64"
#endif
// The npm target name. musl defines no macro of its own.
#if defined(__APPLE__)
#define TE_TARGET "darwin-" TE_ARCH
#define TE_LIBRARY "libterminal_engine_interop.dylib"
#elif defined(__linux__) && defined(__GLIBC__)
#define TE_TARGET "linux-" TE_ARCH "-gnu"
#define TE_LIBRARY "libterminal_engine_interop.so.1"
#elif defined(__linux__)
#define TE_TARGET "linux-" TE_ARCH "-musl"
#define TE_LIBRARY "libterminal_engine_interop.so.1"
#else
#error "Terminal Engine supports Linux and macOS"
#endif

namespace {
// The native owner must not block, so a listener that falls behind loses events.
// One queued gap reports each contiguous loss in stream order.
constexpr size_t kMaxQueuedEvents = 4096;
constexpr size_t kMaxQueuedBytes = 8 * 1024 * 1024;
// Calls use dedicated threads. Reserve eight slots for cancellation and shutdown, which
// wait for a slot instead of failing.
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
  decltype(&te_sdk_validate) validate;
  decltype(&te_sdk_call) call;
  decltype(&te_sdk_release) release;
  decltype(&te_interop_buffer_free) free_buffer;
  size_t pending = 0;  // Unsettled promises. JavaScript thread only.
  bool held = false;   // Whether this environment keeps its event loop alive. JavaScript thread only.
  // The mutex guards everything below.
  std::mutex mutex;
  std::condition_variable work_ready;
  bool closing = false;
  // One queue carries all events and completions, so JavaScript sees the native order:
  // events emitted before a call returned arrive before its promise settles.
  napi_threadsafe_function deliveries = nullptr;
  size_t active = 0;  // Native calls on dedicated threads.
  size_t queued = 0;  // Undelivered events and gaps of all listeners.
  std::deque<std::unique_ptr<Call>> controls;  // Control calls that wait for a call thread.
  std::deque<std::unique_ptr<Call>> jobs;  // Releases and teardown calls for the worker.
  Handles handles;
};
using ApiOwner = std::shared_ptr<Api>;
struct Delivery {
  virtual ~Delivery() = default;
  virtual void deliver(napi_env env) = 0;
};
struct Event final : Delivery {
  explicit Event(std::shared_ptr<Listener> owner) : listener(std::move(owner)) {}
  void deliver(napi_env env) override;
  std::shared_ptr<Listener> listener;
  bool end = false;  // The SDK released the listener. No event follows.
  uint64_t sequence = 0;
  std::vector<uint8_t> bytes;
  // A gap has a nonzero count and grows until JavaScript receives it.
  uint64_t last = 0, dropped = 0, output_bytes = 0;
};
// The SDK callback context and each queued event own a share.
struct Listener {
  ApiOwner api;
  napi_ref callback = nullptr;  // JavaScript thread only.
  // Guarded by api->mutex, as is all queue accounting.
  size_t events = 0, bytes = 0, gaps = 0;
  Event* gap = nullptr;  // The listener's last queued event, if it is a gap.
};
struct Call final : Delivery {
  ~Call() override { api->free_buffer(out); }
  void deliver(napi_env env) override;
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
  // The supported targets are little-endian, so wire numbers have the host byte order.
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
  if (hold) napi_ref_threadsafe_function(env, api.deliveries);
  else napi_unref_threadsafe_function(env, api.deliveries);
}

// Requires the mutex. Discards the delivery if the environment is gone.
bool post(Api& api, std::unique_ptr<Delivery> delivery) {
  if (!api.deliveries ||
      napi_call_threadsafe_function(api.deliveries, delivery.get(), napi_tsfn_nonblocking) != napi_ok) return false;
  delivery.release();
  return true;
}
void deliver(napi_env env, napi_value, void*, void* payload) {
  const std::unique_ptr<Delivery> delivery(static_cast<Delivery*>(payload));
  if (env) delivery->deliver(env);
}
// noexcept: an allocation failure must terminate, not unwind through C or lose events.
void on_event(uint64_t context, uint64_t sequence, const uint8_t* bytes, size_t len) noexcept {
  auto* owner = reinterpret_cast<std::shared_ptr<Listener>*>(static_cast<uintptr_t>(context));
  const auto listener = *owner;
  const auto api = listener->api;
  std::lock_guard<std::mutex> lock(api->mutex);
  if (!bytes) {
    auto end = std::make_unique<Event>(listener);
    end->end = true;
    post(*api, std::move(end));
    delete owner;
    return;
  }
  // Teardown freed the queued events, including the gap that this listener points to.
  if (!api->deliveries) return;
  uint32_t tag;
  std::memcpy(&tag, bytes, sizeof tag);
  // Exit and Drained occur at most once each. Always keep them so consumers can finish.
  const bool terminal = tag == kExit || tag == kDrained;
  if (!terminal && (listener->gaps || listener->events >= kMaxQueuedEvents || listener->bytes + len > kMaxQueuedBytes)) {
    if (!listener->gap) {
      auto gap = std::make_unique<Event>(listener);
      gap->sequence = sequence;
      auto* tail = gap.get();
      if (!post(*api, std::move(gap))) return;
      ++api->queued;
      listener->gap = tail;
      ++listener->gaps;
    }
    listener->gap->last = sequence;
    ++listener->gap->dropped;
    // An encoded Output has a tag and a length before its bytes.
    if (tag == kOutput) listener->gap->output_bytes += len - 2 * sizeof(uint32_t);
    return;
  }
  auto event = std::make_unique<Event>(listener);
  event->sequence = sequence;
  event->bytes.assign(bytes, bytes + len);
  if (!post(*api, std::move(event))) return;
  ++api->queued;
  listener->gap = nullptr;
  ++listener->events;
  listener->bytes += len;
}
void Event::deliver(napi_env env) {
  if (end) {
    napi_delete_reference(env, listener->callback);
    return;
  }
  {
    std::lock_guard<std::mutex> lock(listener->api->mutex);
    --listener->api->queued;
    if (dropped) {
      --listener->gaps;
      if (listener->gap == this) listener->gap = nullptr;
    } else {
      --listener->events;
      listener->bytes -= bytes.size();
    }
    update_hold(env, *listener->api);
  }
  napi_value args[5], receiver, callback, result;
  if (!check(env, napi_get_undefined(env, &receiver)) ||
      !check(env, napi_get_reference_value(env, listener->callback, &callback)) ||
      !check(env, napi_create_bigint_uint64(env, sequence, &args[0]))) return;
  size_t count = 2;
  if (dropped) {
    count = 5;
    args[1] = receiver;
    if (!check(env, napi_create_bigint_uint64(env, last, &args[2])) ||
        !check(env, napi_create_bigint_uint64(env, dropped, &args[3])) ||
        !check(env, napi_create_bigint_uint64(env, output_bytes, &args[4]))) return;
  } else if (!check(env, napi_create_buffer_copy(env, bytes.size(), bytes.data(), nullptr, &args[1]))) return;
  napi_call_function(env, receiver, callback, count, args, &result);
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
// Returns the next control call for this thread, which then keeps its slot.
std::unique_ptr<Call> finish(std::unique_ptr<Call> call) noexcept {
  const auto api = call->api;
  std::unique_ptr<Call> next;
  std::lock_guard<std::mutex> lock(api->mutex);
  if (call->threaded) {
    if (api->controls.empty()) --api->active;
    else {
      next = std::move(api->controls.front());
      api->controls.pop_front();
    }
  }
  if (api->closing) {
    for (const auto& [handle, stop] : call->handles) queue_stop(api, handle, stop);
    api->work_ready.notify_one();
  }
  api->handles.merge(call->handles);
  if (call->deferred) post(*api, std::move(call));
  return next;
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
bool make_result(napi_env env, uint32_t code, const te_interop_buffer& bytes, napi_value* result) {
  napi_value status, data;
  return check(env, napi_create_object(env, result)) &&
      check(env, napi_create_uint32(env, code, &status)) &&
      check(env, napi_create_buffer_copy(env, bytes.len, bytes.data, nullptr, &data)) &&
      check(env, napi_set_named_property(env, *result, "status", status)) &&
      check(env, napi_set_named_property(env, *result, "data", data));
}
void Call::deliver(napi_env env) {
  {
    std::lock_guard<std::mutex> lock(api->mutex);
    --api->pending;
    update_hold(env, *api);
  }
  napi_value result, error;
  if (make_result(env, status, out, &result)) napi_resolve_deferred(env, deferred, result);
  else if (napi_get_and_clear_last_exception(env, &error) == napi_ok) napi_reject_deferred(env, deferred, error);
}
void cleanup(void* data) {
  const std::unique_ptr<ApiOwner> owner(static_cast<ApiOwner*>(data));
  const auto api = *owner;
  std::lock_guard<std::mutex> lock(api->mutex);
  // Stop every route into this environment before its handles disappear. Active calls own
  // their input and can finish later. The worker releases what the environment owned.
  api->closing = true;
  napi_release_threadsafe_function(api->deliveries, napi_tsfn_abort);
  api->deliveries = nullptr;
  api->controls.clear();  // The worker stops every object of this environment instead.
  for (const auto& [handle, stop] : api->handles) queue_stop(api, handle, stop);
  api->work_ready.notify_one();
}

struct PreparedCall {
  napi_env env;
  std::unique_ptr<Call> call = std::make_unique<Call>();
  // The SDK never received this listener, so it cannot report its end.
  ~PreparedCall() {
    if (call && call->listener) napi_delete_reference(env, (*call->listener)->callback);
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
  auto context = std::make_unique<std::shared_ptr<Listener>>(listener);
  if (!check(env, napi_create_reference(env, callback, 1, &listener->callback))) return false;
  call.listener = std::move(context);
  return true;
}
napi_value sdk_call(napi_env env, napi_callback_info info) {
  size_t count = 4;
  napi_value args[4], promise;
  void* instance = nullptr;
  if (!check(env, napi_get_cb_info(env, info, &count, args, nullptr, &instance))) return nullptr;
  if (count < 2) return fail(env, "call expects a method and encoded Buffer");
  const auto api = *static_cast<ApiOwner*>(instance);
  PreparedCall prepared{env};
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
  const bool control = call->method.find(".cancel") != std::string::npos || call->method.find(".shutdown") != std::string::npos;
  if (!control) {
    std::lock_guard<std::mutex> lock(api->mutex);
    // Only this thread starts call threads, so the slot stays available until use.
    if (api->active >= kMaxCalls) return fail(env, "Native SDK concurrent call limit exceeded");
  }
  if (listener_type == napi_function && !listen(env, args[3], *call)) return nullptr;
  if (!check(env, napi_create_promise(env, &call->deferred, &promise))) return nullptr;
  {
    std::lock_guard<std::mutex> lock(api->mutex);
    ++api->pending;
    update_hold(env, *api);
    if (api->active >= kMaxControlCalls) {
      api->controls.push_back(std::move(call));
      return promise;
    }
    ++api->active;
  }
  try {
    // Dedicated threads keep cancellation usable when blocking calls fill the libuv pool.
    std::thread([owned = call.get()] {
      std::unique_ptr<Call> call(owned);
      while (call) {
        run(*call);
        call = finish(std::move(call));
      }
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
// Resolves after JavaScript has received every event that was already queued.
napi_value sdk_flush(napi_env env, napi_callback_info info) {
  void* instance = nullptr;
  size_t count = 0;
  napi_value promise;
  if (!check(env, napi_get_cb_info(env, info, &count, nullptr, nullptr, &instance))) return nullptr;
  const auto api = *static_cast<ApiOwner*>(instance);
  auto call = std::make_unique<Call>();
  call->api = api;
  if (!check(env, napi_create_promise(env, &call->deferred, &promise))) return nullptr;
  std::lock_guard<std::mutex> lock(api->mutex);
  if (!post(*api, std::move(call))) return fail(env, "The Node environment is closing");
  ++api->pending;
  update_hold(env, *api);
  return promise;
}
napi_value sdk_validate(napi_env env, napi_callback_info info) {
  void* instance = nullptr;
  size_t count = 1;
  napi_value schema;
  if (!check(env, napi_get_cb_info(env, info, &count, &schema, nullptr, &instance))) return nullptr;
  void* bytes;
  size_t length;
  if (!check(env, napi_get_buffer_info(env, schema, &bytes, &length))) return nullptr;
  const auto& api = **static_cast<ApiOwner*>(instance);
  te_interop_buffer error{};
  const auto status = api.validate(static_cast<const uint8_t*>(bytes), length, &error);
  napi_value result;
  const bool made = make_result(env, status, error, &result);
  api.free_buffer(error);
  return made ? result : nullptr;
}
napi_value sdk_build_info(napi_env env, napi_callback_info info) {
  void* instance = nullptr;
  size_t count = 0;
  if (!check(env, napi_get_cb_info(env, info, &count, nullptr, nullptr, &instance))) return nullptr;
  const auto& api = **static_cast<ApiOwner*>(instance);
  te_interop_buffer out{};
  // This method reads constants, so it can run on the JavaScript thread.
  const auto status = api.call("native_build_info", nullptr, 0, 0, nullptr, &out);
  napi_value result;
  const bool made = make_result(env, status, out, &result);
  api.free_buffer(out);
  return made ? result : nullptr;
}
// C++ exceptions, such as allocation failure, must not unwind into Node.
template <napi_value (*function)(napi_env, napi_callback_info)>
napi_value guarded(napi_env env, napi_callback_info info) {
  try { return function(env, info); }
  catch (const std::exception& error) { return fail(env, error.what()); }
}
napi_value init(napi_env env, napi_value exports) {
  Dl_info module{};
  if (!dladdr(reinterpret_cast<void*>(&init), &module) || !module.dli_fname)
    return fail(env, "Cannot locate the Terminal Engine bridge");
  // Never unload this addon or the library: native calls and the release worker can outlast
  // the Node environment, and Node closes the addons of a terminated Worker.
  if (!dlopen(module.dli_fname, RTLD_NOW | RTLD_NOLOAD | RTLD_NODELETE)) return fail(env, "Cannot keep the Terminal Engine bridge loaded");
  const char* file = std::getenv("TERMINAL_ENGINE_LIBRARY");
  const char* prefix = std::getenv("TERMINAL_ENGINE_SDK_PREFIX");
  std::string path;
  if (file) path = file;
  else if (prefix) path = std::string(prefix) + "/lib/" TE_LIBRARY;
  else {
    path = module.dli_fname;
    path.resize(path.find_last_of('/') + 1);
    path += TE_LIBRARY;
  }
  void* library = dlopen(path.c_str(), RTLD_NOW | RTLD_LOCAL);
  if (!library) return fail(env, dlerror());
  auto version = reinterpret_cast<decltype(&te_interop_abi_version)>(dlsym(library, "te_interop_abi_version"));
  if (!version || !te_sdk_abi_compatible(version()))
    return fail(env, (path + " does not provide the required Terminal Engine SDK ABI: family 1, revision 1.2 or newer").c_str());
  auto api = std::make_shared<Api>();
  api->validate = reinterpret_cast<decltype(api->validate)>(dlsym(library, "te_sdk_validate"));
  api->call = reinterpret_cast<decltype(api->call)>(dlsym(library, "te_sdk_call"));
  api->release = reinterpret_cast<decltype(api->release)>(dlsym(library, "te_sdk_release"));
  api->free_buffer = reinterpret_cast<decltype(api->free_buffer)>(dlsym(library, "te_interop_buffer_free"));
  if (!api->validate || !api->call || !api->release || !api->free_buffer)
    return fail(env, (path + " lacks required Terminal Engine SDK symbols").c_str());
  auto owner = std::make_unique<ApiOwner>(api);
  napi_value name, target, bundled;
  if (!check(env, napi_create_string_utf8(env, TE_TARGET, NAPI_AUTO_LENGTH, &target)) ||
      !check(env, napi_get_boolean(env, !file && !prefix, &bundled))) return nullptr;
  const napi_property_descriptor properties[] = {
    {"target", nullptr, nullptr, nullptr, nullptr, target, napi_enumerable, nullptr},
    {"bundled", nullptr, nullptr, nullptr, nullptr, bundled, napi_enumerable, nullptr},
    {"validate", nullptr, guarded<sdk_validate>, nullptr, nullptr, nullptr, napi_default, owner.get()},
    {"buildInfo", nullptr, guarded<sdk_build_info>, nullptr, nullptr, nullptr, napi_default, owner.get()},
    {"call", nullptr, guarded<sdk_call>, nullptr, nullptr, nullptr, napi_default, owner.get()},
    {"release", nullptr, guarded<sdk_release>, nullptr, nullptr, nullptr, napi_default, owner.get()},
    {"flush", nullptr, guarded<sdk_flush>, nullptr, nullptr, nullptr, napi_default, owner.get()},
  };
  if (!check(env, napi_define_properties(env, exports, sizeof properties / sizeof *properties, properties)) ||
      !check(env, napi_create_string_utf8(env, "TerminalEngineDelivery", NAPI_AUTO_LENGTH, &name)) ||
      !check(env, napi_create_threadsafe_function(env, nullptr, nullptr, name, 0, 1, nullptr, nullptr, nullptr, deliver, &api->deliveries)) ||
      !check(env, napi_unref_threadsafe_function(env, api->deliveries)) ||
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
