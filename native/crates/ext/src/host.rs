//! Sandboxed QuickJS extension host: reads [`ToHost`] JSON lines from stdin and writes [`ToApp`]
//! JSON lines to stdout. Each extension runs on its own OS thread with its own QuickJS runtime
//! and memory/stack/time/rate limits.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rquickjs::context::EvalOptions;
use rquickjs::{Context, Ctx, Error, Exception, Function, Module, Object, Persistent, Runtime, Value as JsValue};
use serde_json::Value;

use crate::protocol::{Call, Folder, Level, MAX_LINE, ToApp, ToHost};

const PRELUDE_JS: &str = include_str!("prelude.js");

pub const MEMORY_LIMIT: usize = 64 * 1024 * 1024;
pub const STACK_LIMIT: usize = 1024 * 1024;
pub const TURN_LIMIT: Duration = Duration::from_secs(2);
pub const MAX_EVENTS_PER_SEC: u32 = 1000;
pub const MAX_LOG_CHARS: usize = 4000;
const MAX_TIMERS: usize = 1024;
/// How long past its turn limit an extension may go on before the watchdog ends the process.
const STUCK_GRACE: Duration = Duration::from_secs(1);

pub const TIMEOUT_ERROR: &str = "확장이 너무 오래 계산해서 멈췄어요.";
pub const MEMORY_ERROR: &str = "확장이 메모리를 너무 많이 써서 멈췄어요.";
pub const FLOOD_ERROR: &str = "확장이 너무 많은 메시지를 보내서 멈췄어요.";
const OVERSIZED_REPLY_ERROR: &str = "응답이 너무 커요.";
const OVERSIZED_REQUEST_ERROR: &str = "요청이 너무 커요.";
const NOT_RUNNING_ERROR: &str = "확장이 실행 중이 아니에요.";

/// Resource limits for each extension runtime.
#[derive(Clone, Copy, Debug)]
struct Limits {
    memory_bytes: usize,
    stack_bytes: usize,
    turn_time: Duration,
    max_events_per_sec: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            memory_bytes: MEMORY_LIMIT,
            stack_bytes: STACK_LIMIT,
            turn_time: TURN_LIMIT,
            max_events_per_sec: MAX_EVENTS_PER_SEC,
        }
    }
}

/// Entry point for the helper process (`--extension-host`). Reads [`ToHost`] lines from stdin,
/// writes [`ToApp`] lines to stdout, and exits when stdin closes.
pub fn run() -> ! {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let limits = Limits::default();
    let out = Arc::new(OutWriter::new(BufWriter::new(stdout)));
    let turns = Arc::new(Turns::default());
    {
        let (out, turns) = (out.clone(), turns.clone());
        thread::spawn(move || {
            loop {
                thread::sleep(Duration::from_millis(250));
                if let Some(ext) = turns.stuck(limits.turn_time + STUCK_GRACE) {
                    // Its thread can't be ended alone; Baton starts a new process for the others.
                    let _ = out.send_stopped(ext, TIMEOUT_ERROR.into());
                    std::process::exit(1);
                }
            }
        });
    }
    run_io(BufReader::new(stdin.lock()), out, turns, limits);
    std::process::exit(0);
}

/// The turns running now, by extension run. The engine asks its interrupt handler only between
/// JavaScript steps; some built-in functions (`Array.prototype.reverse` on a huge length) never
/// do, so a watchdog looks at this from outside.
#[derive(Default)]
struct Turns(Mutex<HashMap<u64, (String, Instant)>>);

impl Turns {
    fn begin(&self, epoch: u64, ext: &str) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).insert(epoch, (ext.to_owned(), Instant::now()));
    }

    fn end(&self, epoch: u64) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(&epoch);
    }

    fn stuck(&self, limit: Duration) -> Option<String> {
        let turns = self.0.lock().unwrap_or_else(|e| e.into_inner());
        turns.values().find(|(_, since)| since.elapsed() >= limit).map(|(ext, _)| ext.clone())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SendOutcome {
    Sent,
    TooLarge,
    IoError,
}

struct OutWriter {
    inner: Mutex<Box<dyn Write + Send>>,
}

impl OutWriter {
    fn new<W: Write + Send + 'static>(writer: W) -> Self {
        Self { inner: Mutex::new(Box::new(writer)) }
    }

    fn send(&self, msg: &ToApp) -> SendOutcome {
        let Ok(line) = serde_json::to_string(msg) else {
            return SendOutcome::TooLarge;
        };
        if line.len() + 1 > MAX_LINE {
            return SendOutcome::TooLarge;
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.write_all(line.as_bytes()).is_err() || guard.write_all(b"\n").is_err() || guard.flush().is_err() {
            return SendOutcome::IoError;
        }
        SendOutcome::Sent
    }

    fn send_log(&self, ext: String, level: Level, text: String) -> SendOutcome {
        let text = truncate_chars(&text, MAX_LOG_CHARS);
        self.send(&ToApp::Log { ext, level, text })
    }

    fn send_stopped(&self, ext: String, error: String) -> SendOutcome {
        let error = truncate_chars(&error, MAX_LOG_CHARS);
        self.send(&ToApp::Stopped { ext, error })
    }

    fn send_reply(&self, id: u64, result: Result<Value, String>) -> SendOutcome {
        match self.send(&ToApp::Reply { id, result }) {
            SendOutcome::TooLarge => self.send(&ToApp::Reply { id, result: Err(OVERSIZED_REPLY_ERROR.into()) }),
            other => other,
        }
    }
}

enum LineRead {
    Line(Vec<u8>),
    TooLong,
    Eof,
}

fn read_line_bounded<R: BufRead>(reader: &mut R, max: usize) -> io::Result<LineRead> {
    let mut buf = Vec::new();
    let mut oversized = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if oversized {
                return Ok(LineRead::TooLong);
            }
            if buf.is_empty() {
                return Ok(LineRead::Eof);
            }
            return Ok(LineRead::Line(buf));
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if !oversized {
                if buf.len() + pos > max {
                    oversized = true;
                } else {
                    buf.extend_from_slice(&available[..pos]);
                }
            }
            reader.consume(take);
            if oversized {
                return Ok(LineRead::TooLong);
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(LineRead::Line(buf));
        }
        let take = available.len();
        if !oversized {
            if buf.len() + take > max {
                oversized = true;
                buf.clear();
            } else {
                buf.extend_from_slice(available);
            }
        }
        reader.consume(take);
    }
}

enum WorkerMsg {
    Folder(Option<Folder>),
    Call { id: u64, call: Call },
    Reply { id: u64, result: Result<Value, String> },
    Stop,
}

struct RunningExt {
    epoch: u64,
    cancel: Arc<AtomicBool>,
    tx: mpsc::Sender<WorkerMsg>,
    handle: Option<JoinHandle<()>>,
}

type PendingRequests = Arc<Mutex<HashMap<u64, (String, u64, mpsc::Sender<WorkerMsg>)>>>;

fn run_io<R: BufRead>(mut reader: R, out: Arc<OutWriter>, turns: Arc<Turns>, limits: Limits) {
    let pending_requests: PendingRequests = Arc::new(Mutex::new(HashMap::new()));
    let next_request_id = Arc::new(AtomicU64::new(1));
    let mut extensions: HashMap<String, RunningExt> = HashMap::new();
    let mut next_epoch: u64 = 1;

    loop {
        let line = match read_line_bounded(&mut reader, MAX_LINE) {
            Ok(LineRead::Line(line)) => line,
            Ok(LineRead::TooLong) => continue,
            Ok(LineRead::Eof) | Err(_) => break,
        };
        if line.iter().all(|b| b.is_ascii_whitespace()) {
            continue;
        }
        let Ok(msg) = serde_json::from_slice::<ToHost>(&line) else {
            continue;
        };

        match msg {
            ToHost::Start { ext, script, folder } => {
                stop_existing(&mut extensions, &pending_requests, &ext);
                let epoch = next_epoch;
                next_epoch += 1;
                let cancel = Arc::new(AtomicBool::new(false));
                let (tx, rx) = mpsc::channel();
                let worker_tx = tx.clone();
                let worker_cancel = cancel.clone();
                let worker_out = out.clone();
                let worker_turns = turns.clone();
                let worker_pending = pending_requests.clone();
                let worker_next_req = next_request_id.clone();
                let ext_name = ext.clone();
                let thread_name = format!("ext-{}", truncate_chars(&ext, 24));
                let spawned = thread::Builder::new().name(thread_name).spawn(move || {
                    run_extension_worker(WorkerConfig {
                        ext: ext_name,
                        epoch,
                        script,
                        folder,
                        limits,
                        cancel: worker_cancel,
                        rx,
                        self_tx: worker_tx,
                        out: worker_out,
                        turns: worker_turns,
                        pending_requests: worker_pending,
                        next_request_id: worker_next_req,
                    });
                });
                match spawned {
                    Ok(handle) => {
                        extensions.insert(ext, RunningExt { epoch, cancel, tx, handle: Some(handle) });
                    }
                    Err(err) => {
                        let _ = out.send_stopped(ext, format!("확장 스레드를 시작하지 못했어요: {err}"));
                    }
                }
            }
            ToHost::Stop { ext } => {
                stop_existing(&mut extensions, &pending_requests, &ext);
            }
            ToHost::Folder { ext, folder } => {
                if let Some(running) = extensions.get(&ext)
                    && running.tx.send(WorkerMsg::Folder(folder)).is_err()
                {
                    stop_existing(&mut extensions, &pending_requests, &ext);
                }
            }
            ToHost::Call { id, ext, call } => {
                if let Some(running) = extensions.get(&ext) {
                    if running.tx.send(WorkerMsg::Call { id, call }).is_err() {
                        stop_existing(&mut extensions, &pending_requests, &ext);
                        let _ = out.send_reply(id, Err(NOT_RUNNING_ERROR.into()));
                    }
                } else {
                    let _ = out.send_reply(id, Err(NOT_RUNNING_ERROR.into()));
                }
            }
            ToHost::Reply { id, result } => {
                let target = pending_requests.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                if let Some((ext, epoch, tx)) = target
                    && extensions.get(&ext).is_some_and(|r| r.epoch == epoch)
                {
                    let _ = tx.send(WorkerMsg::Reply { id, result });
                }
            }
        }
    }

    // Stdin closed: cancel and join every running extension cleanly.
    let all: Vec<String> = extensions.keys().cloned().collect();
    for ext in all {
        stop_existing(&mut extensions, &pending_requests, &ext);
    }
}

fn stop_existing(
    extensions: &mut HashMap<String, RunningExt>,
    pending_requests: &PendingRequests,
    ext: &str,
) {
    if let Some(mut running) = extensions.remove(ext) {
        running.cancel.store(true, Ordering::SeqCst);
        let _ = running.tx.send(WorkerMsg::Stop);
        pending_requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, (name, epoch, _)| !(name == ext && *epoch == running.epoch));
        if let Some(handle) = running.handle.take() {
            let _ = handle.join();
        }
    }
}

struct WorkerConfig {
    ext: String,
    epoch: u64,
    script: String,
    folder: Option<Folder>,
    limits: Limits,
    cancel: Arc<AtomicBool>,
    rx: mpsc::Receiver<WorkerMsg>,
    self_tx: mpsc::Sender<WorkerMsg>,
    out: Arc<OutWriter>,
    turns: Arc<Turns>,
    pending_requests: PendingRequests,
    next_request_id: Arc<AtomicU64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FatalStop {
    Cancelled,
    Timeout,
    Memory,
    Flood,
}

impl FatalStop {
    fn message(self) -> Option<&'static str> {
        match self {
            FatalStop::Cancelled => None,
            FatalStop::Timeout => Some(TIMEOUT_ERROR),
            FatalStop::Memory => Some(MEMORY_ERROR),
            FatalStop::Flood => Some(FLOOD_ERROR),
        }
    }
}

struct TimerEntry {
    due: Instant,
    interval: Option<Duration>,
}

struct WorkerState {
    cancel: Arc<AtomicBool>,
    deadline: Cell<Option<Instant>>,
    fatal: Cell<Option<FatalStop>>,
    rate_window_start: Cell<Instant>,
    rate_count: Cell<u32>,
    max_events_per_sec: u32,
    timers: RefCell<HashMap<u64, TimerEntry>>,
    unhandled: RefCell<Vec<(Persistent<JsValue<'static>>, String)>>,
}

impl WorkerState {
    fn new(cancel: Arc<AtomicBool>, max_events_per_sec: u32) -> Self {
        Self {
            cancel,
            deadline: Cell::new(None),
            fatal: Cell::new(None),
            rate_window_start: Cell::new(Instant::now()),
            rate_count: Cell::new(0),
            max_events_per_sec,
            timers: RefCell::new(HashMap::new()),
            unhandled: RefCell::new(Vec::new()),
        }
    }

    fn set_fatal(&self, stop: FatalStop) {
        if self.fatal.get().is_none() {
            self.fatal.set(Some(stop));
        }
    }

    fn fatal(&self) -> Option<FatalStop> {
        if self.cancel.load(Ordering::Relaxed) {
            self.set_fatal(FatalStop::Cancelled);
        }
        self.fatal.get()
    }

    fn begin_turn(&self, duration: Duration) {
        self.deadline.set(Some(Instant::now() + duration));
    }

    fn end_turn(&self) {
        self.deadline.set(None);
    }

    /// Counts an outgoing log or request against the per-second flood limit.
    fn record_event(&self) -> bool {
        if self.fatal().is_some() {
            return false;
        }
        let now = Instant::now();
        if now.duration_since(self.rate_window_start.get()) >= Duration::from_secs(1) {
            self.rate_window_start.set(now);
            self.rate_count.set(0);
        }
        let next = self.rate_count.get().saturating_add(1);
        self.rate_count.set(next);
        if next > self.max_events_per_sec {
            self.set_fatal(FatalStop::Flood);
            return false;
        }
        true
    }

    fn next_timer_due(&self) -> Option<Instant> {
        self.timers.borrow().values().map(|t| t.due).min()
    }

    fn take_due_timers(&self, now: Instant) -> Vec<u64> {
        let mut timers = self.timers.borrow_mut();
        let mut due_ids: Vec<(Instant, u64)> = timers
            .iter()
            .filter_map(|(&id, entry)| (entry.due <= now).then_some((entry.due, id)))
            .collect();
        due_ids.sort_unstable();
        let mut fired = Vec::with_capacity(due_ids.len());
        for (_, id) in due_ids {
            if let Some(entry) = timers.get_mut(&id) {
                if let Some(interval) = entry.interval {
                    entry.due = now + interval;
                } else {
                    timers.remove(&id);
                }
                fired.push(id);
            }
        }
        fired
    }
}

struct DispatchHandles {
    on_call: Persistent<Function<'static>>,
    on_reply: Persistent<Function<'static>>,
    on_folder: Persistent<Function<'static>>,
    on_timer: Persistent<Function<'static>>,
}

fn run_extension_worker(cfg: WorkerConfig) {
    let rt = match Runtime::new() {
        Ok(rt) => rt,
        Err(_) => {
            let _ = cfg.out.send_stopped(cfg.ext, MEMORY_ERROR.into());
            return;
        }
    };
    rt.set_memory_limit(cfg.limits.memory_bytes);
    rt.set_max_stack_size(cfg.limits.stack_bytes);

    let state = Rc::new(WorkerState::new(cfg.cancel.clone(), cfg.limits.max_events_per_sec));

    {
        let state = state.clone();
        rt.set_interrupt_handler(Some(Box::new(move || {
            if state.fatal.get().is_some() {
                return true;
            }
            if state.cancel.load(Ordering::Relaxed) {
                state.set_fatal(FatalStop::Cancelled);
                return true;
            }
            if let Some(deadline) = state.deadline.get()
                && Instant::now() >= deadline
            {
                state.set_fatal(FatalStop::Timeout);
                return true;
            }
            false
        })));
    }

    {
        let state = state.clone();
        rt.set_host_promise_rejection_tracker(Some(Box::new(move |ctx, promise, reason, is_handled| {
            if state.fatal().is_some() {
                return;
            }
            let mut list = state.unhandled.borrow_mut();
            if is_handled {
                if let Some(idx) = list.iter().position(|(p, _)| p.clone().restore(&ctx).ok().as_ref() == Some(&promise)) {
                    list.remove(idx);
                }
            } else {
                let (msg, stack) = extract_js_value_error(&ctx, reason);
                let text = if stack.is_empty() { msg } else { stack };
                let saved = Persistent::save(&ctx, promise);
                list.push((saved, text));
            }
        })));
    }

    let ctx = match Context::full(&rt) {
        Ok(ctx) => ctx,
        Err(_) => {
            let _ = cfg.out.send_stopped(cfg.ext, MEMORY_ERROR.into());
            return;
        }
    };

    // Scope ensures every Persistent handle is dropped before `ctx` and `rt`.
    let stop_error = {
        let dispatch = match install_prelude(&ctx, &cfg, &state) {
            Ok(handles) => handles,
            Err(err) => {
                drop(ctx);
                drop(rt);
                let _ = cfg.out.send_stopped(cfg.ext, err);
                return;
            }
        };

        // Run the extension's top-level script in one bounded turn.
        let start_result = run_startup(&ctx, &cfg, &state);
        if let Err(err) = start_result {
            clear_unhandled(&state);
            drop(dispatch);
            drop(ctx);
            drop(rt);
            cleanup_pending(&cfg);
            if let Some(error) = err {
                let _ = cfg.out.send_stopped(cfg.ext, error);
            }
            return;
        }

        if cfg.out.send(&ToApp::Started { ext: cfg.ext.clone() }) == SendOutcome::IoError {
            clear_unhandled(&state);
            drop(dispatch);
            drop(ctx);
            drop(rt);
            cleanup_pending(&cfg);
            return;
        }

        // Main event loop for calls, replies, folder changes, and timers.
        let mut final_stop: Option<String> = None;
        loop {
            if let Some(fatal) = state.fatal() {
                final_stop = fatal.message().map(str::to_owned);
                break;
            }

            // Fire any timers already due before blocking.
            let now = Instant::now();
            let due = state.take_due_timers(now);
            let fired = !due.is_empty();
            if fired {
                for timer_id in due {
                    run_turn(&ctx, &cfg, &state, |ctx| {
                        let f = dispatch.on_timer.clone().restore(ctx)?;
                        f.call::<_, ()>((timer_id as f64,))
                    });
                    if let Some(fatal) = state.fatal() {
                        final_stop = fatal.message().map(str::to_owned);
                        break;
                    }
                }
                if final_stop.is_some() || state.fatal().is_some() {
                    break;
                }
            }

            // Timers that are always due must not keep messages waiting.
            let msg = if fired {
                match cfg.rx.try_recv() {
                    Ok(msg) => Some(msg),
                    Err(mpsc::TryRecvError::Empty) => None,
                    Err(mpsc::TryRecvError::Disconnected) => break,
                }
            } else {
                match state.next_timer_due() {
                    Some(next_due) => {
                        let wait = next_due.saturating_duration_since(Instant::now());
                        match cfg.rx.recv_timeout(wait) {
                            Ok(msg) => Some(msg),
                            Err(mpsc::RecvTimeoutError::Timeout) => None,
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    }
                    None => match cfg.rx.recv() {
                        Ok(msg) => Some(msg),
                        Err(_) => break,
                    },
                }
            };

            let Some(msg) = msg else { continue };
            match msg {
                WorkerMsg::Stop => break,
                WorkerMsg::Folder(folder) => {
                    let name = folder.map(|f| f.name);
                    run_turn(&ctx, &cfg, &state, |ctx| {
                        let f = dispatch.on_folder.clone().restore(ctx)?;
                        f.call::<_, ()>((name,))
                    });
                }
                WorkerMsg::Call { id, call } => {
                    let (kind, name, key, payload) = match call {
                        Call::View { view, key, params } => ("view", view, key, params),
                        Call::Command { command, args } => ("command", command, String::new(), args),
                    };
                    let payload_json = serde_json::to_string(&payload).unwrap_or_else(|_| "null".into());
                    run_turn(&ctx, &cfg, &state, |ctx| {
                        let f = dispatch.on_call.clone().restore(ctx)?;
                        f.call::<_, ()>((id as f64, kind, name, key, payload_json))
                    });
                }
                WorkerMsg::Reply { id, result } => {
                    let (ok, text) = match result {
                        Ok(val) => (true, serde_json::to_string(&val).unwrap_or_else(|_| "null".into())),
                        Err(err) => (false, err),
                    };
                    run_turn(&ctx, &cfg, &state, |ctx| {
                        let f = dispatch.on_reply.clone().restore(ctx)?;
                        f.call::<_, ()>((id as f64, ok, text))
                    });
                }
            }

            if let Some(fatal) = state.fatal() {
                final_stop = fatal.message().map(str::to_owned);
                break;
            }
        }

        clear_unhandled(&state);
        drop(dispatch);
        final_stop
    };

    drop(ctx);
    drop(rt);
    cleanup_pending(&cfg);

    if let Some(error) = stop_error {
        let _ = cfg.out.send_stopped(cfg.ext, error);
    }
}

fn cleanup_pending(cfg: &WorkerConfig) {
    cfg.pending_requests
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|_, (name, epoch, _)| !(name == &cfg.ext && *epoch == cfg.epoch));
}

fn clear_unhandled(state: &Rc<WorkerState>) {
    state.unhandled.borrow_mut().clear();
}

fn install_prelude(ctx: &Context, cfg: &WorkerConfig, state: &Rc<WorkerState>) -> Result<DispatchHandles, String> {
    ctx.with(|ctx| {
        let host = Object::new(ctx.clone()).map_err(|e| format!("호스트 객체를 만들지 못했어요: {e}"))?;

        // initialFolder() -> string | null
        let init_folder = cfg.folder.as_ref().map(|f| f.name.clone());
        host.set(
            "initialFolder",
            Function::new(ctx.clone(), move || init_folder.clone()).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;

        // log(level, text)
        {
            let ext = cfg.ext.clone();
            let out = cfg.out.clone();
            let state = state.clone();
            host.set(
                "log",
                Function::new(ctx.clone(), move |level: String, text: String| {
                    if !state.record_event() {
                        return;
                    }
                    let level = match level.as_str() {
                        "warn" => Level::Warn,
                        "error" => Level::Error,
                        _ => Level::Info,
                    };
                    if out.send_log(ext.clone(), level, text) == SendOutcome::IoError {
                        state.set_fatal(FatalStop::Cancelled);
                    }
                })
                .map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
        }

        // sendRequest(method, paramsJson) -> requestId (f64, 0 on failure)
        {
            let ext = cfg.ext.clone();
            let epoch = cfg.epoch;
            let out = cfg.out.clone();
            let state = state.clone();
            let pending = cfg.pending_requests.clone();
            let next_req = cfg.next_request_id.clone();
            let self_tx = cfg.self_tx.clone();
            host.set(
                "sendRequest",
                Function::new(ctx.clone(), move |method: String, params_json: String| -> f64 {
                    if !state.record_event() {
                        return 0.0;
                    }
                    let params: Value = match serde_json::from_str(&params_json) {
                        Ok(v) => v,
                        Err(_) => Value::Null,
                    };
                    let id = next_req.fetch_add(1, Ordering::Relaxed);
                    pending
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(id, (ext.clone(), epoch, self_tx.clone()));

                    let msg = ToApp::Request { id, ext: ext.clone(), method, params };
                    match out.send(&msg) {
                        SendOutcome::Sent => id as f64,
                        SendOutcome::TooLarge => {
                            pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                            let _ = self_tx.send(WorkerMsg::Reply { id, result: Err(OVERSIZED_REQUEST_ERROR.into()) });
                            id as f64
                        }
                        SendOutcome::IoError => {
                            pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                            state.set_fatal(FatalStop::Cancelled);
                            0.0
                        }
                    }
                })
                .map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
        }

        // finishCall(callId, ok, payloadOrErr, stack)
        {
            let ext = cfg.ext.clone();
            let out = cfg.out.clone();
            let state = state.clone();
            host.set(
                "finishCall",
                Function::new(ctx.clone(), move |call_id: f64, ok: bool, payload: String, stack: String| {
                    if state.fatal().is_some() {
                        return;
                    }
                    let id = call_id as u64;
                    if ok {
                        let result = serde_json::from_str::<Value>(&payload)
                            .map_err(|e| format!("응답을 직렬화하지 못했어요: {e}"));
                        if out.send_reply(id, result) == SendOutcome::IoError {
                            state.set_fatal(FatalStop::Cancelled);
                        }
                    } else {
                        if !stack.is_empty() && state.record_event() {
                            let _ = out.send_log(ext.clone(), Level::Error, stack);
                        }
                        if out.send_reply(id, Err(truncate_chars(&payload, MAX_LOG_CHARS))) == SendOutcome::IoError {
                            state.set_fatal(FatalStop::Cancelled);
                        }
                    }
                })
                .map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
        }

        // setTimer(id, delayMs, repeat) -> bool
        {
            let state = state.clone();
            host.set(
                "setTimer",
                Function::new(ctx.clone(), move |id: f64, delay_ms: f64, repeat: bool| -> bool {
                    let mut timers = state.timers.borrow_mut();
                    if timers.len() >= MAX_TIMERS {
                        return false;
                    }
                    let ms = delay_ms.max(0.0) as u64;
                    let dur = Duration::from_millis(ms);
                    let interval = repeat.then(|| Duration::from_millis(ms.max(1)));
                    timers.insert(id as u64, TimerEntry { due: Instant::now() + dur, interval });
                    true
                })
                .map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
        }

        // clearTimer(id)
        {
            let state = state.clone();
            host.set(
                "clearTimer",
                Function::new(ctx.clone(), move |id: f64| {
                    state.timers.borrow_mut().remove(&(id as u64));
                })
                .map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
        }

        // oom() — called by prelude when an InternalError: out of memory is caught in JS.
        {
            let state = state.clone();
            host.set(
                "oom",
                Function::new(ctx.clone(), move || {
                    state.set_fatal(FatalStop::Memory);
                })
                .map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
        }

        let mut opts = EvalOptions::default();
        opts.global = true;
        opts.strict = true;
        opts.filename = Some("<prelude>".into());
        let factory: Function = ctx
            .eval_with_options(PRELUDE_JS, opts)
            .map_err(|e| format_ctx_error(&ctx, e).0)?;
        let dispatch: Object = factory.call((host,)).map_err(|e| format_ctx_error(&ctx, e).0)?;

        let get_fn = |name: &str| -> Result<Persistent<Function<'static>>, String> {
            let f: Function = dispatch.get(name).map_err(|e| e.to_string())?;
            Ok(Persistent::save(&ctx, f))
        };

        Ok(DispatchHandles {
            on_call: get_fn("onCall")?,
            on_reply: get_fn("onReply")?,
            on_folder: get_fn("onFolder")?,
            on_timer: get_fn("onTimer")?,
        })
    })
}

/// Evaluates a classic script, falling back to an import-less ES module only when classic syntax
/// fails on `export`. Static `import` and dynamic `import()` always fail cleanly.
fn eval_script<'js>(ctx: &Ctx<'js>, script: &str) -> rquickjs::Result<()> {
    let mut opts = EvalOptions::default();
    opts.global = true;
    opts.strict = false;
    opts.filename = Some("main.js".into());
    match ctx.eval_with_options::<JsValue, _>(script, opts) {
        Ok(_) => Ok(()),
        Err(Error::Exception) => {
            let exc = ctx.catch();
            let (msg, _) = extract_js_value_error(ctx, exc.clone());
            // Support export-bearing ES modules without imports; keep static `import` failing cleanly.
            let syntax = exc.as_object().and_then(|e| e.get::<_, String>("name").ok()).is_some_and(|name| name == "SyntaxError");
            if syntax && msg.contains("export") && !msg.contains("import") {
                let promise = Module::evaluate(ctx.clone(), "main.js", script)?;
                promise.finish::<()>()?;
                return Ok(());
            }
            // Re-throw the original exception so the caller extracts its full details.
            Err(ctx.throw(exc))
        }
        Err(other) => Err(other),
    }
}

/// Evaluates the extension script during startup. Returns `Err(Some(msg))` when the extension
/// must stop with an error, or `Err(None)` if intentionally cancelled.
fn run_startup(ctx: &Context, cfg: &WorkerConfig, state: &Rc<WorkerState>) -> Result<(), Option<String>> {
    state.begin_turn(cfg.limits.turn_time);
    cfg.turns.begin(cfg.epoch, &cfg.ext);
    let res: Result<(), String> = ctx.with(|ctx| {
        if let Err(err) = eval_script(&ctx, &cfg.script) {
            if matches!(err, Error::Allocation) {
                state.set_fatal(FatalStop::Memory);
                return Err(MEMORY_ERROR.into());
            }
            if state.fatal().is_some() {
                return Err(String::new());
            }
            let (msg, stack, is_oom) = format_ctx_error_full(&ctx, err);
            if is_oom {
                state.set_fatal(FatalStop::Memory);
                return Err(MEMORY_ERROR.into());
            }
            if !stack.is_empty() && state.record_event() {
                let _ = cfg.out.send_log(cfg.ext.clone(), Level::Error, stack);
            }
            return Err(msg);
        }
        drain_all_jobs(&ctx, cfg, state);
        flush_unhandled(&ctx, cfg, state);
        Ok(())
    });
    cfg.turns.end(cfg.epoch);
    state.end_turn();

    if let Some(fatal) = state.fatal() {
        return Err(fatal.message().map(str::to_owned));
    }
    res.map_err(Some)
}

fn run_turn<F>(ctx: &Context, cfg: &WorkerConfig, state: &Rc<WorkerState>, f: F)
where
    F: for<'js> FnOnce(&Ctx<'js>) -> rquickjs::Result<()>,
{
    state.begin_turn(cfg.limits.turn_time);
    cfg.turns.begin(cfg.epoch, &cfg.ext);
    ctx.with(|ctx| {
        if let Err(err) = f(&ctx) {
            classify_error(&ctx, state, err, cfg);
        }
        if state.fatal().is_none() {
            drain_all_jobs(&ctx, cfg, state);
            flush_unhandled(&ctx, cfg, state);
        }
    });
    cfg.turns.end(cfg.epoch);
    state.end_turn();
}

fn classify_error(ctx: &Ctx<'_>, state: &Rc<WorkerState>, err: Error, cfg: &WorkerConfig) {
    if state.fatal().is_some() {
        return;
    }
    if matches!(err, Error::Allocation) {
        state.set_fatal(FatalStop::Memory);
        return;
    }
    let (msg, stack, is_oom) = format_ctx_error_full(ctx, err);
    if is_oom {
        state.set_fatal(FatalStop::Memory);
        return;
    }
    if state.fatal().is_some() {
        return;
    }
    let text = if stack.is_empty() { msg } else { stack };
    if !text.is_empty() && state.record_event() {
        let _ = cfg.out.send_log(cfg.ext.clone(), Level::Error, text);
    }
}

fn drain_all_jobs(ctx: &Ctx<'_>, cfg: &WorkerConfig, state: &Rc<WorkerState>) {
    loop {
        if state.fatal().is_some() {
            return;
        }
        match ctx.drain_jobs() {
            Ok(()) => return,
            Err(job_err) => {
                if state.fatal().is_some() {
                    return;
                }
                match job_err.into_value(ctx) {
                    Ok(val) => {
                        if is_js_oom_value(&val) {
                            state.set_fatal(FatalStop::Memory);
                            return;
                        }
                        let (msg, stack) = extract_js_value_error(ctx, val);
                        if state.fatal().is_some() {
                            return;
                        }
                        let text = if stack.is_empty() { msg } else { stack };
                        if !text.is_empty() && state.record_event() {
                            let _ = cfg.out.send_log(cfg.ext.clone(), Level::Error, text);
                        }
                    }
                    Err(Error::Allocation) => {
                        state.set_fatal(FatalStop::Memory);
                        return;
                    }
                    Err(_) => {
                        if state.fatal().is_some() {
                            return;
                        }
                    }
                }
            }
        }
    }
}

fn flush_unhandled(ctx: &Ctx<'_>, cfg: &WorkerConfig, state: &Rc<WorkerState>) {
    let entries: Vec<_> = state.unhandled.borrow_mut().drain(..).collect();
    if state.fatal().is_some() {
        return;
    }
    for (promise, text) in entries {
        drop(promise);
        if state.record_event() {
            let _ = cfg.out.send_log(cfg.ext.clone(), Level::Error, format!("Unhandled rejection: {text}"));
        } else {
            break;
        }
    }
    let _ = ctx;
}

fn is_js_oom_value(val: &JsValue<'_>) -> bool {
    if let Some(obj) = val.as_object()
        && let Some(exc) = Exception::from_object(obj.clone())
    {
        let name = obj
            .get::<_, Option<rquickjs::Coerced<String>>>("name")
            .ok()
            .flatten()
            .map(|c| c.0)
            .unwrap_or_default();
        let message = exc.message().unwrap_or_default();
        return name == "InternalError" && message.eq_ignore_ascii_case("out of memory");
    }
    false
}

fn format_ctx_error(ctx: &Ctx<'_>, err: Error) -> (String, String) {
    let (msg, stack, _) = format_ctx_error_full(ctx, err);
    (msg, stack)
}

fn format_ctx_error_full(ctx: &Ctx<'_>, err: Error) -> (String, String, bool) {
    match err {
        Error::Exception => {
            let val = ctx.catch();
            if is_js_oom_value(&val) {
                return (MEMORY_ERROR.into(), String::new(), true);
            }
            let (msg, stack) = extract_js_value_error(ctx, val);
            (msg, stack, false)
        }
        Error::Allocation => (MEMORY_ERROR.into(), String::new(), true),
        other => (other.to_string(), String::new(), false),
    }
}

fn extract_js_value_error<'js>(ctx: &Ctx<'js>, val: JsValue<'js>) -> (String, String) {
    if let Some(obj) = val.as_object()
        && let Some(exc) = Exception::from_object(obj.clone())
    {
        let name = obj
            .get::<_, Option<rquickjs::Coerced<String>>>("name")
            .ok()
            .flatten()
            .map(|c| c.0)
            .unwrap_or_default();
        let message = exc.message().unwrap_or_default();
        let stack = exc.stack().unwrap_or_default();
        let msg = if !message.is_empty() {
            message.clone()
        } else if !name.is_empty() {
            name.clone()
        } else {
            "Error".into()
        };
        let full_stack = if !stack.is_empty() {
            let header = if !name.is_empty() && !message.is_empty() {
                format!("{name}: {message}")
            } else {
                msg.clone()
            };
            format!("{header}\n{stack}")
        } else {
            String::new()
        };
        return (msg, full_stack);
    }
    let text = val
        .get::<rquickjs::Coerced<String>>()
        .map(|c| c.0)
        .unwrap_or_else(|_| format!("{:?}", val.type_of()));
    let _ = ctx;
    (text, String::new())
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    text.chars().take(max).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// In-memory duplex stream pair driving `run_io` in a background thread.
    struct TestHost {
        in_tx: Option<mpsc::Sender<Vec<u8>>>,
        out_rx: mpsc::Receiver<ToApp>,
        handle: Option<JoinHandle<()>>,
    }

    struct ChannelReader {
        rx: mpsc::Receiver<Vec<u8>>,
        buf: Vec<u8>,
        pos: usize,
    }

    impl io::Read for ChannelReader {
        fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
            while self.pos >= self.buf.len() {
                match self.rx.recv() {
                    Ok(chunk) => {
                        self.buf = chunk;
                        self.pos = 0;
                    }
                    Err(_) => return Ok(0),
                }
            }
            let avail = &self.buf[self.pos..];
            let n = avail.len().min(dst.len());
            dst[..n].copy_from_slice(&avail[..n]);
            self.pos += n;
            Ok(n)
        }
    }

    struct ChannelWriter {
        tx: mpsc::Sender<ToApp>,
        line: Vec<u8>,
    }

    impl Write for ChannelWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.line.extend_from_slice(buf);
            while let Some(pos) = self.line.iter().position(|&b| b == b'\n') {
                let raw: Vec<u8> = self.line.drain(..=pos).collect();
                let trimmed = &raw[..raw.len() - 1];
                assert!(trimmed.len() <= MAX_LINE, "host emitted line over MAX_LINE");
                if !trimmed.is_empty() {
                    let msg: ToApp = serde_json::from_slice(trimmed).expect("valid ToApp JSON");
                    let _ = self.tx.send(msg);
                }
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl TestHost {
        fn start(limits: Limits) -> Self {
            let (in_tx, in_rx) = mpsc::channel();
            let (out_tx, out_rx) = mpsc::channel();
            let handle = thread::spawn(move || {
                let reader = BufReader::new(ChannelReader { rx: in_rx, buf: Vec::new(), pos: 0 });
                let writer = ChannelWriter { tx: out_tx, line: Vec::new() };
                run_io(reader, Arc::new(OutWriter::new(writer)), Arc::new(Turns::default()), limits);
            });
            Self { in_tx: Some(in_tx), out_rx, handle: Some(handle) }
        }

        fn send(&self, msg: &ToHost) {
            let mut bytes = serde_json::to_vec(msg).unwrap();
            bytes.push(b'\n');
            self.in_tx.as_ref().unwrap().send(bytes).unwrap();
        }

        fn recv(&self) -> ToApp {
            self.out_rx.recv_timeout(Duration::from_secs(5)).expect("ToApp message")
        }

        fn recv_until(&self, mut pred: impl FnMut(&ToApp) -> bool) -> (ToApp, Vec<ToApp>) {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut skipped = Vec::new();
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                let msg = self.out_rx.recv_timeout(left).unwrap_or_else(|_| {
                    panic!("timed out waiting for message; skipped {skipped:?}");
                });
                if pred(&msg) {
                    return (msg, skipped);
                }
                skipped.push(msg);
            }
        }
    }

    impl Drop for TestHost {
        fn drop(&mut self) {
            drop(self.in_tx.take());
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    #[test]
    fn sandbox_globals_frozen_and_eval_confined() {
        let host = TestHost::start(Limits::default());
        host.send(&ToHost::Start {
            ext: "sec".into(),
            script: r#"
                baton.commands.on("probe", () => {
                    const forbidden = ["require", "process", "fetch", "std", "os", "Deno", "Bun", "__host"];
                    const direct = forbidden.map((k) => typeof globalThis[k]);
                    const viaEval = forbidden.map((k) => eval("typeof " + k));
                    const viaFn = forbidden.map((k) => Function("return typeof " + k)());

                    let mutateThrew = false;
                    try { (function() { "use strict"; baton.api = 99; })(); } catch (_) { mutateThrew = true; }
                    let replaceGlobalThrew = false;
                    try { (function() { "use strict"; globalThis.baton = {}; })(); } catch (_) { replaceGlobalThrew = true; }

                    return {
                        api: baton.api,
                        direct,
                        viaEval,
                        viaFn,
                        frozen: [
                            Object.isFrozen(baton),
                            Object.isFrozen(baton.workspace),
                            Object.isFrozen(baton.views),
                            Object.isFrozen(baton.commands),
                            Object.isFrozen(baton.storage),
                            Object.isFrozen(baton.storage.workspace),
                            Object.isFrozen(baton.ui),
                            Object.isFrozen(baton.editor),
                        ],
                        mutateThrew,
                        replaceGlobalThrew,
                        globalKeysLeak: Object.getOwnPropertyNames(globalThis).filter((k) => k.startsWith("__")),
                    };
                });
            "#
            .into(),
            folder: None,
        });
        assert_eq!(host.recv(), ToApp::Started { ext: "sec".into() });

        host.send(&ToHost::Call {
            id: 1,
            ext: "sec".into(),
            call: Call::Command { command: "probe".into(), args: json!(null) },
        });
        let ToApp::Reply { id: 1, result: Ok(val) } = host.recv() else { panic!("expected Ok reply") };
        assert_eq!(val["api"], 1);
        assert_eq!(val["direct"], json!(["undefined", "undefined", "undefined", "undefined", "undefined", "undefined", "undefined", "undefined"]));
        assert_eq!(val["viaEval"], val["direct"]);
        assert_eq!(val["viaFn"], val["direct"]);
        assert_eq!(val["frozen"], json!([true, true, true, true, true, true, true, true]));
        assert_eq!(val["mutateThrew"], true);
        assert_eq!(val["replaceGlobalThrew"], true);
        assert_eq!(val["globalKeysLeak"], json!([]));
    }

    #[test]
    fn primordial_tampering_does_not_break_host_bridge() {
        let host = TestHost::start(Limits::default());
        host.send(&ToHost::Start {
            ext: "tamper".into(),
            script: r#"
                let seenFolder = null;
                baton.workspace.onChange((name) => { seenFolder = name; });
                baton.commands.on("echo", async (args) => {
                    const got = await baton.storage.get("k");
                    return { args, got, seenFolder, current: baton.workspace.name };
                });

                // Clobber globals and prototypes after registration.
                JSON.stringify = () => "BROKEN";
                JSON.parse = () => "BROKEN";
                Promise.prototype.then = () => { throw new Error("tampered then"); };
                Array.prototype.push = () => { throw new Error("tampered push"); };
                Map.prototype.get = () => { throw new Error("tampered map"); };
                Set.prototype.forEach = () => { throw new Error("tampered set"); };
            "#
            .into(),
            folder: Some(Folder { name: "init".into() }),
        });
        assert_eq!(host.recv(), ToApp::Started { ext: "tamper".into() });

        host.send(&ToHost::Folder { ext: "tamper".into(), folder: Some(Folder { name: "next".into() }) });
        host.send(&ToHost::Call {
            id: 7,
            ext: "tamper".into(),
            call: Call::Command { command: "echo".into(), args: json!({ "a": 1 }) },
        });

        let (req, _) = host.recv_until(|m| matches!(m, ToApp::Request { .. }));
        let ToApp::Request { id: req_id, method, params, .. } = req else { unreachable!() };
        assert_eq!(method, "storage.get");
        assert_eq!(params, json!({ "scope": "global", "key": "k" }));

        host.send(&ToHost::Reply { id: req_id, result: Ok(json!("stored-val")) });
        let (reply, _) = host.recv_until(|m| matches!(m, ToApp::Reply { id: 7, .. }));
        assert_eq!(
            reply,
            ToApp::Reply {
                id: 7,
                result: Ok(json!({
                    "args": { "a": 1 },
                    "got": "stored-val",
                    "seenFolder": "next",
                    "current": "next",
                })),
            }
        );
    }

    #[test]
    fn module_formats_and_imports_rejected() {
        let host = TestHost::start(Limits::default());

        // Export-bearing ES module without imports succeeds.
        host.send(&ToHost::Start {
            ext: "esm".into(),
            script: r#"
                export const answer = 42;
                baton.commands.on("ans", () => answer);
            "#
            .into(),
            folder: None,
        });
        assert_eq!(host.recv(), ToApp::Started { ext: "esm".into() });
        host.send(&ToHost::Call {
            id: 1,
            ext: "esm".into(),
            call: Call::Command { command: "ans".into(), args: json!(null) },
        });
        assert_eq!(host.recv(), ToApp::Reply { id: 1, result: Ok(json!(42)) });

        // Static import fails cleanly with Stopped.
        host.send(&ToHost::Start {
            ext: "bad-import".into(),
            script: r#"import * as os from "os"; console.log(os);"#.into(),
            folder: None,
        });
        let (stopped, _) = host.recv_until(|m| matches!(m, ToApp::Stopped { ext, .. } if ext == "bad-import"));
        assert!(matches!(stopped, ToApp::Stopped { .. }));

        // Dynamic import() rejects cleanly.
        host.send(&ToHost::Start {
            ext: "dyn-import".into(),
            script: r#"
                baton.commands.on("tryImport", async () => {
                    try {
                        await import("os");
                        return "unexpected";
                    } catch (e) {
                        return "rejected:" + String(e);
                    }
                });
            "#
            .into(),
            folder: None,
        });
        assert_eq!(host.recv(), ToApp::Started { ext: "dyn-import".into() });
        host.send(&ToHost::Call {
            id: 2,
            ext: "dyn-import".into(),
            call: Call::Command { command: "tryImport".into(), args: json!(null) },
        });
        let ToApp::Reply { id: 2, result: Ok(val) } = host.recv() else { panic!("expected reply") };
        assert!(val.as_str().unwrap().starts_with("rejected:"), "got {val}");
    }

    #[test]
    fn all_api_methods_requests_console_and_commands() {
        let host = TestHost::start(Limits::default());
        host.send(&ToHost::Start {
            ext: "api".into(),
            script: r#"
                baton.commands.on("add", (a) => a.x + a.y);
                baton.commands.on("exercise", async () => {
                    const sum = await baton.commands.run("add", { x: 2, y: 3 });
                    let missingCmdErr = "";
                    try { await baton.commands.run("no.such"); } catch (e) { missingCmdErr = e.message; }

                    const circ = {};
                    circ.self = circ;
                    console.log("hello", { a: 1 }, circ);
                    console.warn("w".repeat(5000));

                    await baton.views.refresh("todos");
                    await baton.views.refresh("todos", "k");
                    await baton.views.open({ view: "detail", key: "1", title: "One", params: { id: 1 } });
                    await baton.storage.set("g", [1, 2]);
                    await baton.storage.delete("g");
                    await baton.storage.keys();
                    await baton.storage.workspace.get("w");
                    await baton.storage.workspace.set("w", { ok: true });
                    await baton.storage.workspace.delete("w");
                    await baton.storage.workspace.keys();
                    const ok = await baton.ui.confirm({ title: "T", text: "X", ok: "예", danger: true });
                    const val = await baton.ui.input({ title: "I", value: "v", placeholder: "p" });
                    await baton.editor.open("src/main.rs", { line: 12 });
                    return { sum, missingCmdErr, ok, val };
                });
            "#
            .into(),
            folder: None,
        });
        assert_eq!(host.recv(), ToApp::Started { ext: "api".into() });

        // Unknown view / command return clear errors naming them.
        host.send(&ToHost::Call {
            id: 1,
            ext: "api".into(),
            call: Call::View { view: "missing.view".into(), key: String::new(), params: json!(null) },
        });
        let ToApp::Reply { id: 1, result: Err(err) } = host.recv() else { panic!("expected err") };
        assert!(err.contains("missing.view"), "err: {err}");

        host.send(&ToHost::Call {
            id: 2,
            ext: "api".into(),
            call: Call::Command { command: "missing.cmd".into(), args: json!(null) },
        });
        let ToApp::Reply { id: 2, result: Err(err) } = host.recv() else { panic!("expected err") };
        assert!(err.contains("missing.cmd"), "err: {err}");

        // Exercise every outgoing request and verify method + params shapes.
        host.send(&ToHost::Call {
            id: 3,
            ext: "api".into(),
            call: Call::Command { command: "exercise".into(), args: json!(null) },
        });

        let mut logs = Vec::new();
        let mut reqs = Vec::new();
        let final_reply = loop {
            match host.recv() {
                ToApp::Log { level, text, .. } => logs.push((level, text)),
                ToApp::Request { id, method, params, .. } => {
                    let reply_val = match method.as_str() {
                        "ui.confirm" => json!(true),
                        "ui.input" => json!("typed"),
                        "storage.keys" => json!([]),
                        _ => json!(null),
                    };
                    reqs.push((method, params));
                    host.send(&ToHost::Reply { id, result: Ok(reply_val) });
                }
                ToApp::Reply { id: 3, result } => break result.unwrap(),
                other => panic!("unexpected {other:?}"),
            }
        };

        assert_eq!(final_reply, json!({ "sum": 5, "missingCmdErr": "Unknown command: no.such", "ok": true, "val": "typed" }));
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].0, Level::Info);
        assert!(logs[0].1.contains("[Circular]"));
        assert_eq!(logs[1].0, Level::Warn);
        assert_eq!(logs[1].1.chars().count(), MAX_LOG_CHARS);

        assert_eq!(
            reqs,
            vec![
                ("views.refresh".into(), json!({ "view": "todos", "key": null })),
                ("views.refresh".into(), json!({ "view": "todos", "key": "k" })),
                ("views.open".into(), json!({ "view": "detail", "key": "1", "title": "One", "params": { "id": 1 } })),
                ("storage.set".into(), json!({ "scope": "global", "key": "g", "value": [1, 2] })),
                ("storage.delete".into(), json!({ "scope": "global", "key": "g" })),
                ("storage.keys".into(), json!({ "scope": "global" })),
                ("storage.get".into(), json!({ "scope": "workspace", "key": "w" })),
                ("storage.set".into(), json!({ "scope": "workspace", "key": "w", "value": { "ok": true } })),
                ("storage.delete".into(), json!({ "scope": "workspace", "key": "w" })),
                ("storage.keys".into(), json!({ "scope": "workspace" })),
                ("ui.confirm".into(), json!({ "title": "T", "text": "X", "ok": "예", "danger": true })),
                ("ui.input".into(), json!({ "title": "I", "value": "v", "placeholder": "p" })),
                ("editor.open".into(), json!({ "path": "src/main.rs", "line": 12 })),
            ]
        );
    }

    #[test]
    fn waiting_for_reply_does_not_count_toward_turn_limit() {
        let limits = Limits { turn_time: Duration::from_millis(120), ..Limits::default() };
        let host = TestHost::start(limits);
        host.send(&ToHost::Start {
            ext: "wait".into(),
            script: r#"
                baton.commands.on("slowReply", async () => {
                    const ans = await baton.ui.confirm({ title: "ok?" });
                    return ans;
                });
            "#
            .into(),
            folder: None,
        });
        assert_eq!(host.recv(), ToApp::Started { ext: "wait".into() });

        host.send(&ToHost::Call {
            id: 1,
            ext: "wait".into(),
            call: Call::Command { command: "slowReply".into(), args: json!(null) },
        });
        let ToApp::Request { id: req_id, .. } = host.recv() else { panic!("expected request") };

        // Sleep longer than the 120ms turn limit before replying.
        thread::sleep(Duration::from_millis(260));
        host.send(&ToHost::Reply { id: req_id, result: Ok(json!(true)) });
        assert_eq!(host.recv(), ToApp::Reply { id: 1, result: Ok(json!(true)) });
    }

    #[test]
    fn unhandled_rejection_logs_and_timers_work() {
        let host = TestHost::start(Limits::default());
        host.send(&ToHost::Start {
            ext: "bg".into(),
            script: r#"
                // Handled rejection must NOT log.
                const handled = Promise.reject(new Error("handled-one"));
                handled.catch(() => {});

                // Unhandled rejection MUST log as error.
                Promise.reject(new Error("bg-boom"));

                let ticks = 0;
                const iv = setInterval(() => {
                    ticks += 1;
                    if (ticks === 2) {
                        clearInterval(iv);
                        queueMicrotask(() => console.log("ticks:" + ticks));
                    }
                }, 15);
                const cancelled = setTimeout(() => console.log("should-not-run"), 15);
                clearTimeout(cancelled);
            "#
            .into(),
            folder: None,
        });

        let mut logs = Vec::new();
        let (done_log, skipped) = host.recv_until(|m| matches!(m, ToApp::Log { text, .. } if text == "ticks:2"));
        logs.extend(skipped);
        logs.push(done_log);

        assert!(logs.iter().any(|m| matches!(m, ToApp::Log { level: Level::Error, text, .. } if text.contains("bg-boom"))));
        assert!(!logs.iter().any(|m| matches!(m, ToApp::Log { text, .. } if text.contains("handled-one"))));
        assert!(!logs.iter().any(|m| matches!(m, ToApp::Log { text, .. } if text.contains("should-not-run"))));
    }

    #[test]
    fn oversized_reply_and_request_return_errors_without_crashing() {
        let host = TestHost::start(Limits::default());
        host.send(&ToHost::Start {
            ext: "big".into(),
            script: r#"
                baton.commands.on("hugeReply", () => "a".repeat(9 * 1024 * 1024));
                baton.commands.on("hugeReq", async () => {
                    try {
                        await baton.storage.set("k", "b".repeat(9 * 1024 * 1024));
                        return "unexpected";
                    } catch (e) {
                        return "err:" + e.message;
                    }
                });
                baton.commands.on("alive", () => "yes");
            "#
            .into(),
            folder: None,
        });
        assert_eq!(host.recv(), ToApp::Started { ext: "big".into() });

        host.send(&ToHost::Call {
            id: 1,
            ext: "big".into(),
            call: Call::Command { command: "hugeReply".into(), args: json!(null) },
        });
        let ToApp::Reply { id: 1, result: Err(err) } = host.recv() else { panic!("expected oversized reply err") };
        assert_eq!(err, OVERSIZED_REPLY_ERROR);

        host.send(&ToHost::Call {
            id: 2,
            ext: "big".into(),
            call: Call::Command { command: "hugeReq".into(), args: json!(null) },
        });
        let ToApp::Reply { id: 2, result: Ok(val) } = host.recv() else { panic!("expected handled req err") };
        assert_eq!(val, json!(format!("err:{OVERSIZED_REQUEST_ERROR}")));

        // Still alive after both oversized messages.
        host.send(&ToHost::Call {
            id: 3,
            ext: "big".into(),
            call: Call::Command { command: "alive".into(), args: json!(null) },
        });
        assert_eq!(host.recv(), ToApp::Reply { id: 3, result: Ok(json!("yes")) });
    }
}
