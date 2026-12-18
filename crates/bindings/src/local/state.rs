use super::*;
use std::collections::HashMap;
use terminal_engine::{
    Scheduler, SessionId, document,
    interaction::{InteractionController as Controller, InteractionTarget},
};

pub(crate) enum Request {
    History(Reply<Vec<CommandInfo>>),
    ScrollCommand(u64, Reply<bool>),
    DocumentStart(DocumentOptions, Reply<()>),
    DocumentCapture(bool, Reply<()>),
    DocumentStop(Reply<()>),
    DocumentClear(Reply<()>),
    DocumentExport(Reply<Option<String>>),
    DocumentSearch(String, u32, Reply<Vec<DocumentMatch>>),
    DocumentResolve(document::Reference, Reply<Option<String>>),
    DocumentPage(
        document::Query,
        Option<String>,
        u32,
        Reply<Option<DocumentPage>>,
    ),
    DocumentExportFiltered(
        document::Query,
        document::ExportPrivacy,
        usize,
        Reply<Option<Vec<u8>>>,
    ),
    Create(bool, Reply<(u64, Arc<AtomicBool>, Arc<AtomicBool>)>),
    Ownership(u64, bool, Reply<()>),
    Dispatch(u64, native::InteractionEvent, Reply<InteractionResult>),
    ReadView(
        u64,
        terminal_engine::ReadScope,
        terminal_engine::ReadFormat,
        Reply<String>,
    ),
    ViewRevision(u64, Reply<u64>),
}
struct Target {
    controller: Controller,
    view: Option<terminal_engine::View>,
    live: Arc<AtomicBool>,
}
impl Target {
    fn target<'a>(
        &'a mut self,
        session: &'a mut terminal_engine::Session,
    ) -> (&'a mut Controller, InteractionTarget<'a>) {
        (
            &mut self.controller,
            match self.view.as_mut() {
                Some(view) => InteractionTarget::View(view),
                None => InteractionTarget::Session(session),
            },
        )
    }
}
#[derive(Default)]
pub(crate) struct State {
    targets: HashMap<u64, Target>,
    next_id: u64,
    stopped_document: Option<document::Document>,
    cleanup_requested: Arc<AtomicBool>,
}
impl State {
    pub(crate) fn request(&mut self, scheduler: &mut Scheduler, id: SessionId, request: Request) {
        macro_rules! session {
            ($reply:expr, $body:expr) => {{
                let result = scheduler
                    .with_session(id, $body)
                    .ok_or(BindingError::Closed)
                    .and_then(|(_, result)| result);
                let _ = $reply.send(result);
            }};
        }
        match request {
            Request::History(reply) => session!(reply, |session| {
                Ok(session
                    .command_history()
                    .commands()
                    .map(|entry| CommandInfo {
                        id: entry.id.0,
                        prompt_id: entry.prompt_id.map(|id| id.0),
                        parent_id: entry.parent_id.map(|id| id.0),
                        revision: entry.revision,
                        protocol: entry.protocol,
                        boundary: entry.boundary.map(|boundary| match boundary {
                            terminal_engine::CommandBoundary::CommandEnd => CommandEnd::CommandEnd,
                            terminal_engine::CommandBoundary::PromptStart => {
                                CommandEnd::PromptStart
                            }
                            terminal_engine::CommandBoundary::ProcessExit => {
                                CommandEnd::ProcessExit
                            }
                            terminal_engine::CommandBoundary::ContextExit => {
                                CommandEnd::ContextExit
                            }
                        }),
                        exit_code: entry.exit_code,
                        duration_ns: entry
                            .duration()
                            .map(|d| d.as_nanos().min(u128::from(u64::MAX)) as u64),
                        active: entry.is_active(),
                        failed: entry.failed(),
                    })
                    .collect())
            }),
            Request::ScrollCommand(command, reply) => session!(reply, |session| session
                .scroll_to_command(terminal_engine::CommandId(command))
                .map_err(crate::engine)),
            Request::DocumentStart(options, reply) => session!(reply, |session| {
                let mut document_options = document::Options::default();
                document_options.max_commands = options.max_commands as usize;
                document_options.max_bytes = options.max_bytes.try_into().map_err(invalid)?;
                document_options.max_output_bytes =
                    options.max_output_bytes.try_into().map_err(invalid)?;
                document_options.capture_screens = options.capture_screens;
                session
                    .start_document(document_options)
                    .map_err(crate::engine)?;
                self.stopped_document = None;
                Ok(())
            }),
            Request::DocumentCapture(capture, reply) => session!(reply, |session| {
                if session.document().is_none() {
                    return Err(invalid("no active document"));
                }
                session.set_document_capture(capture);
                Ok(())
            }),
            Request::DocumentStop(reply) => session!(reply, |session| {
                if let Some(document) = session.stop_document() {
                    self.stopped_document = Some(document);
                }
                Ok(())
            }),
            Request::DocumentClear(reply) => session!(reply, |session| {
                session.stop_document();
                self.stopped_document = None;
                Ok(())
            }),
            Request::DocumentExport(reply) => session!(reply, |session| {
                let active = session.document();
                active
                    .as_deref()
                    .or(self.stopped_document.as_ref())
                    .map(|doc| {
                        String::from_utf8(doc.to_json().map_err(crate::engine)?)
                            .map_err(crate::internal)
                    })
                    .transpose()
            }),
            Request::DocumentSearch(literal, limit, reply) => session!(reply, |session| {
                let active = session.document();
                Ok(active
                    .as_deref()
                    .or(self.stopped_document.as_ref())
                    .into_iter()
                    .flat_map(|doc| doc.search(&literal))
                    .take(limit as usize)
                    .map(|hit| DocumentMatch {
                        reference: DocumentReference {
                            document_id: hit.reference.document.to_string(),
                            sequence: hit.reference.sequence,
                        },
                        start: hit.range.start as u64,
                        end: hit.range.end as u64,
                    })
                    .collect())
            }),
            Request::DocumentResolve(reference, reply) => session!(reply, |session| {
                let active = session.document();
                Ok(active
                    .as_deref()
                    .or(self.stopped_document.as_ref())
                    .and_then(|doc| doc.resolve(reference))
                    .map(str::to_owned))
            }),
            Request::DocumentPage(query, cursor, limit, reply) => session!(reply, |session| {
                let active = session.document();
                active
                    .as_deref()
                    .or(self.stopped_document.as_ref())
                    .map(|doc| documents::page(doc, query, cursor, limit))
                    .transpose()
            }),
            Request::DocumentExportFiltered(query, privacy, max_bytes, reply) => {
                session!(reply, |session| {
                    let active = session.document();
                    active
                        .as_deref()
                        .or(self.stopped_document.as_ref())
                        .map(|doc| {
                            doc.export_json(&query, privacy, max_bytes)
                                .map_err(crate::engine)
                        })
                        .transpose()
                })
            }
            Request::Create(view, reply) => session!(reply, |session| {
                let target = if view {
                    let live = Arc::new(AtomicBool::new(true));
                    let view = session.view().map_err(crate::engine)?;
                    Target {
                        controller: Controller::for_view(&view),
                        view: Some(view),
                        live,
                    }
                } else {
                    Target {
                        controller: Controller::for_session(session),
                        view: None,
                        live: Arc::new(AtomicBool::new(true)),
                    }
                };
                self.next_id = self
                    .next_id
                    .checked_add(1)
                    .ok_or_else(|| crate::internal("controller IDs exhausted"))?;
                let live = target.live.clone();
                self.targets.insert(self.next_id, target);
                Ok((self.next_id, live, self.cleanup_requested.clone()))
            }),
            Request::Ownership(key, owned, reply) => session!(reply, |session| {
                let target = self.targets.get_mut(&key).ok_or(BindingError::Closed)?;
                let (controller, target) = target.target(session);
                controller
                    .set_input_ownership(
                        target,
                        if owned {
                            native::InputOwnership::Owned
                        } else {
                            native::InputOwnership::ReadOnly
                        },
                    )
                    .map_err(crate::engine)
            }),
            Request::Dispatch(key, event, reply) => session!(reply, |session| {
                let target = self.targets.get_mut(&key).ok_or(BindingError::Closed)?;
                let (controller, target) = target.target(session);
                let value = controller
                    .handle(target, event, Instant::now())
                    .map_err(crate::engine)?;
                Ok(InteractionResult {
                    effect: effect(value)?,
                    next_deadline_ms: deadline(controller),
                })
            }),
            Request::ReadView(key, scope, format, reply) => {
                let _ = reply.send(
                    self.targets
                        .get(&key)
                        .and_then(|target| target.view.as_ref())
                        .ok_or(BindingError::Closed)
                        .and_then(|view| view.read(scope, format).map_err(crate::engine)),
                );
            }
            Request::ViewRevision(key, reply) => {
                let _ = reply.send(
                    self.targets
                        .get(&key)
                        .and_then(|target| target.view.as_ref())
                        .map(|view| view.revision())
                        .ok_or(BindingError::Closed),
                );
            }
        }
    }
    pub(crate) fn cleanup(&mut self, scheduler: &mut Scheduler, id: SessionId) {
        if !self.cleanup_requested.swap(false, Ordering::AcqRel) {
            return;
        }
        self.targets.retain(|_, target| {
            if target.live.load(Ordering::Acquire) {
                return true;
            }
            scheduler.with_session(id, |session| {
                let (controller, target) = target.target(session);
                let _ = controller.set_input_ownership(target, native::InputOwnership::ReadOnly);
            });
            false
        });
    }
}
