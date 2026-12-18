# Terminal Engine — Roadmap to 1.0

**Historical snapshot after [0.5.0](https://crates.io/crates/terminal-engine/0.5.0).** The table and diagram below preserve the plan at that time.
For current capabilities, see [how the engine fits together](../README.md#how-the-engine-fits-together) and the [support tiers](compatibility.md#client-support-tiers).

The goal is a reusable terminal platform for humans, applications and autonomous agents. Local and remote execution should be first-class capabilities of the same engine.

| Version | Theme | Status at this snapshot |
|---|---|---|
| 0.1 | Foundation and consolidation | Published |
| 0.2 | Remote connectivity and persistence | Published |
| 0.3 | Independent session ownership | Published |
| 0.4 | Reliability, intelligence and hardening | Published |
| 0.5 | Persistent computing environments | Published |
| 0.6 | Programmable terminals and automation | Next |
| 0.7 | Distributed connectivity and collaboration | Proposed |
| 0.8 | Portability and developer ecosystem | Proposed |
| 0.9 | Stabilization and production readiness | Proposed |
| 1.0 | Stable public platform | Target |

## How the capabilities build on one another

The table gives the planned release order. The arrows show how the work fits together, not mandatory release dependencies. For example, both automation and distributed collaboration build on 0.5.

```mermaid
flowchart BT
    A["0.1 · Terminal foundation"]
    B["0.2 · Connectivity and persistence"]
    C["0.3 · Independent supervision"]
    D["0.4 · Reliability and intelligence"]
    E["0.5 · Persistent environments"]
    F["0.6 · Programmability"]
    G["0.7 · Distributed collaboration"]
    H["0.8 · Portability and ecosystem"]
    I["0.9 · Stabilization"]
    J["1.0 · Stable platform"]

    A --> B --> C --> D --> E
    E --> F
    E --> G
    F --> H
    G --> H
    H --> I --> J
```

## 0.5.0 — Persistent computing environments

**Make individual terminals part of a cohesive, persistent environment.** This release brought together nine capabilities:

- [Session mobility and automatic recovery](session-mobility.md)
- [Workspaces and session relationships](workspaces.md)
- [Structured terminal documents](documents.md)
- [Collaborative session primitives](collaboration.md)
- [Terminal observability](observability.md)
- [Remote execution infrastructure](execution.md)
- [Portable session interchange](interchange.md)
- [Expanded terminal intelligence](intelligence.md)
- [Python and generated client improvements](client-interfaces.md)

A frontend can reconnect to a live session without owning its process. The process stays on its original host.

## 0.6.0 — Programmable terminals and automation

**Let tools coordinate work using explicit terminal events instead of guessing from screen text.**

- Compose structured execution workflows with concurrent commands, conditions, event subscriptions and triggers.
- Coordinate cancellation and deadlines across a workflow.
- Expand application-provided semantic protocols and interaction capabilities for agents.
- Return structured diagnostics and execution results. Extend machine-readable terminal documents and historical command queries.
- Support reproducible execution and replay. Extend Opcon integration across these operations.

The engine should supply observations and controls. Applications and agents should decide what to do with them.

## 0.7.0 — Distributed connectivity and collaboration

**Keep shared environments dependable across devices and changing networks.**

- Replicate workspace metadata, discover sessions across machines and synchronize offline changes.
- Synchronize participant presence, delegate control and manage temporary and persistent sharing policies.
- Extend resumable artifact transfers and coordinate distributed execution.
- Improve network migration, performance and reliability. Evaluate multipath QUIC against measured workloads.
- Simplify deployment and management of self-hosted relays.

Evaluate Iroh Docs, Gossip, Blobs and related tools against these needs. Adoption is not a milestone in itself.

## 0.8.0 — Portability and developer ecosystem

**Make the engine easier to embed and distribute beyond its current environments.**

- Explore a WebAssembly-compatible subset for browser rendering and replay. Prioritize this before Windows support.
- Expand Python distribution. Evaluate native Node.js bindings and extend Swift and Kotlin validation.
- Consider a stable C interface if consumers need one.
- Improve platform-specific rendering and validate additional GPU backends.
- Provide prebuilt native artifacts, developer SDKs, reference integrations and comprehensive documentation.

## 0.9.0 — Stabilization and production readiness

**Shift from expanding features to validating the contracts we intend to support.**

- Review architecture, consolidate public APIs and audit security, dependencies and licenses.
- Define protocol and persistence format guarantees. Test backward compatibility and migrations.
- Run extended endurance tests, inject failures and fuzz parsers and protocol boundaries.
- Establish measurable performance and resource expectations. Investigate regressions under real application workloads.
- Validate application integrations, migration guides, release automation and distribution.

Security, reliability and performance work continues throughout earlier releases. This phase brings those results together for the release candidate.

## 1.0.0 — Stable public platform

**Make commitments that other developers can rely on.** The difference between 0.9 and 1.0 should be the guarantees, not another feature list.

- Stable public Rust APIs and documented compatibility commitments.
- Versioned network protocols and persistence formats.
- Predictable resource management, clear security boundaries and reliable recovery behavior.
- Explicit support policies for language bindings and platforms.
- Demonstrated reliability in real-world applications.

## What is not a prerequisite for 1.0

- Supporting every operating system, including Windows, or completing WebAssembly support.
- Supporting every programming language.
- Achieving complete rendering parity with Ghostty.
- Operating a commercial networking service.
- Building a graphical terminal application.
- Having Gizmo and Terma adopt every engine feature.
- Migrating running processes between machines.
- Implementing every conceivable terminal protocol.

## How to use this roadmap

Keep the planned order as the default. The themes guide development, not release dates or mandatory feature quotas. Move related work together when it reduces duplication or avoids an incompatible API change.

Patch releases can address defects between milestones. If the engine needs another development cycle after 0.9, 0.10 is valid. Readiness for 1.0 depends on the guarantees above, not the number of preceding releases.
