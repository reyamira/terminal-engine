import { Session, EngineError, type InputReceipt, type Observation, type EffectiveConfiguration } from '@terminal-engine/node';

async function consume() {
  const session = await Session.spawn({
    program: '/bin/sh', arguments: ['-c', 'printf hello'], outputLimit: 1024,
    terminal: {
      semanticCapture: 'metadata', replyPolicy: 'host_managed', titleReportEnabled: false,
      imageStorageLimit: 4096n, imageFileAccess: false,
      imageTempFileAccess: false, imageSharedMemoryAccess: false,
    },
    retention: { commandCapacity: 32n, timelineCapacity: 1024n },
    owner: { mailboxCapacity: 16n, requestsPerTurn: 8n, requestTimeBudgetMs: 1n },
    pendingOperationLimit: 2n,
  });
  try {
    const configuration: EffectiveConfiguration = await session.effectiveConfiguration();
    const capacity: bigint = configuration.owner.mailboxCapacity;
    const replies: 'native' | 'host_managed' | 'disabled' = configuration.terminal.replyPolicy;
    const imageLimit: bigint | null = configuration.terminal.imageStorageLimit;
    const imageFileAccess: boolean = configuration.terminal.imageFileAccess;
    void imageLimit;
    void imageFileAccess;
    await session.submitHostReply(new Uint8Array());
    // @ts-expect-error Policy counters cannot lose precision through Number.
    await Session.spawn({ program: '/bin/sh', owner: { mailboxCapacity: 10 } });
    // @ts-expect-error Image budgets must also preserve exact 64-bit values.
    await Session.spawn({ program: '/bin/sh', terminal: { imageStorageLimit: 4096 } });
    void capacity;
    void replies;
    const controller = new AbortController();
    const observation: Observation = await session.waitText('hello', 1000, { signal: controller.signal });
    const revision: bigint = observation.revision;
    const receipt: InputReceipt = await session.send(new Uint8Array(), { frame: revision });
    const admitted: bigint = receipt.end - receipt.start;
    const delivery = await session.inputDelivery(receipt);
    const delivered: bigint = delivery.deliveredBytes;
    for (const event of await session.takeEvents()) {
      const sequence: bigint = event.sequence;
      if (event.kind === 'output') {
        const bytes: Uint8Array = event.bytes;
        void bytes;
      }
      void sequence;
    }
    // @ts-expect-error Revision guards cannot silently lose precision through Number.
    await session.send(new Uint8Array(), { frame: 9007199254740993 });
    // @ts-expect-error Input must use a byte buffer, not implicit string encoding.
    await session.send('hello');
    void admitted;
    void delivered;
  } catch (error) {
    if (error instanceof EngineError && error.code === 'TIMED_OUT') return;
    throw error;
  } finally {
    await session.shutdown();
  }
}
void consume;
