//! Prepared native transactions and conservative crash recovery.
use std::fs::File;
use std::io::{BufRead, BufReader, IsTerminal, Read, Write};
use std::os::fd::AsRawFd;
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use archon_distro::transaction::{TransactionPlan, TransactionRequest};
use archon_distro::{Backend, Distro};
use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::transaction_state::{ProcessIdentity, Record, Status, Store, state_directory};
use crate::{color, ui};

const MAX_MESSAGE: u64 = 16 * 1024 * 1024;
const MAX_LOG: u64 = 4 * 1024 * 1024;
const PRE_COMMIT_TIMEOUT: Duration = Duration::from_secs(600);
const HELPER_EXIT_TIMEOUT: Duration = Duration::from_secs(3);

fn bridge_timeout() -> anyhow::Error {
    failure(
        "native_bridge_timeout",
        "Native transaction helper stopped responding before commit. Inspect the transaction and native logs before retrying.",
    )
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Failure {
    pub code: String,
    pub message: String,
}

fn failure(code: &str, message: impl Into<String>) -> anyhow::Error {
    Failure {
        code: code.into(),
        message: message.into(),
    }
    .into()
}

#[derive(Debug, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Event {
    Ready {
        pid: u32,
    },
    Plan {
        plan: Box<TransactionPlan>,
    },
    Checkpoint {
        phase: String,
    },
    Complete,
    Cancelled,
    Error {
        code: String,
        message: String,
        uncertain: bool,
    },
}

struct Session {
    child: Child,
    input: Option<ChildStdin>,
    output: Option<BufReader<ChildStdout>>,
    stop_log: Arc<AtomicBool>,
    logger: Option<JoinHandle<()>>,
    finished: bool,
    commit_started: bool,
    pre_commit_timeout: Duration,
}

impl Session {
    fn start(
        mut command: Command,
        request: &TransactionRequest,
        apply: bool,
        mut log: File,
    ) -> Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("cannot start native transaction bridge")?;
        let stop_log = Arc::new(AtomicBool::new(false));
        let stopped = stop_log.clone();
        let mut stderr = child.stderr.take().context("missing bridge log pipe")?;
        let logger = std::thread::spawn(move || {
            let fd = stderr.as_raw_fd();
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } != 0
            {
                return;
            }
            let mut buffer = [0u8; 8192];
            let mut written = log.metadata().map(|m| m.len()).unwrap_or(MAX_LOG);
            let mut final_reads = 0;
            loop {
                if stopped.load(Ordering::Acquire) {
                    final_reads += 1;
                    if final_reads > 64 {
                        break;
                    }
                }
                match stderr.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => {
                        let remaining = MAX_LOG.saturating_sub(written).min(count as u64) as usize;
                        if remaining > 0 {
                            if log.write_all(&buffer[..remaining]).is_err() {
                                written = MAX_LOG;
                            } else {
                                written += remaining as u64;
                            }
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        if stopped.load(Ordering::Acquire) {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            let _ = log.sync_all();
        });
        let mut session = Self {
            input: child.stdin.take(),
            output: Some(BufReader::new(
                child.stdout.take().context("missing bridge pipe")?,
            )),
            child,
            stop_log,
            logger: Some(logger),
            finished: false,
            commit_started: false,
            pre_commit_timeout: PRE_COMMIT_TIMEOUT,
        };
        session.send(&json!({"schema_version": 1, "mode": if apply { "apply" } else { "plan" }, "request": request}))?;
        Ok(session)
    }

    fn send(&mut self, message: &Value) -> Result<()> {
        let input = self.input.as_mut().context("bridge input is closed")?;
        serde_json::to_writer(&mut *input, message)?;
        input.write_all(b"\n")?;
        input.flush()?;
        Ok(())
    }

    fn next(&mut self) -> Result<Event> {
        let mut line = Vec::new();
        let output = self.output.as_mut().context("bridge output is closed")?;
        let deadline = (!self.commit_started).then(|| Instant::now() + self.pre_commit_timeout);
        loop {
            if let Some(deadline) = deadline {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(bridge_timeout());
                }
                if output.buffer().is_empty() {
                    let mut fd = libc::pollfd {
                        fd: output.get_ref().as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    let result =
                        unsafe { libc::poll(&mut fd, 1, remaining.as_millis().max(1) as i32) };
                    if result == 0 {
                        return Err(bridge_timeout());
                    }
                    if result < 0 {
                        let error = std::io::Error::last_os_error();
                        if error.kind() == std::io::ErrorKind::Interrupted {
                            continue;
                        }
                        return Err(error.into());
                    }
                }
            }
            let chunk = output.fill_buf()?;
            ensure!(
                !chunk.is_empty(),
                "native bridge ended early; inspect the transaction log"
            );
            let newline = chunk.iter().position(|byte| *byte == b'\n');
            let count = newline.map_or(chunk.len(), |end| end + 1);
            ensure!(
                (line.len() + count) as u64 <= MAX_MESSAGE,
                "native bridge sent an oversized event; inspect the transaction log"
            );
            line.extend_from_slice(&chunk[..count]);
            output.consume(count);
            if newline.is_some() {
                break;
            }
        }
        let value: Value =
            serde_json::from_slice(&line).context("invalid native transaction protocol")?;
        ensure!(
            value.get("schema_version") == Some(&json!(1)),
            "native bridge protocol version mismatch"
        );
        Ok(serde_json::from_value(value)?)
    }

    fn finish(&mut self) -> Result<ExitStatus> {
        self.input.take();
        // Closing a rejected/oversized protocol stream prevents the helper
        // from blocking forever while trying to send a plan nobody will read.
        self.output.take();
        let result = if self.commit_started {
            self.child.wait().map_err(anyhow::Error::from)
        } else {
            let deadline = Instant::now() + HELPER_EXIT_TIMEOUT;
            loop {
                match self.child.try_wait() {
                    Ok(Some(status)) => break Ok(status),
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(20))
                    }
                    Ok(None) => break Err(bridge_timeout()),
                    Err(error) => break Err(error.into()),
                }
            }
        };
        self.finished = true;
        self.stop_log.store(true, Ordering::Release);
        if let Some(logger) = self.logger.take() {
            let _ = logger.join();
        }
        result
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if !self.finished {
            // EOF cancels any unacknowledged native checkpoint. Never kill an
            // RPM transaction that has already started: let native cleanup run.
            let _ = self.finish();
        }
    }
}

fn provider() -> Result<Box<dyn Backend>> {
    let distro = Distro::detect();
    let backend = distro.backend().context("unsupported distro")?;
    ensure!(
        backend.transaction_engine().is_some(),
        "prepared native transactions are not yet supported by {}; the existing adapter remains available",
        backend.name()
    );
    super::native::ensure_mutable_host(&distro)?;
    Ok(backend)
}

fn bridge_command(backend: &dyn Backend, apply: bool) -> Result<Command> {
    let script = backend
        .transaction_bridge()
        .context("native bridge is unavailable")?;
    let mut command = if apply && unsafe { libc::geteuid() } != 0 {
        let mut command = Command::new("sudo");
        command.args(["--", "/usr/bin/python3"]);
        command
    } else {
        Command::new("/usr/bin/python3")
    };
    // Isolated mode ignores PYTHONPATH, user site packages and the working
    // directory. The privileged source is embedded, never read from user state.
    command.args(["-I", "-c", script]);
    command.current_dir("/");
    Ok(command)
}

pub fn prepare(request: TransactionRequest, json_output: bool) -> Result<()> {
    request.validate().map_err(anyhow::Error::msg)?;
    let backend = provider()?;
    let directory = state_directory()?;
    let log = tempfile::tempfile()?;
    emit(
        json_output,
        "progress",
        json!({"phase": "resolving", "backend": backend.transaction_engine()}),
    );
    let mut session = Session::start(
        bridge_command(backend.as_ref(), false)?,
        &request,
        false,
        log,
    )?;
    let plan = read_plan(&mut session, |_| Ok(()))?;
    plan.validate().map_err(anyhow::Error::msg)?;
    ensure!(
        plan.request == request,
        "native plan does not match the requested operation"
    );
    ensure!(
        matches!(session.next()?, Event::Complete),
        "native plan did not complete"
    );
    ensure!(session.finish()?.success(), "native plan helper failed");
    let record = Record::new(plan)?;
    Store::open(&directory, true)?.save(&record)?;
    if json_output {
        emit(true, "plan", json!({"transaction": record}));
    } else {
        print_plan(&record.plan);
        println!(
            "Saved transaction {}\nApply: archon transaction apply {}",
            record.id, record.id
        );
    }
    Ok(())
}

fn read_plan(
    session: &mut Session,
    mut on_ready: impl FnMut(u32) -> Result<()>,
) -> Result<TransactionPlan> {
    match session.next()? {
        Event::Ready { pid } => {
            on_ready(pid)?;
            session.send(&json!({"continue": true}))?;
        }
        Event::Error { code, message, .. } => return Err(failure(&code, message)),
        _ => bail!("native bridge did not identify its session"),
    }
    match session.next()? {
        Event::Plan { plan } => Ok(*plan),
        Event::Error { code, message, .. } => Err(failure(&code, message)),
        _ => bail!("native bridge did not return a resolved plan"),
    }
}

pub fn apply(id: &str, yes: bool, json_output: bool) -> Result<()> {
    ensure!(
        !id.starts_with("arch-"),
        "Arch install journals cannot be replayed; use archon transaction recover {id}"
    );
    ensure!(
        !json_output || yes,
        "JSON execution requires --yes; review the saved plan first"
    );
    let backend = provider()?;
    let directory = state_directory()?;
    let approved_plan = if yes {
        None
    } else {
        let saved = Store::open_existing(&directory)?.load(id)?;
        ensure!(
            saved.status.can_apply(),
            "transaction {:?} cannot be replayed; run `archon transaction recover {id}`",
            saved.status
        );
        print_plan(&saved.plan);
        if !ui::confirm("Execute this native transaction?")? {
            emit(json_output, "cancelled", json!({"id": id}));
            return Ok(());
        }
        Some(saved.plan)
    };
    let store = Store::open(&directory, true)?;
    let mut record = store.load(id)?;
    ensure!(
        record.status.can_apply(),
        "transaction {:?} cannot be replayed; run `archon transaction recover {id}`",
        record.status
    );
    ensure!(
        Some(record.plan.backend.as_str()) == backend.transaction_engine(),
        "transaction belongs to another native engine"
    );
    ensure!(
        approved_plan.is_none_or(|plan| plan == record.plan),
        "saved plan changed during confirmation; review the new plan before retrying"
    );
    if let Some(helper) = &record.helper {
        ensure!(
            !helper.alive()?,
            "native helper is still running; inspect the transaction before retrying"
        );
    }
    record.owner = ProcessIdentity::current()?;
    record.helper = None;
    record.error = None;
    record.set_status(Status::Resolving);
    store.save(&record)?;
    let outcome = apply_record(&store, &mut record, backend.as_ref(), json_output);
    if let Err(error) = &outcome {
        if record.status != Status::Completed
            && !error
                .downcast_ref::<Failure>()
                .is_some_and(|detail| detail.code == "native_bridge_timeout")
        {
            record.set_status(if record.status == Status::Committing {
                Status::Uncertain
            } else {
                Status::Failed
            });
        }
        record.error = Some(format!("{error:#}"));
        // Failure to persist must remain an error. The last durable in-flight
        // checkpoint still lets recovery infer uncertainty after a crash.
        store
            .save(&record)
            .context("cannot persist failure; inspect native history before retrying")?;
    }
    outcome
}

fn apply_record(
    store: &Store,
    record: &mut Record,
    backend: &dyn Backend,
    json_output: bool,
) -> Result<()> {
    let log = store.log(&record.id)?;
    let mut session = Session::start(
        bridge_command(backend, true)?,
        &record.plan.request,
        true,
        log,
    )?;
    drive_apply(store, record, &mut session, json_output)
}

fn drive_apply(
    store: &Store,
    record: &mut Record,
    session: &mut Session,
    json_output: bool,
) -> Result<()> {
    let actual = read_plan(session, |pid| {
        record.helper = Some(ProcessIdentity::read(pid)?.context("native helper disappeared")?);
        store.save(record)
    })?;
    actual.validate().map_err(anyhow::Error::msg)?;
    if actual != record.plan {
        session.send(&json!({"approve": false}))?;
        return Err(failure(
            "stale_plan",
            "Native packages, repository policy or installed state changed; prepare and review a new transaction",
        ));
    }
    record.set_status(Status::AwaitingConfirmation);
    store.save(record)?;
    session.send(&json!({"approve": true}))?;
    let progress = if !json_output
        && std::io::stdout().is_terminal()
        && std::io::stderr().is_terminal()
        && std::env::var_os("TERM").as_deref() != Some("dumb".as_ref())
    {
        let bar = ProgressBar::with_draw_target(Some(3), ProgressDrawTarget::stderr());
        let template = if color::allows_color() {
            "{spinner:.cyan} {msg} [{wide_bar:.cyan/black}] {pos}/{len} stages · {elapsed_precise}"
        } else {
            "{spinner} {msg} [{wide_bar}] {pos}/{len} stages · {elapsed_precise}"
        };
        bar.set_style(
            ProgressStyle::with_template(template)
                .expect("static progress template is valid")
                .progress_chars("━╸─"),
        );
        bar.enable_steady_tick(std::time::Duration::from_millis(150));
        Some(bar)
    } else {
        None
    };
    loop {
        match session.next()? {
            Event::Checkpoint { phase } => {
                record.set_status(checkpoint(record.status, &phase)?);
                // Never authorize native work before its checkpoint is durable.
                store.save(record)?;
                if let Some(bar) = &progress {
                    bar.set_position(ui::completed_phases(record.status).unwrap_or_default());
                    bar.set_message(ui::status_label(record.status));
                } else {
                    emit(
                        json_output,
                        "progress",
                        json!({"id": record.id, "phase": phase}),
                    );
                }
                session.commit_started = record.status == Status::Committing;
                session.send(&json!({"continue": true}))?;
            }
            Event::Complete => {
                ensure!(
                    record.status == Status::Committing,
                    "native completion before commit checkpoint"
                );
                ensure!(
                    session.finish()?.success(),
                    "native helper failed after completion; inspect native history"
                );
                record.set_status(Status::Completed);
                store.save(record)?;
                if let Some(bar) = &progress {
                    bar.finish_and_clear();
                }
                emit(json_output, "complete", json!({"id": record.id}));
                return Ok(());
            }
            Event::Error {
                code,
                message,
                uncertain,
            } => {
                // The durable checkpoint remains authoritative once
                // permission to start the native commit has been sent.
                record.set_status(if session.commit_started || uncertain {
                    Status::Committing
                } else {
                    Status::Failed
                });
                return Err(failure(&code, message));
            }
            _ => bail!("unexpected native transaction event"),
        }
    }
}

fn checkpoint(current: Status, phase: &str) -> Result<Status> {
    match (current, phase) {
        (Status::AwaitingConfirmation, "downloading") => Ok(Status::Downloading),
        (Status::Downloading, "verifying") => Ok(Status::Verifying),
        (Status::Verifying, "committing") => Ok(Status::Committing),
        _ => bail!("invalid native checkpoint transition: {current:?} -> {phase}"),
    }
}

pub fn list(json_output: bool) -> Result<()> {
    let store = Store::open(&state_directory()?, false)?;
    let records = store.list()?;
    let arch = store.list_arch()?;
    if json_output {
        emit(
            true,
            "transactions",
            json!({"transactions": records, "arch_installs": arch}),
        );
    } else {
        for record in records {
            println!(
                "{}  {:?}  {:?}",
                record.id, record.status, record.plan.request.operation
            );
        }
        for record in arch {
            println!("{}  {:?}  Arch install", record.id, record.status);
        }
    }
    Ok(())
}

pub fn show(id: &str, json_output: bool) -> Result<()> {
    let store = Store::open(&state_directory()?, false)?;
    if id.starts_with("arch-") {
        let record = store.load_arch(id)?;
        emit(json_output, "arch_install", json!({"transaction": record}));
        return Ok(());
    }
    let record = store.load(id)?;
    if json_output {
        emit(true, "transaction", json!({"transaction": record}));
    } else {
        println!("Transaction {}: {:?}", record.id, record.status);
        print_plan(&record.plan);
        if let Some(error) = record.error {
            println!("Last error: {error}");
        }
    }
    Ok(())
}

pub fn recover(id: &str, json_output: bool) -> Result<()> {
    let store = Store::open(&state_directory()?, true)?;
    if id.starts_with("arch-") {
        let mut record = store.load_arch(id)?;
        record.recover()?;
        store.save_arch(&record)?;
        let guidance = if record.status == Status::Uncertain {
            "Inspect pacman history and package state with archon history and archon check before preparing a new install."
        } else {
            "Arch install journal has no pending replay. Use archon transaction show to review the recorded batches."
        };
        emit(
            json_output,
            "recovery",
            json!({
                "id": id, "status": record.status, "safe_to_retry": false,
                "active_batch": record.active_batch, "completed_batches": record.completed_batches,
                "guidance": guidance
            }),
        );
        return Ok(());
    }
    let mut record = store.load(id)?;
    record.recover()?;
    store.save(&record)?;
    let safe_to_retry = record.status.can_apply();
    let guidance = if safe_to_retry {
        format!(
            "Retry with `archon transaction apply {id}`; native state and the saved plan will be revalidated"
        )
    } else if record.status == Status::Completed {
        "Native transaction completed; it will not be replayed".into()
    } else {
        "Run `archon check` and `archon history`, inspect native errors and script state, then prepare a fresh plan. Do not delete native locks or replay this uncertain transaction".into()
    };
    emit(
        json_output,
        "recovery",
        json!({"id": id, "status": record.status, "safe_to_retry": safe_to_retry, "guidance": guidance}),
    );
    Ok(())
}

fn print_plan(plan: &TransactionPlan) {
    if std::io::stdout().is_terminal() {
        print_terminal_plan(plan);
        return;
    }
    println!(
        "Native {} transaction: {:?}",
        plan.backend, plan.request.operation
    );
    for change in &plan.changes {
        println!(
            "  {:?} {} {}.{} [{}; {}] download={} bytes",
            change.action,
            change.package.name,
            change.package.version,
            change.package.architecture,
            change.repository,
            change.reason,
            change.download_bytes
        );
        for previous in &change.replaces {
            println!(
                "    replaces {} {}.{}",
                previous.name, previous.version, previous.architecture
            );
        }
        for next in &change.replaced_by {
            println!(
                "    replaced by {} {}.{}",
                next.name, next.version, next.architecture
            );
        }
    }
    println!(
        "Archive download total: {} bytes; conservative inbound installed size: {} bytes",
        plan.download_bytes, plan.install_bytes
    );
    for warning in &plan.warnings {
        println!("  {warning}");
    }
}

fn print_terminal_plan(plan: &TransactionPlan) {
    use archon_distro::transaction::ChangeAction;

    println!(
        "{} {}  ·  {}",
        color::cyan("╭─"),
        color::bold(&format!("{:?} preview", plan.request.operation)),
        plan.backend
    );
    let count = plan.changes.len();
    println!(
        "{}  {count} package {} · {} in archives · {} inbound installed",
        color::cyan("│"),
        if count == 1 { "change" } else { "changes" },
        ui::bytes(plan.download_bytes),
        ui::bytes(plan.install_bytes)
    );
    for change in &plan.changes {
        let action = ui::action_label(change.action);
        let action = match change.action {
            ChangeAction::Remove | ChangeAction::Replaced => color::red(action),
            ChangeAction::Downgrade => color::yellow(action),
            _ => color::cyan(action),
        };
        println!(
            "{}  {action}  {}  {}.{}",
            color::cyan("│"),
            color::bold(&ui::terminal_text(&change.package.name)),
            ui::terminal_text(&change.package.version),
            ui::terminal_text(&change.package.architecture)
        );
        println!(
            "{}    {}",
            color::cyan("│"),
            color::dim(&format!(
                "{} · {} · {} in archive",
                ui::terminal_text(&change.repository),
                ui::terminal_text(&change.reason),
                ui::bytes(change.download_bytes)
            ))
        );
        for (label, packages) in [
            ("Replaces", &change.replaces),
            ("Replaced by", &change.replaced_by),
        ] {
            for pkg in packages {
                println!(
                    "{}    {label} {} {}.{}",
                    color::cyan("│"),
                    ui::terminal_text(&pkg.name),
                    ui::terminal_text(&pkg.version),
                    ui::terminal_text(&pkg.architecture)
                );
            }
        }
    }
    for warning in &plan.warnings {
        println!(
            "{}  {} {}",
            color::cyan("│"),
            color::yellow("!"),
            ui::terminal_text(warning)
        );
    }
    println!("{}", color::cyan("╰─"));
}

fn emit(json_output: bool, event: &str, fields: Value) {
    if json_output {
        let mut value = json!({"schema_version": 1, "event": event});
        value
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        println!("{value}");
    } else {
        match event {
            "progress" => println!(
                "Native transaction phase: {}",
                fields["phase"].as_str().unwrap_or("unknown")
            ),
            "complete" => println!(
                "Transaction {} completed.",
                fields["id"].as_str().unwrap_or("")
            ),
            "cancelled" => println!("Transaction cancelled before execution."),
            "recovery" => println!(
                "{}",
                fields["guidance"]
                    .as_str()
                    .unwrap_or("Inspect native state before continuing.")
            ),
            _ => println!("{event}: {fields}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAKE_NATIVE: &str = r#"
import json,os,sys
from pathlib import Path
plan=json.loads(sys.argv[1]); marker=Path(sys.argv[2]); record=Path(sys.argv[3]); mode=sys.argv[4]
def emit(event, **fields): print(json.dumps(dict(schema_version=1,event=event,**fields)),flush=True)
def decision():
    line=sys.stdin.readline()
    return json.loads(line) if line else {}
decision()
emit('ready',pid=os.getpid())
if decision() != {'continue':True}: sys.exit(0)
emit('plan',plan=plan)
if decision() != {'approve':True}: sys.exit(0)
for phase in ['downloading','verifying','committing']:
    emit('checkpoint',phase=phase if mode != 'skip' else 'committing')
    if decision() != {'continue':True}: sys.exit(0)
assert json.loads(record.read_text())['status'] == 'committing'
marker.write_text('native commit executed after durable checkpoint')
if mode == 'crash': sys.exit(9)
if mode == 'error_after_commit':
    emit('error',code='internal_error',message='late failure',uncertain=False)
    sys.exit(9)
emit('complete')
"#;

    fn run_fake(mode: &str, stale: bool) -> (Result<()>, Record, bool) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::for_test(dir.path()).unwrap();
        let plan: TransactionPlan =
            serde_json::from_str(include_str!("../../tests/fixtures/native-plan.json")).unwrap();
        let mut record = Record::new(plan.clone()).unwrap();
        record.set_status(Status::Resolving);
        store.save(&record).unwrap();
        let mut actual = plan;
        if stale {
            actual.system_fingerprint = "d".repeat(64);
        }
        let marker = dir.path().join("committed");
        let mut command = Command::new("/usr/bin/python3");
        command
            .args(["-I", "-c", FAKE_NATIVE])
            .arg(serde_json::to_string(&actual).unwrap())
            .arg(&marker)
            .arg(dir.path().join(format!("{}.json", record.id)))
            .arg(mode);
        let mut session = Session::start(
            command,
            &record.plan.request,
            true,
            store.log(&record.id).unwrap(),
        )
        .unwrap();
        let outcome = drive_apply(&store, &mut record, &mut session, true);
        drop(session);
        let committed = marker.exists();
        (outcome, record, committed)
    }

    #[test]
    fn incomplete_bridge_message_times_out_before_commit() {
        let plan: TransactionPlan =
            serde_json::from_str(include_str!("../../tests/fixtures/native-plan.json")).unwrap();
        let mut command = Command::new("/usr/bin/python3");
        command.args([
            "-I",
            "-c",
            "import sys,time; sys.stdin.readline(); print('{', end='', flush=True); time.sleep(.3)",
        ]);
        let mut session =
            Session::start(command, &plan.request, false, tempfile::tempfile().unwrap()).unwrap();
        session.pre_commit_timeout = Duration::from_millis(80);
        let error = session.next().unwrap_err();
        assert_eq!(
            error.downcast_ref::<Failure>().unwrap().code,
            "native_bridge_timeout"
        );
        assert!(!session.commit_started);
    }

    #[test]
    fn changed_native_state_never_receives_execution_approval() {
        let (outcome, record, committed) = run_fake("success", true);
        assert_eq!(
            outcome.unwrap_err().downcast_ref::<Failure>().unwrap().code,
            "stale_plan"
        );
        assert_ne!(record.status, Status::Committing);
        assert!(!committed);
    }

    #[test]
    fn native_commit_requires_a_persisted_checkpoint_and_successful_exit() {
        let (outcome, record, committed) = run_fake("success", false);
        outcome.unwrap();
        assert!(committed);
        assert_eq!(record.status, Status::Completed);
    }

    #[test]
    fn missing_completion_after_commit_requires_uncertain_recovery() {
        let (outcome, mut record, committed) = run_fake("crash", false);
        assert!(outcome.is_err());
        assert!(committed);
        assert_eq!(record.status, Status::Committing);
        record.owner.boot_id = "previous-boot".into();
        record.recover().unwrap();
        assert_eq!(record.status, Status::Uncertain);
        assert!(!record.status.can_apply());
    }

    #[test]
    fn a_late_helper_error_cannot_make_a_committed_plan_replayable() {
        let (outcome, mut record, committed) = run_fake("error_after_commit", false);
        assert!(outcome.is_err());
        assert!(committed);
        assert_eq!(record.status, Status::Committing);
        record.owner.boot_id = "previous-boot".into();
        record.recover().unwrap();
        assert_eq!(record.status, Status::Uncertain);
        assert!(!record.status.can_apply());
    }

    #[test]
    fn out_of_order_native_events_cannot_start_commit() {
        let (outcome, _, committed) = run_fake("skip", false);
        assert!(outcome.is_err());
        assert!(!committed);
    }

    #[test]
    fn checkpoints_cannot_skip_verification_or_reenter_commit() {
        assert!(checkpoint(Status::AwaitingConfirmation, "committing").is_err());
        assert!(checkpoint(Status::Downloading, "committing").is_err());
        assert!(checkpoint(Status::Committing, "committing").is_err());
        assert_eq!(
            checkpoint(Status::Verifying, "committing").unwrap(),
            Status::Committing
        );
    }
}
