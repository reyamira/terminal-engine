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
        session.set_document_capture(False)
        session.send(b"second\r", None)
        session.wait_text("done", 3000).result()
        document = json.loads(session.document_json())
        self.assertNotIn("private-secret", json.dumps(document))
        self.assertEqual(session.search_document("private-secret", 8), [])
        self.assertTrue(any(command.failed for command in session.command_history()))
        session.stop_document()
        self.assertEqual(session.resolve_document(hits[0].reference), output)
        session.clear_document()
        self.assertIsNone(session.document_json())
        self.assertIsNone(session.resolve_document(hits[0].reference))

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
