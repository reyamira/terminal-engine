"""Run with generated bindings and their shared library on PYTHONPATH.

This is an opt-in real PTY proof, not a mock or a default test suite.
Raw output callbacks can expose child-echoed secrets. Never block in callbacks.
"""
import json
import os
import statistics
import threading
import time

import terminal_engine_bindings as te


def pid_exists(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


class Listener(te.EventListener):
    def __init__(self):
        self.events = []
        self.threads = set()
        self.session = None
        self.reentry_rejected = threading.Event()

    def on_event(self, sequence, event):
        self.events.append((sequence, event))
        self.threads.add(threading.get_ident())
        # Re-entry must fail, not deadlock the owner or expose its engine state.
        if self.session is not None and not self.reentry_rejected.is_set():
            try:
                self.session.observe()
            except te.BindingError.ReentrantCall:
                self.reentry_rejected.set()


def cancelled(operation):
    try:
        operation.result()
    except te.BindingError.Cancelled:
        return
    raise AssertionError("wait did not report cancellation")


def proof():
    listener = Listener()
    program = (
        "printf 'pid:%s\\nready\\n' \"$$\"; "
        "read -r first; printf 'received:%s\\n' \"$first\"; "
        "read -r second; printf 'size:'; stty size; "
        "read -r quit; exit 7"
    )
    session = te.Session.spawn("/bin/sh", ["-c", program], 80, 24, listener)
    listener.session = session
    try:
        initial = session.wait_text("ready", 3000).result()
        assert initial.alive and initial.columns == 80 and initial.rows == 24
        child_pid = int(initial.text.split("pid:", 1)[1].split()[0])
        session.send(b"hello\r")
        received = session.wait_text("received:hello", 3000).result()
        assert "received:hello" in received.text

        session.resize(101, 37)
        session.send(b"size\r")
        resized = session.wait_text("size:37 101", 3000).result()
        assert (resized.columns, resized.rows) == (101, 37)
        assert listener.reentry_rejected.is_set()

        operation = session.wait_text("never-emitted-marker", 3000)
        errors = []
        entered = threading.Event()

        def await_cancel():
            entered.set()
            try:
                cancelled(operation)
            except BaseException as error:
                errors.append(repr(error))

        waiter = threading.Thread(target=await_cancel)
        waiter.start()
        assert entered.wait(1)
        started = time.perf_counter_ns()
        operation.cancel()
        waiter.join(1)
        cancel_ns = time.perf_counter_ns() - started
        assert not waiter.is_alive() and not errors, errors

        # A timeout must not close the real session or poison later requests.
        try:
            session.wait_text("never-emitted-marker", 10).result()
        except te.BindingError.TimedOut:
            pass
        else:
            raise AssertionError("wait did not report timeout")

        # Compare identical owner RPCs, rather than calling a fake FFI echo.
        # The delta includes Python, marshalling, and normal scheduling noise.
        session.benchmark_revision(20)
        iterations = 500
        native_samples, python_samples = [], []
        for _ in range(3):
            native = session.benchmark_revision(iterations)
            native_samples.append(native.elapsed_ns / iterations)
            started = time.perf_counter_ns()
            for _ in range(iterations):
                revision = session.revision()
            python_samples.append((time.perf_counter_ns() - started) / iterations)
            assert revision == native.revision

        session.send(b"quit\r")
        final = session.wait_exit(3000).result()
        assert not final.alive and final.output_drained and final.exit_code == 7
        assert "received:hello" in session.observe().text
        session.close()
        assert not pid_exists(child_pid)
        assert len(listener.threads) == 1
        assert threading.get_ident() not in listener.threads
        sequences = [sequence for sequence, _ in listener.events]
        assert sequences == sorted(set(sequences))
        events = [event for _, event in listener.events]
        assert any(isinstance(event, te.Event.OUTPUT) for event in events)
        assert any(isinstance(event, te.Event.RESIZE) for event in events)
        assert any(isinstance(event, te.Event.EXIT) for event in events)
        assert any(isinstance(event, te.Event.DRAINED) for event in events)
        try:
            session.observe()
        except te.BindingError.Closed:
            pass
        else:
            raise AssertionError("closed session accepted observe")
        native_ns = statistics.median(native_samples)
        python_ns = statistics.median(python_samples)
        return {
            "spawn_send_observe_resize_callbacks_cancel_timeout_exit": "passed",
            "owner_callback_threads": len(listener.threads),
            "events": len(events),
            "cancel_ns": cancel_ns,
            "revision_rust_rpc_ns": round(native_ns),
            "revision_python_rpc_ns": round(python_ns),
            "python_and_ffi_increment_ns": round(python_ns - native_ns),
            "revision_rust_rpc_samples_ns": [round(value) for value in native_samples],
            "revision_python_rpc_samples_ns": [round(value) for value in python_samples],
            "iterations_per_sample": iterations,
            "samples": len(native_samples),
        }
    finally:
        listener.session = None
        session.close()


def active_cleanup():
    session = te.Session.spawn("/bin/sh", ["-c", "printf 'pid:%s\\n' \"$$\"; read -r line"], 80, 24, None)
    try:
        observed = session.wait_text("pid:", 3000).result()
        pid = int(observed.text.split("pid:", 1)[1].split()[0])
        operation = session.wait_text("never-emitted-marker", 3000)
        session.close()
        assert not pid_exists(pid)
        try:
            operation.result()
        except te.BindingError.Closed:
            pass
        else:
            raise AssertionError("close did not finish the pending wait")
        return "passed"
    finally:
        session.close()


if __name__ == "__main__":
    if os.name != "posix":
        raise SystemExit("This focused proof requires POSIX PTYs and /bin/sh.")
    result = proof()
    result["active_child_and_pending_wait_cleanup"] = active_cleanup()
    print(json.dumps(result, indent=2))
