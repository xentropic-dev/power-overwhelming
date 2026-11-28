use crate::{
    cgroup::{Scope, WorkerScopes},
    ownership::{Owner as ProcessOwner, Stop},
    persistence::state_directory,
    theme::Scheme,
    wire::{MetadataField, Response, SessionMetadata},
};
use anyhow::{Context, Result};
use application::{
    Labels, Ownership, SessionOptions, TerminalRuntime, agents::AgentProfileRegistry,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use domain::{
    agent::{AgentProfile, Injection},
    session::{Agent, Geometry, Session},
    talk::{Activity, HookState},
};
use ghostty_vt::{
    Terminal,
    fmt::{Format, Formatter, FormatterOptions},
    screen::Screen,
    snapshot,
    terminal::{Event, Mode, Options},
};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, Permissions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

pub(crate) type ActiveScheme = Arc<RwLock<&'static Scheme>>;
/// Reports a session's exit with its detail, and whether everything it started has
/// exited. An incomplete end leaves processes that a later reclaim must end.
type ExitHandler = Arc<dyn Fn(&str, &str, bool) + Send + Sync>;
type ModelChanged = Arc<dyn Fn(&str, &Agent, Option<&str>) -> Result<()> + Send + Sync>;
/// Saves the task and model an agent session reported.
type LabelsChanged = Arc<dyn Fn(&str, &Labels) -> Result<()> + Send + Sync>;
/// Saves a session's foreground agent, its conversation and the shell's directory, and
/// with labels, that agent's labels in the same write.
type ForegroundChanged = Arc<
    dyn Fn(&str, &Agent, Option<&str>, Option<&Path>, Option<&Labels>) -> Result<()> + Send + Sync,
>;
/// A coding agent process left a shell session's foreground.
type ForegroundLeft = Arc<dyn Fn(&str, &Agent) + Send + Sync>;
/// How long a request waits for its terminal to resolve the foreground process.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(2);

/// How often a shell session's working directory is checked for a restore.
const CWD_INTERVAL: Duration = Duration::from_secs(3);
/// How long the agent that owns a shell session's saved state may be out of the
/// foreground before its conversation and labels are forgotten. A reboot kills the
/// agent before the daemon, and this keeps them until the shutdown flush.
const CLEAR_DELAY: Duration = Duration::from_secs(3);
/// An agent restored with resume arguments that exits this soon after launch had
/// nothing to resume, so it is started once more with its fallback arguments.
const RESUME_WINDOW: Duration = Duration::from_secs(5);
/// How often a foreground jcode's session files are read for its current model.
const MODEL_POLL: Duration = Duration::from_secs(2);
/// Written to the terminal when a failed resume starts a new conversation.
const RESUME_NOTICE: &str =
    "\r\n\x1b[2m── could not resume, started a new conversation ──\x1b[0m\r\n";
/// How long the end of a shell's output may trail its exit.
const OUTPUT_DRAIN: Duration = Duration::from_millis(150);
/// How long an agent session's exit waits before it is reported. A reboot signals
/// the agents and the daemon at once, and the wait lets shutdown begin first, so a
/// session that will be restored is not reported as ended.
const AGENT_EXIT_GRACE: Duration = Duration::from_secs(1);
/// How long an ended session's processes have to exit after SIGTERM before they
/// are killed.
const END_GRACE: Duration = Duration::from_secs(3);
/// How long a restarted daemon waits for what an earlier one left of a session to
/// end after `cgroup.kill`.
const RECLAIM_TIMEOUT: Duration = Duration::from_secs(10);

pub struct PtyRuntime {
    pub socket: PathBuf,
    pub scheme: ActiveScheme,
    pub on_exit: ExitHandler,
    pub on_model_changed: ModelChanged,
    pub on_foreground_changed: ForegroundChanged,
    pub on_labels_changed: LabelsChanged,
    pub on_foreground_left: ForegroundLeft,
    /// Set on daemon shutdown. Exits are then not reported and foreground state
    /// is only saved by an explicit flush, so a reboot cannot erase what a restore needs.
    pub shutting_down: Arc<AtomicBool>,
    pub profiles: Arc<dyn AgentProfileRegistry>,
    /// Starts each launch in its own systemd user scope, so its cgroup owns every
    /// process it starts. `None` falls back to process discovery.
    pub scopes: Option<Arc<WorkerScopes>>,
    pub(crate) talk_wake: SyncSender<()>,
}

struct Lifecycle {
    /// Set when the teardown could not end everything the session started.
    incomplete: AtomicBool,
    input: Mutex<TerminalInput>,
    talk_wake: SyncSender<()>,
    running: AtomicBool,
    session: String,
    /// The fallback reaper the current launch runs under, which adopts whatever the
    /// program detaches. None with cgroup ownership, where the scope holds it instead.
    reaper: Mutex<Option<u32>>,
    on_exit: ExitHandler,
    foreground: Mutex<Foreground>,
    on_model_changed: ModelChanged,
    on_foreground_changed: ForegroundChanged,
    on_labels_changed: LabelsChanged,
    on_foreground_left: ForegroundLeft,
    shutting_down: Arc<AtomicBool>,
}

#[derive(Default)]
struct TerminalInput {
    activity: Activity,
    writer: Option<SyncSender<Vec<u8>>>,
}

struct Foreground {
    agent: Agent,
    model: Option<String>,
}

impl Lifecycle {
    /// Output never changes the reported turn state. A repaint after a ready report only
    /// delays delivery for providers that need output quiet.
    fn record_output(&self) {
        let mut input = self.input.lock().unwrap();
        let state = &mut input.activity;
        let now = crate::talk_adapter::now_ms();
        state.last_output = now;
        state.active_since = now;
        state.revision = state.revision.wrapping_add(1);
    }

    fn notify_exit(&self, detail: &str) {
        if self.running.swap(false, Ordering::AcqRel) {
            self.input.lock().unwrap().writer.take();
            if !self.shutting_down.load(Ordering::Acquire) {
                let complete = !self.incomplete.load(Ordering::Acquire);
                (self.on_exit)(&self.session, detail, complete);
            }
        }
    }

    /// Saves foreground state. Only a shutdown flush saves once shutdown has begun.
    fn record_foreground(
        &self,
        agent: &Agent,
        conversation: Option<&str>,
        cwd: Option<&Path>,
        labels: Option<&Labels>,
        flush: bool,
    ) {
        if !flush && self.shutting_down.load(Ordering::Acquire) {
            return;
        }
        if let Err(error) =
            (self.on_foreground_changed)(&self.session, agent, conversation, cwd, labels)
        {
            eprintln!(
                "Could not save foreground state for {}. {error:#}",
                self.session
            );
        }
    }

    /// Saves an agent session's reported labels. Shutdown kills the agents, which clears
    /// their labels, so nothing is saved once it has begun.
    fn record_labels(&self, labels: &Labels) {
        if self.shutting_down.load(Ordering::Acquire) {
            return;
        }
        if let Err(error) = (self.on_labels_changed)(&self.session, labels) {
            eprintln!("Could not save labels for {}. {error:#}", self.session);
        }
    }

    fn set_model(&self, agent: &Agent, model: Option<String>) -> Result<()> {
        let previous = std::mem::replace(&mut self.foreground.lock().unwrap().model, model.clone());
        // Registration takes the DAG lock before reading the live model. Release the
        // model lock before writing to the DAG so either operation can finish first.
        if let Err(error) = (self.on_model_changed)(&self.session, agent, model.as_deref()) {
            self.foreground.lock().unwrap().model = previous;
            return Err(error);
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Handle {
    commands: SyncSender<Command>,
    lifecycle: Arc<Lifecycle>,
    /// Reaches the thread that owns the processes directly, so an end never waits
    /// for the actor.
    stop: Arc<Stop>,
}

impl Handle {
    pub fn is_running(&self) -> bool {
        self.lifecycle.running.load(Ordering::Acquire)
    }

    pub fn send(&self, command: Command) -> Result<(), mpsc::SendError<Command>> {
        self.commands.send(command)
    }

    /// Pauses or resumes every process the session owns. The thread that owns them
    /// applies it, to a relaunched process too.
    pub fn set_paused(&self, paused: bool) {
        self.stop.set_paused(paused);
    }

    pub(crate) fn activity(&self) -> Activity {
        self.lifecycle.input.lock().unwrap().activity
    }

    pub(crate) fn report_turn(&self, hook: HookState, ready_only: bool) {
        let mut input = self.lifecycle.input.lock().unwrap();
        let now = crate::talk_adapter::now_ms();
        let state = &mut input.activity;
        state.ready_only |= ready_only;
        state.hook = hook;
        state.reported_at = now;
        if hook == HookState::Ready {
            state.awaiting_turn_end = false;
        }
        if hook == HookState::Busy {
            state.active_since = now;
        }
        state.revision = state.revision.wrapping_add(1);
        let _ = self.lifecycle.talk_wake.try_send(());
    }

    pub(crate) fn input(&self, bytes: Vec<u8>, notice: Option<Activity>) -> Result<bool> {
        let mut input = self.lifecycle.input.lock().unwrap();
        if notice.is_some_and(|expected| expected != input.activity)
            || !self.is_running()
            || self.lifecycle.shutting_down.load(Ordering::Acquire)
        {
            return Ok(false);
        }
        let Some(writer) = &input.writer else {
            return Ok(false);
        };
        match writer.try_send(bytes) {
            Ok(()) => {}
            Err(mpsc::TrySendError::Full(_)) if notice.is_some() => return Ok(false),
            Err(error) => return Err(error.into()),
        }
        let now = crate::talk_adapter::now_ms();
        let state = &mut input.activity;
        state.active_since = now;
        if notice.is_some() {
            state.last_notice = now;
            // A notice submits a prompt, so a provider that reports turn starts is busy
            // until it reports again. A notify-only provider reports only the turn's end.
            if state.ready_only {
                state.awaiting_turn_end = true;
            } else if state.hook == HookState::Ready {
                state.hook = HookState::Busy;
                state.reported_at = now;
            }
        } else {
            // User keystrokes may be navigation or a draft. They delay delivery until the
            // user pauses but never make the turn busy.
            state.last_input = now;
        }
        state.revision = state.revision.wrapping_add(1);
        let _ = self.lifecycle.talk_wake.try_send(());
        Ok(true)
    }

    pub(crate) fn refresh_theme(&self) {
        // A full queue already guarantees another actor iteration.
        let _ = self.commands.try_send(Command::RefreshTheme);
    }
}

impl TerminalRuntime for PtyRuntime {
    type Handle = Handle;

    fn start(
        &self,
        session: &Session,
        options: SessionOptions,
        profile: Option<&AgentProfile>,
    ) -> Result<Self::Handle> {
        launch(self, session, options, profile)
    }

    fn is_running(&self, handle: &Self::Handle) -> bool {
        handle.is_running()
    }

    /// Starts the teardown without waiting on the actor, which may be blocked on a
    /// session store write. The actor learns of the end from `stop` if its queue is
    /// full.
    fn end(&self, handle: Self::Handle) -> Result<()> {
        handle.stop.request();
        match handle.commands.try_send(Command::End) {
            Ok(()) | Err(mpsc::TrySendError::Full(_)) => Ok(()),
            Err(mpsc::TrySendError::Disconnected(_)) => {
                anyhow::bail!("Terminal session has already ended")
            }
        }
    }

    fn pause(&self, handle: &Self::Handle, paused: bool) -> Result<()> {
        handle.set_paused(paused);
        Ok(())
    }

    /// The session's ownership boundary first: its recorded cgroups, or descent from its
    /// fallback reaper. Then the terminal's ancestry. A terminal that does not
    /// answer, or a ledger that cannot be read, leaves it unknown.
    fn owns_process(&self, handle: &Self::Handle, pid: u32) -> Ownership {
        let session = &handle.lifecycle.session;
        let Ok(scopes) = state_directory().and_then(|state| crate::owned::scopes(&state, session))
        else {
            return Ownership::Unknown;
        };
        let reaper = *handle.lifecycle.reaper.lock().unwrap();
        match crate::membership::boundary(pid, &scopes, reaper) {
            Ownership::NotOwned => {}
            found => return found,
        }
        let (reply, answer) = mpsc::sync_channel(1);
        if handle.send(Command::Owns { pid, reply }).is_err() {
            return Ownership::Unknown;
        }
        match answer.recv_timeout(std::time::Duration::from_secs(3)) {
            Ok(true) => Ownership::Owned,
            // The session's mark proves nothing, since anyone can set it, but a process
            // that carries it is not confirmed outside either.
            Ok(false) => crate::membership::marked_for(pid, session),
            Err(_) => Ownership::Unknown,
        }
    }

    fn marked_process(&self, pid: u32) -> Ownership {
        crate::membership::marked(pid)
    }

    /// Ends what any earlier launch of `session` left, whichever backend started it:
    /// the scopes its ledger records, wherever they are, the scopes of this daemon's
    /// slice, and fallback reapers, so a daemon that restarts with or without cgroup
    /// ownership still finds what the earlier one started. Anything that cannot be
    /// verified gone is an error, which defers the session.
    fn reclaim(&self, session: &str) -> Result<()> {
        let state = state_directory()?;
        let recorded = crate::owned::scopes(&state, session)?;
        let mut ended = crate::cgroup::reclaim_paths(&recorded, RECLAIM_TIMEOUT)?;
        if let Some(scopes) = &self.scopes {
            ended += scopes.reclaim(session, RECLAIM_TIMEOUT)?;
        }
        ended += crate::reaper::reclaim(&format!("POWER_SESSION={session}"), RECLAIM_TIMEOUT)?;
        if ended > 0 {
            eprintln!(
                "Ended {ended} scope(s) or reaper(s) an earlier daemon left for session {session}."
            );
        }
        crate::owned::forget(&state, session)
    }

    fn agent(&self, handle: &Self::Handle) -> Option<Agent> {
        Some(handle.lifecycle.foreground.lock().unwrap().agent.clone())
    }

    fn model(&self, handle: &Self::Handle, agent: &Agent) -> Option<String> {
        let foreground = handle.lifecycle.foreground.lock().unwrap();
        if foreground.agent == *agent {
            foreground.model.clone()
        } else {
            None
        }
    }

    /// Asks the terminal to recheck its foreground process now. The periodic check runs
    /// every 500 ms, so a coding agent that sends at once on launch would otherwise still
    /// look like the shell.
    fn resolve_agent(&self, handle: &Self::Handle) -> Option<Agent> {
        let (reply, answer) = mpsc::sync_channel(1);
        handle.send(Command::ResolveForeground(reply)).ok()?;
        answer.recv_timeout(RESOLVE_TIMEOUT).ok()
    }
}

pub enum Command {
    RefreshTheme,
    Attach(SyncSender<Response>),
    Resize(Geometry),
    WorkingDirectory(SyncSender<Option<PathBuf>>),
    SetMetadata {
        pid: u32,
        field: MetadataField,
        value: Option<String>,
        reply: SyncSender<Result<bool>>,
    },
    /// An agent wrapper in this shell session reports the agent it starts, with the
    /// conversation when it knows it. The wrapper's process becomes the agent.
    SetConversation {
        pid: u32,
        agent: Agent,
        conversation: Option<String>,
        /// The agent starts fresh in place of a failed resume.
        fresh: bool,
        /// The agent resumes `conversation` rather than starting it.
        resumed: bool,
        reply: SyncSender<bool>,
    },
    Output(Vec<u8>),
    /// A failed resume was replaced by a fresh agent process with this PID.
    /// A failed resume's fresh start: its PID and the model it was started with.
    Relaunched(Option<u32>, Option<String>),
    /// Recheck which agent owns the foreground of a shell session.
    Poll,
    /// Recheck the foreground now and reply with the agent that owns it.
    ResolveForeground(SyncSender<Agent>),
    /// Whether process `pid` runs inside this session: the session's own process or one
    /// of its descendants.
    Owns {
        pid: u32,
        reply: SyncSender<bool>,
    },
    OutputClosed,
    ProcessExited(String),
    /// Save pending scrollback and foreground state, then acknowledge after the attempt.
    FlushScrollback(SyncSender<()>),
    End,
}

fn launch(
    runtime: &PtyRuntime,
    session: &Session,
    options: SessionOptions,
    profile: Option<&AgentProfile>,
) -> Result<Handle> {
    let geometry = Geometry::default();
    let pair = native_pty_system().openpty(pty_size(geometry))?;
    // A shell shows its saved model only once its agent is back, so only an agent
    // session seeds the live model here.
    let model = if profile.is_some() {
        launch_model(&session.agent, &options.args, &options.labels)
    } else {
        requested_model(&session.agent, &options.args)
    };
    let cwd = options
        .cwd
        .clone()
        .unwrap_or_else(|| session.worktree.clone());
    let mut conversation = None;
    let mut ready_only = false;
    // No process of this session runs now, so a server still listening on one of its
    // earlier launch sockets is an orphan of a previous daemon.
    crate::agent_socket::reclaim(&session.id, &runtime.socket);
    let installed = crate::skill_install::LocalInstalledSkills(&session.worktree);
    // Profiles that take no prompt argument get the initial prompt typed with their
    // instructions instead.
    let typed = match profile {
        Some(profile) => crate::shell::first_message(
            profile,
            &options.args,
            options.initial_prompt.as_deref(),
            &installed,
        )?,
        None => None,
    };
    let mut process = if let Some(profile) = profile {
        let (command, id, notify_only) = agent_command(profile, &cwd, &options.args)?;
        ready_only = notify_only;
        conversation = id;
        command
    } else if let Some((program, args)) = options.args.split_first() {
        let mut command = CommandBuilder::new(program);
        command.args(args);
        command
    } else {
        CommandBuilder::new(std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into()))
    };
    if let Some(prompt) = &options.initial_prompt
        && profile.is_none_or(|profile| profile.injection != Injection::FirstMessage)
    {
        process.arg(prompt);
    }
    let server = configure(&mut process, runtime, session, &options, &cwd, profile);
    // Without cgroups, a subreaper adopts whatever the program starts, so its exit
    // still means the whole tree has gone.
    let reaper = match &runtime.scopes {
        Some(_) => None,
        None => Some(std::env::current_exe().context("Find the reaper")?),
    };
    let contain = |command: &mut CommandBuilder| {
        if let Some(reaper) = &reaper {
            crate::reaper::wrap(command, reaper)?;
        }
        runtime
            .scopes
            .as_ref()
            .map(|scopes| scopes.wrap(command, &session.id))
            .transpose()
    };
    // Recorded before the launch, so a restart in either mode finds the scope.
    let record = |scope: &Option<Scope>| -> Result<()> {
        if let Some(scope) = scope {
            crate::owned::record(&state_directory()?, &session.id, scope.path())?;
        }
        Ok(())
    };
    let scope = contain(&mut process)?;
    record(&scope)?;
    // The fresh start never repeats the initial prompt.
    let fallback = match (profile, &options.fallback_args) {
        (Some(profile), Some(args)) => {
            let (mut command, conversation, _) = agent_command(profile, &cwd, args)?;
            // The fresh start gets its own server socket.
            configure(
                &mut command,
                runtime,
                session,
                &options,
                &cwd,
                profile.into(),
            );
            let scope = contain(&mut command)?;
            record(&scope)?;
            let typed = crate::shell::first_message(profile, args, None, &installed)?;
            let model = requested_model(&session.agent, args);
            Some((command, scope, conversation, typed, model))
        }
        _ => None,
    };

    let mut reader = pair.master.try_clone_reader()?;
    let mut writer = pair.master.take_writer()?;
    let process = pair.slave.spawn_command(process)?;
    let reaped = reaper.is_some();
    // The terminal follows the program, not the reaper that runs it.
    let pid = process.process_id().map(|pid| {
        if reaped {
            crate::reaper::program_of(pid)
        } else {
            pid
        }
    });
    let started_at = crate::talk_adapter::now_ms();
    let (write_tx, write_rx) = mpsc::sync_channel::<Vec<u8>>(128);
    let lifecycle = Arc::new(Lifecycle {
        incomplete: AtomicBool::new(false),
        input: Mutex::new(TerminalInput {
            activity: Activity {
                last_output: started_at,
                active_since: started_at,
                ready_only,
                // The initial prompt (including a restore continuation) starts a turn.
                awaiting_turn_end: ready_only && options.initial_prompt.is_some(),
                ..Activity::default()
            },
            writer: Some(write_tx.clone()),
        }),
        talk_wake: runtime.talk_wake.clone(),
        running: AtomicBool::new(true),
        session: session.id.clone(),
        reaper: Mutex::new(process.process_id().filter(|_| reaped)),
        on_exit: runtime.on_exit.clone(),
        foreground: Mutex::new(Foreground {
            agent: session.agent.clone(),
            model,
        }),
        on_model_changed: runtime.on_model_changed.clone(),
        on_foreground_changed: runtime.on_foreground_changed.clone(),
        on_labels_changed: runtime.on_labels_changed.clone(),
        on_foreground_left: runtime.on_foreground_left.clone(),
        shutting_down: runtime.shutting_down.clone(),
    });
    // A relaunch needs the slave, which also keeps the reader from seeing EOF between
    // the two processes.
    let (relaunch, fresh_model) = match fallback {
        Some((command, scope, conversation, fresh_typed, model)) => (
            Some(Relaunch {
                command,
                scope,
                conversation,
                stale_server: server,
                slave: pair.slave,
                deadline: Instant::now() + RESUME_WINDOW,
                typed: fresh_typed.as_deref().map(crate::shell::typed_message),
            }),
            model,
        ),
        None => {
            drop(pair.slave);
            (None, None)
        }
    };
    // A resume that fails exits without reading its input, which would then reach the
    // fresh start. Hold the message until the resume has outlived its window.
    let mut typed = typed.as_deref().map(crate::shell::typed_message);
    if conversation.is_some() {
        lifecycle.record_foreground(&session.agent, conversation.as_deref(), None, None, false);
    }

    let (tx, rx) = mpsc::sync_channel(128);
    let input_ready = Arc::new(InputReady::default());
    let typist = {
        let input_ready = input_ready.clone();
        let writer = write_tx.clone();
        move |input: Vec<u8>, seen: u64| {
            let input_ready = input_ready.clone();
            let writer = writer.clone();
            thread::spawn(move || {
                input_ready.wait_beyond(seen, INPUT_READY_TIMEOUT);
                let _ = writer.send(input);
            });
        }
    };
    if relaunch.is_none()
        && let Some(input) = typed.take()
    {
        typist(input, 0);
    }
    thread::spawn(move || {
        for bytes in write_rx {
            if writer.write_all(&bytes).is_err() {
                break;
            }
        }
    });

    let reader_tx = tx.clone();
    let output_lifecycle = lifecycle.clone();
    let reader_ready = input_ready.clone();
    thread::spawn(move || {
        let mut buffer = [0; 16 * 1024];
        let mut tail = Vec::new();
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    output_lifecycle.record_output();
                    reader_ready.observe(&mut tail, &buffer[..count]);
                    if reader_tx
                        .send(Command::Output(buffer[..count].to_vec()))
                        .is_err()
                    {
                        break;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let _ = reader_tx.send(Command::OutputClosed);
    });
    let waiter_tx = tx.clone();
    let stop = Arc::new(Stop::default());
    let waiter_stop = stop.clone();
    let gone = Arc::new(TreeGone::default());
    let waiter_gone = gone.clone();
    let waiter_lifecycle = lifecycle.clone();
    let launched = session.agent.clone();
    let owner = format!("POWER_SESSION={}", session.id);
    thread::spawn(move || {
        // Even a panicking waiter releases whoever waits for the tree.
        let gone_guard = SetOnDrop(waiter_gone);
        let result = wait_process(
            process,
            scope,
            reaped,
            Some(owner),
            relaunch,
            PendingInput {
                held: typed,
                ready: &input_ready,
                send: typist,
            },
            &waiter_stop,
            &waiter_lifecycle.shutting_down,
            |pid, conversation| {
                eprintln!(
                    "Could not resume {}, so it starts a new conversation.",
                    waiter_lifecycle.session
                );
                if reaped {
                    *waiter_lifecycle.reaper.lock().unwrap() = pid;
                }
                let pid = pid.map(|pid| {
                    if reaped {
                        crate::reaper::program_of(pid)
                    } else {
                        pid
                    }
                });
                // A fresh start is a new conversation, so the failed one's conversation
                // and labels are dropped in one write. A fresh start without a preassigned
                // ID clears the rejected one, so a later restore cannot return to it. It is
                // saved before the actor takes the new process, so no report from that
                // process can be overwritten.
                let fresh = Labels {
                    task: None,
                    model: fresh_model.clone(),
                    model_reported: false,
                };
                waiter_lifecycle.record_foreground(
                    &launched,
                    conversation,
                    None,
                    Some(&fresh),
                    false,
                );
                let _ = waiter_tx.send(Command::Output(RESUME_NOTICE.as_bytes().to_vec()));
                let _ = waiter_tx.send(Command::Relaunched(pid, fresh_model));
            },
        );
        let detail = match result {
            Ok((status, Ok(()))) => {
                // Nothing this launch recorded runs any more.
                if let Err(error) = state_directory()
                    .and_then(|state| crate::owned::forget(&state, &waiter_lifecycle.session))
                {
                    eprintln!(
                        "Could not forget the scopes of {}. {error:#}",
                        waiter_lifecycle.session
                    );
                }
                format!("Worker process exited ({status})")
            }
            Ok((status, Err(left))) => {
                waiter_lifecycle.incomplete.store(true, Ordering::Release);
                eprintln!(
                    "Session {} ended incompletely: {left} are still running.",
                    waiter_lifecycle.session
                );
                format!("Worker process exited ({status}), but {left} are still running")
            }
            Err(error) => {
                // Nothing confirmed the end, so a later reclaim must.
                waiter_lifecycle.incomplete.store(true, Ordering::Release);
                format!("Could not wait for worker process ({error})")
            }
        };
        // Before the send, which blocks while an ending actor waits for this.
        drop(gone_guard);
        let _ = waiter_tx.send(Command::ProcessExited(detail));
    });
    // Shells poll for foreground changes. A jcode session polls for its model, which jcode
    // records only in its own session files.
    if session.agent == Agent::Shell || session.agent.as_str() == "jcode" {
        let poll_tx = tx.clone();
        let lifecycle = lifecycle.clone();
        thread::spawn(move || {
            while lifecycle.running.load(Ordering::Acquire) && poll_tx.send(Command::Poll).is_ok() {
                thread::sleep(Duration::from_millis(500));
            }
        });
    }
    let launched_agent = session.agent.clone();
    let labels = options.labels.clone();
    // A restored shell keeps the saved labels for the agent it resumes.
    let restored = options.resume.as_ref().map(|resume| Owner {
        identity: Identity {
            agent: Agent::Coding(resume.program.clone().into()),
            conversation: resume.conversation.clone(),
        },
        labels: options.labels.clone(),
    });
    let actor_lifecycle = lifecycle.clone();
    let active_scheme = runtime.scheme.clone();
    let profiles = runtime.profiles.clone();
    let actor_stop = stop.clone();
    thread::spawn(move || {
        let result = terminal_actor(
            rx,
            write_tx,
            pair.master,
            geometry,
            pid,
            launched_agent,
            ActorEnv {
                lifecycle: &actor_lifecycle,
                active_scheme,
                profiles: profiles.as_ref(),
                cwd,
                initial_task: options.initial_task,
                labels,
                restored,
                teardown: Teardown(actor_stop),
                gone: &gone,
            },
        );
        if actor_lifecycle.running.load(Ordering::Acquire) {
            // Report the exit only once the process tree is gone, so an exited agent
            // never has live processes.
            gone.wait();
            let detail = match result {
                Ok(detail) => detail.unwrap_or_else(|| "Terminal session ended".into()),
                Err(error) => {
                    eprintln!("Terminal session failed. {error:#}");
                    format!("Terminal session failed ({error:#})")
                }
            };
            actor_lifecycle.notify_exit(&detail);
        }
    });
    Ok(Handle {
        commands: tx,
        lifecycle,
        stop,
    })
}

/// The agent binary with Power's instructions, any pinned conversation ID, and `args`.
fn agent_command(
    profile: &AgentProfile,
    worktree: &Path,
    args: &[OsString],
) -> Result<(CommandBuilder, Option<String>, bool)> {
    let mut command = CommandBuilder::new(&profile.command);
    let installed = crate::skill_install::LocalInstalledSkills(worktree);
    command.args(crate::shell::instruction_args(profile, args, &installed)?);
    let (callbacks, ready_only) = crate::shell::launch_callbacks(profile, args, worktree);
    command.args(callbacks);
    let launch = crate::shell::assign_conversation(profile, args).unwrap_or_default();
    command.args(launch.args);
    command.args(args);
    Ok((command, launch.conversation, ready_only))
}

/// Sets the environment and directory every process in a Power terminal starts with.
fn configure(
    process: &mut CommandBuilder,
    runtime: &PtyRuntime,
    session: &Session,
    options: &SessionOptions,
    cwd: &Path,
    profile: Option<&AgentProfile>,
) -> Option<PathBuf> {
    let (env, server) = profile
        .map(|profile| crate::shell::profile_env(profile, &session.id, &runtime.socket))
        .unwrap_or_default();
    // A conversation ID the daemon inherited (say, from the jcode that started it) is
    // not this session's. Left in place, the launched process would report it, and a
    // restore would resume a conversation that belongs to someone else.
    for name in runtime
        .profiles
        .profiles()
        .iter()
        .filter_map(|profile| profile.conversation_env.as_deref())
    {
        process.env_remove(name);
    }
    for (name, value) in env {
        process.env(name, value);
    }
    for (name, value) in &options.env {
        match value {
            Some(value) => process.env(name, value),
            None => process.env_remove(name),
        }
    }
    if let Some(resume) = &options.resume {
        process.env("POWER_RESUME", crate::shell::resume_command(resume));
    }
    process.cwd(cwd);
    process.env("TERM", "xterm-256color");
    process.env("COLORTERM", "truecolor");
    process.env("POWER_SESSION", &session.id);
    process.env("POWER_SOCKET", &runtime.socket);
    process.env_remove("TMUX");
    if let Ok(executable) = std::env::current_exe()
        && let Some(dir) = executable.parent()
    {
        process.env("POWER_BIN", &executable);
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        if let Ok(path) = std::env::join_paths(
            std::iter::once(dir.to_owned()).chain(std::env::split_paths(&inherited)),
        ) {
            process.env("PATH", path);
        }
    }
    server
}

type Child = Box<dyn portable_pty::Child + Send + Sync>;

/// A fresh start for an agent launched with resume arguments.
struct Relaunch {
    command: CommandBuilder,
    /// The scope the fresh start runs in, apart from the failed resume's.
    scope: Option<Scope>,
    /// Conversation the fresh start pins, if its profile can assign one.
    conversation: Option<String>,
    /// The failed resume's server socket. Any server it started is stopped first.
    stale_server: Option<PathBuf>,
    slave: Box<dyn portable_pty::SlavePty + Send>,
    /// An exit after this is a normal exit, not a failed resume.
    deadline: Instant,
    /// Input typed into the fresh start once it runs.
    typed: Option<Vec<u8>>,
}

/// Waits for the session's process and owns everything it starts until all of it
/// has exited: its cgroup, or its process tree without one. A `stop` request asks
/// for a teardown, which cancels any relaunch before anything is signalled. If the
/// process exits before the relaunch deadline outside shutdown and teardown, its
/// fresh start replaces it once, and `relaunched` gets the new PID and conversation.
/// Either way, everything the process started is ended before it is reaped, so a
/// returned status means the whole tree is gone, unless the second value names
/// processes the fallback could not end.
/// Input held for the first process is sent once it outlives the deadline. A fresh
/// start gets its own input instead.
#[allow(clippy::too_many_arguments)]
fn wait_process(
    mut process: Child,
    scope: Option<Scope>,
    reaped: bool,
    marker: Option<String>,
    mut relaunch: Option<Relaunch>,
    mut input: PendingInput<'_, impl Fn(Vec<u8>, u64)>,
    stop: &Stop,
    shutting_down: &AtomicBool,
    relaunched: impl FnOnce(Option<u32>, Option<&str>),
) -> io::Result<(portable_pty::ExitStatus, Result<(), String>)> {
    let own = |process: &Child, scope: Option<Scope>| {
        process
            .process_id()
            .map(|pid| ProcessOwner::new(pid, scope, reaped, marker.clone()))
    };
    let mut relaunched = Some(relaunched);
    let mut owner = own(&process, scope);
    // Whether the owned tree was last paused. A relaunch starts unpaused.
    let mut paused = false;
    loop {
        let wanted = stop.paused();
        if wanted != paused && !stop.requested() {
            if let Some(owner) = owner.as_mut() {
                let sent = if wanted {
                    owner.pause(marker.as_deref())
                } else {
                    owner.resume(marker.as_deref())
                };
                let action = if wanted { "Paused" } else { "Resumed" };
                eprintln!("{action} {sent} processes of a worker.");
            }
            paused = wanted;
        }
        if stop.requested() {
            // Cancel the fresh start before signalling, so an exit caused by the
            // teardown is never mistaken for a failed resume.
            drop(relaunch.take());
            // A paused tree is never resumed first, which would let it run ordinary
            // work, or report, before it is asked to end. Each backend sends every
            // process SIGTERM and only then SIGCONT, so a stopped process wakes with
            // the end already pending and runs only its handler.
            if paused && let Some(owner) = owner.as_mut() {
                owner.end_paused(marker.as_deref());
            }
            let ended = owner
                .as_mut()
                .map_or(Ok(()), |owner| owner.terminate(END_GRACE));
            if owner
                .as_ref()
                .is_some_and(|owner| !owner.releasable(&ended))
            {
                return Ok((keep_owning(process), ended));
            }
            let _ = process.kill();
            return Ok((process.wait()?, ended));
        }
        let exited = match &owner {
            Some(owner) => owner.root_exited(),
            // Without a PID there is nothing to own, only the process.
            None => process.try_wait()?.is_some(),
        };
        if exited {
            let next = relaunch
                .take()
                .filter(|next| Instant::now() < next.deadline);
            // Anything the process left behind ends before it is reaped.
            let ended = owner
                .as_mut()
                .map_or(Ok(()), |owner| owner.terminate(END_GRACE));
            let status = process.wait()?;
            let Some(next) = next else {
                return Ok((status, ended));
            };
            if let Err(left) = &ended {
                // A fresh start would take over the owner, and its clean exit would
                // then report the session complete while the failed resume's
                // processes still run. Report the incomplete end instead.
                eprintln!("The failed resume left {left} running, so no fresh start runs.");
                return Ok((status, ended));
            }
            // Checked here, after the drain and at the spawn itself, with requests
            // held off until the spawn is done. An end that arrived first wins; one
            // that arrives after ends the fresh process on the next pass.
            input.held = None;
            if let Some(server) = &next.stale_server {
                crate::agent_socket::stop_listeners(server);
                let _ = std::fs::remove_file(server);
            }
            let seen = input.ready.count();
            let held = stop.hold();
            if *held || shutting_down.load(Ordering::Acquire) {
                return Ok((status, ended));
            }
            let spawned = next.slave.spawn_command(next.command);
            drop(held);
            match spawned {
                Ok(child) => {
                    process = child;
                    owner = own(&process, next.scope);
                    paused = false;
                    if let Some(relaunched) = relaunched.take() {
                        relaunched(process.process_id(), next.conversation.as_deref());
                    }
                    if let Some(typed) = next.typed {
                        (input.send)(typed, seen);
                    }
                    continue;
                }
                Err(error) => {
                    eprintln!("Could not start a new conversation. {error:#}");
                    return Ok((status, ended));
                }
            }
        }
        // Past the deadline, release the slave so the reader sees EOF at exit.
        if relaunch
            .as_ref()
            .is_none_or(|next| Instant::now() >= next.deadline)
        {
            relaunch = None;
            if let Some(typed) = input.held.take() {
                (input.send)(typed, 0);
            }
        }
        stop.wait(Duration::from_millis(100), paused);
    }
}

/// Leaves a reaper that has not confirmed its tree is gone running, since it still
/// owns that tree, and reaps it once it exits. A later reclaim ends it through its
/// owner marker. The status stands in for the one it has not reported yet.
fn keep_owning(mut process: Child) -> portable_pty::ExitStatus {
    thread::spawn(move || {
        let _ = process.wait();
    });
    portable_pty::ExitStatus::with_exit_code(1)
}

/// Set once a session's process tree is gone, for everyone who reports its end.
#[derive(Default)]
struct TreeGone {
    gone: Mutex<bool>,
    changed: std::sync::Condvar,
}

impl TreeGone {
    fn set(&self) {
        *self.gone.lock().unwrap() = true;
        self.changed.notify_all();
    }

    fn wait(&self) {
        let mut gone = self.gone.lock().unwrap();
        while !*gone {
            gone = self.changed.wait(gone).unwrap();
        }
    }

    /// Waits like `wait`, discarding whatever arrives on `rx` meanwhile, so no
    /// sender that the end waits for ever blocks on a full queue.
    fn wait_draining<T>(&self, rx: &Receiver<T>) {
        loop {
            while rx.try_recv().is_ok() {}
            let gone = self.gone.lock().unwrap();
            if *gone {
                return;
            }
            let _ = self
                .changed
                .wait_timeout(gone, Duration::from_millis(10))
                .unwrap();
        }
    }
}

struct SetOnDrop(Arc<TreeGone>);

impl Drop for SetOnDrop {
    fn drop(&mut self) {
        self.0.set();
    }
}

/// Asks the waiter to tear the tree down when dropped, which is before the actor
/// closes the PTY, so a hangup exit is never taken for a failed resume.
struct Teardown(Arc<Stop>);

impl Drop for Teardown {
    fn drop(&mut self) {
        self.0.request();
    }
}

/// Input to type into a session's process once it can take it.
struct PendingInput<'a, F: Fn(Vec<u8>, u64)> {
    /// Input for the first process, held while a failed resume could still replace it.
    held: Option<Vec<u8>>,
    ready: &'a InputReady,
    /// Sends input once the [`InputReady`] count exceeds the given value.
    send: F,
}

/// How long typed input waits for the program to enable bracketed paste. A program that
/// never does still gets the input after this.
const INPUT_READY_TIMEOUT: Duration = Duration::from_secs(30);
const ENABLE_BRACKETED_PASTE: &[u8] = b"\x1b[?2004h";

/// Counts how often the program in a terminal enabled bracketed paste. A TUI does that
/// once it has put the terminal in raw mode. Input typed before then goes through the
/// terminal's line discipline, which turns a carriage return (Enter) into a line feed.
#[derive(Default)]
struct InputReady {
    enabled: Mutex<u64>,
    changed: std::sync::Condvar,
}

impl InputReady {
    /// Counts the sequences in `bytes`. `tail` carries the end of the previous read, so a
    /// sequence split across reads still counts once.
    fn observe(&self, tail: &mut Vec<u8>, bytes: &[u8]) {
        tail.extend_from_slice(bytes);
        let found = tail
            .windows(ENABLE_BRACKETED_PASTE.len())
            .filter(|window| *window == ENABLE_BRACKETED_PASTE)
            .count() as u64;
        let keep = tail.len().min(ENABLE_BRACKETED_PASTE.len() - 1);
        tail.drain(..tail.len() - keep);
        if found > 0 {
            *self.enabled.lock().unwrap() += found;
            self.changed.notify_all();
        }
    }

    fn count(&self) -> u64 {
        *self.enabled.lock().unwrap()
    }

    /// Waits until the count exceeds `seen`, or until `timeout` passes.
    fn wait_beyond(&self, seen: u64, timeout: Duration) {
        let enabled = self.enabled.lock().unwrap();
        let _ = self
            .changed
            .wait_timeout_while(enabled, timeout, |enabled| *enabled <= seen);
    }
}

fn pty_size(geometry: Geometry) -> PtySize {
    PtySize {
        rows: geometry.rows,
        cols: geometry.cols,
        pixel_width: geometry.cols.saturating_mul(geometry.cell_width),
        pixel_height: geometry.rows.saturating_mul(geometry.cell_height),
    }
}

struct ActorEnv<'a> {
    lifecycle: &'a Lifecycle,
    active_scheme: ActiveScheme,
    profiles: &'a dyn AgentProfileRegistry,
    /// Directory the session started in.
    cwd: PathBuf,
    initial_task: Option<String>,
    /// Labels saved before a restore.
    labels: Labels,
    /// What a restored shell saved: the agent it resumes and that agent's labels.
    restored: Option<Owner>,
    /// Tears the process tree down once the actor stops, before the PTY closes.
    teardown: Teardown,
    gone: &'a TreeGone,
}

fn terminal_actor(
    rx: Receiver<Command>,
    writer: SyncSender<Vec<u8>>,
    master: Box<dyn portable_pty::MasterPty + Send>,
    mut geometry: Geometry,
    mut shell_pid: Option<u32>,
    launched_agent: Agent,
    env: ActorEnv<'_>,
) -> Result<Option<String>> {
    let ActorEnv {
        lifecycle,
        active_scheme,
        profiles,
        cwd,
        initial_task,
        labels,
        restored,
        teardown,
        gone,
    } = env;
    let mut terminal = Terminal::new(Options {
        cols: geometry.cols,
        rows: geometry.rows,
        max_scrollback: crate::client::SCROLLBACK_MAX_BYTES,
    })?;
    crate::client::limit_scrollback(&mut terminal)?;
    // A snapshot taken while saving an alternate screen may cross a PTY read boundary.
    terminal.set_continuation_max_bytes(CONTINUATION_LIMIT)?;
    let mut scheme = *active_scheme.read().unwrap();
    scheme.apply_to(&mut terminal)?;
    terminal.set_xtversion(Some("Power Overwhelming".into()));
    // The daemon's terminal answers the program's graphics queries and acks.
    crate::kitty::enable(&mut terminal)?;
    terminal.resize(
        geometry.cols,
        geometry.rows,
        geometry.cell_width.into(),
        geometry.cell_height.into(),
    )?;
    let mut scrollback =
        match state_directory().and_then(|dir| Scrollback::new(&dir, &lifecycle.session)) {
            Ok(mut scrollback) => {
                if let Err(error) = scrollback.restore(&mut terminal) {
                    eprintln!(
                        "Could not restore scrollback for {}. {error:#}",
                        lifecycle.session
                    );
                }
                Some(scrollback)
            }
            Err(error) => {
                eprintln!(
                    "Could not open scrollback for {}. {error:#}",
                    lifecycle.session
                );
                None
            }
        };
    let mut clients: Vec<SyncSender<Response>> = Vec::new();
    let mut sequence = 0;
    let mut exited = false;
    // The conversation an agent session last reported, to skip saving repeats.
    let mut reported: Option<String> = None;
    let mut run = if launched_agent == Agent::Shell {
        None
    } else {
        shell_pid.map(|pid| (pid, launched_agent.clone()))
    };
    // A command worker owns its task label even as foreground programs change.
    let command_worker = launched_agent == Agent::Shell && initial_task.is_some();
    // A restored agent session shows its saved labels at once. A restored shell keeps its
    // saved labels until the agent resumed with their conversation is in the foreground.
    let agent_session = launched_agent != Agent::Shell;
    let mut metadata = SessionMetadata {
        task: initial_task.or_else(|| labels.task.clone().filter(|_| agent_session)),
        model: lifecycle.foreground.lock().unwrap().model.clone(),
    };
    let mut model_reported = agent_session && labels.model_reported;

    let mut restore = RestoreState::new(
        launched_agent.clone(),
        cwd,
        restored.filter(|_| !agent_session),
    );
    // When the foreground jcode's session files were last read for its model.
    let mut model_checked: Option<Instant> = None;

    let mut output_closed = false;
    let mut process_exit: Option<PendingExit> = None;
    loop {
        // Give the reader time to deliver the end of the transcript. A descendant may keep
        // the slave open after the launched process exits, so EOF is not required forever.
        if process_exit
            .as_ref()
            .is_some_and(|exit| Instant::now() >= exit.due(output_closed))
        {
            let detail = process_exit.take().unwrap().detail;
            lifecycle.notify_exit(&with_terminal_tail(&terminal, detail));
            exited = true;
            lifecycle.foreground.lock().unwrap().model = None;
            clear_metadata(&mut metadata, &mut clients);
            clients.retain(|client| client.try_send(Response::Exit).is_ok());
        }
        let now = Instant::now();
        let save_at = scrollback.as_mut().and_then(|scrollback| {
            if scrollback
                .deadline()
                .is_some_and(|deadline| now >= deadline)
            {
                scrollback.flush(&terminal);
            }
            scrollback.deadline()
        });
        let deadline = save_at
            .into_iter()
            .chain(process_exit.as_ref().map(|exit| exit.due(output_closed)))
            .min();
        let received = match deadline {
            Some(deadline) => rx.recv_timeout(deadline.saturating_duration_since(Instant::now())),
            None => rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
        };
        let command = match received {
            Ok(command) => command,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        // An end that found the queue full is only in `stop`, and it comes first.
        let command = if teardown.0.requested() {
            Command::End
        } else {
            command
        };
        let next = *active_scheme.read().unwrap();
        if !std::ptr::eq(next, scheme) {
            next.apply_to(&mut terminal)?;
            if !exited
                && next.terminal_mode() != scheme.terminal_mode()
                && terminal.mode(Mode::COLOR_SCHEME_REPORT)?
            {
                let mut report = [0; 32];
                let len = next.terminal_mode().encode_report(&mut report)?;
                let _ = writer.try_send(report[..len].to_vec());
            }
            scheme = next;
        }
        if !exited
            && launched_agent == Agent::Shell
            && matches!(
                command,
                Command::Attach(_)
                    | Command::Poll
                    | Command::ResolveForeground(_)
                    | Command::SetMetadata { .. }
                    | Command::SetConversation { .. }
            )
        {
            let current = foreground_agent(
                master
                    .process_group_leader()
                    .and_then(|pid| u32::try_from(pid).ok()),
                shell_pid,
                profiles,
            );
            if current != run {
                let left = std::mem::replace(&mut run, current);
                let current = run
                    .as_ref()
                    .map_or(Agent::Shell, |(_, agent)| agent.clone());
                let initial_model = run
                    .as_ref()
                    .and_then(|(pid, agent)| process_model(*pid, agent));
                // Detection alone never changes what is saved. Only an agent known from a
                // report, its wrapper's start or its own labels, claims the session.
                let claimed = run
                    .as_ref()
                    .and_then(|(pid, agent)| Some((*pid, restore.known(*pid, agent)?)));
                let restored = claimed
                    .as_ref()
                    .and_then(|(pid, identity)| restore.labels_for(*pid, identity));
                let (next, reported) = foreground_labels(
                    command_worker.then(|| metadata.task.clone()).flatten(),
                    restored,
                    initial_model,
                );
                model_reported = reported;
                let initial_model = next.model.clone();
                let previous = std::mem::replace(
                    &mut *lifecycle.foreground.lock().unwrap(),
                    Foreground {
                        agent: current.clone(),
                        model: initial_model.clone(),
                    },
                );
                if previous.agent != current {
                    clients.retain(|client| {
                        client
                            .try_send(Response::Agent {
                                agent: current.clone().into(),
                            })
                            .is_ok()
                    });
                }
                if next != metadata {
                    metadata = next;
                    notify_metadata(&metadata, &mut clients);
                }
                if run.is_none() {
                    let mut input = lifecycle.input.lock().unwrap();
                    input.activity.ready_only = false;
                    input.activity.awaiting_turn_end = false;
                    input.activity.hook = HookState::Unknown;
                    input.activity.revision = input.activity.revision.wrapping_add(1);
                }
                match claimed {
                    Some((pid, identity)) => restore.claim(
                        pid,
                        identity,
                        current_labels(&metadata, model_reported),
                        lifecycle,
                    ),
                    None => restore.foreground_changed(run.as_ref().map(|(pid, _)| *pid)),
                }
                // The process changed, so any identity derived from the old one ends. During
                // a shutdown every process stops at once; the restore retires those.
                if let Some((_, left)) = left
                    && !lifecycle.shutting_down.load(Ordering::Acquire)
                {
                    (lifecycle.on_foreground_left)(&lifecycle.session, &left);
                }
            }
        }
        match command {
            Command::Attach(client) => {
                let data = STANDARD.encode(snapshot::encode(&terminal)?);
                if client
                    .try_send(Response::Snapshot {
                        sequence,
                        data,
                        exited,
                    })
                    .is_ok()
                    && client
                        .try_send(Response::Agent {
                            agent: lifecycle.foreground.lock().unwrap().agent.clone().into(),
                        })
                        .is_ok()
                    && (metadata == SessionMetadata::default()
                        || client
                            .try_send(Response::Metadata {
                                metadata: metadata.clone(),
                            })
                            .is_ok())
                {
                    clients.push(client);
                }
            }
            Command::Resize(next) if next != geometry && !exited => {
                if let Err(error) = master.resize(pty_size(next)) {
                    eprintln!("Could not resize terminal. {error}");
                    continue;
                }
                terminal.resize(
                    next.cols,
                    next.rows,
                    next.cell_width.into(),
                    next.cell_height.into(),
                )?;
                geometry = next;
                sequence += 1;
                clients.retain(|client| {
                    client
                        .try_send(Response::Geometry {
                            sequence,
                            geometry: geometry.into(),
                        })
                        .is_ok()
                });
            }
            Command::Resize(_) => {}
            Command::WorkingDirectory(reply) => {
                let directory = if exited {
                    None
                } else {
                    master
                        .process_group_leader()
                        .and_then(|pid| u32::try_from(pid).ok())
                        .and_then(process_directory)
                        .or_else(|| shell_pid.and_then(process_directory))
                };
                let _ = reply.send(directory);
            }
            Command::SetMetadata {
                pid,
                field,
                value,
                reply,
            } => {
                let result = (|| {
                    let owner = match field {
                        MetadataField::Task if command_worker => {
                            shell_pid.map(|owner| (owner, &launched_agent))
                        }
                        _ => run.as_ref().map(|(owner, agent)| (*owner, agent)),
                    };
                    let Some((owner, agent)) =
                        owner.filter(|(owner, _)| !exited && descends_from(pid, *owner))
                    else {
                        return Ok(false);
                    };
                    let is_model = matches!(field, MetadataField::Model);
                    let field = match field {
                        // The daemon keeps usage reports itself once the caller is checked.
                        MetadataField::Usage => return Ok(true),
                        MetadataField::Task => &mut metadata.task,
                        MetadataField::Model => {
                            if metadata.model != value {
                                lifecycle
                                    .set_model(agent, value.clone())
                                    .context("Could not save agent model")?;
                            }
                            &mut metadata.model
                        }
                    };
                    let changed = *field != value;
                    *field = value;
                    if is_model {
                        model_reported = true;
                    }
                    let labels = current_labels(&metadata, model_reported);
                    if agent_session {
                        restore.set_labels(labels, lifecycle);
                    } else if matches!(agent, Agent::Coding(_)) {
                        // The agent that passed the check owns these labels, under the
                        // conversation its wrapper reported.
                        let identity = restore.known(owner, agent).unwrap_or_else(|| Identity {
                            agent: agent.clone(),
                            conversation: None,
                        });
                        restore.claim(owner, identity, labels, lifecycle);
                    }
                    // Save before anyone sees the report, so a daemon killed right after
                    // it was shown still restores the agent that made it.
                    if changed {
                        notify_metadata(&metadata, &mut clients);
                    }
                    Ok(true)
                })();
                let _ = reply.send(result);
            }
            Command::Output(bytes) => {
                terminal.vt_write(&bytes);
                if let Some(scrollback) = &mut scrollback {
                    scrollback.dirty = true;
                }
                sequence += 1;
                if !clients.is_empty() {
                    let data = STANDARD.encode(&bytes);
                    clients.retain(|client| {
                        client
                            .try_send(Response::Output {
                                sequence,
                                data: data.clone(),
                            })
                            .is_ok()
                    });
                }
            }
            Command::Owns { pid, reply } => {
                let owned = !exited && shell_pid.is_some_and(|root| descends_from(pid, root));
                let _ = reply.send(owned);
            }
            Command::ResolveForeground(reply) => {
                let _ = reply.send(lifecycle.foreground.lock().unwrap().agent.clone());
            }
            Command::Poll => {
                if !exited && launched_agent == Agent::Shell {
                    restore.poll(run.as_ref().map(|(pid, _)| *pid), shell_pid, lifecycle);
                }
                if !exited
                    && let Some((pid, agent)) = run.as_ref()
                    && agent.as_str() == "jcode"
                    && model_checked.is_none_or(|at| at.elapsed() >= MODEL_POLL)
                {
                    model_checked = Some(Instant::now());
                    if let Some(model) = crate::agents::jcode_process_model(*pid)
                        && metadata.model.as_ref() != Some(&model)
                    {
                        match lifecycle.set_model(agent, Some(model.clone())) {
                            Ok(()) => {
                                metadata.model = Some(model);
                                notify_metadata(&metadata, &mut clients);
                            }
                            Err(error) => eprintln!("Could not save agent model. {error:#}"),
                        }
                    }
                }
            }
            Command::SetConversation {
                pid,
                agent,
                conversation,
                fresh,
                resumed,
                reply,
            } => {
                // Only a session's own descendants may name its conversation: a wrapper
                // in a shell session, or a command run by the agent of an agent session.
                let descendant =
                    shell_pid.is_some_and(|root| pid != root && descends_from(pid, root));
                let accepted = !exited
                    && descendant
                    && (launched_agent == Agent::Shell || launched_agent == agent);
                if accepted && launched_agent == Agent::Shell {
                    let identity = Identity {
                        agent,
                        conversation,
                    };
                    if fresh {
                        restore.fresh_start(lifecycle);
                    } else if !resumed {
                        restore.new_conversation(&identity, lifecycle);
                    }
                    restore.started(pid, identity, resumed);
                } else if accepted
                    && let Some(conversation) = conversation
                    && reported.as_ref() != Some(&conversation)
                {
                    lifecycle.record_foreground(&agent, Some(&conversation), None, None, false);
                    reported = Some(conversation);
                }
                let _ = reply.send(accepted);
            }
            Command::RefreshTheme => {}
            Command::OutputClosed => output_closed = true,
            Command::ProcessExited(detail) => {
                process_exit = Some(PendingExit::new(
                    detail,
                    launched_agent == Agent::Shell,
                    Instant::now(),
                ));
            }
            Command::Relaunched(pid, model) => {
                shell_pid = pid;
                // The fresh start never repeats the initial prompt, so no turn is running.
                {
                    let mut input = lifecycle.input.lock().unwrap();
                    input.activity.awaiting_turn_end = false;
                    input.activity.revision = input.activity.revision.wrapping_add(1);
                }
                if launched_agent != Agent::Shell {
                    run = pid.map(|pid| (pid, launched_agent.clone()));
                    // The fresh start is a new conversation and shows none of the failed
                    // one's labels.
                    if metadata.model != model
                        && let Err(error) = lifecycle.set_model(&launched_agent, model.clone())
                    {
                        eprintln!(
                            "Could not save agent model for {}. {error:#}",
                            lifecycle.session
                        );
                    }
                    let fresh = SessionMetadata { task: None, model };
                    model_reported = false;
                    if metadata != fresh {
                        metadata = fresh;
                        notify_metadata(&metadata, &mut clients);
                    }
                    restore.labels = Some(current_labels(&metadata, model_reported));
                }
            }
            Command::FlushScrollback(reply) => {
                if let Some(scrollback) = &mut scrollback {
                    scrollback.flush(&terminal);
                }
                if !exited {
                    restore.flush(shell_pid, lifecycle);
                }
                let _ = reply.send(());
            }
            Command::End => {
                if let Some(scrollback) = &scrollback
                    && let Err(error) = scrollback.remove()
                {
                    eprintln!(
                        "Could not remove scrollback for {}. {error:#}",
                        lifecycle.session
                    );
                }
                if !exited {
                    // Ending a session ends everything it started, not only its root:
                    // an agent's MCP servers, shells and their background jobs too.
                    // The PTY stays open until the waiter has ended the tree, so the
                    // processes get SIGTERM and its grace before any hangup.
                    drop(teardown);
                    // The waiter may still be sending, such as a relaunch notice, so
                    // the queue keeps draining while the tree ends.
                    gone.wait_draining(&rx);
                    return Ok(Some(with_terminal_tail(
                        &terminal,
                        "Terminal session ended".into(),
                    )));
                }
                break;
            }
        }
        for event in terminal.events() {
            if let Event::PtyWrite(bytes) = event {
                let _ = writer.try_send(bytes);
            }
        }
    }
    Ok(None)
}

/// An exit the actor reports once the end of the output has arrived.
struct PendingExit {
    detail: String,
    /// When the exit may be reported if the output has closed.
    earliest: Instant,
    /// When the exit is reported even if a descendant keeps the output open.
    latest: Instant,
}

impl PendingExit {
    fn new(detail: String, shell: bool, now: Instant) -> Self {
        // Shells report at once. An agent session's exit waits out the grace period,
        // after which [`Lifecycle::notify_exit`] drops it if shutdown has begun.
        let (earliest, latest) = if shell {
            (now, now + OUTPUT_DRAIN)
        } else {
            (now + AGENT_EXIT_GRACE, now + AGENT_EXIT_GRACE)
        };
        Self {
            detail,
            earliest,
            latest,
        }
    }

    fn due(&self, output_closed: bool) -> Instant {
        if output_closed {
            self.earliest
        } else {
            self.latest
        }
    }
}

/// The agent that owns a shell session's saved labels: its kind and its conversation.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Identity {
    agent: Agent,
    conversation: Option<String>,
}

/// What a shell session saves for a restore. The agent, its conversation and its labels
/// change together and are saved in one write, so labels never outlive their agent.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Owner {
    identity: Identity,
    labels: Labels,
}

impl Owner {
    fn shell() -> Self {
        Self {
            identity: Identity {
                agent: Agent::Shell,
                conversation: None,
            },
            labels: Labels::default(),
        }
    }
}

/// What a shell session last saved for a restore.
///
/// The saved state belongs to the agent that last reported: its wrapper announced its
/// start, or it reported labels while it was the active agent. Seeing an agent in the
/// foreground never changes the saved state on its own, so a job that never reported
/// cannot become what a restore resumes.
struct RestoreState {
    shell: bool,
    /// The owner as saved, or as the record of a restored session holds it.
    saved: Owner,
    /// Process of the owner in `saved`, once it has reported in this run.
    owner_pid: Option<u32>,
    /// A restored session's saved owner, until the agent resumed with that conversation
    /// claims its labels.
    restored: Option<Owner>,
    /// Agents whose wrappers reported their start, newest last, and whether each
    /// resumed the conversation it named rather than starting it.
    started: Vec<(u32, Identity, bool)>,
    cwd: Option<PathBuf>,
    cwd_checked: Instant,
    /// When the owner being out of the foreground makes the saved state stale.
    clear_at: Option<Instant>,
    /// Whether this actor has saved anything. Until then, the record of a restored
    /// session keeps the agent it is about to resume.
    touched: bool,
    /// An agent session's labels as this actor last saved them. `None` until the first
    /// save, so a first report matching a dispatch title is still saved.
    labels: Option<Labels>,
}

/// The labels shown once an agent takes the foreground, and whether its model was
/// reported. Labels saved for that agent come back. Otherwise the task is the one a
/// command worker keeps and the model is what the process was started with.
fn foreground_labels(
    kept_task: Option<String>,
    saved: Option<Labels>,
    process_model: Option<String>,
) -> (SessionMetadata, bool) {
    match saved {
        Some(saved) => (
            SessionMetadata {
                model: if saved.model_reported {
                    saved.model
                } else {
                    process_model.or(saved.model)
                },
                task: saved.task,
            },
            saved.model_reported,
        ),
        None => (
            SessionMetadata {
                model: process_model,
                task: kept_task,
            },
            false,
        ),
    }
}

/// The model an agent session starts with. A reported model, even an empty one, wins over
/// the launch flags, which the agent may have overridden since.
fn launch_model(agent: &Agent, args: &[std::ffi::OsString], labels: &Labels) -> Option<String> {
    if labels.model_reported {
        labels.model.clone()
    } else {
        requested_model(agent, args)
    }
}

fn current_labels(metadata: &SessionMetadata, model_reported: bool) -> Labels {
    Labels {
        task: metadata.task.clone(),
        model: metadata.model.clone(),
        model_reported,
    }
}

/// Wrapper starts kept for processes that have not become the active agent yet.
const STARTED_LIMIT: usize = 16;

impl RestoreState {
    fn new(launched: Agent, cwd: PathBuf, restored: Option<Owner>) -> Self {
        let shell = launched == Agent::Shell;
        let saved = match &restored {
            Some(restored) => restored.clone(),
            None if shell => Owner::shell(),
            None => Owner {
                identity: Identity {
                    agent: launched,
                    conversation: None,
                },
                labels: Labels::default(),
            },
        };
        Self {
            shell,
            saved,
            owner_pid: None,
            restored,
            started: Vec::new(),
            cwd: Some(cwd),
            cwd_checked: Instant::now(),
            clear_at: None,
            touched: false,
            labels: None,
        }
    }

    fn save(&mut self, lifecycle: &Lifecycle, flush: bool) {
        self.touched = true;
        lifecycle.record_foreground(
            &self.saved.identity.agent,
            self.saved.identity.conversation.as_deref(),
            self.cwd.as_deref(),
            Some(&self.saved.labels),
            flush,
        );
    }

    fn set_labels(&mut self, labels: Labels, lifecycle: &Lifecycle) {
        if self.labels.as_ref() != Some(&labels) {
            lifecycle.record_labels(&labels);
            self.labels = Some(labels);
        }
    }

    /// Records an agent wrapper's start. The wrapper's process becomes the agent.
    fn started(&mut self, pid: u32, identity: Identity, resumed: bool) {
        self.started
            .retain(|(pid, _, _)| Path::new(&format!("/proc/{pid}")).exists());
        if self.started.len() >= STARTED_LIMIT {
            self.started.remove(0);
        }
        self.started.push((pid, identity, resumed));
    }

    /// The wrapper start of the agent process `pid`, if one reported it.
    fn start_of(&self, pid: u32, agent: &Agent) -> Option<&(u32, Identity, bool)> {
        self.started
            .iter()
            .rev()
            .find(|(start, identity, _)| identity.agent == *agent && descends_from(pid, *start))
    }

    /// The identity a report established for the agent process `pid`: its wrapper's
    /// start, or its own earlier labels.
    fn known(&self, pid: u32, agent: &Agent) -> Option<Identity> {
        self.start_of(pid, agent)
            .map(|(_, identity, _)| identity.clone())
            .or_else(|| {
                (self.owner_pid == Some(pid) && self.saved.identity.agent == *agent)
                    .then(|| self.saved.identity.clone())
            })
    }

    /// Labels saved for the agent `pid` with `identity`: its own, when the owner comes
    /// back, or a restored owner's, when this agent resumed that conversation. An unknown
    /// conversation never matches, since two unknown conversations may differ.
    fn labels_for(&mut self, pid: u32, identity: &Identity) -> Option<Labels> {
        if self.owner_pid == Some(pid) && self.saved.identity == *identity {
            return Some(self.saved.labels.clone());
        }
        identity.conversation.as_ref()?;
        // Only a resume selecting the saved conversation continues it. A launch that
        // assigns the same ID starts a new conversation under it.
        self.start_of(pid, &identity.agent)
            .is_some_and(|(_, _, resumed)| *resumed)
            .then_some(())?;
        self.restored
            .take_if(|restored| restored.identity == *identity)
            .map(|restored| restored.labels)
    }

    /// A restored shell's fallback started a new conversation in place of the failed
    /// resume. Its labels belonged to the failed conversation, so they go, even if the
    /// new one reuses its ID.
    fn fresh_start(&mut self, lifecycle: &Lifecycle) {
        // The failed resume may already have claimed them before it exited.
        if let Some(restored) = self.restored.take()
            && self.saved.identity == restored.identity
        {
            self.owner_pid = None;
            self.clear_at = None;
            self.saved.labels = Labels::default();
            self.save(lifecycle, false);
        }
    }

    /// A wrapper started a new conversation, not a resume. If it reuses the restored
    /// conversation's ID, as a manual `--session-id <id>` can, it is still a different
    /// conversation, so the restored labels go.
    fn new_conversation(&mut self, identity: &Identity, lifecycle: &Lifecycle) {
        if self
            .restored
            .as_ref()
            .is_some_and(|restored| restored.identity == *identity)
        {
            self.fresh_start(lifecycle);
        }
    }

    /// Makes the agent `pid` the owner of the saved state, with its current labels.
    fn claim(&mut self, pid: u32, identity: Identity, labels: Labels, lifecycle: &Lifecycle) {
        self.owner_pid = Some(pid);
        self.clear_at = None;
        let owner = Owner { identity, labels };
        if !self.touched || self.saved != owner {
            self.saved = owner;
            self.save(lifecycle, false);
        }
    }

    /// Starts the grace period when the owner leaves the foreground, and ends it when the
    /// owner is back. Any other process in the foreground leaves the saved state alone.
    fn foreground_changed(&mut self, active: Option<u32>) {
        if self.owner_pid.is_some() && active != self.owner_pid {
            self.clear_at.get_or_insert(Instant::now() + CLEAR_DELAY);
        } else {
            self.clear_at = None;
        }
    }

    fn poll(&mut self, active: Option<u32>, shell_pid: Option<u32>, lifecycle: &Lifecycle) {
        let now = Instant::now();
        if self.clear_at.is_some_and(|at| now >= at) {
            self.clear_at = None;
            if active != self.owner_pid {
                self.owner_pid = None;
                self.saved = Owner::shell();
                self.save(lifecycle, false);
            }
        }
        if now >= self.cwd_checked + CWD_INTERVAL {
            self.cwd_checked = now;
            let cwd = shell_pid.and_then(process_directory);
            if cwd.is_some() && cwd != self.cwd {
                self.cwd = cwd;
                self.save(lifecycle, false);
            }
        }
    }

    fn flush(&mut self, shell_pid: Option<u32>, lifecycle: &Lifecycle) {
        if !self.shell || !self.touched {
            return;
        }
        if let Some(cwd) = shell_pid.and_then(process_directory) {
            self.cwd = Some(cwd);
        }
        self.save(lifecycle, true);
    }
}

const SCROLLBACK_LIMIT: usize = 2 * 1024 * 1024;
const SCROLLBACK_INTERVAL: Duration = Duration::from_secs(30);
const CONTINUATION_LIMIT: usize = 64 * 1024;
const LEAVE_ALT_SCREEN: &[u8] = b"\x1b[?1049l";

struct Scrollback {
    path: PathBuf,
    dirty: bool,
    save_at: Instant,
}

impl Scrollback {
    fn new(state_dir: &Path, session: &str) -> Result<Self> {
        anyhow::ensure!(
            Path::new(session).file_name() == Some(OsStr::new(session)),
            "Invalid scrollback session ID"
        );
        Ok(Self {
            path: state_dir.join("scrollback").join(session),
            dirty: false,
            save_at: Instant::now() + SCROLLBACK_INTERVAL,
        })
    }

    fn restore(&mut self, terminal: &mut Terminal) -> Result<()> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        terminal.vt_write(&bytes);
        terminal.vt_write(b"\x18"); // Cancel a partial VT sequence before writing the separator.
        if terminal.active_screen()? == Screen::Alternate {
            terminal.vt_write(LEAVE_ALT_SCREEN);
        }
        // DECSTR resets modes, margins and the cursor style without clearing the history.
        terminal.vt_write(b"\x1b[!p\x1b]8;;\x1b\\\x1b[0m\r\n\x1b[2m");
        terminal.vt_write("── restored after restart ──".as_bytes());
        terminal.vt_write(b"\x1b[0m\r\n");
        terminal.events().for_each(drop);
        self.dirty = true;
        self.remove()?;
        Ok(())
    }

    fn deadline(&self) -> Option<Instant> {
        self.dirty.then_some(self.save_at)
    }

    fn flush(&mut self, terminal: &Terminal) {
        if !self.dirty {
            return;
        }
        self.save_at = Instant::now() + SCROLLBACK_INTERVAL;
        match format_scrollback(terminal).and_then(|bytes| write_scrollback(&self.path, &bytes)) {
            Ok(()) => self.dirty = false,
            Err(error) => eprintln!(
                "Could not save scrollback at {}. {error:#}",
                self.path.display()
            ),
        }
    }

    fn remove(&self) -> io::Result<()> {
        match fs::remove_file(&self.path) {
            Ok(()) => File::open(self.path.parent().unwrap())?.sync_all(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

fn format_scrollback(terminal: &Terminal) -> Result<Vec<u8>> {
    // VT formatting emits SGR and CRLF. Preserve physical line boundaries so the
    // saved tail can start at a complete row. Omit the old application's modes.
    let options = || {
        FormatterOptions::new()
            .with_format(Format::Vt)
            .with_trim(true)
    };
    let mut bytes = Vec::new();
    if terminal.active_screen()? == Screen::Alternate {
        // The formatter sees only the active screen. Switch a copy so saving
        // the primary history cannot disturb the live TUI or its VT parser.
        let snapshot = snapshot::encode(terminal).context("Encode terminal snapshot")?;
        let mut copy = snapshot::Decoder::from_slice(&snapshot)
            .decode()
            .context("Decode terminal snapshot")?;
        copy.vt_write(b"\x18");
        copy.vt_write(LEAVE_ALT_SCREEN);
        Formatter::new(&copy, options())?.format_to(&mut bytes)?;
        if !bytes.is_empty() {
            bytes.extend_from_slice(b"\r\n");
        }
    }
    Formatter::new(terminal, options())?.format_to(&mut bytes)?;
    Ok(bytes)
}

fn write_scrollback(path: &Path, bytes: &[u8]) -> Result<()> {
    let directory = path.parent().context("Invalid scrollback path")?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)?;
    fs::set_permissions(directory, Permissions::from_mode(0o700))?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary
        .as_file()
        .set_permissions(Permissions::from_mode(0o600))?;
    temporary.write_all(scrollback_tail(bytes))?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    File::open(directory)?.sync_all()?;
    Ok(())
}

fn scrollback_tail(bytes: &[u8]) -> &[u8] {
    if bytes.len() <= SCROLLBACK_LIMIT {
        return bytes;
    }
    // Skip through the first complete CRLF at or past the cap. This avoids
    // starting the replay inside a UTF-8 character or a VT escape sequence.
    let tail = &bytes[bytes.len() - SCROLLBACK_LIMIT - 1..];
    tail.windows(2)
        .position(|pair| pair == b"\r\n")
        .map_or(&[], |newline| &tail[newline + 2..])
}

fn with_terminal_tail(terminal: &Terminal, mut detail: String) -> String {
    if let Ok(mut formatter) = Formatter::new(
        terminal,
        FormatterOptions::new().with_trim(true).with_unwrap(true),
    ) && let Ok(bytes) = formatter.format_alloc()
    {
        let screen = String::from_utf8_lossy(&bytes);
        let lines: Vec<_> = screen
            .lines()
            .rev()
            .filter(|line| !line.trim().is_empty())
            .take(20)
            .collect();
        if !lines.is_empty() {
            detail.push_str("\n\nLast terminal lines:");
            for line in lines.into_iter().rev() {
                detail.push('\n');
                detail.push_str(line);
            }
        }
    }
    detail
}

fn notify_metadata(metadata: &SessionMetadata, clients: &mut Vec<SyncSender<Response>>) {
    clients.retain(|client| {
        client
            .try_send(Response::Metadata {
                metadata: metadata.clone(),
            })
            .is_ok()
    });
}

fn clear_metadata(metadata: &mut SessionMetadata, clients: &mut Vec<SyncSender<Response>>) {
    if std::mem::take(metadata) != SessionMetadata::default() {
        notify_metadata(metadata, clients);
    }
}

fn process_directory(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

/// Finds the agent that owns the foreground job, including one sharing the shell's group.
fn foreground_agent(
    leader: Option<u32>,
    shell: Option<u32>,
    profiles: &dyn AgentProfileRegistry,
) -> Option<(u32, Agent)> {
    let proc = Path::new("/proc");
    if let Some(shell) = shell
        && leader == Some(shell)
    {
        return shell_group_agent(proc, shell, profiles);
    }
    let mut pid = leader;
    for _ in 0..32 {
        let Some(current) = pid.filter(|current| Some(*current) != shell && *current > 1) else {
            break;
        };
        if let Some(agent) = process_agent(&proc.join(current.to_string()), profiles) {
            return Some((current, agent));
        }
        pid = parent_pid(current);
    }
    None
}

/// Shell initialization can start an agent before job control is enabled. Search only
/// the shell's foreground group so a background job cannot own the session's metadata.
fn shell_group_agent(
    proc: &Path,
    shell: u32,
    profiles: &dyn AgentProfileRegistry,
) -> Option<(u32, Agent)> {
    let mut newest = None;
    let mut parents = vec![shell];
    while let Some(parent) = parents.pop() {
        for pid in child_pids(&proc.join(parent.to_string())) {
            let process = proc.join(pid.to_string());
            let Some(started) = group_child_start(&process, parent, shell) else {
                continue;
            };
            parents.push(pid);
            if let Some(agent) = process_agent(&process, profiles)
                && newest.as_ref().is_none_or(|(key, _)| (started, pid) > *key)
            {
                newest = Some(((started, pid), agent));
            }
        }
    }
    newest.map(|((_, pid), agent)| (pid, agent))
}

fn child_pids(process: &Path) -> Vec<u32> {
    let mut children = Vec::new();
    // Linux records children under the thread that spawned them.
    if let Ok(threads) = fs::read_dir(process.join("task")) {
        for thread in threads.flatten() {
            if let Ok(pids) = fs::read_to_string(thread.path().join("children")) {
                children.extend(
                    pids.split_whitespace()
                        .filter_map(|pid| pid.parse::<u32>().ok()),
                );
            }
        }
    }
    children
}

fn group_child_start(process: &Path, parent: u32, group: u32) -> Option<u64> {
    let stat = fs::read_to_string(process.join("stat")).ok()?;
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
    // proc_pid_stat(5): ppid (4), pgrp (5), starttime (22).
    if fields.nth(1)?.parse::<u32>().ok()? != parent || fields.next()?.parse::<u32>().ok()? != group
    {
        return None;
    }
    fields.nth(16)?.parse().ok()
}

fn descends_from(mut pid: u32, owner: u32) -> bool {
    for _ in 0..64 {
        if pid == owner {
            return true;
        }
        let Some(parent) = parent_pid(pid).filter(|parent| *parent > 1 && *parent != pid) else {
            break;
        };
        pid = parent;
    }
    false
}

fn process_agent(process: &Path, profiles: &dyn AgentProfileRegistry) -> Option<Agent> {
    let cmdline = fs::read(process.join("cmdline")).ok()?;
    let cmdline = String::from_utf8_lossy(&cmdline);
    let mut args = cmdline.split('\0').filter(|arg| !arg.is_empty());
    let program = args.next()?;
    let cwd = fs::read_link(process.join("cwd")).ok();
    // Interpreters such as `node /usr/bin/codex` carry the agent in the next argument.
    let interpreted = matches!(
        program_name(program),
        "node" | "bun" | "deno" | "sh" | "bash" | "dash" | "zsh" | "python" | "python3"
    );
    let (program, executable) = if interpreted {
        let script = args.find(|arg| !arg.starts_with('-'))?;
        let path = Path::new(script);
        // Without the CWD a relative script can still match by name below.
        let path = if path.is_relative() {
            cwd.as_ref().map(|cwd| cwd.join(path))
        } else {
            Some(path.to_owned())
        };
        (script, path.and_then(|path| path.canonicalize().ok()))
    } else {
        (program, fs::read_link(process.join("exe")).ok())
    };
    if let Some(agent) = agent_for_program(program, profiles) {
        return Some(agent);
    }
    // A wrapper or symlink on PATH can start a binary under another name, such as
    // `~/.jcode/builds/versions/1.1.2/jcode-linux-x86_64.bin`. Profile commands are
    // resolved the way the process's own shell would, with its PATH and CWD.
    let executable = executable?;
    let path = process_path(process).or_else(|| std::env::var_os("PATH"));
    profiles
        .profiles()
        .iter()
        .find(|profile| {
            resolve_command(&profile.command, path.clone(), cwd.as_deref()).is_some_and(|target| {
                installed_build_of(program, &executable, &profile.command, &target)
            })
        })
        .map(|profile| Agent::Coding(profile.id.clone()))
}

/// Whether `executable`, started as `program`, is the install the profile `command`
/// resolves to at `target`. It is when it is the target itself, or when its name or
/// versions layout names the command and it sits beside the target, as a launcher's
/// versioned build or a newer version in the same versions folder does.
fn installed_build_of(program: &str, executable: &Path, command: &str, target: &Path) -> bool {
    if executable == target {
        return true;
    }
    let command = program_name(command);
    let named = [program, &executable.to_string_lossy()]
        .into_iter()
        .any(|program| {
            let name = program_name(program);
            name == command
                || versioned_build_of(name, command)
                || versions_owner(program) == Some(command)
        });
    // Sharing a general-purpose directory such as `bin` is no evidence. The executable
    // must sit in the same versioned install as the target, possibly at another version
    // after a launcher such as `builds/stable` was repointed while it ran.
    named
        && executable
            .parent()
            .and_then(versions_root)
            .is_some_and(|root| target.parent().and_then(versions_root) == Some(root))
}

/// The `versions` folder of a versioned install that `dir` is, or a version of.
fn versions_root(dir: &Path) -> Option<&Path> {
    if dir.file_name()? == "versions" {
        return Some(dir);
    }
    let parent = dir.parent()?;
    (parent.file_name()? == "versions" && is_version(dir.file_name()?.to_str()?)).then_some(parent)
}

/// The PATH a process started with.
fn process_path(process: &Path) -> Option<OsString> {
    use std::os::unix::ffi::OsStrExt;

    let environ = fs::read(process.join("environ")).ok()?;
    environ
        .split(|&byte| byte == 0)
        .find_map(|entry| entry.strip_prefix(b"PATH="))
        .map(|path| OsStr::from_bytes(path).to_owned())
}

/// The file a profile command runs once PATH and symlinks are resolved.
fn resolve_command(command: &str, path: Option<OsString>, cwd: Option<&Path>) -> Option<PathBuf> {
    crate::cgroup::find_program(OsStr::new(command), path, cwd)?
        .canonicalize()
        .ok()
}

fn process_model(pid: u32, agent: &Agent) -> Option<String> {
    use std::os::unix::ffi::OsStrExt;

    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    requested_model(
        agent,
        cmdline
            .split(|&byte| byte == 0)
            .skip(1)
            .map(OsStr::from_bytes),
    )
}

fn requested_model(
    agent: &Agent,
    args: impl IntoIterator<Item = impl AsRef<OsStr>>,
) -> Option<String> {
    domain::agent::requested_model(agent.as_str(), args)
}

pub(crate) use domain::agent::valid_metadata;

fn program_name(arg: &str) -> &str {
    let name = arg.rsplit('/').next().unwrap_or(arg);
    [".js", ".mjs", ".cjs"]
        .iter()
        .find_map(|suffix| name.strip_suffix(suffix))
        .unwrap_or(name)
}

/// Whether `name` is a versioned build of `command`: the command followed by platform
/// and version parts, as in `jcode-linux-x86_64.bin` or `claude-2.0.1-darwin-arm64`.
fn versioned_build_of(name: &str, command: &str) -> bool {
    let name = [".bin", ".exe"]
        .iter()
        .find_map(|suffix| name.strip_suffix(suffix))
        .unwrap_or(name);
    let Some(rest) = name
        .strip_prefix(command)
        .and_then(|rest| rest.strip_prefix('-').or_else(|| rest.strip_prefix('_')))
    else {
        return false;
    };
    !rest.is_empty() && rest.split(['-', '_']).all(is_platform_or_version)
}

fn is_platform_or_version(part: &str) -> bool {
    matches!(
        part,
        "linux"
            | "darwin"
            | "macos"
            | "windows"
            | "x86"
            | "x64"
            | "amd64"
            | "arm64"
            | "aarch64"
            | "armv7"
            | "musl"
            | "gnu"
            | "unknown"
            | "apple"
            | "pc"
            | "64"
    ) || is_version(part.strip_prefix('v').unwrap_or(part))
}

fn is_version(part: &str) -> bool {
    !part.is_empty()
        && part.starts_with(|c: char| c.is_ascii_digit())
        && part.chars().all(|c| c.is_ascii_digit() || c == '.')
}

/// The agent a program under a versions folder belongs to, such as `claude` for
/// `~/.local/share/claude/versions/2.0.1`, whose file name is only a version.
fn versions_owner(program: &str) -> Option<&str> {
    let mut parts = program.rsplit('/');
    let version = parts.next()?;
    (is_version(version) && parts.next()? == "versions").then_some(())?;
    parts.next()
}

fn agent_for_program(program: &str, profiles: &dyn AgentProfileRegistry) -> Option<Agent> {
    let name = program_name(program);
    let profiles = profiles.profiles();
    profiles
        .iter()
        .find(|profile| profile.command == program)
        .or_else(|| {
            profiles
                .iter()
                .find(|profile| program_name(&profile.command) == name)
        })
        .map(|profile| Agent::Coding(profile.id.clone()))
}

fn parent_pid(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name can contain spaces and parentheses, so parse after the last one.
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ghostty_vt::terminal::{Point, PointCoordinate};

    /// Whether each relaunch had a PID, and the conversation it reported.
    type Reports = Vec<(bool, Option<String>)>;

    /// When a test asks for a teardown.
    #[derive(Clone, Copy)]
    enum Teardown {
        Never,
        /// Before the waiter starts.
        First,
        /// This long after the waiter starts.
        After(Duration),
    }

    /// Runs `first` in a scope of its own with a fresh start of `fresh`, and returns
    /// the exit status, the relaunch reports, the PTY output and the scopes.
    fn wait_with_relaunch(
        first: &str,
        fresh: &str,
        window: Duration,
        shutting_down: bool,
        teardown: Teardown,
    ) -> Result<(u32, Reports, String, [Scope; 2])> {
        let test = crate::cgroup::tests::TestScopes::new();
        let pair = native_pty_system().openpty(pty_size(Geometry::default()))?;
        let shell = |script: &str| -> Result<(CommandBuilder, Scope)> {
            let mut command = CommandBuilder::new("/bin/sh");
            command.args(["-c", script]);
            let scope = test.scopes.wrap(&mut command, "relaunch-test")?;
            Ok((command, scope))
        };
        let (first, first_scope) = shell(first)?;
        let (fresh, fresh_scope) = shell(fresh)?;
        let scopes = [
            Scope::at_path(first_scope.path()),
            Scope::at_path(fresh_scope.path()),
        ];
        let process = pair.slave.spawn_command(first)?;
        let relaunch = Relaunch {
            command: fresh,
            scope: Some(fresh_scope),
            conversation: Some("conv-1".into()),
            stale_server: None,
            slave: pair.slave,
            deadline: Instant::now() + window,
            typed: Some(b"fresh input".to_vec()),
        };
        let mut reader = pair.master.try_clone_reader()?;
        let output = thread::spawn(move || {
            let mut output = Vec::new();
            let _ = reader.read_to_end(&mut output);
            String::from_utf8_lossy(&output).into_owned()
        });
        let stop = Arc::new(Stop::default());
        match teardown {
            Teardown::Never => {}
            Teardown::First => stop.request(),
            Teardown::After(delay) => {
                let stop = stop.clone();
                thread::spawn(move || {
                    thread::sleep(delay);
                    stop.request();
                });
            }
        }
        let mut reports = Vec::new();
        let typed = Mutex::new(Vec::new());
        let (status, ended) = wait_process(
            process,
            Some(first_scope),
            false,
            None,
            Some(relaunch),
            PendingInput {
                held: Some(b"resume input".to_vec()),
                ready: &InputReady::default(),
                send: |input, _| typed.lock().unwrap().push(input),
            },
            &stop,
            &AtomicBool::new(shutting_down),
            |pid, conversation| reports.push((pid.is_some(), conversation.map(Into::into))),
        )?;
        assert_eq!(ended, Ok(()));
        for scope in &scopes {
            assert!(!scope.populated(), "{} still holds processes", scope.name());
        }
        drop(pair.master);
        let typed = typed.into_inner().unwrap();
        let typed = typed
            .iter()
            .map(|input| String::from_utf8_lossy(input).into_owned());
        reports.extend(typed.map(|input| (false, Some(input))));
        Ok((status.exit_code(), reports, output.join().unwrap(), scopes))
    }

    #[test]
    fn a_resume_that_exits_at_once_is_relaunched_once_with_its_fresh_start() -> Result<()> {
        let (code, reports, output, _) = wait_with_relaunch(
            "echo resume; exit 1",
            "echo fresh; exit 3",
            RESUME_WINDOW,
            false,
            Teardown::Never,
        )?;
        // The fresh start also exits at once, but there is no second retry. It gets its own
        // input, never the input held for the resume.
        assert_eq!(code, 3);
        assert_eq!(
            reports,
            [
                (true, Some("conv-1".into())),
                (false, Some("fresh input".into()))
            ]
        );
        assert!(
            output.contains("resume") && output.contains("fresh"),
            "{output:?}"
        );
        Ok(())
    }

    #[test]
    fn a_resume_that_runs_past_the_window_is_not_relaunched() -> Result<()> {
        let (code, reports, output, _) = wait_with_relaunch(
            "sleep 0.5; exit 1",
            "echo fresh",
            Duration::from_millis(100),
            false,
            Teardown::Never,
        )?;
        assert_eq!(code, 1);
        // The resume outlived its window, so it gets the input held for it.
        assert_eq!(reports, [(false, Some("resume input".into()))]);
        assert!(!output.contains("fresh"), "{output:?}");
        Ok(())
    }

    #[test]
    fn shutdown_never_relaunches_a_failed_resume() -> Result<()> {
        let (code, reports, _, _) =
            wait_with_relaunch("exit 1", "echo fresh", RESUME_WINDOW, true, Teardown::Never)?;
        assert_eq!(code, 1);
        assert!(reports.is_empty(), "{reports:?}");
        Ok(())
    }

    #[test]
    fn a_teardown_inside_the_resume_window_never_starts_a_fresh_conversation() -> Result<()> {
        // The resumed worker is ended moments after it starts, as a finished worker
        // with a short grace is. Its exit must not count as a failed resume.
        let started = Instant::now();
        let (code, reports, output, _) = wait_with_relaunch(
            "echo resume; sleep 600",
            "echo fresh",
            RESUME_WINDOW,
            false,
            Teardown::First,
        )?;
        assert!(started.elapsed() < RESUME_WINDOW, "the teardown was slow");
        assert_ne!(code, 0);
        assert!(reports.is_empty(), "{reports:?}");
        assert!(!output.contains("fresh"), "{output:?}");
        Ok(())
    }

    #[test]
    fn an_end_during_the_resume_drain_never_spawns_a_fresh_process() -> Result<()> {
        // The resume exits at once but leaves a detached child that ignores SIGTERM,
        // so draining its scope takes the whole grace. The end arrives inside that
        // drain, after the waiter has already chosen the fresh start.
        let started = Instant::now();
        let (_, reports, output, [_, fresh]) = wait_with_relaunch(
            "echo resume; setsid -f sh -c \"trap '' TERM; touch /tmp/.power-drain-$$-ready; exec sleep 600\"; \
             until test -f /tmp/.power-drain-$$-ready; do sleep 0.02; done; rm -f /tmp/.power-drain-$$-ready; exit 1",
            "echo fresh; sleep 600",
            RESUME_WINDOW,
            false,
            Teardown::After(Duration::from_millis(500)),
        )?;
        assert!(started.elapsed() >= END_GRACE, "the drain ended early");
        assert!(reports.is_empty(), "{reports:?}");
        assert!(!output.contains("fresh"), "{output:?}");
        assert!(!fresh.exists(), "the fresh start's scope was created");
        Ok(())
    }

    #[test]
    fn an_incomplete_resume_drain_never_spawns_a_fresh_process() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let test = crate::cgroup::tests::TestScopes::new();
        let directory = tempfile::tempdir()?;
        let ready = directory.path().join("ready");
        let pair = native_pty_system().openpty(pty_size(Geometry::default()))?;
        let shell = |script: &str| -> Result<(CommandBuilder, Scope)> {
            let mut command = CommandBuilder::new("/bin/sh");
            command.args(["-c", script]);
            let scope = test.scopes.wrap(&mut command, "stuck-resume-test")?;
            Ok((command, scope))
        };
        // The resume leaves a helper that ignores SIGTERM, then waits until the test
        // has made its scope's cgroup.kill fail before it exits.
        let (first, first_scope) = shell(&format!(
            "setsid -f sh -c \"trap '' TERM; exec sleep 600\"; touch {0}; \
             until test -f {0}.go; do sleep 0.02; done; exit 1",
            ready.display()
        ))?;
        let (fresh, fresh_scope) = shell("echo fresh; exit 0")?;
        let check = Scope::at_path(first_scope.path());
        let fresh_check = Scope::at_path(fresh_scope.path());
        let process = pair.slave.spawn_command(first)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            assert!(Instant::now() < deadline, "the resume never started");
            thread::sleep(Duration::from_millis(20));
        }
        let kill = check.path().join("cgroup.kill");
        fs::set_permissions(&kill, fs::Permissions::from_mode(0o444))?;
        fs::write(directory.path().join("ready.go"), "")?;
        let mut reports = Vec::new();
        let result = wait_process(
            process,
            Some(first_scope),
            false,
            None,
            Some(Relaunch {
                command: fresh,
                scope: Some(fresh_scope),
                conversation: None,
                stale_server: None,
                slave: pair.slave,
                deadline: Instant::now() + Duration::from_secs(60),
                typed: None,
            }),
            PendingInput {
                held: None,
                ready: &InputReady::default(),
                send: |_, _| {},
            },
            &Stop::default(),
            &AtomicBool::new(false),
            |pid, _| reports.push(pid),
        );
        fs::set_permissions(&kill, fs::Permissions::from_mode(0o644))?;
        let (_, ended) = result?;
        assert!(
            ended.is_err(),
            "an incomplete drain reported a complete end"
        );
        assert!(
            reports.is_empty(),
            "a fresh start replaced an incomplete drain"
        );
        assert!(!fresh_check.exists(), "the fresh start's scope was created");
        assert!(check.populated(), "the failed resume's scope was not kept");
        assert_eq!(
            test.scopes
                .reclaim("stuck-resume-test", Duration::from_secs(5))
                .unwrap(),
            1
        );
        Ok(())
    }

    #[test]
    fn an_ending_actor_keeps_draining_so_a_full_queue_never_blocks_the_waiter() {
        // The actor waits for the tree while the waiter, whose tree is not yet gone,
        // sends into a queue that is already full, as after a relaunch.
        let gone = Arc::new(TreeGone::default());
        let (tx, rx) = mpsc::sync_channel::<u32>(1);
        tx.send(0).unwrap();
        let waiter = {
            let gone = gone.clone();
            thread::spawn(move || {
                for notice in 1..=5 {
                    tx.send(notice).unwrap();
                }
                gone.set();
            })
        };
        let (done_tx, done_rx) = mpsc::channel();
        thread::spawn(move || {
            gone.wait_draining(&rx);
            let _ = done_tx.send(());
        });
        assert!(
            done_rx.recv_timeout(Duration::from_secs(5)).is_ok(),
            "the ending actor and the waiter deadlocked"
        );
        waiter.join().unwrap();
    }

    #[test]
    fn a_root_exit_waits_for_a_detached_helper_with_a_clean_environment() -> Result<()> {
        let test = crate::cgroup::tests::TestScopes::new();
        let directory = tempfile::tempdir()?;
        let pid_file = directory.path().join("pid");
        let pair = native_pty_system().openpty(pty_size(Geometry::default()))?;
        // The helper leaves the session, drops POWER_SESSION and everything else, and
        // is reparented once the root exits, which discovery could not follow.
        let mut command = CommandBuilder::new("/bin/sh");
        command.args([
            "-c",
            &format!(
                "setsid -f env -i /bin/sh -c 'echo $$ > {0}.tmp; mv {0}.tmp {0}; exec sleep 600'; \
                 until test -f {0}; do sleep 0.05; done",
                pid_file.display()
            ),
        ]);
        let scope = test.scopes.wrap(&mut command, "root-exit-test")?;
        let check = Scope::at_path(scope.path());
        let process = pair.slave.spawn_command(command)?;
        drop(pair.slave);
        let (_, ended) = wait_process(
            process,
            Some(scope),
            false,
            Some("POWER_SESSION=root-exit-test".into()),
            None,
            PendingInput {
                held: None,
                ready: &InputReady::default(),
                send: |_, _| {},
            },
            &Stop::default(),
            &AtomicBool::new(false),
            |_, _| {},
        )?;
        assert_eq!(ended, Ok(()));
        assert!(
            !check.populated(),
            "the scope still held processes at the exit"
        );
        let pid = fs::read_to_string(&pid_file)?.trim().to_owned();
        let state = fs::read_to_string(format!("/proc/{pid}/stat")).ok();
        assert!(
            state.is_none_or(|stat| stat.contains(") Z ")),
            "the helper {pid} outlived the reported exit"
        );
        Ok(())
    }

    #[test]
    fn without_cgroups_a_root_exit_still_waits_for_marked_descendants() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let pid_file = directory.path().join("pid");
        let pair = native_pty_system().openpty(pty_size(Geometry::default()))?;
        let marker = format!("TERMINAL_TEST_OWNER=detached-{}", std::process::id());
        let mut command = CommandBuilder::new("/bin/sh");
        command.args([
            "-c",
            &format!(
                "setsid sleep 600 & echo $! > {0}.tmp; mv {0}.tmp {0}",
                pid_file.display()
            ),
        ]);
        let (name, value) = marker.split_once('=').unwrap();
        command.env(name, value);
        let process = pair.slave.spawn_command(command)?;
        drop(pair.slave);
        let (_, ended) = wait_process(
            process,
            None,
            false,
            Some(marker),
            None,
            PendingInput {
                held: None,
                ready: &InputReady::default(),
                send: |_, _| {},
            },
            &Stop::default(),
            &AtomicBool::new(false),
            |_, _| {},
        )?;
        assert_eq!(ended, Ok(()));
        let pid = fs::read_to_string(&pid_file)?.trim().to_owned();
        let state = fs::read_to_string(format!("/proc/{pid}/stat")).ok();
        assert!(
            state.is_none_or(|stat| stat.contains(") Z ")),
            "the detached child {pid} outlived the reported exit"
        );
        Ok(())
    }

    #[test]
    fn input_waits_for_bracketed_paste_even_when_the_sequence_spans_reads() {
        let ready = Arc::new(InputReady::default());
        let mut tail = Vec::new();
        ready.observe(&mut tail, b"starting\x1b[?20");
        assert_eq!(ready.count(), 0);
        let waiter = {
            let ready = ready.clone();
            thread::spawn(move || {
                let started = Instant::now();
                ready.wait_beyond(0, Duration::from_secs(10));
                started.elapsed()
            })
        };
        thread::sleep(Duration::from_millis(50));
        ready.observe(&mut tail, b"04h\x1b[?2004h");
        assert_eq!(ready.count(), 2);
        assert!(waiter.join().unwrap() < Duration::from_secs(5));
        // A program that never enables it still gets its input after the timeout.
        let started = Instant::now();
        ready.wait_beyond(2, Duration::from_millis(50));
        assert!(started.elapsed() >= Duration::from_millis(50));
    }

    #[test]
    fn agent_exits_wait_for_shutdown_to_begin_before_they_are_reported() {
        let now = Instant::now();
        let shell = PendingExit::new("exit".into(), true, now);
        assert_eq!(shell.due(true), now);
        assert_eq!(shell.due(false), now + OUTPUT_DRAIN);
        let agent = PendingExit::new("exit".into(), false, now);
        assert_eq!(agent.due(true), now + AGENT_EXIT_GRACE);
        assert_eq!(agent.due(false), now + AGENT_EXIT_GRACE);
    }

    #[test]
    fn exits_during_shutdown_are_not_reported() {
        let reported = Arc::new(Mutex::new(Vec::new()));
        let lifecycle = Lifecycle {
            incomplete: AtomicBool::new(false),
            input: Mutex::default(),
            talk_wake: mpsc::sync_channel(1).0,
            running: AtomicBool::new(true),
            reaper: Mutex::new(None),
            session: "worker".into(),
            on_exit: {
                let reported = reported.clone();
                Arc::new(move |session: &str, _: &str, _: bool| {
                    reported.lock().unwrap().push(session.to_owned())
                })
            },
            foreground: Mutex::new(Foreground {
                agent: Agent::Coding("claude".into()),
                model: None,
            }),
            on_model_changed: Arc::new(|_, _, _| Ok(())),
            on_foreground_changed: Arc::new(|_, _, _, _, _| Ok(())),
            on_labels_changed: Arc::new(|_, _| Ok(())),
            on_foreground_left: Arc::new(|_, _| {}),
            shutting_down: Arc::new(AtomicBool::new(false)),
        };
        // A reboot sets shutdown during the agent's exit grace period.
        lifecycle.shutting_down.store(true, Ordering::Release);
        lifecycle.notify_exit("Worker process exited");
        assert!(reported.lock().unwrap().is_empty());
    }

    fn test_terminal() -> Terminal {
        let mut terminal = Terminal::new(Options {
            cols: 40,
            rows: 3,
            ..Options::default()
        })
        .unwrap();
        terminal
            .set_continuation_max_bytes(CONTINUATION_LIMIT)
            .unwrap();
        terminal
    }

    fn terminal_text(terminal: &Terminal) -> String {
        let bytes = Formatter::new(terminal, FormatterOptions::new().with_trim(true))
            .unwrap()
            .format_alloc()
            .unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[test]
    fn scrollback_vt_round_trip_preserves_history_screen_and_style() -> Result<()> {
        let mut original = test_terminal();
        original.vt_write(
            "\x1b[1;31mold red line\x1b[0m\r\nsecond\r\n\r\nthird\r\n  current 界".as_bytes(),
        );
        let mut replayed = test_terminal();
        replayed.vt_write(&format_scrollback(&original)?);

        assert_eq!(terminal_text(&replayed), terminal_text(&original));
        assert_eq!(replayed.scrollback_rows()?, 2);
        let history_start = Point::History(PointCoordinate { x: 0, y: 0 });
        let style = replayed.grid_ref(history_start)?.style()?;
        assert!(!style.is_default());
        assert_eq!(style, original.grid_ref(history_start)?.style()?);
        Ok(())
    }

    #[test]
    fn scrollback_replay_consumes_snapshot_and_allows_a_new_alternate_screen() -> Result<()> {
        let state_dir = tempfile::tempdir()?;
        let mut store = Scrollback::new(state_dir.path(), "test-session")?;
        let mut original = test_terminal();
        original.vt_write(b"first\r\nsecond\r\nthird\r\nold prompt");
        original.vt_write(b"\x1b[?1049h\x1b[?25l\x1b[?2004h\x1b[Hprevious TUI\x1b[");
        store.dirty = true;
        store.flush(&original);
        assert!(!store.dirty);
        assert_eq!(original.active_screen()?, Screen::Alternate);
        assert!(!original.is_vt_ground()?);

        let mut replayed = test_terminal();
        store.restore(&mut replayed)?;
        assert!(store.dirty);
        assert!(!store.path.exists());
        assert_eq!(replayed.active_screen()?, Screen::Primary);
        assert!(replayed.is_cursor_visible()?);
        assert!(!replayed.mode(Mode::BRACKETED_PASTE)?);
        assert!(replayed.cursor_style()?.is_default());
        replayed.vt_write(b"new prompt");
        let restored = terminal_text(&replayed);
        assert_eq!(
            restored,
            "first\nsecond\nthird\nold prompt\nprevious TUI\n── restored after restart ──\nnew prompt"
        );
        assert!(
            replayed
                .grid_ref(Point::Active(PointCoordinate { x: 0, y: 1 }))?
                .style()?
                .faint
        );

        replayed.vt_write(b"\x1b[?1049h\x1b[Hnew TUI");
        assert_eq!(replayed.active_screen()?, Screen::Alternate);
        assert_eq!(terminal_text(&replayed), "new TUI");
        replayed.vt_write(LEAVE_ALT_SCREEN);
        assert_eq!(terminal_text(&replayed), restored);

        let mut unused = test_terminal();
        store.restore(&mut unused)?;
        assert!(terminal_text(&unused).trim().is_empty());
        Ok(())
    }

    #[test]
    fn scrollback_file_keeps_the_newest_complete_rows_within_the_size_cap() -> Result<()> {
        let state_dir = tempfile::tempdir()?;
        let store = Scrollback::new(state_dir.path(), "test-session")?;
        let line = "\x1b[31molder 界 row\x1b[0m\r\n".repeat(SCROLLBACK_LIMIT / 20);
        let bytes = line + "\x1b[1mnewest row\x1b[0m";
        assert!(bytes.len() > SCROLLBACK_LIMIT);
        write_scrollback(&store.path, bytes.as_bytes())?;

        let saved = fs::read_to_string(&store.path)?;
        assert!(saved.len() <= SCROLLBACK_LIMIT);
        assert!(saved.len() > SCROLLBACK_LIMIT - 32);
        assert!(saved.starts_with("\x1b[31molder 界 row\x1b[0m\r\n"));
        assert!(saved.ends_with("\x1b[1mnewest row\x1b[0m"));
        Ok(())
    }

    #[test]
    fn scrollback_replaces_the_file_atomically_with_private_permissions() -> Result<()> {
        let state_dir = tempfile::tempdir()?;
        let store = Scrollback::new(state_dir.path(), "test-session")?;
        let directory = state_dir.path().join("scrollback");
        write_scrollback(&store.path, b"old scrollback")?;
        let mut previous = File::open(&store.path)?;
        write_scrollback(&store.path, b"new scrollback")?;

        let mut old = String::new();
        previous.read_to_string(&mut old)?;
        assert_eq!(old, "old scrollback");
        assert_eq!(fs::read(&store.path)?, b"new scrollback");
        assert_eq!(
            fs::metadata(&directory)?.permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&store.path)?.permissions().mode() & 0o777,
            0o600
        );
        let other_session = directory.join("other-session");
        fs::create_dir(&other_session)?;
        assert!(write_scrollback(&other_session, b"failed write").is_err());
        assert!(other_session.is_dir());
        assert_eq!(fs::read_dir(&directory)?.count(), 2);
        Ok(())
    }

    #[test]
    fn recognizes_agent_programs() {
        let profiles = crate::agents::AgentProfiles::default();
        assert_eq!(
            agent_for_program("/usr/bin/claude", &profiles),
            Some(Agent::Coding("claude".into()))
        );
        assert_eq!(
            agent_for_program("/opt/codex/bin/codex.js", &profiles),
            Some(Agent::Coding("codex".into()))
        );
        assert_eq!(agent_for_program("vim", &profiles), None);
    }

    #[test]
    fn recognizes_versioned_builds_only_beside_the_profile_install() {
        let target = Path::new("/home/u/.jcode/builds/versions/1.1.2/jcode");
        let bin = Path::new("/home/u/.jcode/builds/versions/1.1.2/jcode-linux-x86_64.bin");
        assert!(installed_build_of(
            &bin.to_string_lossy(),
            bin,
            "jcode",
            target
        ));
        assert!(installed_build_of("anything", target, "jcode", target));
        let claude = Path::new("/home/u/.local/share/claude/versions/2.0.2");
        let installed = Path::new("/home/u/.local/share/claude/versions/2.0.1");
        assert!(installed_build_of(
            &claude.to_string_lossy(),
            claude,
            "claude",
            installed
        ));
        // A running build stays recognized after `stable` moves to a newer version.
        let upgraded = Path::new("/home/u/.jcode/builds/versions/1.1.3/jcode");
        assert!(installed_build_of("jcode", target, "jcode", upgraded));
        assert!(installed_build_of(
            &bin.to_string_lossy(),
            bin,
            "jcode",
            upgraded
        ));
        // Names and layouts that fit the patterns but sit elsewhere are not the agent.
        for (program, command, target) in [
            // An unrelated build beside the profile's command in a shared bin folder.
            ("/usr/local/bin/codex-64", "codex", "/usr/local/bin/codex"),
            (
                "/home/u/.jcode/builds/versions/1.1.2/jcode",
                "jcode",
                "/home/v/.jcode/builds/versions/1.1.3/jcode",
            ),
            ("/opt/x/codex-64", "codex", "/usr/lib/codex/codex"),
            (
                "/tmp/unrelated/claude/versions/2.0.1",
                "claude",
                installed.to_str().unwrap(),
            ),
            (
                "/opt/jcode-linux-x86_64.bin",
                "jcode",
                target.to_str().unwrap(),
            ),
            (
                "/home/u/.jcode/builds/versions/1.1.2/helper",
                "jcode",
                target.to_str().unwrap(),
            ),
        ] {
            assert!(
                !installed_build_of(program, Path::new(program), command, Path::new(target)),
                "{program}"
            );
        }
        // A file name alone never names an agent.
        let profiles = crate::agents::AgentProfiles::default();
        for program in [
            "codex-64",
            "jcode-linux-x86_64.bin",
            "/x/claude/versions/2.0.1",
        ] {
            assert_eq!(agent_for_program(program, &profiles), None, "{program}");
        }
    }

    #[test]
    fn versioned_names_need_platform_or_version_parts() {
        assert!(versioned_build_of("jcode-linux-x86_64.bin", "jcode"));
        assert!(versioned_build_of("jcode-v1.1.2-darwin-arm64", "jcode"));
        for name in ["jcodex", "jcode-helper", "jcode-linux-helper.bin", "jcode-"] {
            assert!(!versioned_build_of(name, "jcode"), "{name}");
        }
        assert_eq!(versions_owner("/a/claude/versions/2.0.1"), Some("claude"));
        assert_eq!(versions_owner("/a/claude/releases/2.0.1"), None);
    }

    #[test]
    fn a_relative_script_matches_by_name_without_a_readable_cwd() -> Result<()> {
        let proc = tempfile::tempdir()?;
        fs::write(proc.path().join("cmdline"), "python3\0./jcode\0")?;
        assert_eq!(
            process_agent(proc.path(), &crate::agents::AgentProfiles::default()),
            Some(Agent::Coding("jcode".into()))
        );
        Ok(())
    }

    #[test]
    fn profile_commands_resolve_in_the_process_environment() -> Result<()> {
        let root = tempfile::tempdir()?;
        let root = root.path().canonicalize()?;
        let builds = root.join("builds");
        fs::create_dir(&builds)?;
        let build = builds.join("agent-build-7");
        fs::write(&build, "")?;
        fs::set_permissions(&build, Permissions::from_mode(0o755))?;
        let bin = root.join("bin");
        fs::create_dir(&bin)?;
        std::os::unix::fs::symlink(&build, bin.join("jcode"))?;
        let process = root.join("proc");
        fs::create_dir(&process)?;
        fs::write(process.join("cmdline"), "agent-build-7\0")?;
        std::os::unix::fs::symlink(&build, process.join("exe"))?;
        std::os::unix::fs::symlink(&root, process.join("cwd"))?;
        let profiles = crate::agents::AgentProfiles::default();
        assert_eq!(process_agent(&process, &profiles), None);
        fs::write(
            process.join("environ"),
            format!("A=1\0PATH={}\0", bin.display()),
        )?;
        assert_eq!(
            process_agent(&process, &profiles),
            Some(Agent::Coding("jcode".into()))
        );
        // A relative profile command resolves from the process's directory.
        fs::remove_file(process.join("environ"))?;
        let mut custom = crate::agents::AgentProfiles::default();
        let mut profile = custom.0[0].clone();
        profile.id = "custom".into();
        profile.command = "bin/jcode".into();
        custom.0 = vec![profile];
        assert_eq!(
            process_agent(&process, &custom),
            Some(Agent::Coding("custom".into()))
        );
        Ok(())
    }

    #[test]
    fn recognizes_a_configured_agent_by_its_executable() {
        let mut profiles = crate::agents::AgentProfiles::default();
        profiles.0.push(AgentProfile {
            id: "custom".into(),
            command: "/opt/agent/bin/assistant.mjs".into(),
            injection: Default::default(),
            skip_subcommands: Vec::new(),
            skip_if_args_contain: Vec::new(),
            model_callback: domain::agent::ModelCallback::None,
            turn_hook: domain::agent::TurnHook::None,
            skills_dir: None,
            resume: None,
            env: Vec::new(),
            conversation_env: None,
            server_socket_env: None,
        });
        assert_eq!(
            agent_for_program("/opt/agent/bin/assistant.mjs", &profiles),
            Some(Agent::Coding("custom".into()))
        );
    }

    #[test]
    fn shell_group_selects_the_newest_matching_descendant() -> Result<()> {
        let proc = tempfile::tempdir()?;
        let process = |pid: u32, parent, group, started, cmdline, children| -> Result<()> {
            let path = proc.path().join(pid.to_string());
            let thread = path.join(format!("task/{pid}"));
            fs::create_dir_all(&thread)?;
            fs::write(thread.join("children"), children)?;
            fs::write(path.join("cmdline"), cmdline)?;
            fs::write(
                path.join("stat"),
                format!(
                    "{pid} (a ) name) S {parent} {group} {} {started}",
                    "0 ".repeat(16)
                ),
            )?;
            Ok(())
        };
        process(10, 1, 10, 1, "bash", "80 20 30 40")?;
        process(80, 10, 10, 2, "claude", "")?;
        process(20, 10, 10, 3, "wrapper", "21")?;
        process(21, 20, 10, 4, "node\0/bin/codex.js", "")?;
        process(30, 10, 30, 5, "claude", "")?; // background job
        process(40, 10, 10, 6, "sleep", "")?;
        let profiles = crate::agents::AgentProfiles::default();
        let detect = || shell_group_agent(proc.path(), 10, &profiles);
        assert_eq!(detect(), Some((21, Agent::Coding("codex".into()))));
        fs::remove_dir_all(proc.path().join("21"))?;
        assert_eq!(detect(), Some((80, Agent::Coding("claude".into()))));
        fs::remove_dir_all(proc.path().join("80"))?;
        assert_eq!(detect(), None);
        Ok(())
    }

    #[test]
    fn reads_parent_of_current_process() {
        let parent = parent_pid(std::process::id()).unwrap();
        assert_eq!(parent, std::os::unix::process::parent_id());
    }

    fn claude() -> Agent {
        Agent::Coding("claude".into())
    }

    fn codex() -> Agent {
        Agent::Coding("codex".into())
    }

    fn labels(task: &str, model: Option<&str>) -> Labels {
        Labels {
            task: Some(task.into()),
            model: model.map(Into::into),
            model_reported: true,
        }
    }

    fn identity(agent: Agent, conversation: Option<&str>) -> Identity {
        Identity {
            agent,
            conversation: conversation.map(Into::into),
        }
    }

    #[test]
    fn a_reported_model_wins_over_the_launch_flag_and_an_empty_one_clears_it() {
        let args: Vec<std::ffi::OsString> = ["--model", "launch-model"].map(Into::into).to_vec();
        let labels = |model: Option<&str>, model_reported| Labels {
            task: None,
            model: model.map(Into::into),
            model_reported,
        };
        let launch = |labels: Labels| launch_model(&claude(), &args, &labels);
        assert_eq!(
            launch(labels(Some("reported"), true)).as_deref(),
            Some("reported")
        );
        // An explicit clear is not the same as a model that was never reported.
        assert_eq!(launch(labels(None, true)), None);
        assert_eq!(launch(labels(None, false)).as_deref(), Some("launch-model"));
    }

    #[test]
    fn a_saved_clear_is_not_refilled_from_the_process_model() {
        let cleared = Labels {
            model: None,
            ..labels("Task", None)
        };
        let (shown, _) = foreground_labels(None, Some(cleared.clone()), Some("flag".into()));
        assert_eq!(shown.model, None);
        let unreported = Labels {
            model_reported: false,
            ..cleared
        };
        let (shown, _) = foreground_labels(None, Some(unreported), Some("flag".into()));
        assert_eq!(shown.model.as_deref(), Some("flag"));
    }

    #[test]
    fn a_foreground_agent_keeps_a_command_workers_dispatch_task() {
        let (shown, reported) = foreground_labels(Some("Dispatch".into()), None, None);
        assert_eq!(shown.task.as_deref(), Some("Dispatch"));
        assert!(!reported);
        let (shown, _) = foreground_labels(None, None, None);
        assert_eq!(shown.task, None);
    }

    #[test]
    fn finds_an_agent_that_shares_the_shells_process_group() {
        use std::os::unix::{fs::PermissionsExt, process::CommandExt};

        let directory = tempfile::tempdir().unwrap();
        let agent = directory.path().join("claude");
        std::fs::write(&agent, "#!/bin/sh\nsleep 30\n").unwrap();
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Like Bash running a resume from its prompt hook, the shell leads the group.
        let mut shell = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("{} & wait", agent.display()))
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = shell.id();
        let profiles = crate::agents::AgentProfiles::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        let found = loop {
            let found = foreground_agent(Some(pid), Some(pid), &profiles);
            if found.is_some() || Instant::now() > deadline {
                break found;
            }
            thread::sleep(Duration::from_millis(20));
        };
        // A background job in its own group is not the foreground.
        let background = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("{} & wait", agent.display()))
            .process_group(0)
            .spawn()
            .unwrap();
        let _ = shell.kill();
        let mut background = background;
        let _ = background.kill();
        let _ = shell.wait();
        let _ = background.wait();
        assert_eq!(found.map(|(_, agent)| agent), Some(claude()));
    }

    /// One save of a shell session's restore state: agent, conversation and labels.
    type Saved = (Agent, Option<String>, Option<Labels>);

    type Recorded<T> = Arc<Mutex<Vec<T>>>;

    fn recording_lifecycle() -> (Lifecycle, Recorded<Saved>, Recorded<Labels>) {
        let saved = Arc::new(Mutex::new(Vec::new()));
        let agent_labels = Arc::new(Mutex::new(Vec::new()));
        let lifecycle = Lifecycle {
            incomplete: AtomicBool::new(false),
            input: Mutex::default(),
            talk_wake: mpsc::sync_channel(1).0,
            running: AtomicBool::new(true),
            reaper: Mutex::new(None),
            session: "shell".into(),
            on_exit: Arc::new(|_: &str, _: &str, _: bool| {}),
            foreground: Mutex::new(Foreground {
                agent: Agent::Shell,
                model: None,
            }),
            on_model_changed: Arc::new(|_, _, _| Ok(())),
            on_foreground_changed: {
                let saved = saved.clone();
                Arc::new(
                    move |_: &str,
                          agent: &Agent,
                          conversation: Option<&str>,
                          _,
                          labels: Option<&Labels>| {
                        saved.lock().unwrap().push((
                            agent.clone(),
                            conversation.map(Into::into),
                            labels.cloned(),
                        ));
                        Ok(())
                    },
                )
            },
            on_labels_changed: {
                let agent_labels = agent_labels.clone();
                Arc::new(move |_: &str, labels: &Labels| {
                    agent_labels.lock().unwrap().push(labels.clone());
                    Ok(())
                })
            },
            on_foreground_left: Arc::new(|_, _| {}),
            shutting_down: Arc::new(AtomicBool::new(false)),
        };
        (lifecycle, saved, agent_labels)
    }

    fn shell_restore(restored: Option<Owner>) -> RestoreState {
        RestoreState::new(Agent::Shell, PathBuf::from("/"), restored)
    }

    /// This test process stands in for an agent, which descends from its own start.
    fn me() -> u32 {
        std::process::id()
    }

    #[test]
    fn a_first_report_of_the_dispatch_title_is_saved() {
        let (lifecycle, _, saved) = recording_lifecycle();
        let mut restore = RestoreState::new(claude(), PathBuf::from("/"), None);
        // The dispatch title is already shown, but nothing has saved it yet.
        let labels = Labels {
            task: Some("Dispatch title".into()),
            ..Labels::default()
        };
        restore.set_labels(labels.clone(), &lifecycle);
        restore.set_labels(labels.clone(), &lifecycle);
        assert_eq!(*saved.lock().unwrap(), [labels]);
    }

    #[test]
    fn an_agent_that_never_reported_is_never_saved() {
        // Detection may attribute the foreground to a background job. Without a start or
        // label report from that job, the saved state does not change.
        let (lifecycle, saved, _) = recording_lifecycle();
        let mut restore = shell_restore(None);
        assert_eq!(restore.known(me(), &claude()), None);
        restore.foreground_changed(Some(me()));
        restore.poll(Some(me()), None, &lifecycle);
        restore.foreground_changed(None);
        restore.flush(None, &lifecycle);
        assert!(saved.lock().unwrap().is_empty());
    }

    #[test]
    fn a_wrapper_start_identifies_the_agent_and_its_conversation() {
        let mut restore = shell_restore(None);
        restore.started(me(), identity(claude(), Some("conv")), true);
        assert_eq!(restore.known(me(), &codex()), None);
        assert_eq!(
            restore.known(me(), &claude()),
            Some(identity(claude(), Some("conv")))
        );
        // A process that is not the started one, nor its descendant, is unknown.
        assert_eq!(restore.known(1, &claude()), None);
    }

    #[test]
    fn restored_labels_go_only_to_the_agent_resumed_with_their_conversation() {
        let saved = labels("Saved task", Some("saved-model"));
        let mut restore = shell_restore(Some(Owner {
            identity: identity(claude(), Some("conv-a")),
            labels: saved.clone(),
        }));
        // Another agent, or the same agent in another conversation, gets none of them.
        assert_eq!(
            restore.labels_for(me(), &identity(codex(), Some("conv-a"))),
            None
        );
        assert_eq!(
            restore.labels_for(me(), &identity(claude(), Some("conv-b"))),
            None
        );
        assert_eq!(restore.labels_for(me(), &identity(claude(), None)), None);
        // A start that assigned the saved ID to a new conversation gets none either.
        restore.started(me(), identity(claude(), Some("conv-a")), false);
        assert_eq!(
            restore.labels_for(me(), &identity(claude(), Some("conv-a"))),
            None
        );
        // Only a start that resumed the saved conversation gets them.
        restore.started(me(), identity(claude(), Some("conv-a")), true);
        assert_eq!(
            restore.labels_for(me(), &identity(claude(), Some("conv-a"))),
            Some(saved)
        );
        // They are handed over once.
        assert_eq!(
            restore.labels_for(2, &identity(claude(), Some("conv-a"))),
            None
        );
    }

    #[test]
    fn restored_labels_never_go_to_a_conversation_nobody_knows() {
        // Two unknown conversations may differ, so absent IDs on both sides never match.
        let mut restore = shell_restore(Some(Owner {
            identity: identity(codex(), None),
            labels: labels("Saved task", Some("saved-model")),
        }));
        assert_eq!(restore.labels_for(me(), &identity(codex(), None)), None);
        assert_eq!(
            restore.labels_for(me(), &identity(codex(), Some("conv"))),
            None
        );
    }

    #[test]
    fn the_owner_gets_its_labels_back_when_it_returns_to_the_foreground() {
        let (lifecycle, _, _) = recording_lifecycle();
        let mut restore = shell_restore(None);
        let own = identity(claude(), Some("conv"));
        restore.claim(me(), own.clone(), labels("Task", None), &lifecycle);
        assert_eq!(restore.known(me(), &claude()), Some(own.clone()));
        assert_eq!(restore.labels_for(me(), &own), Some(labels("Task", None)));
        // Another process with the same identity is not the owner.
        assert_eq!(restore.labels_for(2, &own), None);
    }

    #[test]
    fn a_new_owner_replaces_the_agent_and_its_labels_in_one_write() {
        let (lifecycle, saved, _) = recording_lifecycle();
        let mut restore = shell_restore(None);
        restore.claim(
            me(),
            identity(claude(), Some("conv-a")),
            labels("Claude task", Some("opus")),
            &lifecycle,
        );
        // Claude exits and Codex takes the foreground. Seeing Codex changes nothing.
        restore.foreground_changed(None);
        restore.foreground_changed(Some(2));
        // A reboot now flushes Claude with its own labels.
        lifecycle.shutting_down.store(true, Ordering::Release);
        restore.flush(None, &lifecycle);
        lifecycle.shutting_down.store(false, Ordering::Release);
        // Once Codex reports, it replaces both together.
        restore.claim(
            2,
            identity(codex(), None),
            labels("Codex task", None),
            &lifecycle,
        );
        lifecycle.shutting_down.store(true, Ordering::Release);
        restore.flush(None, &lifecycle);
        let claude_saved = (
            claude(),
            Some("conv-a".into()),
            Some(labels("Claude task", Some("opus"))),
        );
        let codex_saved = (codex(), None, Some(labels("Codex task", None)));
        assert_eq!(
            *saved.lock().unwrap(),
            [
                claude_saved.clone(),
                claude_saved,
                codex_saved.clone(),
                codex_saved
            ]
        );
    }

    #[test]
    fn the_owner_keeps_its_labels_through_the_grace_period() {
        let (lifecycle, saved, _) = recording_lifecycle();
        let mut restore = shell_restore(None);
        restore.claim(
            me(),
            identity(claude(), None),
            labels("Task", None),
            &lifecycle,
        );
        restore.foreground_changed(None);
        restore.poll(None, None, &lifecycle);
        assert_eq!(saved.lock().unwrap().len(), 1);
        // The grace period ends with the owner still gone.
        restore.clear_at = Some(Instant::now());
        restore.poll(None, None, &lifecycle);
        assert_eq!(
            saved.lock().unwrap().last(),
            Some(&(Agent::Shell, None, Some(Labels::default())))
        );
    }

    #[test]
    fn the_owner_returning_ends_the_grace_period() {
        let (lifecycle, saved, _) = recording_lifecycle();
        let mut restore = shell_restore(None);
        restore.claim(
            me(),
            identity(claude(), None),
            labels("Task", None),
            &lifecycle,
        );
        restore.foreground_changed(None);
        restore.foreground_changed(Some(me()));
        assert_eq!(restore.clear_at, None);
        restore.foreground_changed(Some(2));
        restore.foreground_changed(None);
        restore.clear_at = Some(Instant::now());
        // The owner is back when the grace period ends, so nothing is cleared.
        restore.poll(Some(me()), None, &lifecycle);
        assert_eq!(saved.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_restored_record_is_kept_until_an_agent_claims_the_session() {
        // A resume that never ran, or a profile that was removed, leaves the record as it
        // was. Its labels stay with their own agent and conversation.
        let (lifecycle, saved, _) = recording_lifecycle();
        let mut restore = shell_restore(Some(Owner {
            identity: identity(claude(), Some("conv-a")),
            labels: labels("Saved", None),
        }));
        restore.foreground_changed(Some(2));
        restore.flush(None, &lifecycle);
        assert!(saved.lock().unwrap().is_empty());
        restore.claim(2, identity(codex(), None), Labels::default(), &lifecycle);
        assert_eq!(
            *saved.lock().unwrap(),
            [(codex(), None, Some(Labels::default()))]
        );
    }
}
