import uniffi.terminal_engine_bindings.*

fun main() {
    val session = Session.spawnWithOptions(
        SpawnOptions(
            program = "/bin/sh",
            arguments = listOf("-c", "printf '\\033]0;kotlin-reference\\007\\033]133;A\\007value:%s\\nready\\n' \"\$BINDING_LITERAL\"; read -r line; printf 'received:%s\\n' \"\$line\"; exit 7"),
            columns = 80u, rows = 24u, workingDirectory = "/tmp",
            environment = mapOf("BINDING_LITERAL" to "\$literal value"), inheritEnvironment = false,
        ),
        null,
    )
    try {
        session.waitText("ready", 3000u).use { wait ->
            val ready = wait.result()
            check(ready.text.contains("value:\$literal value"))
            check(ready.alive && ready.columns == 80u && ready.rows == 24u)
            check(ready.intelligence.title?.text == "kotlin-reference")
            check(ready.intelligence.shell?.phase == ShellPhase.PROMPT_START)
        }
        session.interactiveController().use { controller ->
            check(controller.commitText("must-not-arrive").effect is InteractionEffect.Ignored)
            controller.setInputOwned(true)
            controller.focus(true)
            check(controller.key(KeyInput(
                KeyAction.PRESS, PhysicalKey.UNIDENTIFIED, 0u, 0u, null, "typed-", false,
            )).effect is InteractionEffect.InputSent)
        }
        session.observerView().use { observer ->
            observer.controller().use { controller ->
                try {
                    controller.setInputOwned(true)
                    error("observer acquired input")
                } catch (_: BindingException.Engine) {
                    // Observer authority is fixed by the native owner.
                }
            }
            check(observer.read("viewport", "plain").contains("ready"))
        }
        session.resize(101u, 37u)
        session.focus(false)
        session.focus(true)
        session.paste("hello".toByteArray(), null)
        session.key(KeyInput(
            KeyAction.PRESS, PhysicalKey.ENTER, 0u, 0u, 13u, "", false,
        ), null).use { receipt ->
            check(receipt.end() - receipt.start() == 1uL)
        }
        session.waitExit(3000u).use { wait ->
            val final = wait.result()
            check(final.text.contains("received:typed-hello"))
            check(!final.alive && final.outputDrained && final.exitCode == 7)
            check(final.columns == 101u && final.rows == 37u)
        }
        session.shutdown()
        try {
            session.observe()
            error("shut down session accepted observe")
        } catch (_: BindingException.Closed) {
            // The native owner has stopped; the wrapper remains valid until close().
        }
        println("Kotlin packaged local typed input/intelligence/observer/PTY lifecycle: passed")
    } finally {
        try {
            session.shutdown()
        } finally {
            session.close()
        }
    }
}
