// Reference Node-API 6 consumer. No V8, Node C++ or private UniFFI APIs.
// The narrow run(program, input) method executes scenario.c on a worker.
#include "scenario.h"
#include <algorithm>
#include <memory>
#include <node_api.h>
#include <stdexcept>
#include <string>
#include <vector>

static void checked(napi_status status) {
  if (status != napi_ok)
    throw std::runtime_error("Node-API operation failed");
}

struct Job {
  napi_async_work work = nullptr;
  napi_deferred deferred = nullptr;
  std::string program;
  std::vector<uint8_t> input;
  te_interop_observation report = {};
  te_interop_buffer error = {};
  uint64_t start = 0, end = 0;
  uint32_t status = TE_INTEROP_OK;

  ~Job() {
    te_interop_buffer_free(error);
    te_interop_buffer_free(report.text);
  }
};

static void execute(napi_env, void *data) {
  auto &job = *static_cast<Job *>(data);
  // This thread never touches JS values. Rust retains its own session owner.
  job.status =
      interop_scenario(job.program.c_str(), job.input.data(), job.input.size(),
                       &job.report, &job.start, &job.end, &job.error);
  // Failure may have freed an observation while preserving its first error.
  if (job.status != TE_INTEROP_OK)
    job.report.text = {};
}

static napi_value string(napi_env env, const uint8_t *data, size_t len) {
  napi_value value;
  checked(napi_create_string_utf8(
      env, len ? reinterpret_cast<const char *>(data) : "", len, &value));
  return value;
}

static void bigint(napi_env env, napi_value object, const char *name,
                   uint64_t number) {
  napi_value value;
  checked(napi_create_bigint_uint64(env, number, &value));
  checked(napi_set_named_property(env, object, name, value));
}

static void number(napi_env env, napi_value object, const char *name,
                   int32_t number) {
  napi_value value;
  checked(napi_create_int32(env, number, &value));
  checked(napi_set_named_property(env, object, name, value));
}

static void boolean(napi_env env, napi_value object, const char *name,
                    bool state) {
  napi_value value;
  checked(napi_get_boolean(env, state, &value));
  checked(napi_set_named_property(env, object, name, value));
}

static void complete(napi_env env, napi_status status, void *data) {
  std::unique_ptr<Job> job(static_cast<Job *>(data));
  try {
    napi_value result;
    if (status != napi_ok || job->status != TE_INTEROP_OK) {
      napi_value message = status == napi_ok
                               ? string(env, job->error.data, job->error.len)
                               : string(env,
                                        reinterpret_cast<const uint8_t *>(
                                            "Native work cancelled"),
                                        21);
      checked(napi_create_error(env, nullptr, message, &result));
      number(env, result, "status", static_cast<int32_t>(job->status));
      checked(napi_reject_deferred(env, job->deferred, result));
    } else {
      checked(napi_create_object(env, &result));
      checked(napi_set_named_property(
          env, result, "text",
          string(env, job->report.text.data, job->report.text.len)));
      bigint(env, result, "revision", job->report.revision);
      bigint(env, result, "inputStart", job->start);
      bigint(env, result, "inputEnd", job->end);
      number(env, result, "columns", static_cast<int32_t>(job->report.columns));
      number(env, result, "rows", static_cast<int32_t>(job->report.rows));
      number(env, result, "exitCode", job->report.exit_code);
      boolean(env, result, "alive", job->report.alive != 0);
      boolean(env, result, "outputDrained", job->report.output_drained != 0);
      checked(napi_resolve_deferred(env, job->deferred, result));
    }
  } catch (const std::exception &error) {
    // Do not let C++ exceptions cross Node's C callback boundary.
    napi_value message, failure;
    if (napi_create_string_utf8(env, error.what(), NAPI_AUTO_LENGTH,
                                &message) == napi_ok &&
        napi_create_error(env, nullptr, message, &failure) == napi_ok)
      napi_reject_deferred(env, job->deferred, failure);
  }
  napi_delete_async_work(env, job->work);
}

static napi_value run(napi_env env, napi_callback_info info) {
  std::unique_ptr<Job> job;
  try {
    size_t count = 2;
    napi_value arguments[2];
    checked(napi_get_cb_info(env, info, &count, arguments, nullptr, nullptr));
    if (count != 2)
      throw std::runtime_error(
          "Expected run(program, Buffer containing a newline)");
    job = std::make_unique<Job>();
    size_t len;
    checked(napi_get_value_string_utf8(env, arguments[0], nullptr, 0, &len));
    job->program.resize(len + 1);
    checked(napi_get_value_string_utf8(env, arguments[0], job->program.data(),
                                       len + 1, &len));
    job->program.resize(len);
    if (job->program.find('\0') != std::string::npos)
      throw std::runtime_error("program must not contain NUL");
    bool is_buffer;
    checked(napi_is_buffer(env, arguments[1], &is_buffer));
    if (!is_buffer)
      throw std::runtime_error("input must be a Buffer");
    void *bytes;
    checked(napi_get_buffer_info(env, arguments[1], &bytes, &len));
    // Copy before returning to JS: the caller can mutate or release its Buffer.
    if (len)
      job->input.assign(static_cast<uint8_t *>(bytes),
                        static_cast<uint8_t *>(bytes) + len);
    if (std::find(job->input.begin(), job->input.end(), '\n') ==
        job->input.end())
      throw std::runtime_error("scenario input must contain a newline");
    napi_value promise, name;
    checked(napi_create_promise(env, &job->deferred, &promise));
    checked(napi_create_string_utf8(env, "terminal-engine-interop",
                                    NAPI_AUTO_LENGTH, &name));
    checked(napi_create_async_work(env, nullptr, name, execute, complete,
                                   job.get(), &job->work));
    checked(napi_queue_async_work(env, job->work));
    job.release(); // complete() owns the job after successful admission.
    return promise;
  } catch (const std::exception &error) {
    if (job && job->work)
      napi_delete_async_work(env, job->work);
    bool pending = false;
    napi_is_exception_pending(env, &pending);
    if (!pending)
      napi_throw_error(env, nullptr, error.what());
    return nullptr;
  }
}

NAPI_MODULE_INIT() {
  napi_value function;
  if (napi_create_function(env, "run", NAPI_AUTO_LENGTH, run, nullptr,
                           &function) != napi_ok ||
      napi_set_named_property(env, exports, "run", function) != napi_ok)
    return nullptr;
  return exports;
}
