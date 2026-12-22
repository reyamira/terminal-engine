import uniffi.terminal_engine_bindings.*

object RemoteProof {
    @JvmStatic
    fun main(args: Array<String>) {
        fun connect(role: String): RemoteClient {
            val hex = System.getenv("TERMINAL_ENGINE_REMOTE_PROOF_${role}_KEY")
            return RemoteClient.connect(RemoteOptions(
                hex.chunked(2).map { it.toInt(16).toByte() }.toByteArray(),
                System.getenv("TERMINAL_ENGINE_REMOTE_PROOF_HOST_ID"),
                System.getenv("TERMINAL_ENGINE_REMOTE_PROOF_ADDRESSES").split('\n'), null,
            ))
        }
        connect("WRITER").use { client ->
            try {
                connect("OBSERVER").use { observer ->
                    try {
                        val session = client.listSessions().first()
                        client.attach(session)
                        observer.attach(session)
                        try {
                            observer.semanticSnapshot()
                            error("observer bypassed history permission")
                        } catch (_: RemoteException.Denied) {
                            // The host rejects history access for this authenticated observer.
                        }
                        client.subscribeSemantic(null).use { subscription ->
                            try {
                                val initial = subscription.next(3000u)
                                check(initial.cursor.sessionId == session && initial.timeline.enabled)
                                check(initial.snapshot != null && !initial.snapshot!!.intelligence.replay)
                                client.claim()
                                val inputId = remoteInputId()
                                val status = client.key(inputId, KeyInput(
                                    KeyAction.PRESS, PhysicalKey.UNIDENTIFIED, 0u, 0u, null, "kotlin-typed", false,
                                ))
                                try {
                                    check(status is RemoteInputStatus.Accepted)
                                    check(status.receipt.end() - status.receipt.start() == 12uL)
                                    val recovered = client.receipt(inputId)
                                    try {
                                        check(recovered is RemoteInputStatus.Accepted)
                                        check(recovered.receipt.start() == status.receipt.start())
                                        check(recovered.receipt.end() == status.receipt.end())
                                    } finally {
                                        recovered.destroy()
                                    }
                                } finally {
                                    status.destroy()
                                }
                                client.key(remoteInputId(), KeyInput(
                                    KeyAction.PRESS, PhysicalKey.ENTER, 0u, 0u, 13u, "", false,
                                )).destroy()
                                val deadline = System.nanoTime() + 3_000_000_000L
                                var observed = client.observe()
                                while (!observed.observation.text.contains("reply:kotlin-typed")) {
                                    val remaining = deadline - System.nanoTime()
                                    check(remaining > 0) { "missing remote shell output" }
                                    observed = client.watch(maxOf(1L, remaining / 1_000_000L).toUInt())
                                }
                                var update = subscription.next(3000u)
                                while (!client.semanticSnapshot().snapshot!!.commands.any { it.completionObserved }) {
                                    val remaining = deadline - System.nanoTime()
                                    check(remaining > 0) { "missing remote semantic completion" }
                                    update = subscription.next(maxOf(1L, remaining / 1_000_000L).toUInt())
                                }
                                check(update.cursor.revision > initial.cursor.revision)
                                check(!update.timeline.gap)
                                client.release()
                            } finally {
                                subscription.cancel()
                            }
                        }
                        client.shutdown()
                        try {
                            client.observe()
                            error("closed client accepted observe")
                        } catch (_: RemoteException.Closed) {
                        }
                        println("Kotlin packaged remote typed input/receipts/semantic watch/permissions/shutdown: passed")
                    } finally {
                        observer.shutdown()
                    }
                }
            } finally {
                client.shutdown()
            }
        }
    }
}
