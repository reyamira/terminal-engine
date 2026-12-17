"""Real generated Python remote contracts, driven by the remote_python example."""
import json
import os
import threading
import time

import terminal_engine_bindings as te


def connect(options):
    options["secret_key"] = bytes(options["secret_key"])
    return te.RemoteClient.connect(te.RemoteOptions(**options))


def main():
    options = json.loads(os.environ.pop("TERMINAL_ENGINE_REMOTE_PROOF_OPTIONS"))
    client = connect(options["writer"])
    observer = connect(options["observer"])
    try:
        session = client.list_sessions()[0]
        client.attach(session)
        observer.attach(session)
        try:
            observer.semantic_snapshot()
        except te.RemoteError:
            pass
        else:
            raise AssertionError("semantic snapshot bypassed history permission")
        snapshot = client.semantic_snapshot()
        assert snapshot.cursor.session_id == session
        assert snapshot.timeline.enabled
        assert snapshot.snapshot is not None
        assert snapshot.snapshot.intelligence.replay is False
        subscription = client.subscribe_semantic(None)
        initial = subscription.next(3000)
        assert initial.snapshot is not None
        cursor = subscription.cursor()
        try:
            subscription.next(20)
        except te.RemoteError.TimedOut:
            pass
        else:
            raise AssertionError("idle semantic watch did not time out")
        assert subscription.cursor() == cursor
        client.claim()
        client.send(te.remote_input_id(), b"generated-semantic\n")
        update = subscription.next(3000)
        assert update.cursor.revision > initial.cursor.revision
        assert not update.timeline.gap
        assert update.timeline.entries
        assert all(entry.revision > initial.cursor.revision for entry in update.timeline.entries)
        # Drain retained events until the native shell completion is observed.
        while not any(command.completion_observed for command in client.semantic_snapshot().snapshot.commands):
            update = subscription.next(3000)
        # Eviction is explicit through the generated gap and snapshot records.
        client.send(te.remote_input_id(), b"burst-1\nburst-2\nburst-3\nburst-4\nburst-5\nburst-6\nburst-7\nburst-8\n")
        observed = client.observe()
        deadline = time.monotonic() + 3
        while "reply:burst-8" not in observed.observation.text:
            remaining = deadline - time.monotonic()
            assert remaining > 0, "missing burst output"
            observed = client.watch(max(1, int(remaining * 1000)))
        gap = subscription.next(3000)
        assert gap.timeline.gap and gap.snapshot is not None
        assert gap.cursor.revision > cursor.revision
        resumed = client.subscribe_semantic(subscription.cursor())
        assert resumed.cursor() == subscription.cursor()
        resumed.cancel()
        try:
            resumed.next(3000)
        except te.RemoteError.Closed:
            pass
        else:
            raise AssertionError("closed subscription remained readable")
        parked = client.subscribe_semantic(client.semantic_snapshot().cursor)
        result = []
        entered = threading.Event()
        def read():
            entered.set()
            try:
                parked.next(10000)
            except te.RemoteError.Closed:
                result.append("closed")
        thread = threading.Thread(target=read)
        thread.start()
        assert entered.wait(2)
        parked.cancel()
        thread.join(2)
        assert not thread.is_alive() and result == ["closed"]
        assert client.semantic_snapshot().snapshot is not None
        subscription.cancel()
        print("generated Python remote semantic contracts passed")
    finally:
        observer.shutdown()
        client.shutdown()


if __name__ == "__main__":
    main()
