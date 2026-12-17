//! Wait for two independent PTYs and send a notification only after both drain.
use std::{process::Command, time::Duration};
use terminal_engine::{
    Scheduler,
    automation::{
        Condition, RevisionGuard,
        workflow::{Workflow, WorkflowAction, WorkflowSpec, WorkflowStatus, WorkflowStep},
    },
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut scheduler = Scheduler::default();
    let mut steps = Vec::new();
    for id in ["first", "second"] {
        let mut command = Command::new("printf");
        command.args(["%s\\n", id]);
        steps.push(WorkflowStep {
            id: id.into(),
            session: scheduler.spawn_command(Default::default(), command)?,
            dependencies: vec![],
            when: None,
            action: WorkflowAction::Wait {
                condition: Condition::Exited,
            },
        });
    }

    let mut listener = Command::new("/bin/sh");
    listener.args(["-c", "read -r message && test \"$message\" = drained"]);
    let receiver = scheduler.spawn_command(Default::default(), listener)?;
    steps.push(WorkflowStep {
        id: "notify".into(),
        session: receiver,
        dependencies: vec!["first".into(), "second".into()],
        when: None,
        action: WorkflowAction::Input {
            guard: RevisionGuard::capture(scheduler.session(receiver).unwrap()),
            bytes: b"drained\r".to_vec(),
        },
    });
    steps.push(WorkflowStep {
        id: "receiver_exit".into(),
        session: receiver,
        dependencies: vec!["notify".into()],
        when: None,
        action: WorkflowAction::Wait {
            condition: Condition::Exited,
        },
    });
    let spec = WorkflowSpec {
        steps,
        timeout: Duration::from_secs(5),
        ..Default::default()
    };
    let output = Workflow::new(&scheduler, spec)?.run(&mut scheduler, |_, _| Ok(()))?;
    for step in &output.steps {
        println!("{}: {:?}", step.id, step.status);
    }
    if output.status != WorkflowStatus::Succeeded {
        return Err(format!("workflow ended: {:?}", output.status).into());
    }
    // Exited means the PTY drained, not that the process succeeded.
    let process = scheduler.session(receiver).unwrap().intelligence().process;
    if !process.is_some_and(|exit| exit.exit_code == 0) {
        return Err("receiver did not confirm the notification".into());
    }
    Ok(())
}
