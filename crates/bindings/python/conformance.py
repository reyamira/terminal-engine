"""Shared real-PTY vectors for the generated Python API."""
import json
import os
from pathlib import Path

import terminal_engine_bindings as te


def key(physical=te.PhysicalKey.ENTER, text=""):
    return te.KeyInput(
        action=te.KeyAction.PRESS, physical_key=physical, modifiers=0,
        consumed_modifiers=0, unshifted_codepoint=None, text=text, composing=False,
    )


def run():
    path = Path(os.environ.get(
        "TERMINAL_ENGINE_CONFORMANCE_FIXTURE",
        Path(__file__).resolve().parents[1] / "conformance/local-pty.tsv",
    ))
    settings, vectors = {}, []
    for line in path.read_text(encoding="utf-8").splitlines():
        fields = line.split("\t")
        if fields[0] == "vector":
            _, identifier, text, code = fields
            vectors.append((identifier, text, int(code)))
        else:
            name, value = fields
            settings[name] = value
    assert settings["schema"] == "1"
    results = []
    for identifier, text, code in vectors:
        errors = []
        try:
            te.Condition.from_json("{")
        except te.BindingError.InvalidCondition:
            errors.append("invalid_condition")
        else:
            raise AssertionError("invalid condition was accepted")
        session = te.Session.spawn_with_options(te.SpawnOptions(
            program="/bin/sh", arguments=["-c", settings["script"]],
            columns=int(settings["columns"]), rows=int(settings["rows"]),
            working_directory="/tmp", inherit_environment=False,
            environment={"BINDING_TITLE": settings["title"],
                         "BINDING_LITERAL": settings["literal"],
                         "BINDING_EXIT_CODE": str(code)},
        ), None)
        try:
            ready = session.wait_text("ready", 3000).result()
            assert ready.alive and ready.columns == int(settings["columns"])
            assert ready.rows == int(settings["rows"])
            assert "value:" + settings["literal"] in ready.text
            assert ready.intelligence.title.text == settings["title"]
            assert ready.intelligence.shell.phase == te.ShellPhase.PROMPT_START
            try:
                session.send(b"must-not-arrive", te.RevisionGuard(frame=0, output=None, signal=None))
            except te.BindingError.StaleRevision:
                errors.append("stale_revision")
            else:
                raise AssertionError("stale revision admitted input")
            controller = session.interactive_controller()
            assert isinstance(controller.commit_text("must-not-arrive").effect, te.InteractionEffect.IGNORED)
            controller.set_input_owned(True)
            controller.focus(True)
            assert isinstance(controller.key(key(te.PhysicalKey.UNIDENTIFIED, settings["typedPrefix"])).effect,
                              te.InteractionEffect.INPUT_SENT)
            observer = session.observer_view()
            try:
                observer.controller().set_input_owned(True)
            except te.BindingError.Engine:
                pass
            else:
                raise AssertionError("observer acquired input")
            assert "ready" in observer.read("viewport", "plain")
            session.resize(int(settings["resizedColumns"]), int(settings["resizedRows"]))
            session.focus(False)
            session.focus(True)
            session.paste(settings["paste"].encode(), None)
            receipt = session.send(text.encode(), None)
            enter = session.key(key(), None)
            assert receipt.session_id() == ready.session_id == enter.session_id()
            assert receipt.start() == len((settings["typedPrefix"] + settings["paste"]).encode())
            assert receipt.end() - receipt.start() == len(text.encode())
            assert enter.start() == receipt.end() and enter.end() - enter.start() == 1
            final = session.wait_exit(3000).result()
            received = settings["typedPrefix"] + settings["paste"] + text
            assert "received:" + received in final.text
            assert not final.alive and final.output_drained and final.exit_code == code
            assert final.columns == int(settings["resizedColumns"])
            assert final.rows == int(settings["resizedRows"])
            delivery = session.input_delivery(receipt)
            assert delivery.accepted_bytes == delivery.delivered_bytes == len(text.encode())
            assert delivery.state == te.InputDeliveryState.DELIVERED
            # Final terminal output remains readable before explicit shutdown.
            assert session.observe().text == final.text
            session.shutdown()
            try:
                session.observe()
            except te.BindingError.Closed:
                errors.append("closed")
            else:
                raise AssertionError("closed session accepted observe")
            results.append(dict(
                id=identifier, received=received, exitCode=final.exit_code,
                columns=final.columns, rows=final.rows,
                receiptStart=receipt.start(), receiptBytes=receipt.end() - receipt.start(),
                keyBytes=enter.end() - enter.start(), deliveredBytes=delivery.delivered_bytes,
                errors=errors,
            ))
        finally:
            session.shutdown()
    print("CONFORMANCE_JSON=" + json.dumps(results, ensure_ascii=False))
    return results


if __name__ == "__main__":
    run()
