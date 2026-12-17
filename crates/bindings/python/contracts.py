"""Real PTY contracts for generated Python bindings; no mocks or timed polling.

Run: PYTHONPATH=target/bindings/python python3 crates/bindings/python/contracts.py
"""
import json
import unittest

import terminal_engine_bindings as te


def key(physical=te.PhysicalKey.ENTER, text=""):
    return te.KeyInput(
        action=te.KeyAction.PRESS, physical_key=physical, modifiers=0,
        consumed_modifiers=0, unshifted_codepoint=None, text=text, composing=False,
    )


class LocalContracts(unittest.TestCase):
    def spawn(self, script):
        session = te.Session.spawn("/bin/sh", ["-c", script], 80, 24, None)
        self.addCleanup(session.shutdown)
        return session

    def test_keyboard_receipts_private_diagnostics_and_opt_in_timeline(self):
        session = self.spawn(
            "stty -echo; printf '\\033]2;before-private-title\\007ready\\n'; "
            "read -r phase; "
            "printf '\\033]133;C\\007private-output\\n\\033]133;D;7\\007"
            "\\033]133;A\\007after\\n'; read -r quit"
        )
        session.wait_text("ready", 3000).result()
        disabled = json.loads(session.semantic_timeline_json(0))
        self.assertFalse(disabled["enabled"])
        self.assertEqual(disabled["entries"], [])
        self.assertEqual(session.set_semantic_timeline_capacity(2), 2)
        before = json.loads(session.diagnostics_json())["session"]["pty"]["accepted_input_bytes"]
        with self.assertRaises(te.BindingError.StaleRevision):
            session.key(key(te.PhysicalKey.UNIDENTIFIED, "must-not-arrive"),
                        te.RevisionGuard(frame=0, output=None, signal=None))
        self.assertEqual(
            json.loads(session.diagnostics_json())["session"]["pty"]["accepted_input_bytes"],
            before,
        )
        receipt = session.key(key(te.PhysicalKey.UNIDENTIFIED, "go"), None)
        self.assertEqual(receipt.end() - receipt.start(), 2)
        session.key(key(), None)
        session.wait_text("after", 3000).result()
        delivery = session.input_delivery(receipt)
        self.assertEqual(delivery.accepted_bytes, 2)
        self.assertEqual(delivery.delivered_bytes, 2)
        self.assertIn("private-output", session.read("viewport", "plain"))
        timeline = json.loads(session.semantic_timeline_json(0))
        self.assertTrue(timeline["enabled"])
        self.assertTrue(timeline["gap"])
        self.assertLessEqual(len(timeline["entries"]), 2)
        self.assertTrue(any(
            entry["command"] and entry["command"]["completion_observed"]
            and entry["command"]["exit_code"] == 7
            for entry in timeline["entries"]
        ))
        self.assertEqual(
            json.loads(session.semantic_timeline_json(timeline["next_revision"]))["entries"], [],
        )
        snapshot_text = session.diagnostics_json()
        snapshot = json.loads(snapshot_text)
        self.assertEqual(snapshot["session"]["protocols"]["osc133"], "observed")
        for secret in ("private-output", "before-private-title", receipt.session_id()):
            self.assertNotIn(secret, snapshot_text)
        session.set_semantic_timeline_capacity(0)
        cleared = json.loads(session.semantic_timeline_json(0))
        self.assertFalse(cleared["enabled"])
        self.assertEqual(cleared["entries"], [])

    def test_document_privacy_references_and_utf8_ranges(self):
        session = self.spawn(
            "printf 'ready\\n'; read -r first; "
            "printf '\\033]133;C\\007public-é\\n\\033]133;D;0\\007stage-two\\n'; "
            "read -r second; "
            "printf '\\033]133;C\\007private-secret\\n\\033]133;D;1\\007done\\n'; "
            "read -r quit"
        )
        session.wait_text("ready", 3000).result()
        self.assertIsNone(session.document_json())
        self.assertEqual(session.search_document("ready", 5), [])
        session.start_document(te.DocumentOptions(
            max_commands=8, max_bytes=8192, max_output_bytes=4096,
            capture_screens=False,
        ))
        session.send(b"first\r", None)
        session.wait_text("stage-two", 3000).result()
        hits = session.search_document("é", 8)
        self.assertEqual(len(hits), 1)
        output = session.resolve_document(hits[0].reference)
        self.assertEqual(output.encode()[hits[0].start:hits[0].end], "é".encode())
        query = te.DocumentQuery(
            literal=None, exit=te.DocumentExitFilter.ANY(), boundary=None,
            availability=te.DocumentAvailability.ANY, after=None, before=None,
            order=te.DocumentOrder.OLDEST_FIRST,
        )
        page = session.document_page(query, None, 1)
        self.assertEqual(page.commands[0].reference.sequence, hits[0].reference.sequence)
        self.assertIsInstance(page.commands[0].output, te.DocumentOutput.AVAILABLE)
        self.assertIn("public-é", page.commands[0].output.text)
        safe_export = json.loads(session.export_document(query, False, False, 8192))
        self.assertEqual(safe_export["commands"][0]["output"]["value"], "privacy")
        self.assertNotIn("public-é", json.dumps(safe_export, ensure_ascii=False))
        disclosed = json.loads(session.export_document(query, True, False, 8192))
        self.assertIn("public-é", disclosed["commands"][0]["output"]["value"])
        with self.assertRaises(te.BindingError):
            session.export_document(query, True, False, 1)
        session.set_document_capture(False)
        session.send(b"second\r", None)
        session.wait_text("done", 3000).result()
        document = json.loads(session.document_json())
        self.assertNotIn("private-secret", json.dumps(document))
        self.assertEqual(session.search_document("private-secret", 8), [])
        self.assertTrue(any(command.failed for command in session.command_history()))
        session.stop_document()
        self.assertEqual(session.resolve_document(hits[0].reference), output)
        self.assertEqual(session.document_page(query, None, 1).commands[0].output.text, output)
        session.clear_document()
        self.assertIsNone(session.document_json())
        self.assertIsNone(session.resolve_document(hits[0].reference))
        self.assertIsNone(session.document_page(query, None, 1))

    def test_controller_ownership_ime_and_paste_review(self):
        session = self.spawn(
            "printf 'ready\\n'; read -r first; printf 'first:%s\\n' \"$first\"; "
            "read -r second; printf 'second:%s\\n' \"$second\"; read -r quit"
        )
        session.wait_text("ready", 3000).result()
        controller = session.interactive_controller()
        ignored = controller.commit_text("must-not-arrive").effect
        self.assertIsInstance(ignored, te.InteractionEffect.IGNORED)
        self.assertEqual(ignored.reason, te.IgnoreReason.READ_ONLY)
        controller.set_input_owned(True)
        self.assertEqual(controller.commit_text("unfocused").effect.reason, te.IgnoreReason.UNFOCUSED)
        controller.focus(True)
        controller.preedit("preedit-secret")
        controller.commit_text("é")
        controller.key(key())
        observation = session.wait_text("first:é", 3000).result()
        self.assertNotIn("preedit-secret", observation.text)
        token = controller.request_paste().effect.token
        invalid = key(te.PhysicalKey.UNIDENTIFIED, "must-not-arrive")
        invalid.unshifted_codepoint = 0xD800
        with self.assertRaises(te.BindingError.Engine):
            controller.key(invalid)
        review = controller.provide_paste(token, b"rejected\n").effect
        self.assertIsInstance(review, te.InteractionEffect.REVIEW_PASTE)
        self.assertTrue(review.contains_line_breaks)
        controller.decide_paste(review.token, False)
        self.assertEqual(controller.decide_paste(review.token, True).effect.reason, te.IgnoreReason.STALE_PASTE)
        token = controller.request_paste().effect.token
        review = controller.provide_paste(token, b"approved\n").effect
        controller.decide_paste(review.token, True)
        observation = session.wait_text("second:approved", 3000).result()
        self.assertNotIn("second:rejected", observation.text)
        pending = controller.request_paste().effect.token
        controller.set_input_owned(False)
        self.assertEqual(controller.provide_paste(pending, b"revoked\n").effect.reason, te.IgnoreReason.READ_ONLY)

    def test_scoped_semantics_and_fresh_agent_status(self):
        session = self.spawn(
            "stty -echo; "
            "printf '\\033]3008;start=outer;type=shell\\007\\033]133;C\\007"
            "\\033]26;CodeAgent=parent;Status=awaiting-input\\007"
            "\\033]9;4;1;25\\007\\033[?2004h\\033[?1004houter-ready\\n'; "
            "read -r child; "
            "printf '\\033]3008;start=inner;type=shell\\007\\033]133;C\\007"
            "\\033]26;CodeAgent=child;Status=running\\007\\033]9;4;1;75\\007"
            "\\033[?1049h\\033[?1000hchild-ready\\n'; "
            "read -r close; "
            "printf '\\033]3008;end=inner\\007\\033[?1049l\\033[?1000lparent-ready\\n'; "
            "read -r fresh; "
            "printf '\\033]26;Status=awaiting-input\\007fresh-report\\n'; "
            "read -r quit"
        )
        initial = session.wait_text("outer-ready", 3000).result()
        parent = next(command for command in session.command_history() if command.active)
        self.assertIsNone(parent.parent_id)
        self.assertEqual(initial.intelligence.progress.context_id, "outer")
        self.assertEqual(initial.intelligence.progress.progress, 25)
        self.assertTrue(initial.intelligence.application.bracketed_paste)
        self.assertTrue(initial.intelligence.application.focus_events)
        status_revision = initial.intelligence.agent.status_revision
        self.assertGreater(status_revision, 0)

        session.send(b"child\r", None)
        child = session.wait_text("child-ready", 3000).result()
        self.assertEqual(child.intelligence.agent.code_agent, "child")
        self.assertEqual(child.intelligence.progress.context_id, "inner")
        self.assertEqual(child.intelligence.progress.progress, 75)
        self.assertTrue(child.intelligence.application.alternate_screen)
        self.assertTrue(child.intelligence.application.mouse_tracking)
        condition = te.Condition.from_json(json.dumps({
            "signal_state": {"agent_status": {
                "code_agent": "parent", "status": "awaiting-input",
            }},
        }))
        operation = session.interact(b"close\r", condition, 30, None)
        with self.assertRaises(te.BindingError.TimedOut):
            operation.result()
        self.assertEqual(
            sum(receipt.end() - receipt.start() for receipt in operation.input_receipts()), 6,
        )
        restored = session.wait_text("parent-ready", 3000).result()
        self.assertEqual(restored.intelligence.agent.code_agent, "parent")
        self.assertEqual(restored.intelligence.agent.status_revision, status_revision)
        self.assertEqual(restored.intelligence.progress.context_id, "outer")
        self.assertEqual(restored.intelligence.progress.progress, 25)
        self.assertFalse(restored.intelligence.application.alternate_screen)
        self.assertFalse(restored.intelligence.application.mouse_tracking)
        history = session.command_history()
        unfinished = next(command for command in history if command.parent_id == parent.id)
        self.assertEqual(unfinished.boundary, te.CommandEnd.CONTEXT_EXIT)
        self.assertIsNone(unfinished.exit_code)
        self.assertFalse(unfinished.active or unfinished.failed)
        self.assertTrue(next(command for command in history if command.id == parent.id).active)
        fresh = session.interact(b"fresh\r", condition, 3000, None).result()
        self.assertGreater(fresh.intelligence.agent.status_revision, status_revision)

    def test_observer_selection_and_input_isolation(self):
        session = self.spawn("printf 'alpha beta\\nready\\n'; read -r quit")
        session.wait_text("ready", 3000).result()
        observer = session.observer_view()
        controller = observer.controller()
        with self.assertRaises(te.BindingError.Engine):
            controller.set_input_owned(True)
        self.assertEqual(controller.key(key()).effect.reason, te.IgnoreReason.READ_ONLY)
        result = json.loads(controller.search("beta").effect.json)
        self.assertEqual(result["total_matches"], 1)
        # Search is view-local. It must not change or hide source output.
        self.assertIn("alpha beta", session.observe().text)
        controller.pointer(te.PointerInput(
            action=te.PointerAction.PRESS, button=te.PointerButton.LEFT,
            column=0, row=0, column_fraction=0.1, row_fraction=0.5,
            modifiers=0, click_count=2, force_selection=True,
        ))
        controller.pointer(te.PointerInput(
            action=te.PointerAction.RELEASE, button=te.PointerButton.LEFT,
            column=0, row=0, column_fraction=0.1, row_fraction=0.5,
            modifiers=0, click_count=2, force_selection=True,
        ))
        self.assertEqual(controller.copy().effect.text, "alpha")
        controller.clear_selection()
        self.assertEqual(controller.copy().effect.reason, te.IgnoreReason.NO_SELECTION)
        session.shutdown()
        with self.assertRaises(te.BindingError.Closed):
            observer.read("viewport", "plain")


if __name__ == "__main__":
    unittest.main()
