"""Run with generated bindings and their shared library on PYTHONPATH.

This is an opt-in real PTY proof, not a mock or a default test suite.
Raw output callbacks can expose child-echoed secrets. Never block in callbacks.
"""
import json
import os
import statistics
import threading
import time
import tempfile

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
        "printf '\\033]0;binding-title\\007\\033]133;A\\007'; "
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
        assert isinstance(initial.intelligence, te.TerminalIntelligence)
        assert initial.intelligence.revision == initial.signal_revision
        assert initial.intelligence.title.text == "binding-title"
        assert initial.intelligence.shell.phase == te.ShellPhase.PROMPT_START
        condition = te.Condition.from_json('{"visible_text":"received:hello"}')
        assert json.loads(condition.to_json()) == {"visible_text": "received:hello"}
        operation = session.interact(b"hello\r", condition, 3000, None)
        received = operation.result()
        receipts = operation.input_receipts()
        assert sum(receipt.end() - receipt.start() for receipt in receipts) == 6
        assert all(receipt.session_id() == initial.session_id for receipt in receipts)
        assert all(
            session.input_delivery(receipt).state == te.InputDeliveryState.DELIVERED
            for receipt in receipts
        )
        assert "received:hello" in received.text

        stale = te.RevisionGuard(
            frame=None, output=None, signal=received.signal_revision ^ (1 << 63)
        )
        try:
            session.send(b"must-not-arrive\r", stale)
        except te.BindingError.StaleRevision as error:
            assert error.expected.signal == stale.signal
            assert error.actual.signal != stale.signal
        else:
            raise AssertionError("stale send admitted input")

        rejected = session.interact(b"must-not-arrive\r", condition, 3000, stale)
        try:
            rejected.result()
        except te.BindingError.StaleRevision:
            assert not rejected.input_receipts()
        else:
            raise AssertionError("stale interact admitted input")
        session.resize(101, 37)
        size_receipt = session.send(b"size\r", None)
        assert size_receipt.end() - size_receipt.start() == 5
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

        session.send(b"quit\r", None)
        final = session.wait_exit(3000).result()
        assert not final.alive and final.output_drained and final.exit_code == 7
        assert "received:hello" in session.observe().text
        session.shutdown()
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
            raise AssertionError("shut down session accepted observe")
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
        session.shutdown()


def admitted_timeout():
    session = te.Session.spawn(
        "/bin/sh",
        ["-c", "printf 'ready\\n'; read -r line; printf 'accepted:%s\\n' \"$line\"; read -r quit"],
        80, 24, None,
    )
    try:
        session.wait_text("ready", 3000).result()
        operation = session.interact(
            b"once\r", te.Condition.from_json('{"visible_text":"never-emitted-marker"}'),
            30, None,
        )
        try:
            operation.result()
        except te.BindingError.TimedOut:
            receipts = operation.input_receipts()
            assert sum(receipt.end() - receipt.start() for receipt in receipts) == 5
            assert all(
                session.input_delivery(receipt).state == te.InputDeliveryState.DELIVERED
                for receipt in receipts
            )
        else:
            raise AssertionError("interaction did not time out")
        assert "accepted:once" in session.wait_text("accepted:once", 3000).result().text
        return "passed"
    finally:
        session.shutdown()


def active_cleanup():
    session = te.Session.spawn("/bin/sh", ["-c", "printf 'pid:%s\\n' \"$$\"; read -r line"], 80, 24, None)
    try:
        observed = session.wait_text("pid:", 3000).result()
        pid = int(observed.text.split("pid:", 1)[1].split()[0])
        operation = session.wait_text("never-emitted-marker", 3000)
        session.shutdown()
        assert not pid_exists(pid)
        try:
            operation.result()
        except te.BindingError.Closed:
            pass
        else:
            raise AssertionError("shutdown did not finish the pending wait")
        return "passed"
    finally:
        session.shutdown()


def configured_launch_and_paste():
    # Disable echo and canonical input so native paste wrappers remain observable.
    program = (
        "import os, sys, tty; tty.setraw(0); "
        "print(os.getcwd(), os.environ['BINDING_LITERAL'], "
        "'inherited=' + str('BINDING_PARENT_ONLY' in os.environ), flush=True); "
        "sys.stdout.write('\\x1b[?2004h\\x1b[?1004hready'); sys.stdout.flush(); "
        "data = b''; "
        "exec(\"while not data.endswith(b'\\\\x1b[201~'):\\n data += os.read(0, 1)\"); "
        "print('\\r\\ninput:' + data.hex(), flush=True)"
    )
    previous = os.environ.get("BINDING_PARENT_ONLY")
    os.environ["BINDING_PARENT_ONLY"] = "must-not-leak"
    try:
        with tempfile.TemporaryDirectory() as directory:
            session = te.Session.spawn_with_options(
                te.SpawnOptions(
                    program=os.path.realpath(os.sys.executable),
                    arguments=["-c", program],
                    columns=120, rows=24,
                    working_directory=directory,
                    environment={"BINDING_LITERAL": "$literal value"},
                    inherit_environment=False,
                    terminal=te.TerminalSettings(
                        semantic_capture=te.SemanticCapture.METADATA,
                        reply_policy=te.ReplyPolicy.NATIVE,
                        title_report_enabled=False, clipboard_write_max_bytes=17,
                        image_storage_limit=1024,
                    ),
                    retention=te.RetentionSettings(command_capacity=64, timeline_capacity=5000),
                    owner=te.OwnerSettings(mailbox_capacity=32, requests_per_turn=8),
                    pending_operation_limit=2,
                ),
                None,
            )
            try:
                ready = session.wait_text("ready", 3000).result()
                assert directory in ready.text
                assert "$literal value" in ready.text and "inherited=False" in ready.text
                effective = session.effective_configuration()
                assert not effective.terminal.title_report_enabled
                assert not effective.terminal.clipboard_write
                assert effective.terminal.clipboard_write_max_bytes == 17
                assert effective.terminal.image_storage_limit == 1024
                assert not effective.terminal.image_file_access
                assert not effective.terminal.image_temp_file_access
                assert not effective.terminal.image_shared_memory_access
                assert effective.retention.command_capacity == 64
                assert effective.retention.timeline_capacity == 5000
                assert effective.owner.mailbox_capacity == 32
                assert effective.owner.requests_per_turn == 8
                assert effective.pending_operation_limit == 2
                pending = session.wait_text("never-emitted-marker", 3000)
                second = session.wait_text("another-missing-marker", 3000)
                try:
                    session.interact(
                        b"must-not-arrive", te.Condition.from_json('{"visible_text":"input:"}'),
                        3000, None,
                    )
                except te.BindingError.Busy:
                    pass
                else:
                    raise AssertionError("operation limit admitted extra input")
                second.cancel()
                cancelled(second)
                pending.cancel()
                cancelled(pending)
                stale = te.RevisionGuard(frame=None, output=None, signal=ready.signal_revision ^ (1 << 63))
                try:
                    session.paste(b"must-not-arrive", stale)
                except te.BindingError.StaleRevision:
                    pass
                else:
                    raise AssertionError("stale paste admitted input")
                session.focus(False)
                session.focus(True)
                session.paste(b"literal $text", None)
                final = session.wait_exit(3000).result()
                expected = b"\x1b[O\x1b[I\x1b[200~literal $text\x1b[201~"
                assert "input:" + expected.hex() in final.text
                assert final.exit_code == 0
            finally:
                session.shutdown()
    finally:
        if previous is None:
            os.environ.pop("BINDING_PARENT_ONLY", None)
        else:
            os.environ["BINDING_PARENT_ONLY"] = previous
    return "passed"


if __name__ == "__main__":
    if os.name != "posix":
        raise SystemExit("This focused proof requires POSIX PTYs and /bin/sh.")
    result = proof()
    result["active_child_and_pending_wait_cleanup"] = active_cleanup()
    result["admission_receipts_survive_timeout"] = admitted_timeout()
    result["configured_launch_guarded_paste_and_focus"] = configured_launch_and_paste()
    from conformance import run as run_conformance
    result["shared_behavioral_vectors"] = len(run_conformance())
    print(json.dumps(result, indent=2))
