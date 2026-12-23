//! `--bench` / `--bench-type` / `--bench-scroll`: a scripted stream with timings taken inside the app.
//!
//! What the numbers are:
//! - total: from pushing the first chunk until the frame that shows the last chunk was handed to the GPU;
//! - chunk→frame / key→frame / scroll→frame: from the push, insert or wheel event until the frame containing it
//!   was handed over;
//! - frame time: main-thread time of one frame, from the root view's `render` until hand-over
//!   (layout, text shaping, painting; not the GPU's own time, nor the wait for a drawable, which only
//!   shows up as a gap);
//! - gap / blocked: a 1 ms heartbeat on the main thread. "blocked" is the share of the run spent in gaps
//!   longer than 16 ms.

use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use baton_model::{Action, AgentUpdate, DEFAULT_PROFILE};
use gpui::{App, AppContext as _, Entity, PlatformInput, ScrollDelta, ScrollEvent, Window, point, px};
use gpui_component::input::EditorState;

use serde_json::json;

use crate::{chat_pane::ChatPane, store::Store};

const SETTLE: Duration = Duration::from_secs(3);
const CHUNKS: usize = 200;
const CHUNK_INTERVAL: Duration = Duration::from_millis(16);
const TYPE_INTERVAL: Duration = Duration::from_millis(50);
const TYPED: &str = "let value = compute(42); // 한글 주석\n";
const SCROLL_INTERVAL: Duration = Duration::from_micros(16_667);
const SCROLL_STEP: f32 = 800.;
/// Steps in one direction before turning around: the stream lasts about 200 steps, so up once and back down.
const SCROLL_TURN: usize = 100;
const TIMEOUT: Duration = Duration::from_secs(45);

/// What happens while the chunks stream.
#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Stream,
    Type,
    Scroll,
}

#[derive(Default)]
struct Samples {
    first_frame: Option<Instant>,
    /// Set while the stream runs.
    start: Option<Instant>,
    end: Option<Instant>,
    /// Pushed chunks not painted yet: when, and the answer length that includes them.
    chunks: Vec<(Instant, usize)>,
    /// Typed characters or scroll steps not painted yet.
    inputs: Vec<Instant>,
    /// The rows seen at the top of the chat while scrolling.
    rows: Vec<usize>,
    chunk_ms: Vec<f64>,
    input_ms: Vec<f64>,
    frame_ms: Vec<f64>,
    gap_ms: Vec<f64>,
}

/// What is measured: chunks go through the store like an agent's.
pub struct Subject {
    pub store: Entity<Store>,
    pub key: String,
    pub chat: Entity<ChatPane>,
    pub editor: Entity<EditorState>,
}

#[derive(Clone, Default)]
pub struct Bench(Rc<RefCell<Samples>>);

impl Bench {
    /// Called once per frame, right after the frame was handed to the GPU. `started` is when its
    /// render began and `answer_len` how much of the last answer it shows.
    pub fn frame_done(&self, started: Instant, answer_len: usize) {
        let now = Instant::now();
        let s = &mut *self.0.borrow_mut();
        s.first_frame.get_or_insert(now);
        if s.start.is_none() || s.end.is_some() {
            return;
        }
        s.frame_ms.push(ms(now - started));
        for (pushed, _) in s.chunks.extract_if(.., |(_, len)| *len <= answer_len) {
            s.chunk_ms.push(ms(now - pushed));
        }
        s.input_ms.extend(s.inputs.drain(..).map(|at| ms(now - at)));
        if s.chunk_ms.len() == CHUNKS {
            s.end = Some(now);
        }
    }

    /// Settles, streams the chunks, prints one line and quits.
    pub fn run(&self, launched: Instant, subject: Subject, mode: Mode, window: &mut Window, cx: &mut App) {
        let Subject { store, key, chat, editor } = subject;
        let samples = self.0.clone();
        cx.spawn(async move |cx| {
            let mut last = Instant::now();
            loop {
                cx.background_executor().timer(Duration::from_millis(1)).await;
                let now = Instant::now();
                let s = &mut *samples.borrow_mut();
                if s.start.is_some_and(|start| start <= last) && s.end.is_none() {
                    s.gap_ms.push(ms(now - last));
                }
                last = now;
            }
        })
        .detach();

        let samples = self.0.clone();
        window
            .spawn(cx, async move |cx| {
                let executor = cx.background_executor().clone();
                let timer = |duration| executor.timer(duration);
                timer(SETTLE).await;
                let loaded = memory_mb();
                // The chunks go to a turn of their own, so their answer starts empty.
                let mut len = 0;
                let (agent, session) = key.split_once(':').unwrap_or((&key, ""));
                let (agent, session) = (agent.to_owned(), session.to_owned());
                let question =
                    Action::UserMessage { key: key.clone(), text: "측정".into(), attachments: vec![], brief_label: None };
                cx.update_entity(&store, |store, cx| store.apply(question, cx));
                let start = Instant::now();
                samples.borrow_mut().start = Some(start);

                if mode == Mode::Type {
                    let samples = samples.clone();
                    cx.spawn(async move |cx| {
                        for ch in TYPED.chars().cycle() {
                            if samples.borrow().end.is_some() {
                                break;
                            }
                            samples.borrow_mut().inputs.push(Instant::now());
                            let insert = |window: &mut Window, cx: &mut App| {
                                editor.update(cx, |editor, cx| editor.insert(ch.to_string(), window, cx))
                            };
                            if cx.update(insert).is_err() {
                                break;
                            }
                            cx.background_executor().timer(TYPE_INTERVAL).await;
                        }
                    })
                    .detach();
                }

                if mode == Mode::Scroll {
                    let (samples, chat) = (samples.clone(), chat.clone());
                    cx.spawn(async move |cx| {
                        for step in 0.. {
                            if samples.borrow().end.is_some() {
                                break;
                            }
                            let up = (step / SCROLL_TURN).is_multiple_of(2);
                            let event = ScrollEvent {
                                position: point(px(300.), px(400.)),
                                delta: ScrollDelta::Pixels(point(px(0.), px(if up { SCROLL_STEP } else { -SCROLL_STEP }))),
                                ..Default::default()
                            };
                            samples.borrow_mut().inputs.push(Instant::now());
                            let scroll = |window: &mut Window, cx: &mut App| {
                                window.dispatch_event(PlatformInput::Scroll(event), cx);
                                chat.read(cx).top_row(cx)
                            };
                            let Ok(row) = cx.update(scroll) else { break };
                            samples.borrow_mut().rows.push(row);
                            cx.background_executor().timer(SCROLL_INTERVAL).await;
                        }
                    })
                    .detach();
                }

                for i in 0..CHUNKS {
                    let chunk = format!("조각 {i} **굵게** ");
                    len += chunk.len();
                    samples.borrow_mut().chunks.push((Instant::now(), len));
                    let update = json!({
                        "sessionUpdate": "agent_message_chunk",
                        "content": { "type": "text", "text": chunk },
                    });
                    let update = AgentUpdate {
                        agent_id: agent.clone(),
                        profile_id: DEFAULT_PROFILE.into(),
                        session_id: session.clone(),
                        update,
                    };
                    cx.update_entity(&store, |store, cx| store.apply(Action::Update(update), cx));
                    timer(CHUNK_INTERVAL).await;
                }
                while samples.borrow().end.is_none() && start.elapsed() < TIMEOUT {
                    timer(Duration::from_millis(5)).await;
                }
                let active = cx.update(|window, _| window.is_window_active())?;
                println!("{}", samples.borrow_mut().report(mode, launched, loaded, memory_mb(), active));
                cx.update(|_, cx| cx.quit())
            })
            .detach();
    }
}

impl Samples {
    fn report(
        &mut self,
        mode: Mode,
        launched: Instant,
        loaded: Option<Memory>,
        end: Option<Memory>,
        active: bool,
    ) -> String {
        let (Some(first_frame), Some(start), Some(done)) = (self.first_frame, self.start, self.end) else {
            return format!("bench FAILED: {} of {CHUNKS} chunks painted", self.chunk_ms.len());
        };
        let total = ms(done - start);
        let memory = |m: Option<Memory>| match m {
            Some(m) => format!("{:.0}/{:.0} MB", m.resident, m.footprint),
            None => "n/a".into(),
        };
        let blocked = blocked_percent(&self.gap_ms, total);
        let mut line = format!(
            "bench total {total:.0} ms | longest gap {:.1} ms | blocked {blocked:.1}% | frame p95 {:.1} ms max {:.1} ms \
             ({} frames) | chunk→frame p95 {:.1} ms | first frame {:.0} ms after launch | resident/footprint loaded {} end {} | active {active}",
            percentile(&mut self.gap_ms, 100),
            percentile(&mut self.frame_ms, 95),
            percentile(&mut self.frame_ms, 100),
            self.frame_ms.len(),
            percentile(&mut self.chunk_ms, 95),
            ms(first_frame - launched),
            memory(loaded),
            memory(end),
        );
        if !self.input_ms.is_empty() {
            line += &format!(
                " | {}→frame p50 {:.1} p95 {:.1} max {:.1} ms ({} inputs)",
                if mode == Mode::Scroll { "scroll" } else { "key" },
                percentile(&mut self.input_ms, 50),
                percentile(&mut self.input_ms, 95),
                percentile(&mut self.input_ms, 100),
                self.input_ms.len(),
            );
        }
        if let (Some(first), Some(last)) = (self.rows.iter().min(), self.rows.iter().max()) {
            line += &format!(" | top row {first}–{last}");
        }
        line
    }
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.
}

/// Nearest-rank percentile; sorts `values`. 0 when there are none.
fn percentile(values: &mut [f64], percent: usize) -> f64 {
    values.sort_by(f64::total_cmp);
    let rank = (values.len() * percent).div_ceil(100);
    values.get(rank.saturating_sub(1)).copied().unwrap_or(0.)
}

fn blocked_percent(gaps: &[f64], total: f64) -> f64 {
    // Adding 0 turns the "-0" an empty sum gives into 0.
    (gaps.iter().filter(|gap| **gap > 16.).sum::<f64>() + 0.) / total * 100.
}

struct Memory {
    resident: f64,
    /// macOS "physical footprint", the number Activity Monitor shows.
    footprint: f64,
}

#[cfg(target_os = "macos")]
fn memory_mb() -> Option<Memory> {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v4>::zeroed();
    // SAFETY: `info` is a zeroed buffer of the type RUSAGE_INFO_V4 asks for.
    let info = unsafe {
        let status = libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V4, info.as_mut_ptr().cast());
        (status == 0).then(|| info.assume_init())?
    };
    let mb = |bytes: u64| bytes as f64 / (1024. * 1024.);
    Some(Memory { resident: mb(info.ri_resident_size), footprint: mb(info.ri_phys_footprint) })
}

#[cfg(not(target_os = "macos"))]
fn memory_mb() -> Option<Memory> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_use_the_nearest_rank() {
        let mut values: Vec<f64> = (1..=20).rev().map(f64::from).collect();
        assert_eq!(percentile(&mut values, 50), 10.);
        assert_eq!(percentile(&mut values, 95), 19.);
        assert_eq!(percentile(&mut values, 100), 20.);
        assert_eq!(percentile(&mut [], 95), 0.);
    }

    #[test]
    fn only_gaps_over_a_frame_count_as_blocked() {
        assert_eq!(blocked_percent(&[1., 16., 20., 30.], 100.), 50.);
    }
}
