"""Exercise an installed SDK with a real full-screen application, when Vim exists."""

import shutil

import terminal_engine_bindings as te


def main():
    vim = shutil.which("vim")
    if vim is None:
        print("Vim application check skipped: vim is not installed")
        return
    session = te.Session.spawn(
        vim, ["-Nu", "NONE", "-n", "-i", "NONE", "-c", "echo 'vim-sdk-ready'"],
        80, 24, None,
    )
    try:
        ready = session.wait_text("vim-sdk-ready", 3000).result()
        assert ready.alive
        session.resize(100, 30)
        session.send(b":q!\r", None)
        final = session.wait_exit(3000).result()
        assert final.exit_code == 0 and final.output_drained and not final.alive
    finally:
        session.shutdown()
    print("Installed Python Vim application passed")


if __name__ == "__main__":
    main()
