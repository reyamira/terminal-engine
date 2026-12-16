import uniffi.terminal_engine_bindings.BindingException
import uniffi.terminal_engine_bindings.Session
import uniffi.terminal_engine_bindings.SpawnOptions

fun main() {
    val session = Session.spawnWithOptions(
        SpawnOptions(
            program = "/bin/sh",
            arguments = listOf("-c", "printf 'value:%s\\nready\\n' \"\$BINDING_LITERAL\"; read -r line; printf 'received:%s\\n' \"\$line\"; exit 7"),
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
        }
        session.resize(101u, 37u)
        session.focus(false)
        session.focus(true)
        session.paste("hello".toByteArray(), null)
        session.send(byteArrayOf(13), null).use { receipt ->
            check(receipt.end() - receipt.start() == 1uL)
        }
        session.waitExit(3000u).use { wait ->
            val final = wait.result()
            check(final.text.contains("received:hello"))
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
        println("Kotlin spawn/options/paste/focus/resize/receipts/exit/shutdown: passed")
    } finally {
        try {
            session.shutdown()
        } finally {
            session.close()
        }
    }
}
