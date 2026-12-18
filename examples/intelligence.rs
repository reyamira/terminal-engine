//! Read structured, source-labelled reports instead of guessing from screen text.
use terminal_engine::{ProgramReport, ProgramState, Session, SessionOptions};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut session = Session::replay(SessionOptions::default())?;
    let mut report = ProgramReport::new("build", ProgramState::Working);
    report.app = "example";
    report.progress = Some(40);
    report.title = "Compile";
    // Reports belong on application output, never terminal input.
    let encoded = report.encode_osc7501()?;
    // Transport reads can split a control sequence anywhere.
    for bytes in encoded.as_bytes().chunks(7) {
        session.feed(bytes)?;
    }
    let working = session.intelligence();
    let program = working
        .program_in_context("build", None)
        .ok_or("missing working report")?;
    assert_eq!(program.state, ProgramState::Working);
    assert_eq!(program.progress, Some(40));
    report.state = ProgramState::Done;
    report.progress = None;
    session.feed(report.encode_osc7501()?.as_bytes())?;
    session.feed(b"\x1b]133;A\x07\x1b]133;C\x07building\r\n\x1b]133;D;7\x07\x1b]133;A\x07")?;
    let state = session.intelligence();
    let program = state
        .program_in_context("build", None)
        .ok_or("missing program report")?;
    assert_eq!(program.state, ProgramState::Done);
    assert_eq!(program.progress, None);
    assert_eq!(
        state
            .last_command
            .ok_or("missing command boundary")?
            .exit_code,
        Some(7)
    );
    assert!(state.process.is_none());
    assert!(state.replay);
    // The command-end report is not an OS process exit. Neither claim grants authority.
    println!("{}", serde_json::to_string_pretty(&state)?);
    Ok(())
}
