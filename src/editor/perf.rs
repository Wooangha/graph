//! Opt-in frame timing. With `AI_GRAPH_PERF=1` the editor reports, on stderr, every frame that
//! took longer than a 60 Hz budget (with the time spent building each part of the window) and
//! once a second a summary. Any other non-empty value is a file path to append the report to.
//! Off, every call here is a single cached boolean check.

use std::cell::RefCell;
use std::io::Write as _;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const SLOW_FRAME: Duration = Duration::from_millis(16);
const REPORT_EVERY: Duration = Duration::from_secs(1);

fn sink() -> Option<&'static str> {
    static SINK: OnceLock<Option<String>> = OnceLock::new();
    SINK.get_or_init(|| {
        std::env::var("AI_GRAPH_PERF").ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty() && v != "0")
    })
    .as_deref()
}

pub fn enabled() -> bool {
    sink().is_some()
}

fn emit(line: &str) {
    match sink() {
        Some("1") | None => eprintln!("{line}"),
        Some(path) => {
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(f, "{line}");
            }
        }
    }
}

#[derive(Default)]
struct Window {
    since: Option<Instant>,
    frames: u32,
    slow: u32,
    build: Duration,
    total: Duration,
    max_total: Duration,
}

#[derive(Default)]
struct Frame {
    started: Option<Instant>,
    built: Option<Instant>,
    sections: Vec<(&'static str, Duration)>,
}

#[derive(Default)]
struct Perf {
    frame: Frame,
    window: Window,
}

thread_local! {
    static PERF: RefCell<Perf> = RefCell::new(Perf::default());
}

/// Marks the start of `GraphEditor::render`.
pub fn begin_frame() {
    if !enabled() {
        return;
    }
    PERF.with_borrow_mut(|p| p.frame = Frame { started: Some(Instant::now()), ..Frame::default() });
}

/// Times one part of the frame's element tree.
pub fn time<T>(label: &'static str, f: impl FnOnce() -> T) -> T {
    if !enabled() {
        return f();
    }
    let start = Instant::now();
    let out = f();
    let spent = start.elapsed();
    PERF.with_borrow_mut(|p| p.frame.sections.push((label, spent)));
    out
}

/// Marks the end of `render` (the element tree is built; layout and paint follow).
pub fn end_build() {
    if !enabled() {
        return;
    }
    PERF.with_borrow_mut(|p| p.frame.built = Some(Instant::now()));
}

/// Called from a paint callback placed after everything else: the frame is drawn.
pub fn end_frame() {
    if !enabled() {
        return;
    }
    let now = Instant::now();
    let mut lines = Vec::new();
    PERF.with_borrow_mut(|p| {
        let frame = std::mem::take(&mut p.frame);
        let Some(started) = frame.started else { return };
        let total = now - started;
        let build = frame.built.map_or(total, |b| b - started);
        let w = &mut p.window;
        let since = *w.since.get_or_insert(started);
        w.frames += 1;
        w.build += build;
        w.total += total;
        w.max_total = w.max_total.max(total);
        if total > SLOW_FRAME {
            w.slow += 1;
            let parts: Vec<String> = frame.sections.iter().map(|(l, d)| format!("{l} {}", ms(*d))).collect();
            lines.push(format!(
                "[perf] slow frame {} (build {} · layout+paint {}) · {}",
                ms(total),
                ms(build),
                ms(total - build),
                parts.join(" · ")
            ));
        }
        if now - since >= REPORT_EVERY {
            let n = w.frames.max(1);
            let (lock_max, lock_count) = crate::runtime::AgentRuntime::take_mirror_lock_stats();
            lines.push(format!(
                "[perf] {} frames/{:.1}s · avg build {} · avg frame {} · max frame {} · slow {} · mirror lock max {} over {} applies",
                w.frames,
                (now - since).as_secs_f32(),
                ms(w.build / n),
                ms(w.total / n),
                ms(w.max_total),
                w.slow,
                ms(lock_max),
                lock_count,
            ));
            *w = Window { since: Some(now), ..Window::default() };
        }
    });
    for line in lines {
        emit(&line);
    }
}

fn ms(d: Duration) -> String {
    format!("{:.1}ms", d.as_secs_f64() * 1000.0)
}
