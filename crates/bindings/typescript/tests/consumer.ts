import {
  Session, SpawnOptions, TerminalSettings, SemanticCapture, ReplyPolicy, RetentionSettings,
  OwnerSettings, RevisionGuard, BindingError, EventCollector, waitResult,
  type InputReceipt, type Observation, type EffectiveConfiguration, type WaitOperation,
} from '@terminal-engine/node';

async function consume() {
  const events = new EventCollector(1024);
  const session = await Session.spawn_with_options(new SpawnOptions({
    program: '/bin/sh', arguments: ['-c', 'printf hello'], columns: 80, rows: 24,
    working_directory: null, environment: {}, inherit_environment: true,
    terminal: new TerminalSettings({
      semantic_capture: SemanticCapture.Metadata, reply_policy: ReplyPolicy.HostManaged, title_report_enabled: false,
      image_storage_limit: 4096n, image_file_access: false,
      image_temp_file_access: false, image_shared_memory_access: false,
    }),
    retention: new RetentionSettings({ command_capacity: 32n, timeline_capacity: 1024n }),
    owner: new OwnerSettings({ mailbox_capacity: 16n, requests_per_turn: 8n, request_time_budget_ms: 1n }),
    pending_operation_limit: 2n,
  }), events);
  let operation: WaitOperation | undefined;
  let receipt: InputReceipt | undefined;
  try {
    const configuration: EffectiveConfiguration = await session.effective_configuration();
    const capacity: bigint = configuration.owner.mailbox_capacity;
    const replies: ReplyPolicy = configuration.terminal.reply_policy;
    const imageLimit: bigint | null = configuration.terminal.image_storage_limit;
    const imageFileAccess: boolean = configuration.terminal.image_file_access;
    void imageLimit;
    void imageFileAccess;
    await session.submit_host_reply(new Uint8Array());
    // @ts-expect-error Policy counters cannot lose precision through Number.
    new OwnerSettings({ mailbox_capacity: 10 });
    // @ts-expect-error Image budgets must preserve exact 64-bit values.
    new TerminalSettings({ semantic_capture: SemanticCapture.Metadata, reply_policy: ReplyPolicy.Native, image_storage_limit: 4096 });
    void capacity;
    void replies;
    const controller = new AbortController();
    operation = await session.wait_text('hello', 1000);
    const observation: Observation = await waitResult(operation, { signal: controller.signal });
    const revision: bigint = observation.revision;
    receipt = await session.send(new Uint8Array(), new RevisionGuard({ frame: revision, output: null, signal: null }));
    const admitted: bigint = await receipt.end() - await receipt.start();
    const delivery = await session.input_delivery(receipt);
    const delivered: bigint = delivery.delivered_bytes;
    for (const { sequence, event } of await events.take()) {
      const position: bigint = sequence;
      if (event.tag === 'Output') {
        const bytes: Uint8Array = event.bytes;
        void bytes;
      }
      void position;
    }
    // @ts-expect-error Revision guards cannot silently lose precision through Number.
    new RevisionGuard({ frame: 9007199254740993, output: null, signal: null });
    // @ts-expect-error Input requires a byte buffer, not implicit string encoding.
    await session.send('hello', null);
    void admitted;
    void delivered;
  } catch (error) {
    if (error instanceof BindingError && error.tag === 'TimedOut') return;
    throw error;
  } finally {
    try { await session.shutdown(); } finally {
      await receipt?.dispose();
      await operation?.dispose();
      await session.dispose();
    }
  }
}
void consume;
